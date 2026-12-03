# Rovortex 架构决策记录（ADR）

> 状态标记说明：本文档描述**当前实现**（2026-11-30 勘实）。早期阶段的规划快照
> 保留在 §8 历史决策记录中，与现状冲突时以本文为准。

## 1. 架构风格：模块化单体（Modular Monolith）

**决策**：以 Workspace 多 crate 组织代码，每个业务域一个 crate（当前 `users`），
单一可执行入口 `gateway_api`；基础设施独立 crate（`storage_pg`、`infra_mail`）。

**理由**：
- 相比微服务：无网络开销、无分布式事务、单进程部署运维简单；
- 相比单 crate 大泥球：编译增量、边界由编译器强制（crate 间只能通过显式 `pub` API 交互）、团队可并行；
- 演进友好：任何模块未来可独立抽出为服务（其 trait 边界与 HTTP API 已经就位）。

**依赖规则（编译器强制）**：

```
gateway_api ──▶ users / monitor（业务域） ──▶ common（横切契约，无框架依赖）
    │  │  │              ▲                        ▲
    │  │  └─ storage_pg / infra_mail（实现 common+users 定义的 trait，注入回业务层）
    │  └─ web/admin（admin SPA 构建产物经 rust-embed 嵌入）
    └─ 单一部署单元：一个二进制 = API + admin 面板
```

- `users` 禁止依赖 axum / sqlx / 数据库驱动（serde 仅用于 JWT claims 与
  配置反序列化，属业务数据本身）；
- 表现层只做：协议适配（JSON DTO）、状态码映射、依赖注入；
- 业务层只做：领域规则、用例编排、发布抽象（trait）；
- **仓储 trait 不出业务层**（issue #20）：`UserService::repository()` 已收窄
  为 `#[cfg(test)]`，gateway 侧跨层仓储访问是编译错误；表现层读资料走
  `UserService::get_profile()`。

## 2. 用户系统设计

### 实体

| 字段 | 类型 | 说明 |
|------|------|------|
| id | UUID v7 | 时间有序，B 树索引友好；由仓储实现生成 |
| username | String | 3-32 字符，字母开头，`[A-Za-z0-9_]`；大小写不敏感唯一；可自动生成（邮箱前缀 + 4 位后缀） |
| email | String | 格式门槛校验；大小写不敏感唯一；变更走验证邮件确认 |
| password_hash | String | PHC 格式 Argon2id，禁止序列化出业务层；可空（纯 OAuth 账号） |
| status | i16 | 0=active / 1=banned / 2=deleted（软删 + 冷静期恢复） |
| is_admin | bool | 管理面权限；每请求实时校验（见 §3） |

### 用例（按域拆分模块，crates/users/src/service/）

- **registration**：不建号式注册（先验证邮箱后建号）、码 + magic link 双通道、
  username 自动生成；
- **login**：密码登录（LoginGuard 限流）、email-entry 统一入口（登录/注册合一，
  防枚举 200/202）；
- **oauth**：GitHub + Google/Microsoft OIDC + Discord OAuth2；身份绑定/解绑；资料同步；
- **password_reset**：verified-only 门（未验证账号不可走重置，防接管）；
- **email_flows**：邮箱验证 / 变更邮箱，验证码 + PC 链接 + App 深链三通道矩阵；
- **account**：注销（软删 + 冷静期）与恢复；
- **refresh token 轮换**：`consume_and_rotate` 单事务原子消费 + 签发（issue #14，
  见 docs/REFRESH_TOKEN_ATOMIC.md）；设备会话列表与踢除。

### 安全决策

1. **Argon2id** 而非 bcrypt/scrypt：OWASP 2024 首选推荐，抗 GPU/ASIC；
2. **防账号枚举**：登录失败统一 `InvalidCredentials`；注册/发码类端点恒 202；
3. **防时序侧信道**：argon2 的 `PasswordVerifier` 为常数时间比较；
4. **唯一性双重保险**：服务层预检查（快速友好错误）+ 仓储层强制唯一（并发正确性，数据库阶段用唯一索引）；
5. **密码不出业务层**：`User` 实体不实现 Serialize，对外 DTO 由表现层显式构造；
6. **封禁即时生效**（issue #15）：守卫中间件每请求实时查账号状态（无缓存 TTL，
   撤销延迟 = 0）；封禁用户即使持有效 access token 也被 403；
7. **启动配置校验**（issue #17）：JWT 密钥缺失/空白/占位/<32 字符直接拒绝启动；
8. **Docker socket 零挂载**（issue #18）：容器自重启 = marker 文件 + 宿主机
   systemd path unit，应用进程无任何 Docker 控制能力。

## 3. 认证与会话策略（已决策，替代 §8 的历史未决项）

**混合模型**：

- **access token**：JWT（HS256），2 小时有效，无状态验证；但每请求叠加
  `ensure_active`（账号状态实时查库）——"无状态验证 + 有状态授权"；
- **refresh token**：服务端存储（PG，SHA-256 哈希落库），轮换制（每次刷新
  旧 token 原子消费 + 新 token 同事务签发），TTL 可配置（默认天级）；
- **吊销路径**：改密码/封禁/强制下线 → `revoke_all_for_user`（refresh 即时
  失效）+ 状态检查（access 即时失效）；无缓存窗口。

**SSE 认证例外**（issue #21）：EventSource 无法携带自定义头，两个 admin-only
观测流（日志/metrics）从 `access_token` query 参数取 JWT；代理侧防护见
docs/DEPLOY.md「访问日志与凭据脱敏」。

## 4. 依赖注入（组合根模式）

- 全部契约（`UserRepository`、`RefreshTokenRepository`、
  `EmailVerificationRepository`、`MailSender`、`LoginGuard`、
  `AuditRepository`、`OauthIdentityRepository`、`DbBrowser`）定义在 `users`
  或 `gateway_api`；
- 具体实现（`storage_pg::*`、`infra_mail::ResendSender`）以
  `Arc<dyn Trait>` 注入；
- 唯一组装点：`gateway_api::state::AppState::with_log_buffer()`。

## 5. 错误处理流

```
UserError（users，thiserror）
    └─▶ ApiError（gateway_api，IntoResponse）
            ├─ UsernameTaken / EmailTaken      → 409 CONFLICT
            ├─ InvalidUsername/Email/Password  → 400 BAD_REQUEST
            ├─ UserNotFound                    → 404 NOT_FOUND
            ├─ InvalidCredentials              → 401 UNAUTHORIZED
            ├─ AccountBanned / AccountDeleted  → 403 FORBIDDEN
            └─ Hashing（意外）                  → 500 + error! 日志
```

## 6. 健康探针与部署假设（issue #19）

| 端点 | 语义 | 行为 |
|---|---|---|
| `GET /health` | liveness | 纯进程响应，不查依赖；DB 故障不触发重启 |
| `GET /ready` | readiness | DB `SELECT 1`；compose healthcheck 指向此端点 |

**单实例假设**（issue #12，硬约束）：限流（LoginGuard / MailRateLimiter /
confirm 限流）、定时任务框架、metrics 折线图、日志 ring buffer 均为进程内
实现——**禁止多副本**。完整后果表与扩容前置条件见 docs/DEPLOY.md
「单实例约束」。

**部署入口**：唯一 TLS 入口 `https://api.lokahe.top:8443`（Caddy 反代 →
loopback:8080）；admin 面板同二进制（`/admin`，rust-embed 嵌入），经
`https://admin.lokahe.top:8443`（Caddy file_server + `/api/*` 反代）。
完整部署流程见 docs/DEPLOY.md。

## 7. 架构分层决策与模块边界

### 7.1 当前分层（已落地，2026-11-30 三层拆分）

```
gateway_api (表达层: axum 路由/守卫/SSE/嵌入式 admin SPA)
    │
    ▼
users (用户业务域)      monitor (客户端可观测性域: 崩溃遗言, 未来日志/请求监控)
    │                      │
    └──────┬───────────────┘
           ▼
common (横切契约: audit / settings / mail / login_guard)
           ▲ (trait 注入)
storage_pg / infra_mail (持久化 / 邮件实现)
```

### 7.2 依赖规则（编译器强制）

- `gateway_api` 可依赖 `users`、`monitor`、`storage_pg`、`infra_mail`、`common`；
- 业务域（users / monitor）→ common；禁止依赖 gateway_api、axum、sqlx、HTTP 客户端；
- `common` 不依赖任何业务域；基础设施层只实现 common/users 定义的 trait；
- `storage_pg` 是唯一持久化实现（in-memory 仅存于测试）；换实现 = 换 crate；
- 新业务模块接入标准路径：新 crate 依赖 common（拿审计/设置契约）→
  gateway 加路由组 + admin 路由组按需加管理端点 → 组合根注入。

### 7.3 基础公共模块（`common`）决策

结论：**已拆**（2026-11-30，原「暂不拆」判定的触发条件已成立——
crash_report 成为第二个业务域，db_browse/audit 等横切契约被 admin 复用，
且新模块不能为拿契约而依赖 users）。

common 现含：审计（`AuditRepository` + 独立 `AuditError`）、运行期设置
（`AppSettings`/`SettingsStore`）、邮件（`MailSender`）、登录限流
（`LoginGuard` + `LoginGuardError`）。拆分时归正的错误寄居：审计/限流
原借用 `UserError`，现各自有领域错误，业务层经 `From` 转换保持网关错误面不变。

db_browse 留在 users（表白名单与 users 表耦合）；新表出现时再评估上移。

## 8. 历史决策记录（规划快照，已被现状超越）

以下为首版架构文档（2026-09）的路线图与未决项，保留供追溯：

| 历史条目 | 现状 |
|---|---|
| Phase 1：骨架 + 注册/登录 + Argon2id + in-memory | ✅ 已落地并演进 |
| Phase 2：JWT 双令牌、登录限流、refresh 轮换 | ✅ 已落地（+#14 原子轮换、+#15 状态检查） |
| Phase 3：PostgreSQL 落地 | ✅ 已落地（12 个迁移，见 docs/DATABASE.md） |
| Phase 4：邮箱验证、密码重置、审计日志 | ✅ 已落地（Resend 替代 lettre；三通道矩阵超原规划） |
| Phase 5：RBAC、OAuth2、新业务模块 | OAuth ✅（GitHub+Google+Microsoft+Discord）；RBAC 未做（当前 admin 二元）；新业务模块未启动 |
| ~~未决策：会话策略 JWT vs 服务端会话~~ | ✅ 已决策：混合模型（JWT + 服务端 refresh + 实时状态检查），见 §3 |
| ~~未决策：观测后端 OTLP → Prometheus/Grafana 或 Jaeger~~ | 进程内 /metrics（折线图数据）+ ring buffer 日志页，未接外部后端；多实例前必须重决策（见 §6） |

历史决策中仍然有效的条目：数据库 PostgreSQL 16+ / 访问层 sqlx / 迁移
sqlx migrate / 本地开发 docker-compose PG 容器。
~~`common` 暂不拆~~ → 已拆（见 §7.3）。
