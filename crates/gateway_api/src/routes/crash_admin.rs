//! admin 崩溃报告接口：rustkv 遗言上报的查看端。
//!
//! POST /api/crash 是公开接收端（routes/crash.rs）；本模块是 admin 侧
//! 查看端（挂 require_admin）：分页列表 + 单份 payload 详情。
//! 业务直接走 CrashReportRepository（只读，无需 AdminService 编排）。

use axum::Json;
use axum::extract::{Path, Query, State};
use serde::Deserialize;
use uuid::Uuid;

use crate::error::ApiError;
use crate::routes::auth::AdminUser;
use crate::state::AppState;

#[derive(Debug, Deserialize)]
pub struct ListCrashQuery {
    pub page: Option<u32>,
    pub per_page: Option<u32>,
}

/// GET /api/admin/crash-reports?page=&per_page= —— 分页列表（时间倒序）。
pub async fn list_crash_reports(
    State(state): State<AppState>,
    _admin: AdminUser,
    Query(query): Query<ListCrashQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let per_page = query.per_page.unwrap_or(20).clamp(1, 100);
    let page = query.page.unwrap_or(1).max(1);
    let offset = ((page - 1) as i64) * (per_page as i64);

    let total = state
        .crash_reports
        .count()
        .await
        .map_err(|e| ApiError::internal(format!("crash reports count failed: {e}")))?;
    let reports = state
        .crash_reports
        .list(per_page as i64, offset)
        .await
        .map_err(|e| ApiError::internal(format!("crash reports list failed: {e}")))?;

    Ok(Json(serde_json::json!({
        "reports": reports,
        "total": total,
        "page": page,
        "per_page": per_page,
    })))
}

/// GET /api/admin/crash-reports/:id —— 单份完整 payload（详情 JSON 查看）。
pub async fn crash_report_detail(
    State(state): State<AppState>,
    _admin: AdminUser,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let payload = state
        .crash_reports
        .get_payload(id)
        .await
        .map_err(|e| ApiError::internal(format!("crash report get failed: {e}")))?;
    payload
        .map(Json)
        .ok_or_else(ApiError::not_found)
}
