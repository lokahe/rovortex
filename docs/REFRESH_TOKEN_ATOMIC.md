# Refresh Token 原子消费改造（issue #14）

> 状态：**已实施**（2026-11-27）。方案 §4 落地：trait 两参签名 + storage_pg 单事务实现 + 3 个回滚/并发测试；测试 stub 同步实现单锁串行化语义。
> 来源：[issue #14](https://github.com/lokahe/rovortex/issues/14) —— [P1] 将 refresh token 轮换改为原子消费与签发。
> 相关代码：`crates/users/src/service/login.rs`（refresh 流程）、`crates/storage_pg/src/refresh_tokens.rs`（仓储 SQL）。

## 1. 背景

refresh token 设计为**一次性**：每次刷新消费旧 token、签发新 token（轮换）。当前实现把「查活跃 → 吊销 → 查用户 → 签发」拆成四次独立的库调用，且吊销操作不反馈受影响行数——并发下同一 token 可被消费两次。

## 2. 当前流程时序图

```mermaid
sequenceDiagram
    autonumber
    participant C as 客户端
    participant G as 网关 POST /api/auth/refresh
    participant S as UserService.refresh
    participant R as RefreshTokenRepository
    participant U as UserRepository
    participant A as AuditRepository

    C->>G: refresh_token (明文)
    G->>S: refresh(token, ip, ctx)
    S->>S: hash(token) → token_hash
    S->>R: find_active_by_hash(token_hash)
    R-->>S: SELECT … WHERE revoked_at IS NULL AND expires_at > now()<br/>返回 (user_id, token_hash) 或 None
    alt 无活跃行
        S-->>C: InvalidRefreshToken（记 RefreshFailure 审计）
    end
    S->>R: revoke_by_hash(token_hash)
    R-->>S: UPDATE … SET revoked_at=now() WHERE revoked_at IS NULL<br/>⚠ 不返回 rows_affected，0 行也返回 Ok(())
    S->>U: find_by_id(user_id)
    U-->>S: user
    S->>A: RefreshSuccess（尽力而为，失败不阻断）
    S->>S: issue_session：状态检查 → 生成新 refresh token → INSERT
    S-->>C: 新 Session（access + refresh）
```

## 3. 竞态窗口（#14 的问题）

```mermaid
sequenceDiagram
    autonumber
    participant A as 并发请求 A
    participant B as 并发请求 B（同一 token）
    participant DB as PostgreSQL

    A->>DB: SELECT 活跃行 → 命中
    B->>DB: SELECT 活跃行 → 命中（A 尚未 UPDATE）
    A->>DB: UPDATE revoked_at → 1 行
    B->>DB: UPDATE revoked_at → 0 行（已被 A 吊销）
    Note over B: 但 revoke_by_hash 不看行数，0 行照样 Ok(())
    B->>DB: find_by_id → issue_session → 签发第二个会话
    Note over A,B: 结果：一个 token 换出两套新会话<br/>“一次性 token”在并发下形同虚设
```

三个缺陷点：

| # | 缺陷 | 后果 |
|---|------|------|
| ① | 查活跃 → 吊销 → 查用户 → 签发，四步无事务 | 中间失败留半状态：token 已吊销但无新会话（客户端被迫重登，可接受）；但「查用户失败时白吊销」不必要 |
| ② | `revoke_by_hash` 吞掉受影响行数 | 双消费无法检测：B 的 UPDATE 影响 0 行仍返回 Ok，照样签发会话 |
| ③ | 新 token INSERT 与旧 token 吊销不同事务 | 签发失败（如 DB 瞬断）时旧 token 已死、新 token 未生——半完成状态 |

另外 client 端重复提交（网络重试）是双消费的现实触发源：浏览器/HTTP 库超时重试时，同一 refresh token 常被连续发送两次。

## 4. 修复方案

### 4.1 核心：单条条件 UPDATE 完成消费判定

存储层新增 `consume_by_hash`，用**一条 UPDATE 的 WHERE 条件 + RETURNING** 把「是否活跃」的判定和「吊销」合并为原子操作：

```sql
UPDATE refresh_tokens
SET revoked_at = now()
WHERE token_hash = $1
  AND revoked_at IS NULL
  AND expires_at > now()
RETURNING user_id, token_hash
```

- 命中 1 行 → 返回 `(user_id, token_hash)`，消费成功
- 命中 0 行 → 不存在 / 已吊销 / 已过期，统一返回 `None` → 业务层报 `InvalidRefreshToken`

PG 的 UPDATE 对同一行的修改是串行化的（行锁），两个并发请求只有一个能命中，另一个 WHERE 不满足返回 0 行——**判定即消费，无双消费窗口**。

### 4.2 事务边界：消费 + 签发在同一事务

```
BEGIN
  1. UPDATE … RETURNING user_id        ← 原子消费（0 行则整个事务回滚，报 InvalidRefreshToken）
  2. SELECT 用户                        ← 失败/用户不存在 → 回滚（token 未被消费！）
  3. INSERT 新 refresh token            ← 失败 → 回滚（旧 token 未被消费）
COMMIT
```

相比现状的行为改进：**任何一步失败，旧 token 都不会被消费**。不再出现「旧 token 已吊销但新会话没签出来」的半状态；用户被删/冻结的场景下旧 token 保留原状（若已被其他途径吊销则本来也刷不了）。

事务在仓储层开（`PgRefreshTokenRepository` 持有 pool，`pool.begin()` 起事务；用户查询经注入的 `UserRepository` 走同一连接需要调整——见 4.4）。

### 4.3 业务层流程（改后）

`refresh_inner` 从「四步」缩为「三步」：

```rust
async fn refresh_inner(&self, token_hash: &str, client_ip: &str, ctx: &SessionContext) -> Result<Session, UserError> {
    // 1. 原子消费 + 取用户 + 签发新 token，全在一个事务
    let (user, new_refresh) = self.refresh.consume_and_issue(token_hash, ctx).await?;
    // 2. 审计（尽力而为）
    self.audit(Some(user.id), AuditAction::RefreshSuccess, "", client_ip).await;
    // 3. 签发 access token，组装 Session
    Ok(self.build_session(user, new_refresh))
}
```

### 4.4 事务归属的分层权衡

项目分层约定：事务放仓储层（storage_pg），业务层不接触 SQL/事务。但「消费 + 查用户 + 插新 token」跨越两个仓储（RefreshTokenRepository、UserRepository）。两种做法：

| 方案 | 做法 | 评价 |
|------|------|------|
| **A（采纳）** | `RefreshTokenRepository` 增加 `consume_and_issue(hash, ctx)`，内部开事务：消费旧 token → 注入的 `UserRepository` 查用户（**同一 tx 连接**）→ INSERT 新 token → commit | 单一仓储方法承担完整轮换事务；缺点是 RefreshTokenRepository 反向依赖 UserRepository——用回调/闭包注入查询逻辑规避循环依赖 |
| B | 业务层显式管理事务 | 违反分层（业务层不得持有事务），否决 |

具体接口（方案 A）：

```rust
#[async_trait]
pub trait RefreshTokenRepository: Send + Sync {
    // …现有方法…

    /// 原子消费旧 token 并在同一事务内签发新 token。
    /// 返回 (消费到的 user_id, 新 token 明文哈希, 新 token 行 id)。
    /// 0 行命中（不存在/已吊销/已过期）返回 Ok(None)。
    /// 用户查询失败或用户不存在 → 整个事务回滚，旧 token 保持未消费。
    async fn consume_and_issue(
        &self,
        token_hash: &str,
        issue: IssueRefreshToken<'_>,   // 新 token 的插入参数（由业务层预生成）
    ) -> Result<Option<(Uuid, NewRefreshToken)>, UserError>;
}
```

事务内查用户：给 `consume_and_issue` 传一个「在同一事务连接上执行」的用户查询闭包，由 storage_pg 内部实现（同 crate 可直接用 `sqlx::PgConnection`，无 trait 循环）：

```rust
// storage_pg 内部
let mut tx = self.pool.begin().await?;
let row = sqlx::query!(UPDATE …RETURNING…).fetch_optional(&mut *tx).await?;
let Some(row) = row else { tx.rollback(); return Ok(None) };      // 0 行 → InvalidRefreshToken 由业务层映射
let user = sqlx::query!(SELECT … FROM users WHERE id = $1 …)      // 同一 tx 连接
    .bind(row.user_id).fetch_optional(&mut *tx).await?;
let Some(user) = user else { tx.rollback()?; return Err(UserError::UserNotFound) };
sqlx::query!(INSERT INTO refresh_tokens …).execute(&mut *tx).await?;
tx.commit().await?;
```

### 4.5 新 token 的生成归属

现状：业务层 `issue_session` 生成明文 token + 哈希，把 `NewRefreshToken` 交给仓储插入。改造后保持不变——**生成仍在业务层**（哈希算法、TTL、token 格式的领域规则不该下沉到 storage_pg），仓储只负责「在事务里插这行」。即 `issue` 参数由业务层构造好传入。

### 4.6 测试存储的同步改造

`TestRefreshRepository`（`crates/users/src/service/tests.rs`）实现同样的 `consume_and_issue` 语义：

- 用 `HashMap` + 检查 `revoked_at`/`expires_at` 模拟条件 UPDATE；命中则置 revoked 并插入新 token
- 返回值、错误语义与 PG 版一致（0 行 → None；用户不存在 → UserNotFound）

### 4.7 并发验证测试

新增集成测试（PG 环境）：

```rust
// 同一 token 两个并发 consume_and_issue：恰好一个 Ok(Some)，一个 Ok(None)
let (r1, r2) = tokio::join!(repo.consume_and_issue(&h, &issue), repo.consume_and_issue(&h, &issue));
assert!(r1.is_some() ^ r2.is_some());   // 异或：恰好一个成功
```

事务回滚用例：

- 用户不存在 → `UserNotFound`，且旧 token 的 `revoked_at` 仍为 NULL（未消费）
- 新 token 插入失败（模拟）→ 同样回滚，旧 token 未消费

### 4.8 错误语义与兼容性

| 场景 | 现状 | 改后 |
|------|------|------|
| token 不存在/已吊销/已过期 | `InvalidRefreshToken` | 不变（0 行 → None → 同错误） |
| 并发双消费 | 两个都成功 | 恰好一个成功，另一个 `InvalidRefreshToken` |
| 用户已删除 | token 白吊销 + `UserNotFound` | `UserNotFound`，token 未消费 |
| 新 token 插入失败 | 旧 token 已吊销（半状态） | 全回滚，旧 token 未消费，客户端重试即可 |
| 审计失败 | 不阻断（现状保持） | 不变（audit 在事务外，尽力而为） |

对外 API 行为不变（同样的错误码），纯内部健壮性改造。

## 5. 修复后时序图

```mermaid
sequenceDiagram
    autonumber
    participant C as 客户端
    participant G as 网关 POST /api/auth/refresh
    participant S as UserService.refresh
    participant R as RefreshTokenRepository
    participant DB as PostgreSQL（单事务）

    C->>G: refresh_token (明文)
    G->>S: refresh(token, ip, ctx)
    S->>S: hash(token)；预生成新 refresh token（明文+哈希）
    S->>R: consume_and_issue(token_hash, issue)
    rect rgb(235, 245, 255)
        R->>DB: BEGIN
        R->>DB: UPDATE … SET revoked_at=now()<br/>WHERE token_hash=$1 AND revoked_at IS NULL AND expires_at>now()<br/>RETURNING user_id
        alt 命中 0 行（不存在/已吊销/已过期/被并发抢先）
            R-->>S: Ok(None) → InvalidRefreshToken（事务已回滚，无副作用）
        else 命中 1 行
            R->>DB: SELECT 用户（同一事务连接）
            alt 用户不存在
                R-->>S: Err(UserNotFound)（回滚，旧 token 未消费）
            else 用户正常
                R->>DB: INSERT 新 refresh token 行
                R->>DB: COMMIT
                R-->>S: Ok(Some((user_id, 新 token)))
            end
        end
    end
    S->>S: 审计 RefreshSuccess（事务外，尽力而为）
    S-->>C: 新 Session（access + refresh）
```

并发语义：

```mermaid
sequenceDiagram
    autonumber
    participant A as 并发请求 A
    participant B as 并发请求 B（同一 token）
    participant DB as PostgreSQL

    A->>DB: UPDATE … WHERE revoked_at IS NULL … RETURNING
    Note over DB: 行锁：B 的 UPDATE 等待 A 提交
    B->>DB: UPDATE …（被 A 阻塞，A 提交后执行）
    A-->>A: 命中 1 行 → 签发会话 ✅
    B-->>B: 命中 0 行（revoked_at 已非 NULL）→ InvalidRefreshToken ❌
    Note over A,B: 判定即消费：恰好一个成功
```

## 6. 验收标准对照（issue #14 原文）

| 验收标准 | 本方案如何满足 |
|----------|----------------|
| 同一旧 token 的并发刷新最多一个成功 | 条件 UPDATE 行锁串行化，判定即消费（§4.1、§5 并发图） |
| 新 token 创建失败时不留半完成状态 | 消费+查用户+插入同一事务，任一失败整体回滚（§4.2） |
| PostgreSQL 集成测试覆盖并发刷新和事务回滚 | §4.7：并发异或断言 + 用户不存在回滚 + 插入失败回滚 |
