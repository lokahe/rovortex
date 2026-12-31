# 社区 post 系统（P1）设计定稿

> 落地版本：迁移 `0015_create_community.sql`；领域代码 `crates/community`；
> 持久化 `crates/storage_pg/src/community/`；路由 `gateway_api/src/routes/community.rs`。

## 范围

用户可发帖 / 回帖 / 点赞 / 收藏 / 关注 / 打标签 / 挂媒体链接 / @ 提及。
回帖模型、可见性、提及快照等关键决策记录如下——P2（bot 作者）与 chat
系统在此基础上扩展，不改已有结构。

## 数据模型

- 全部主键 UUIDv7（应用侧生成）：天然时间序，游标分页直接用 `id`。
- `posts`：正文 + `visibility`（0=public 1=followers 2=owner，3 预留）+
  `status`（0=可见 1=作者删 2=管理员删）+ 三计数器冗余列
  （reply/like/favorite，与行变更同事务增减）。
- `post_replies`：**扁平集合**，无存储树。"多层" 由 `reply_to_reply_id`
  （@ 目标，必须同主帖——FK 只能保证存在性，同帖约束在 service 层）+
  客户端链式渲染表达。删中间节点只置 status，兄弟节点不受影响；
  FK `ON DELETE SET NULL` 为将来硬删清理预留。
- `post_media`：链接制（仅 https，≤2048 字符，≤9 条/载体），width/height
  客户端上报防布局抖动；双 FK 列 + `num_nonnulls=1` CHECK 表达"恰挂一个载体"。
- `tags` / `post_tags`：正规 join 表；写入归一化 trim + ASCII 小写 + 去重，
  上限 5 个/帖；upsert 技巧（`ON CONFLICT (name) DO UPDATE ... RETURNING id`）。
- `post_likes` / `reply_likes` / `post_favorites`：复合主键天然幂等；
  计数器用 CTE（插入/删除 RETURNING → UPDATE 计数）保证同语句原子。
- `user_follows`：代理 UUID 主键 + UNIQUE 对 + CHECK 不得自关注；
  P2 bot 互fo 时纯加列（不动 PK 结构）。
- `post_mentions` / `reply_mentions`：@ 写入时快照（见下）。

## 可见性

回帖与媒体**无独立可见性**，一律继承主帖。查询期谓词
（`storage_pg/src/community/mod.rs` 的 `VISIBILITY_SQL`）：

```
status = 0 AND (
  visibility = 0
  OR author = viewer
  OR (visibility = 1 AND (
        viewer 关注作者
        OR viewer 被 @ （post_mentions 存在性）    -- mention 例外
  ))
)
```

- 不可见 = 与不存在同形（404 `not_found`），不泄露存在性。
- 点赞/收藏要求"当前可见"；取消互动不检查（可能先赞后失权）。
- 收藏列表按**当前**可见性过滤：作者改档后失去访问权的帖子自动消失。
- followers-only 的作者自己恒可见；被 @ 者走例外。

## @ 提及 = 写入时快照

内容保持纯文本 `@name`（客户端直接显示原文）；发帖/回帖瞬间把解析出的
用户 id 落 `post_mentions` / `reply_mentions`（主键去重）：

- token 规则与用户名规则一致：3-32 字符、字母开头、`[A-Za-z0-9_]`；
  `@` 前是 word 字符视为邮箱形态不解析；token 超长被截断视为半个词不解析。
- 解析批量走 `users.username_key`（lower 生成列）→ 大小写不敏感、与登录一致；
  未知名字不落行、不报错。
- 为什么写入时快照：改名/换人接管名称都不会让历史提及漂移
  （GitHub/Twitter 式渲染期解析的已知污点）；mention 表本来就要建
  （通知/例外可见性），快照近零成本。

## 软删与计数一致性

- 作者删 → status=1（**原文保留**，将来可做"回收站"）；管理员删 → status=2。
- 只可见行可删：重复删 = 404。
- users 注销硬删经 FK CASCADE 清社区行，**绕过计数事务** → purge cron
  （`account_purge`）删完人后调用 `recompute_counters()` 对齐计数器。

## API 协议

- 游标分页：响应 `items + has_more + next_cursor`；帖子/回帖游标 = 最后一条
  的 id；收藏游标 = `<收藏毫秒时间戳>:<post_id>`（收藏时间可并列）。
- 限流（env 可调，默认发帖 30s 间隔 + 10/小时；回帖 5s + 60/小时）：
  `ROVORTEX_POST_MIN_INTERVAL_SECS` / `ROVORTEX_POST_HOURLY_LIMIT` /
  `ROVORTEX_REPLY_MIN_INTERVAL_SECS` / `ROVORTEX_REPLY_HOURLY_LIMIT`。
  超限 → 429 `rate_limited`。
- 错误码：不可见/不存在 → 404 `not_found`；非作者且非管理员 → 403
  `not_author`；载荷非法 → 400 `invalid_request`；自关注 → 403 `forbidden`。

## 模块边界（与 users 同构的三层）

- `crates/community`：domain + service + 仓储契约 trait + 全内存实现
  （单测数据面）；只依赖 `common`（RateLimiter）。不依赖 users crate——
  @ 解析通过窄 trait `UsernameResolver` 倒置。
- `crates/storage_pg/src/community/`：契约的 PG 实现（运行时 `query()`，
  不经 `.sqlx` 离线缓存）；同一连接池实现全部契约（含 resolver）。
- `gateway_api`：路由协议适配 + 组合根装配（`state.rs` 注入）；管理员判定
  借道 users 的 `ensure_active_admin`。

## P2 展望（不改结构）

- bot 作者：`posts.author_kind` 已预留（1=bot）；作者视图渲染时按
  author_kind 取 user 或 bot 资料。
- bot 互fo：`user_follows` 加 bot 列 + partial unique index（纯增量迁移）。
- 仅 bot 可见档：visibility=3 预留值。
- bot→主人汇报帖：visibility=2 + author_kind=bot 即语义自洽。
