//! social 仓储 PG 实现：关注（幂等）/ 粉丝关注列表 / 标签列表。

use async_trait::async_trait;
use sqlx::Row;
use uuid::Uuid;

use rovortex_community::domain::{AuthorView, CommunityError, Tag};
use rovortex_community::repository::{FollowRepository, TagRepository};

use super::{PgCommunityStore, storage_err};

#[async_trait]
impl FollowRepository for PgCommunityStore {
    async fn follow(&self, follower: Uuid, followee: Uuid) -> Result<(), CommunityError> {
        // 自关注被服务层 SelfFollow 预检拦截；CHECK 约束兜底
        sqlx::query(
            "INSERT INTO user_follows (id, follower_user_id, followee_user_id) \
             VALUES ($1, $2, $3) ON CONFLICT (follower_user_id, followee_user_id) DO NOTHING",
        )
        .bind(Uuid::now_v7())
        .bind(follower)
        .bind(followee)
        .execute(&self.pool)
        .await
        .map_err(storage_err)?;
        Ok(())
    }

    async fn unfollow(&self, follower: Uuid, followee: Uuid) -> Result<(), CommunityError> {
        sqlx::query("DELETE FROM user_follows WHERE follower_user_id = $1 AND followee_user_id = $2")
            .bind(follower)
            .bind(followee)
            .execute(&self.pool)
            .await
            .map_err(storage_err)?;
        Ok(())
    }

    async fn list_following(
        &self,
        user_id: Uuid,
        limit: i64,
    ) -> Result<Vec<AuthorView>, CommunityError> {
        let rows = sqlx::query(
            "SELECT u.id AS user_id, u.username, u.display_name, u.avatar_url \
             FROM user_follows f JOIN users u ON u.id = f.followee_user_id \
             WHERE f.follower_user_id = $1 ORDER BY f.created_at DESC LIMIT $2",
        )
        .bind(user_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(storage_err)?;
        Ok(rows
            .iter()
            .map(|r| AuthorView {
                user_id: r.get("user_id"),
                username: r.get("username"),
                display_name: r.get("display_name"),
                avatar_url: r.get("avatar_url"),
            })
            .collect())
    }

    async fn list_followers(
        &self,
        user_id: Uuid,
        limit: i64,
    ) -> Result<Vec<AuthorView>, CommunityError> {
        let rows = sqlx::query(
            "SELECT u.id AS user_id, u.username, u.display_name, u.avatar_url \
             FROM user_follows f JOIN users u ON u.id = f.follower_user_id \
             WHERE f.followee_user_id = $1 ORDER BY f.created_at DESC LIMIT $2",
        )
        .bind(user_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(storage_err)?;
        Ok(rows
            .iter()
            .map(|r| AuthorView {
                user_id: r.get("user_id"),
                username: r.get("username"),
                display_name: r.get("display_name"),
                avatar_url: r.get("avatar_url"),
            })
            .collect())
    }
}

#[async_trait]
impl TagRepository for PgCommunityStore {
    /// 前缀匹配（left(name, len(q)) = q，避开 LIKE 转义问题），按名字序。
    async fn list(&self, q: Option<&str>, limit: i64) -> Result<Vec<Tag>, CommunityError> {
        let rows = sqlx::query(
            "SELECT id, name FROM tags \
             WHERE ($1::text IS NULL OR left(name, char_length($1)) = $1) \
             ORDER BY name LIMIT $2",
        )
        .bind(q)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(storage_err)?;
        Ok(rows
            .iter()
            .map(|r| Tag { id: r.get("id"), name: r.get("name") })
            .collect())
    }
}
