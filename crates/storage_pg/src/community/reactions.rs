//! reactions 仓储 PG 实现：点赞/收藏幂等（唯一约束 + CTE 行变更返回），
//! 计数器与行变更同语句；收藏列表按收藏时间倒序、按当前可见性过滤。

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::Row;
use uuid::Uuid;

use rovortex_community::domain::CommunityError;
use rovortex_community::repository::ReactionRepository;

use super::{POST_VIEW_COLS, PgCommunityStore, VISIBILITY_SQL, map_post_view, storage_err};

impl PgCommunityStore {
    async fn like_post_row(&self, post_id: Uuid, user_id: Uuid) -> Result<(), CommunityError> {
        sqlx::query(
            "WITH changed AS ( \
                 INSERT INTO post_likes (post_id, user_id) VALUES ($1, $2) \
                 ON CONFLICT DO NOTHING RETURNING post_id \
             ) \
             UPDATE posts SET like_count = like_count + 1 \
             FROM changed WHERE posts.id = changed.post_id",
        )
        .bind(post_id)
        .bind(user_id)
        .execute(&self.pool)
        .await
        .map_err(storage_err)?;
        Ok(())
    }

    async fn unlike_post_row(&self, post_id: Uuid, user_id: Uuid) -> Result<(), CommunityError> {
        sqlx::query(
            "WITH changed AS ( \
                 DELETE FROM post_likes WHERE post_id = $1 AND user_id = $2 RETURNING post_id \
             ) \
             UPDATE posts SET like_count = GREATEST(like_count - 1, 0) \
             FROM changed WHERE posts.id = changed.post_id",
        )
        .bind(post_id)
        .bind(user_id)
        .execute(&self.pool)
        .await
        .map_err(storage_err)?;
        Ok(())
    }

    async fn like_reply_row(&self, reply_id: Uuid, user_id: Uuid) -> Result<(), CommunityError> {
        sqlx::query(
            "WITH changed AS ( \
                 INSERT INTO reply_likes (reply_id, user_id) VALUES ($1, $2) \
                 ON CONFLICT DO NOTHING RETURNING reply_id \
             ) \
             UPDATE post_replies SET like_count = like_count + 1 \
             FROM changed WHERE post_replies.id = changed.reply_id",
        )
        .bind(reply_id)
        .bind(user_id)
        .execute(&self.pool)
        .await
        .map_err(storage_err)?;
        Ok(())
    }

    async fn unlike_reply_row(&self, reply_id: Uuid, user_id: Uuid) -> Result<(), CommunityError> {
        sqlx::query(
            "WITH changed AS ( \
                 DELETE FROM reply_likes WHERE reply_id = $1 AND user_id = $2 RETURNING reply_id \
             ) \
             UPDATE post_replies SET like_count = GREATEST(like_count - 1, 0) \
             FROM changed WHERE post_replies.id = changed.reply_id",
        )
        .bind(reply_id)
        .bind(user_id)
        .execute(&self.pool)
        .await
        .map_err(storage_err)?;
        Ok(())
    }

    async fn favorite_row(&self, post_id: Uuid, user_id: Uuid) -> Result<(), CommunityError> {
        sqlx::query(
            "WITH changed AS ( \
                 INSERT INTO post_favorites (post_id, user_id) VALUES ($1, $2) \
                 ON CONFLICT DO NOTHING RETURNING post_id \
             ) \
             UPDATE posts SET favorite_count = favorite_count + 1 \
             FROM changed WHERE posts.id = changed.post_id",
        )
        .bind(post_id)
        .bind(user_id)
        .execute(&self.pool)
        .await
        .map_err(storage_err)?;
        Ok(())
    }

    async fn unfavorite_row(&self, post_id: Uuid, user_id: Uuid) -> Result<(), CommunityError> {
        sqlx::query(
            "WITH changed AS ( \
                 DELETE FROM post_favorites WHERE post_id = $1 AND user_id = $2 RETURNING post_id \
             ) \
             UPDATE posts SET favorite_count = GREATEST(favorite_count - 1, 0) \
             FROM changed WHERE posts.id = changed.post_id",
        )
        .bind(post_id)
        .bind(user_id)
        .execute(&self.pool)
        .await
        .map_err(storage_err)?;
        Ok(())
    }
}

#[async_trait]
impl ReactionRepository for PgCommunityStore {
    async fn like_post(&self, post_id: Uuid, user_id: Uuid) -> Result<(), CommunityError> {
        self.like_post_row(post_id, user_id).await
    }

    async fn unlike_post(&self, post_id: Uuid, user_id: Uuid) -> Result<(), CommunityError> {
        self.unlike_post_row(post_id, user_id).await
    }

    async fn like_reply(&self, reply_id: Uuid, user_id: Uuid) -> Result<(), CommunityError> {
        self.like_reply_row(reply_id, user_id).await
    }

    async fn unlike_reply(&self, reply_id: Uuid, user_id: Uuid) -> Result<(), CommunityError> {
        self.unlike_reply_row(reply_id, user_id).await
    }

    async fn favorite(&self, post_id: Uuid, user_id: Uuid) -> Result<(), CommunityError> {
        self.favorite_row(post_id, user_id).await
    }

    async fn unfavorite(&self, post_id: Uuid, user_id: Uuid) -> Result<(), CommunityError> {
        self.unfavorite_row(post_id, user_id).await
    }

    /// 收藏列表（$1=user；$2/$3=复合游标 (fav_time, post_id)，None 传 NULL；
    /// $4=limit+1）。favorited 恒真（行本身就是该用户的收藏）。
    async fn list_favorites(
        &self,
        user_id: Uuid,
        cursor: Option<(DateTime<Utc>, Uuid)>,
        limit: i64,
    ) -> Result<(Vec<rovortex_community::domain::PostView>, Option<(DateTime<Utc>, Uuid)>), CommunityError> {
        let sql = format!(
            "SELECT {POST_VIEW_COLS}, pf.created_at AS fav_at \
             FROM post_favorites pf \
             JOIN posts p ON p.id = pf.post_id \
             JOIN users u ON u.id = p.author_user_id \
             WHERE pf.user_id = $1 AND {VISIBILITY_SQL} \
             AND ($2::timestamptz IS NULL OR (pf.created_at, pf.post_id) < ($2, $3::uuid)) \
             ORDER BY pf.created_at DESC, pf.post_id DESC LIMIT $4"
        );
        let rows = sqlx::query(&sql)
            .bind(user_id)
            .bind(cursor.map(|(t, _)| t))
            .bind(cursor.map(|(_, p)| p))
            .bind(limit + 1)
            .fetch_all(&self.pool)
            .await
            .map_err(storage_err)?;

        let has_more = rows.len() > limit as usize;
        let mut items: Vec<rovortex_community::domain::PostView> = Vec::new();
        for r in rows.iter().take(limit as usize) {
            items.push(map_post_view(r));
        }
        // 游标 = 最后一条返回的 (fav_at, post_id)
        let next = if has_more {
            rows.get(limit as usize - 1)
                .map(|r| (r.get::<DateTime<Utc>, _>("fav_at"), r.get::<Uuid, _>("id")))
        } else {
            None
        };
        Ok((items, next))
    }
}
