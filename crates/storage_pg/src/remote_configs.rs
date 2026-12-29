//! PostgreSQL 远程配置仓储（迁移 0014：remote_configs + remote_config_meta）。
//!
//! 用运行时 `query()`（非 `query!` 宏）：新增查询不经 .sqlx 离线缓存即可编译
//! （本地无 PG 时跑不了 cargo sqlx prepare）；列结构由迁移文件保证，
//! 类型错误会在部署后首个调用点暴露。

use async_trait::async_trait;
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};

use rovortex_remote_config::{
    ConfigValueType, NewRemoteConfig, RemoteConfig, RemoteConfigError, RemoteConfigStore,
};

pub struct PgRemoteConfigStore {
    pool: PgPool,
}

impl PgRemoteConfigStore {
    pub fn from_pool(pool: PgPool) -> Self {
        Self { pool }
    }
}

fn map_row(row: &PgRow) -> RemoteConfig {
    RemoteConfig {
        key: row.get("key"),
        value: row.get("value"),
        value_type: ConfigValueType::parse(&row.get::<String, _>("value_type"))
            .unwrap_or(ConfigValueType::String),
        platform: row.get("platform"),
        group_name: row.get("group_name"),
        description: row.get("description"),
        enabled: row.get("enabled"),
        updated_by: row.get("updated_by"),
        updated_at: row.get("updated_at"),
    }
}

const CONFIG_COLS: &str = "key, value, value_type, platform, group_name, description, enabled, updated_by, updated_at";

#[async_trait]
impl RemoteConfigStore for PgRemoteConfigStore {
    async fn load_all(&self) -> Result<(Vec<RemoteConfig>, i64), RemoteConfigError> {
        let rows = sqlx::query(&format!(
            "SELECT {CONFIG_COLS} FROM remote_configs ORDER BY key"
        ))
        .fetch_all(&self.pool)
        .await
        .map_err(|e| RemoteConfigError::Storage(e.to_string()))?;
        let items = rows.iter().map(map_row).collect();

        let revision = sqlx::query("SELECT revision FROM remote_config_meta WHERE id = 1")
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| RemoteConfigError::Storage(e.to_string()))?
            .map(|r| r.get::<i64, _>("revision"))
            .unwrap_or(0);
        Ok((items, revision))
    }

    async fn upsert(
        &self,
        item: &NewRemoteConfig,
        updated_by: &str,
    ) -> Result<i64, RemoteConfigError> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| RemoteConfigError::Storage(e.to_string()))?;

        sqlx::query(
            r#"INSERT INTO remote_configs
                   (key, value, value_type, platform, group_name, description, enabled, updated_by)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
               ON CONFLICT (key) DO UPDATE SET
                   value = EXCLUDED.value,
                   value_type = EXCLUDED.value_type,
                   platform = EXCLUDED.platform,
                   group_name = EXCLUDED.group_name,
                   description = EXCLUDED.description,
                   enabled = EXCLUDED.enabled,
                   updated_by = EXCLUDED.updated_by,
                   updated_at = now()"#,
        )
        .bind(&item.key)
        .bind(&item.value)
        .bind(item.value_type.as_str())
        .bind(&item.platform)
        .bind(&item.group_name)
        .bind(&item.description)
        .bind(item.enabled)
        .bind(updated_by)
        .execute(&mut *tx)
        .await
        .map_err(|e| RemoteConfigError::Storage(e.to_string()))?;

        let revision: i64 = sqlx::query(
            "UPDATE remote_config_meta SET revision = revision + 1 WHERE id = 1 RETURNING revision",
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| RemoteConfigError::Storage(e.to_string()))?
        .get("revision");

        tx.commit()
            .await
            .map_err(|e| RemoteConfigError::Storage(e.to_string()))?;
        Ok(revision)
    }

    async fn delete(&self, key: &str) -> Result<Option<i64>, RemoteConfigError> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| RemoteConfigError::Storage(e.to_string()))?;

        let deleted = sqlx::query("DELETE FROM remote_configs WHERE key = $1 RETURNING key")
            .bind(key)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| RemoteConfigError::Storage(e.to_string()))?;

        if deleted.is_none() {
            // 条目不存在：整体回滚，不 bump revision。
            tx.rollback().await.ok();
            return Ok(None);
        }

        let revision: i64 = sqlx::query(
            "UPDATE remote_config_meta SET revision = revision + 1 WHERE id = 1 RETURNING revision",
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| RemoteConfigError::Storage(e.to_string()))?
        .get("revision");

        tx.commit()
            .await
            .map_err(|e| RemoteConfigError::Storage(e.to_string()))?;
        Ok(Some(revision))
    }
}
