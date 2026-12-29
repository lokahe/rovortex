//! admin 远程配置管理：CRUD 即生效（落库 bump revision → 快照 → SSE 广播）。
//! 与 /api/admin/config（.env 服务配置，改后需重启）完全独立——那个管
//! 服务端自身运行环境，这里管下发给客户端的运行期参数。

use axum::Json;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{HeaderMap, StatusCode};
use serde::Deserialize;
use std::net::SocketAddr;

use crate::error::ApiError;
use crate::routes::auth::AdminUser;
use crate::routes::users::client_ip;
use crate::state::AppState;
use rovortex_common::{AuditAction, NewAuditLog};
use rovortex_remote_config::{ConfigValueType, NewRemoteConfig, RemoteConfigError};

fn api_err(e: RemoteConfigError) -> ApiError {
    match e {
        RemoteConfigError::Validation(m) => ApiError::bad_request(m),
        RemoteConfigError::Storage(m) => ApiError::internal(m),
    }
}

#[derive(Debug, Deserialize)]
pub struct ConfigWriteRequest {
    pub value: String,
    #[serde(default = "default_value_type")]
    pub value_type: String,
    #[serde(default = "default_platform")]
    pub platform: String,
    #[serde(default = "default_group")]
    pub group_name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Debug, Deserialize)]
pub struct ConfigCreateRequest {
    pub key: String,
    #[serde(flatten)]
    pub config: ConfigWriteRequest,
}

fn default_value_type() -> String {
    "string".into()
}
fn default_platform() -> String {
    "all".into()
}
fn default_group() -> String {
    "general".into()
}
fn default_true() -> bool {
    true
}

/// 请求字段 → 领域载荷；value_type 解析失败映射 400。
fn to_new(
    key: String,
    req: ConfigWriteRequest,
) -> Result<NewRemoteConfig, ApiError> {
    let value_type = ConfigValueType::parse(req.value_type.trim())
        .ok_or_else(|| ApiError::bad_request(format!("unknown value_type: {}", req.value_type)))?;
    Ok(NewRemoteConfig {
        key,
        value: req.value,
        value_type,
        platform: req.platform,
        group_name: req.group_name,
        description: req.description,
        enabled: req.enabled,
    })
}

/// GET /api/admin/remote-config —— 全量列表（含 disabled）+ 当前 revision。
pub async fn list(State(state): State<AppState>, _admin: AdminUser) -> Json<serde_json::Value> {
    let snap = state.remote_config.snapshot().await;
    let items: Vec<_> = snap.items.values().collect();
    Json(serde_json::json!({ "revision": snap.revision, "items": items }))
}

/// POST /api/admin/remote-config —— 新增（key 冲突即覆盖，与 PUT 等价）。
pub async fn create(
    State(state): State<AppState>,
    admin: AdminUser,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<ConfigCreateRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    apply_upsert(state, admin, addr, &headers, to_new(req.key, req.config)?).await
}

/// PUT /api/admin/remote-config/{key} —— 覆盖式更新（key 不可改）。
pub async fn update(
    State(state): State<AppState>,
    admin: AdminUser,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(key): Path<String>,
    Json(req): Json<ConfigWriteRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    apply_upsert(state, admin, addr, &headers, to_new(key, req)?).await
}

async fn apply_upsert(
    state: AppState,
    admin: AdminUser,
    addr: std::net::SocketAddr,
    headers: &HeaderMap,
    new: NewRemoteConfig,
) -> Result<Json<serde_json::Value>, ApiError> {
    let key = new.key.clone();
    let revision = state
        .remote_config
        .upsert(&new, &admin.user_id.to_string())
        .await
        .map_err(api_err)?;

    let _ = state
        .audit
        .append(NewAuditLog {
            user_id: Some(admin.user_id),
            action: AuditAction::AdminRemoteConfigUpdate,
            detail: format!("remote-config upsert key={key} revision={revision}"),
            client_ip: client_ip(headers, addr),
        })
        .await;
    Ok(Json(serde_json::json!({ "revision": revision })))
}

/// DELETE /api/admin/remote-config/{key} —— 删除；key 不存在 404。
pub async fn remove(
    State(state): State<AppState>,
    admin: AdminUser,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(key): Path<String>,
) -> Result<StatusCode, ApiError> {
    let deleted = state
        .remote_config
        .delete(&key)
        .await
        .map_err(api_err)?;
    if !deleted {
        return Err(ApiError::not_found());
    }
    let _ = state
        .audit
        .append(NewAuditLog {
            user_id: Some(admin.user_id),
            action: AuditAction::AdminRemoteConfigUpdate,
            detail: format!("remote-config delete key={key}"),
            client_ip: client_ip(&headers, addr),
        })
        .await;
    Ok(StatusCode::OK)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;
    use axum::Json as AxumJson;
    use uuid::Uuid;

    fn test_state() -> AppState {
        let mut state = AppState::for_guard_test_stub_users();
        // 换成独立实例，避免与其他测试共享进程内状态
        state.remote_config =
            std::sync::Arc::new(rovortex_remote_config::RemoteConfigService::in_memory_for_test());
        state
    }

    fn admin() -> AdminUser {
        AdminUser { user_id: Uuid::now_v7() }
    }

    fn req(value: &str, value_type: &str) -> ConfigCreateRequest {
        ConfigCreateRequest {
            key: "crash.breadcrumbs".into(),
            config: ConfigWriteRequest {
                value: value.into(),
                value_type: value_type.into(),
                platform: "android".into(),
                group_name: "crash".into(),
                description: "test".into(),
                enabled: true,
            },
        }
    }

    #[tokio::test]
    async fn create_then_list_roundtrip() {
        let state = test_state();
        let addr: SocketAddr = "127.0.0.1:1111".parse().unwrap();

        let resp = create(State(state.clone()), admin(), ConnectInfo(addr), HeaderMap::new(), AxumJson(req("true", "bool")))
            .await
            .unwrap();
        assert_eq!(resp.0.get("revision").and_then(|v| v.as_i64()), Some(1));

        let list = list(State(state.clone()), admin()).await;
        assert_eq!(list.0.get("revision").and_then(|v| v.as_i64()), Some(1));
        let items = list.0.get("items").and_then(|v| v.as_array()).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].get("key").and_then(|k| k.as_str()), Some("crash.breadcrumbs"));
    }

    #[tokio::test]
    async fn invalid_value_type_is_bad_request() {
        let state = test_state();
        let addr: SocketAddr = "127.0.0.1:1111".parse().unwrap();
        let err = create(State(state.clone()), admin(), ConnectInfo(addr), HeaderMap::new(), AxumJson(req("x", "yaml")))
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::Http(StatusCode::BAD_REQUEST, _, _)));
    }

    #[tokio::test]
    async fn invalid_value_is_bad_request() {
        let state = test_state();
        let addr: SocketAddr = "127.0.0.1:1111".parse().unwrap();
        // bool 类型传非法值
        let err = create(State(state.clone()), admin(), ConnectInfo(addr), HeaderMap::new(), AxumJson(req("yes", "bool")))
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::Http(StatusCode::BAD_REQUEST, _, _)));
    }

    #[tokio::test]
    async fn delete_missing_is_not_found() {
        let state = test_state();
        let addr: SocketAddr = "127.0.0.1:1111".parse().unwrap();
        let err = remove(State(state.clone()), admin(), ConnectInfo(addr), HeaderMap::new(), Path("nope".into()))
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::Http(StatusCode::NOT_FOUND, _, _)));
    }
}
