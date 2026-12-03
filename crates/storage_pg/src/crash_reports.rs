//! PostgreSQL 崩溃报告仓储（`/api/crash` 接收端持久化）。

use async_trait::async_trait;
use sqlx::PgPool;
use uuid::Uuid;

use rovortex_monitor::crash_report::{
    CrashReportRepository, CrashReportSummary, NewCrashReport,
};

pub struct PgCrashReportRepository {
    pool: PgPool,
}

impl PgCrashReportRepository {
    pub fn from_pool(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl CrashReportRepository for PgCrashReportRepository {
    /// 插入一条崩溃报告。指纹冲突（重复上报）返回 Ok(false)：去重是正常路径而非错误。
    async fn insert(&self, report: &NewCrashReport) -> Result<bool, String> {
        let result = sqlx::query(
            r#"INSERT INTO crash_reports (id, user_id, fingerprint, payload, app_name, app_version, client_ip)
               VALUES ($1, $2, $3, $4, $5, $6, $7)
               ON CONFLICT (fingerprint) DO NOTHING"#,
        )
        .bind(Uuid::now_v7())
        .bind(report.user_id)
        .bind(&report.fingerprint)
        .bind(&report.payload)
        .bind(&report.app_name)
        .bind(&report.app_version)
        .bind(&report.client_ip)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(result.rows_affected() > 0)
    }

    async fn list(&self, limit: i64, offset: i64) -> Result<Vec<CrashReportSummary>, String> {
        let rows = sqlx::query!(
            r#"SELECT id, user_id, fingerprint, app_name, app_version, client_ip, received_at,
                      jsonb_array_length(COALESCE(payload->'crash_event', '[]'::jsonb))::bigint
                          AS crash_event_count
               FROM crash_reports
               ORDER BY received_at DESC
               LIMIT $1 OFFSET $2"#,
            limit,
            offset,
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(|r| CrashReportSummary {
                id: r.id,
                user_id: r.user_id,
                fingerprint: r.fingerprint,
                app_name: r.app_name,
                app_version: r.app_version,
                client_ip: r.client_ip,
                received_at: r.received_at,
                crash_event_count: r.crash_event_count.unwrap_or(0),
            })
            .collect())
    }

    async fn get_payload(&self, id: Uuid) -> Result<Option<serde_json::Value>, String> {
        let row = sqlx::query!(
            r#"SELECT payload FROM crash_reports WHERE id = $1"#,
            id,
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.map(|r| r.payload))
    }

    async fn count(&self) -> Result<i64, String> {
        let row = sqlx::query!(r#"SELECT count(*) FROM crash_reports"#)
            .fetch_one(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
        Ok(row.count.unwrap_or(0))
    }
}
