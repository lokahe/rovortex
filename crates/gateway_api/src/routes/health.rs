//! 健康探针（issue #19）：/health = liveness（纯进程），/ready = readiness（DB 依赖）。
//!
//! - `/health`：进程能响应即 200，不查任何依赖——依赖故障不应触发 liveness 重启。
//! - `/ready`：执行 `SELECT 1` 探测 DB 连接池，成功 200 / 失败 503——
//!   供 compose healthcheck 与流量调度判断"能否接流量"。

use axum::Json;
use serde_json::json;

use crate::state::AppState;

pub async fn handler() -> Json<serde_json::Value> {
    Json(json!({ "status": "ok" }))
}

/// GET /ready —— readiness 探针：DB `SELECT 1`。
pub async fn ready(
    State(state): State<AppState>,
) -> axum::response::Response {
    let ok = match &state.db_pool {
        Some(pool) => sqlx::query("SELECT 1").execute(pool).await.is_ok(),
        None => false,
    };
    if ok {
        Json(json!({ "status": "ready" })).into_response()
    } else {
        (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "status": "not-ready" })),
        )
            .into_response()
    }
}

use axum::extract::State;
use axum::response::IntoResponse;

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试构造的 AppState db_pool=None → /ready 恒 503。
    /// 真实就绪路径（SELECT 1 成功）由 compose healthcheck 在部署时验证。
    #[tokio::test]
    async fn ready_returns_503_without_db_pool() {
        let state = crate::state::AppState::for_guard_test_stub_users();
        let res = ready(State(state)).await;
        assert_eq!(res.status(), axum::http::StatusCode::SERVICE_UNAVAILABLE);
    }
}
