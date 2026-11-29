//! PostgreSQL 版 refresh token 仓储实现。
//!
//! 库中只存 token 的 SHA-256 哈希（领域层传入时已哈希）。
//! 轮换（consume_and_rotate）在单个事务内完成：条件 UPDATE 原子消费旧 token →
//! 同连接查用户 → 插入新 token；任一步失败整体回滚，旧 token 保持未消费。

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use rovortex_users::{ConsumedSession, NewRefreshToken, RefreshTokenRepository, SessionView, User, UserError};

use crate::repository;

pub struct PgRefreshTokenRepository {
    pool: PgPool,
}

impl PgRefreshTokenRepository {
    pub fn from_pool(pool: PgPool) -> Self {
        Self { pool }
    }
}

fn map_err(e: sqlx::Error) -> UserError {
    UserError::Hashing(e.to_string())
}

/// 同一事务连接上的用户查询（与 PgUserRepository 同 SQL、同行映射）。
/// 跨表读取是轮换事务原子性的前提，内聚在本仓储而非抽象出回调。
async fn user_by_id_in_tx(
    tx: &mut sqlx::PgConnection,
    id: Uuid,
) -> Result<Option<User>, UserError> {
    let row = sqlx::query_as!(
        repository::UserRow,
        r#"SELECT id, username, username_key, email, email_key, password_hash, status, email_verified, is_admin, display_name, avatar_url, bio, website_url, deleted_at, created_at, updated_at
           FROM users WHERE id = $1"#,
        id,
    )
    .fetch_optional(&mut *tx)
    .await
    .map_err(map_err)?;
    Ok(row.map(repository::into_user))
}
#[async_trait]
impl RefreshTokenRepository for PgRefreshTokenRepository {
    async fn insert(&self, token: NewRefreshToken) -> Result<(), UserError> {
        sqlx::query!(
            r#"INSERT INTO refresh_tokens (id, user_id, token_hash, expires_at, device_label, ua, ip_last)
               VALUES ($1, $2, $3, $4, $5, $6, $7)"#,
            token.id,
            token.user_id,
            token.token_hash,
            token.expires_at,
            token.device_label,
            token.ua,
            token.ip,
        )
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(())
    }

    async fn find_active_by_hash(
        &self,
        token_hash: &str,
    ) -> Result<Option<(Uuid, String)>, UserError> {
        let row = sqlx::query!(
            r#"SELECT user_id, token_hash FROM refresh_tokens
               WHERE token_hash = $1 AND revoked_at IS NULL AND expires_at > now()"#,
            token_hash,
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(row.map(|r| (r.user_id, r.token_hash)))
    }

    async fn consume_and_rotate(
        &self,
        token_hash: &str,
        new_token: NewRefreshToken,
    ) -> Result<Option<ConsumedSession>, UserError> {
        let mut tx = self.pool.begin().await.map_err(map_err)?;

        // 1. 判定即消费：行锁串行化并发请求，0 行 = 已吊销/过期/不存在/被抢先。
        let row = sqlx::query!(
            r#"UPDATE refresh_tokens SET revoked_at = now()
               WHERE token_hash = $1 AND revoked_at IS NULL AND expires_at > now()
               RETURNING user_id"#,
            token_hash,
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_err)?;
        let Some(row) = row else {
            // 未消费：无写操作需回滚，但事务必须显式结束释放连接。
            tx.rollback().await.map_err(map_err)?;
            return Ok(None);
        };

        // 2. 同事务连接查用户；用户不存在 → 整体回滚（旧 token 未消费）。
        let user = match user_by_id_in_tx(&mut tx, row.user_id).await {
            Ok(u) => u,
            Err(e) => {
                let _ = tx.rollback();
                return Err(e);
            }
        };
        let Some(user) = user else {
            tx.rollback().await.map_err(map_err)?;
            return Err(UserError::UserNotFound);
        };

        // 3. 插入新 token（user_id 以第 1 步 RETURNING 为准）；失败整体回滚。
        if let Err(e) = sqlx::query!(
            r#"INSERT INTO refresh_tokens (id, user_id, token_hash, expires_at, device_label, ua, ip_last)
               VALUES ($1, $2, $3, $4, $5, $6, $7)"#,
            new_token.id,
            row.user_id,
            new_token.token_hash,
            new_token.expires_at,
            new_token.device_label,
            new_token.ua,
            new_token.ip,
        )
        .execute(&mut *tx)
        .await
        {
            let _ = tx.rollback();
            return Err(map_err(e));
        }

        tx.commit().await.map_err(map_err)?;
        Ok(Some(ConsumedSession {
            user,
            new_refresh_token: new_token.raw,
            refresh_expires_at: new_token.expires_at,
        }))
    }

    async fn revoke_by_hash(&self, token_hash: &str) -> Result<(), UserError> {
        sqlx::query!(
            r#"UPDATE refresh_tokens SET revoked_at = now()
               WHERE token_hash = $1 AND revoked_at IS NULL"#,
            token_hash,
        )
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(())
    }

    async fn revoke_all_for_user(&self, user_id: Uuid) -> Result<u64, UserError> {
        let result = sqlx::query!(
            r#"UPDATE refresh_tokens SET revoked_at = now()
               WHERE user_id = $1 AND revoked_at IS NULL"#,
            user_id,
        )
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(result.rows_affected())
    }

    async fn list_active_for_user(&self, user_id: Uuid) -> Result<Vec<SessionView>, UserError> {
        let rows = sqlx::query!(
            r#"SELECT id, device_label, ua, ip_last, created_at, expires_at
               FROM refresh_tokens
               WHERE user_id = $1 AND revoked_at IS NULL AND expires_at > now()
               ORDER BY created_at DESC"#,
            user_id,
        )
        .fetch_all(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(rows
            .into_iter()
            .map(|r| SessionView {
                id: r.id,
                device_label: r.device_label,
                ua: r.ua,
                ip: r.ip_last,
                created_at: r.created_at,
                expires_at: r.expires_at,
            })
            .collect())
    }

    async fn revoke_by_id(&self, user_id: Uuid, id: Uuid) -> Result<bool, UserError> {
        let result = sqlx::query!(
            r#"UPDATE refresh_tokens SET revoked_at = now()
               WHERE id = $1 AND user_id = $2 AND revoked_at IS NULL AND expires_at > now()"#,
            id,
            user_id,
        )
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(result.rows_affected() > 0)
    }

    async fn purge_expired_before(
        &self,
        cutoff: DateTime<Utc>,
    ) -> Result<u64, rovortex_users::UserError> {
        let result = sqlx::query!("DELETE FROM refresh_tokens WHERE expires_at < $1", cutoff)
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        Ok(result.rows_affected())
    }
}

// 避免未使用导入警告：expires_at 的比较由 SQL 完成。
#[allow(dead_code)]
fn _type_assert(_: DateTime<Utc>) {}
