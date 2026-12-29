# 远程配置（Remote Config）

下发给各端的运行期参数：admin CRUD 即生效，客户端经 GET `/api/config` 拉取 + SSE 收 revision 回拉。
与「服务配置」(`/api/admin/config`, .env + 重启) 完全独立——那个管服务端自身运行环境，这里管客户端。

## 三层结构

| 层 | 位置 | 说明 |
|---|---|---|
| 领域 crate | `crates/remote_config` | 类型/校验/Service（内存快照 + 写穿存储 + revision 多播），store trait 由 storage_pg 实现 |
| 存储 | `migrations/0014_create_remote_configs.sql` | `remote_configs`（key 主键）+ `remote_config_meta` 单行 revision 计数（同事务 +1 RETURNING） |
| 网关 | `crates/gateway_api/src/routes/{public_config,remote_config}.rs` | 公开拉取+SSE / admin CRUD + 审计 |
| admin 前端 | `web/admin/src/pages/RemoteConfigPage.tsx` | CRUD、启停、平台/类型标签；platform 语义写进页内提示 |
| Android | `backend-rovortex/.../RemoteConfigRepository.kt` | 前台 SSE 订阅 + ETag 拉取 + DataStore 离线缓存 + 类型化取值 |

## 端点

| 方法/路径 | 说明 |
|---|---|
| `GET /api/config?platform=android` | 公开下发：仅 enabled 且 platform=all 或匹配项；`ETag: "N"`，If-None-Match 命中 → 304 |
| `GET /api/config/stream?since=N` | SSE：先补发一次 `event: config`（since≠当前才补），之后每次写广播 `{"revision":N}`；KeepAlive 15s；每 IP 并发上限（SseConcurrencyLimiter，超限 429） |
| `GET/POST /api/admin/remote-config` | 列表（含 disabled）/ 新增（key 冲突即覆盖） |
| `PUT/DELETE /api/admin/remote-config/{key}` | 覆盖式更新（key 不可改）/ 删除（不存在 404） |

## 关键语义

- **revision 全局单调**：单行表计数器，客户端只比 revision，不做 per-key diff；推送只是加速器，拉取是事实来源。
- **platform 是「谁能看见」**：一行一 key 一值；不同端要不同值时拆 key（如 `xxx.android`）。未知平台只拿到 all 项。
- **值类型**：string/int/bool/json，服务端校验值与类型匹配（bool 仅 true/false，int i64，json 可解析）。
- **上限**：条目 200（已有 key 更新不受限）、值 ≤4096B、description ≤512、key/group `[a-z0-9_.]`（写入时 trim+小写归一化）。
- **审计**：admin 写/删记 `admin_remote_config_update`（detail 含 key + revision）。

## Android 消费端

- `RemoteConfigRepository.start()`（MyApplication 调用）：装缓存 → 首拉 → ProcessLifecycleOwner 绑定（onStart 拉取+连 SSE，onStop 断开，后台不占每 IP 配额）。
- SSE 客户端：共享连接池 `newBuilder().readTimeout(0)`（15s 心跳不能触发读超时）；断流退避 1s→30s，onOpen 复位；后台 cancel 不会触发重连（sseWanted 门控）。
- 缓存：独立 DataStore 文件 `rovortex_remote_config`（revision + values JSON + etag），离线启动即有上次快照。
- 服务器响应无条件覆盖本地（不比 revision 大小——降级部署下服务器 revision 可能小于客户端缓存，以服务器为准）。
- 取值：`string/bool/int(key, default)`；首个消费参数 `app.log_level` 热更新 L.setLevel（CrashConfig 不可热更，见下）。
- DevTools 测试项：崩溃测试卡下方 Remote config 卡（revision + 全量键值 + 强制拉取），仅 debug 变体。

## 待定 / 待完善

1. **运行时查询而非 sqlx 宏**：`storage_pg/src/remote_configs.rs` 用 `sqlx::query()`（本地无 PG 无法 `cargo sqlx prepare` 出 .sqlx 缓存）。后续本地有 PG 时可改宏获得编译期校验。
2. **updated_by 存 user_id（UUID）**：admin 列表显示前 8 位。跨服务不 join username；如需可读名， future 加 users 快照缓存。
3. **并发写陈旧快照守卫**：revision 单调丢弃旧结果，最终一致靠下一次写或重启 load 兜底——无主动同步（多实例部署时快照各自收敛，当前单实例无影响）。
4. **web 端未消费**：admin 前端自身未接 /api/config（当前只有 Android）；需要时前端加个轻量轮询即可（页面自带 SSE 的话注意复用同一客户端）。
5. **CrashConfig 不可热更**：:crash 的 config 是私有字段无 setter——想远程调崩溃上报参数需先给 :crash 加热更接口。
6. **iOS 预留**：platform 白名单含 ios，无客户端。
7. **SSE since 补发**：只补 revision 不补全量——客户端收到后回拉 GET 拿全量，语义等价；per-key 事件流（将来若有）需重新设计。

## 验收路径

1. 服务器部署后（migration 0014 自动执行）：admin 前端 → 远程配置 → 新增 `app.log_level` (string=DEBUG, platform=android)。
2. 真机前台打开 App → DevTools 应显示 revision ≥1 + 该键值；改值（admin）→ 数秒内 DevTools 数值变化、Logcat 级别生效。
3. 后台/杀网重进 → 缓存快照仍显示（fromCache）；恢复网络 → 自动收敛。
