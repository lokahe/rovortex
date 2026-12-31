//! PostgreSQL 社区仓储（迁移 0015：posts / post_replies / tags / post_media /
//! 点赞收藏 / user_follows / mention 快照）。
//!
//! 与 in_memory 语义一一对应（repository.rs 约定）：
//! - 计数器增减与行变更同事务；
//! - 可见性谓词 status=0 + visibility（含 mention 例外），不可见 = 不存在；
//! - 游标 = 最后一条 id（UUIDv7），取 limit+1 判 has_more；
//! - 插入/更新返回完整视图。
//!
//! 约定：所有带可见性的查询 viewer 绑定为 $1（`VISIBILITY_SQL` / 标志位共用）。
//! 用运行时 `query()`（非 `query!` 宏）：本地无 PG 跑不了 cargo sqlx prepare，
//! 列结构由迁移文件保证，类型错误在部署后首个调用点暴露。

mod posts;
mod reactions;
mod replies;
mod social;

use std::collections::HashMap;

use async_trait::async_trait;
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, PgPool, Row};
use uuid::Uuid;

use rovortex_community::domain::{
    AuthorView, CommunityError, MediaItem, Post, PostDetail, PostView, Reply, ReplyView, Tag,
};
use rovortex_community::repository::{MentionRepository, UsernameResolver};

/// 社区持久化入口：一个连接池实现全部社区仓储契约（含 @ 用户名解析）。
pub struct PgCommunityStore {
    pool: PgPool,
}

impl PgCommunityStore {
    pub fn from_pool(pool: PgPool) -> Self {
        Self { pool }
    }
}

pub(crate) fn storage_err(e: sqlx::Error) -> CommunityError {
    CommunityError::Storage(e.to_string())
}

/// 可见性谓词（表别名 p；viewer=$1）。与 in_memory::visible 一一对应。
pub(crate) const VISIBILITY_SQL: &str = concat!(
    "(p.status = 0 AND (p.visibility = 0",
    " OR p.author_user_id = $1",
    " OR (p.visibility = 1 AND (",
    " EXISTS (SELECT 1 FROM user_follows uf",
    " WHERE uf.follower_user_id = $1 AND uf.followee_user_id = p.author_user_id)",
    " OR EXISTS (SELECT 1 FROM post_mentions pm",
    " WHERE pm.post_id = p.id AND pm.mentioned_user_id = $1)))))",
);

/// 帖子视图的 SELECT 列清单（无 SELECT/FROM 关键字，可追加列）。
pub(crate) const POST_VIEW_COLS: &str = concat!(
    "p.*, u.username, u.display_name, u.avatar_url,",
    " EXISTS (SELECT 1 FROM post_likes pl WHERE pl.post_id = p.id AND pl.user_id = $1) AS liked,",
    " EXISTS (SELECT 1 FROM post_favorites pf WHERE pf.post_id = p.id AND pf.user_id = $1) AS favorited",
);

pub(crate) const POST_VIEW_FROM: &str = " FROM posts p JOIN users u ON u.id = p.author_user_id";

/// 回帖 + 作者 + @目标作者 + viewer 标志位的视图 SELECT（FROM post_replies r）。
pub(crate) const REPLY_VIEW_SELECT: &str = concat!(
    "SELECT r.*,",
    " ru.username AS author_username, ru.display_name AS author_display_name,",
    " ru.avatar_url AS author_avatar_url,",
    " t.id AS rt_id, t.status AS rt_status, tu.username AS rt_username,",
    " EXISTS (SELECT 1 FROM reply_likes rl WHERE rl.reply_id = r.id AND rl.user_id = $1) AS liked",
    " FROM post_replies r",
    " JOIN users ru ON ru.id = r.author_user_id",
    " LEFT JOIN post_replies t ON t.id = r.reply_to_reply_id",
    " LEFT JOIN users tu ON tu.id = t.author_user_id",
);

pub(crate) fn map_post(row: &PgRow) -> Post {
    Post {
        id: row.get("id"),
        author_user_id: row.get("author_user_id"),
        author_kind: row.get("author_kind"),
        title: row.get("title"),
        content: row.get("content"),
        visibility: row.get("visibility"),
        status: row.get("status"),
        reply_count: row.get("reply_count"),
        like_count: row.get("like_count"),
        favorite_count: row.get("favorite_count"),
        edited_at: row.get("edited_at"),
        created_at: row.get("created_at"),
    }
}

pub(crate) fn map_author(username: String, display_name: Option<String>, avatar_url: Option<String>, user_id: Uuid) -> AuthorView {
    AuthorView {
        user_id,
        username,
        display_name,
        avatar_url,
    }
}

pub(crate) fn map_post_view(row: &PgRow) -> PostView {
    PostView {
        post: map_post(row),
        author: map_author(
            row.get("username"),
            row.get("display_name"),
            row.get("avatar_url"),
            row.get("author_user_id"),
        ),
        liked: row.get("liked"),
        favorited: row.get("favorited"),
    }
}

pub(crate) fn map_reply(row: &PgRow) -> Reply {
    Reply {
        id: row.get("id"),
        post_id: row.get("post_id"),
        author_user_id: row.get("author_user_id"),
        reply_to_reply_id: row.get("reply_to_reply_id"),
        content: row.get("content"),
        status: row.get("status"),
        like_count: row.get("like_count"),
        created_at: row.get("created_at"),
    }
}

pub(crate) fn map_reply_view(row: &PgRow) -> ReplyView {
    // @目标：仅目标可见（status=0）时给出作者，否则渲染"已删除"
    let rt_status: Option<i16> = row.get("rt_status");
    let target_visible = rt_status == Some(0);
    ReplyView {
        reply: map_reply(row),
        author: map_author(
            row.get("author_username"),
            row.get("author_display_name"),
            row.get("author_avatar_url"),
            row.get("author_user_id"),
        ),
        reply_to_user_id: if target_visible { row.get("rt_id") } else { None },
        reply_to_username: if target_visible { row.get("rt_username") } else { None },
        liked: row.get("liked"),
    }
}

/// 详情（含 tags/media）。viewer 过可见性谓词。
pub(crate) async fn load_detail(
    pool: &PgPool,
    viewer: Uuid,
    post_id: Uuid,
) -> Result<Option<PostDetail>, CommunityError> {
    let Some(row) = sqlx::query(&format!(
        "SELECT {POST_VIEW_COLS}{POST_VIEW_FROM} WHERE p.id = $2 AND {VISIBILITY_SQL}"
    ))
        .bind(viewer)
        .bind(post_id)
        .fetch_optional(pool)
        .await
        .map_err(storage_err)?
    else {
        return Ok(None);
    };
    let view = map_post_view(&row);
    let tags = load_post_tags(pool, post_id).await?;
    let media = load_carrier_media(pool, post_id).await?;
    Ok(Some(PostDetail { view, tags, media }))
}

/// 回帖完整视图（viewer=$1 过 liked 标志；reply_id=$2）。
pub(crate) async fn load_reply_view(
    pool: &PgPool,
    viewer: Uuid,
    reply_id: Uuid,
) -> Result<Option<ReplyView>, CommunityError> {
    let row = sqlx::query(&format!("{REPLY_VIEW_SELECT} WHERE r.id = $2"))
        .bind(viewer)
        .bind(reply_id)
        .fetch_optional(pool)
        .await
        .map_err(storage_err)?;
    Ok(row.map(|r| map_reply_view(&r)))
}

pub(crate) async fn load_post_tags(
    pool: &PgPool,
    post_id: Uuid,
) -> Result<Vec<Tag>, CommunityError> {
    let rows = sqlx::query(
        "SELECT t.id, t.name FROM post_tags pt \
         JOIN tags t ON t.id = pt.tag_id WHERE pt.post_id = $1 ORDER BY t.name",
    )
    .bind(post_id)
    .fetch_all(pool)
    .await
    .map_err(storage_err)?;
    Ok(rows
        .iter()
        .map(|r| Tag { id: r.get("id"), name: r.get("name") })
        .collect())
}

/// 载体（帖子或回帖）的媒体列表，position 升序。
pub(crate) async fn load_carrier_media(
    pool: &PgPool,
    carrier_id: Uuid,
) -> Result<Vec<MediaItem>, CommunityError> {
    let rows = sqlx::query(
        "SELECT id, post_id, reply_id, kind, url, position, width, height \
         FROM post_media WHERE post_id = $1 OR reply_id = $1 ORDER BY position",
    )
    .bind(carrier_id)
    .fetch_all(pool)
    .await
    .map_err(storage_err)?;
    Ok(rows
        .iter()
        .map(|r| MediaItem {
            id: r.get("id"),
            post_id: r.get("post_id"),
            reply_id: r.get("reply_id"),
            kind: r.get("kind"),
            url: r.get("url"),
            position: r.get("position"),
            width: r.get("width"),
            height: r.get("height"),
        })
        .collect())
}

/// 标签 upsert（name 冲突 → 返回既有行 id）并挂到 post；返回写入顺序的 Tag 列表。
pub(crate) async fn upsert_post_tags(
    tx: &mut PgConnection,
    post_id: Uuid,
    names: &[String],
) -> Result<Vec<Tag>, CommunityError> {
    let mut out = Vec::with_capacity(names.len());
    for name in names {
        let tag_id: Uuid = sqlx::query(
            "INSERT INTO tags (id, name) VALUES ($1, $2) \
             ON CONFLICT (name) DO UPDATE SET name = EXCLUDED.name RETURNING id",
        )
        .bind(Uuid::now_v7())
        .bind(name)
        .fetch_one(&mut *tx)
        .await
        .map_err(storage_err)?
        .get("id");
        sqlx::query("INSERT INTO post_tags (post_id, tag_id) VALUES ($1, $2) ON CONFLICT DO NOTHING")
            .bind(post_id)
            .bind(tag_id)
            .execute(&mut *tx)
            .await
            .map_err(storage_err)?;
        out.push(Tag { id: tag_id, name: name.clone() });
    }
    Ok(out)
}

/// 媒体链接落库（恰挂一个载体；position = 数组下标）。
pub(crate) async fn insert_carrier_media(
    tx: &mut PgConnection,
    post_id: Option<Uuid>,
    reply_id: Option<Uuid>,
    media: &[rovortex_community::domain::NewMedia],
) -> Result<(), CommunityError> {
    for (i, m) in media.iter().enumerate() {
        sqlx::query(
            "INSERT INTO post_media (id, post_id, reply_id, kind, url, position, width, height) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(Uuid::now_v7())
        .bind(post_id)
        .bind(reply_id)
        .bind(m.kind.as_i16())
        .bind(&m.url)
        .bind(i as i16)
        .bind(m.width)
        .bind(m.height)
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;
    }
    Ok(())
}

pub(crate) async fn insert_post_mentions(
    tx: &mut PgConnection,
    post_id: Uuid,
    user_ids: &[Uuid],
) -> Result<(), CommunityError> {
    for uid in user_ids {
        sqlx::query(
            "INSERT INTO post_mentions (post_id, mentioned_user_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
        )
        .bind(post_id)
        .bind(uid)
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;
    }
    Ok(())
}

pub(crate) async fn insert_reply_mentions(
    tx: &mut PgConnection,
    reply_id: Uuid,
    user_ids: &[Uuid],
) -> Result<(), CommunityError> {
    for uid in user_ids {
        sqlx::query(
            "INSERT INTO reply_mentions (reply_id, mentioned_user_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
        )
        .bind(reply_id)
        .bind(uid)
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;
    }
    Ok(())
}

#[async_trait]
impl MentionRepository for PgCommunityStore {
    async fn post_mentions_user(
        &self,
        post_id: Uuid,
        user_id: Uuid,
    ) -> Result<bool, CommunityError> {
        let row = sqlx::query(
            "SELECT EXISTS (SELECT 1 FROM post_mentions \
             WHERE post_id = $1 AND mentioned_user_id = $2) AS m",
        )
        .bind(post_id)
        .bind(user_id)
        .fetch_one(&self.pool)
        .await
        .map_err(storage_err)?;
        Ok(row.get("m"))
    }
}

/// @ 解析：users 表 username_key（lower 生成列）批量匹配，输入顺序返回。
#[async_trait]
impl UsernameResolver for PgCommunityStore {
    async fn resolve_usernames(
        &self,
        usernames: &[String],
    ) -> Result<Vec<(String, Uuid)>, CommunityError> {
        if usernames.is_empty() {
            return Ok(Vec::new());
        }
        let lowered: Vec<String> = usernames.iter().map(|n| n.to_lowercase()).collect();
        let rows = sqlx::query("SELECT id, username FROM users WHERE username_key = ANY($1)")
            .bind(&lowered)
            .fetch_all(&self.pool)
            .await
            .map_err(storage_err)?;
        let by_key: HashMap<String, Uuid> = rows
            .into_iter()
            .map(|r| {
                let username: String = r.get("username");
                (username.to_lowercase(), r.get("id"))
            })
            .collect();
        Ok(usernames
            .iter()
            .filter_map(|n| {
                by_key
                    .get(&n.to_lowercase())
                    .map(|id| (n.clone(), *id))
            })
            .collect())
    }
}
