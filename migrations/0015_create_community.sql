-- 社区（P1 post 系统）：帖子 / 回帖 / 标签 / 多媒体链接 / 点赞 / 收藏 / 关注 / @提及快照。
--
-- 设计定稿（docs/COMMUNITY.md 同步）：
-- - 回帖模型 = 扁平 + reply_to_reply_id（@目标），多层语义由客户端链式渲染；
--   无存储树，删中间节点不影响兄弟节点；FK ON DELETE SET NULL 配合将来硬删清理。
-- - 回帖 / 媒体无独立可见性，一律继承主帖（作者不能降也不能升）。
-- - 可见性枚举：0=public 1=followers（bot 作者=关注该 bot 的人）2=owner（bot 作者=其主人）；
--   3 预留（bot 可读轴 P2 再定）。mention 例外：被 @ 者可见 followers-only 帖（查询期 EXISTS）。
-- - 媒体 = 链接制（仅 https，不做上传）；width/height 客户端上报，布局防抖动。
-- - 标签正规 join 表；写入归一化 trim + ASCII 小写。
-- - 点赞 / 收藏计数器冗余在 posts 上，与行插入/删除同事务增减；唯一约束防重复。
-- - 作者软删（status=1）原文保留；注销硬删经 users FK CASCADE 全清，purge cron 事后重算计数。
-- - @ 提及 = 写入时快照（文本保持纯文本 @name，ID 落 mention 表）——改名/换名安全。
-- - 所有主键 UUIDv7（应用侧生成）：天然时间序，游标分页直接用 id。

CREATE TABLE posts (
    id              UUID PRIMARY KEY,
    author_user_id  UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    author_kind     SMALLINT NOT NULL DEFAULT 0,     -- 0=user（1=bot，P2 预留）
    title           VARCHAR(200),                    -- 可空：动态/长文两用
    content         TEXT NOT NULL,                   -- markdown 原文，渲染在客户端
    visibility      SMALLINT NOT NULL DEFAULT 0,     -- 0=public 1=followers 2=owner
    status          SMALLINT NOT NULL DEFAULT 0,     -- 0=可见 1=作者删 2=管理员删
    reply_count     INTEGER NOT NULL DEFAULT 0,
    like_count      INTEGER NOT NULL DEFAULT 0,
    favorite_count  INTEGER NOT NULL DEFAULT 0,
    edited_at       TIMESTAMPTZ,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX posts_author_idx ON posts (author_user_id, id DESC);

CREATE TABLE post_replies (
    id                UUID PRIMARY KEY,
    post_id           UUID NOT NULL REFERENCES posts(id) ON DELETE CASCADE,
    author_user_id    UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    reply_to_reply_id UUID REFERENCES post_replies(id) ON DELETE SET NULL,
    content           TEXT NOT NULL,
    status            SMALLINT NOT NULL DEFAULT 0,   -- 0=可见 1=作者删 2=管理员删
    like_count        INTEGER NOT NULL DEFAULT 0,
    created_at        TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX post_replies_post_idx ON post_replies (post_id, id DESC);
CREATE INDEX post_replies_author_idx ON post_replies (author_user_id, id DESC);

CREATE TABLE tags (
    id   UUID PRIMARY KEY,
    name VARCHAR(64) NOT NULL UNIQUE      -- 归一化（trim + ASCII 小写）后的名字
);

CREATE TABLE post_tags (
    post_id UUID NOT NULL REFERENCES posts(id) ON DELETE CASCADE,
    tag_id  UUID NOT NULL REFERENCES tags(id) ON DELETE CASCADE,
    PRIMARY KEY (post_id, tag_id)
);

CREATE INDEX post_tags_tag_idx ON post_tags (tag_id, post_id DESC);

CREATE TABLE post_media (
    id       UUID PRIMARY KEY,
    post_id  UUID REFERENCES posts(id) ON DELETE CASCADE,
    reply_id UUID REFERENCES post_replies(id) ON DELETE CASCADE,
    kind     SMALLINT NOT NULL,              -- 0=image 1=video 2=audio 3=link
    url      TEXT NOT NULL,                  -- 仅 https，≤2048
    position SMALLINT NOT NULL DEFAULT 0,
    width    INTEGER,
    height   INTEGER,
    -- 恰好挂在一个载体上（FK 完整性用双列表达，不用无 FK 的多态列）
    CHECK (num_nonnulls(post_id, reply_id) = 1),
    CHECK (kind >= 0 AND kind <= 3)
);

CREATE INDEX post_media_post_idx ON post_media (post_id, position);
CREATE INDEX post_media_reply_idx ON post_media (reply_id, position);

CREATE TABLE post_likes (
    post_id    UUID NOT NULL REFERENCES posts(id) ON DELETE CASCADE,
    user_id    UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (post_id, user_id)
);

CREATE TABLE reply_likes (
    reply_id   UUID NOT NULL REFERENCES post_replies(id) ON DELETE CASCADE,
    user_id    UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (reply_id, user_id)
);

CREATE TABLE post_favorites (
    post_id    UUID NOT NULL REFERENCES posts(id) ON DELETE CASCADE,
    user_id    UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (post_id, user_id)
);

CREATE INDEX post_favorites_user_idx ON post_favorites (user_id, created_at DESC);

-- P1 = user↔user；P2 bot 互fo 时纯加列（follower_bot_id / followee_bot_id / kind
-- + 各组合 partial unique index），代理主键避免动 PK 结构。
CREATE TABLE user_follows (
    id               UUID PRIMARY KEY,
    follower_user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    followee_user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (follower_user_id, followee_user_id),
    CHECK (follower_user_id <> followee_user_id)
);

CREATE INDEX user_follows_followee_idx ON user_follows (followee_user_id, created_at DESC);

-- @ 提及写入时快照：主键去重（同人多次提及只留一行）。
CREATE TABLE post_mentions (
    post_id          UUID NOT NULL REFERENCES posts(id) ON DELETE CASCADE,
    mentioned_user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    PRIMARY KEY (post_id, mentioned_user_id)
);

CREATE INDEX post_mentions_user_idx ON post_mentions (mentioned_user_id, post_id DESC);

CREATE TABLE reply_mentions (
    reply_id         UUID NOT NULL REFERENCES post_replies(id) ON DELETE CASCADE,
    mentioned_user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    PRIMARY KEY (reply_id, mentioned_user_id)
);
