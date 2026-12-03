//! 鉴权中间件：校验 `Authorization: Bearer <jwt>`，把用户 id 注入请求扩展。

use axum::Json;
use axum::extract::{FromRequestParts, State};
use axum::http::header::AUTHORIZATION;
use axum::http::request::Parts;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::json;

use std::future::Future;

use rovortex_users::UserError;

use crate::state::AppState;

/// 经过鉴权中间件后，handler 通过此提取器拿到当前用户 id。
#[derive(Debug, Clone, Copy)]
pub struct AuthUser {
    pub user_id: uuid::Uuid,
}

/// admin 路由专用提取器：在 require_admin 中间件之后使用。
#[derive(Debug, Clone, Copy)]
pub struct AdminUser {
    pub user_id: uuid::Uuid,
}

impl<S> FromRequestParts<S> for AdminUser
where
    S: Send + Sync,
{
    type Rejection = Response;

    fn from_request_parts(
        parts: &mut Parts,
        _state: &S,
    ) -> impl Future<Output = Result<Self, Self::Rejection>> + Send {
        let admin = parts.extensions.get::<AdminUser>().copied();
        std::future::ready(match admin {
            Some(a) => Ok(a),
            // 走到这里说明路由没挂 require_admin 中间件——配置错误，按 500 报。
            None => Err((
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                "admin middleware not installed",
            )
                .into_response()),
        })
    }
}

impl<S> FromRequestParts<S> for AuthUser
where
    S: Send + Sync,
{
    type Rejection = Response;

    fn from_request_parts(
        parts: &mut Parts,
        _state: &S,
    ) -> impl Future<Output = Result<Self, Self::Rejection>> + Send {
        let user_id = parts
            .extensions
            .get::<AuthUser>()
            .copied()
            .map(|a| a.user_id);
        std::future::ready(match user_id {
            Some(id) => Ok(AuthUser { user_id: id }),
            // 走到这里说明路由没挂 require_auth 中间件——配置错误，按 500 报。
            None => Err((
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                "auth middleware not installed",
            )
                .into_response()),
        })
    }
}

/// 从请求提取 JWT：`Authorization: Bearer` 头优先；fallback `access_token`
/// 查询参数（EventSource 不能带自定义头，SSE 流只能走 query——OAuth2 规范同款）。
fn bearer_token(req: &axum::extract::Request) -> Option<String> {
    if let Some(v) = req
        .headers()
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
    {
        return Some(v.to_string());
    }
    let query = req.uri().query()?;
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == "access_token").then(|| urldecode(v))
    })
}

/// JWT 是 base64url（A-Za-z0-9-_.），query 里唯一可能被转义的是 `.`（%2E）
/// 和字符集外的 %；做最小 percent 解码。
fn urldecode(v: &str) -> String {
    let bytes = v.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(n) =
                u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""), 16)
            {
                out.push(n);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 鉴权中间件（issue #15）：JWT 验证之外每请求实时查账号状态——
/// 封禁/注销即刻对已签发的 access token 生效，撤销延迟为 0。
/// 代价是每次受保护请求一个主键点查；DB 故障时 fail-closed（拒绝放行）。
pub async fn require_auth(
    State(state): State<AppState>,
    req: axum::extract::Request,
    next: Next,
) -> Result<Response, Response> {
    guard_active(&state.tokens, &state.users, req, next).await
}

/// admin 守卫（issue #15）：先过 JWT，再一次点查同时校验账号状态与 is_admin
/// （find_by_id 返回的 User 同时携带两个字段，查询数与旧版持平）。
/// 封禁/注销/撤权的管理员即刻失去 admin 端点访问权，不等 token 过期。
pub async fn require_admin(
    State(state): State<AppState>,
    req: axum::extract::Request,
    next: Next,
) -> Result<Response, Response> {
    guard_admin(&state.tokens, &state.users, req, next).await
}

// ---- 守卫内核（与 AppState 解耦，便于用真 JWT + stub 服务做单测）----

/// 普通受保护端点：验 JWT → ensure_active → 注入 AuthUser。
pub(crate) async fn guard_active(
    tokens: &rovortex_users::TokenSigner,
    users: &rovortex_users::UserService,
    mut req: axum::extract::Request,
    next: Next,
) -> Result<Response, Response> {
    let Some(token) = bearer_token(&req) else {
        return Err(unauthorized("missing bearer token"));
    };

    let user_id = tokens
        .verify(&token)
        .map_err(|_| unauthorized("invalid or expired token"))?;

    match users.ensure_active(user_id).await {
        Ok(_) => {
            req.extensions_mut().insert(AuthUser { user_id });
            Ok(next.run(req).await)
        }
        // 用户被硬删（如冷静期 cron）→ token 指向不存在账号，按未认证报。
        Err(UserError::UserNotFound) => Err(unauthorized("invalid or expired token")),
        Err(UserError::AccountBanned) => Err(forbidden_account("account is banned")),
        Err(UserError::AccountDeleted) => Err(forbidden_account("account is deleted")),
        // DB 故障 fail-closed：拒绝放行，绝不因查询失败而放行请求。
        Err(_) => Err(forbidden_account("access denied")),
    }
}

/// admin 端点：验 JWT → ensure_active_admin → 注入 AuthUser + AdminUser。
pub(crate) async fn guard_admin(
    tokens: &rovortex_users::TokenSigner,
    users: &rovortex_users::UserService,
    mut req: axum::extract::Request,
    next: Next,
) -> Result<Response, Response> {
    let Some(token) = bearer_token(&req) else {
        return Err(unauthorized("missing bearer token"));
    };

    let user_id = tokens
        .verify(&token)
        .map_err(|_| unauthorized("invalid or expired token"))?;

    match users.ensure_active_admin(user_id).await {
        Ok(_) => {
            req.extensions_mut().insert(AuthUser { user_id });
            req.extensions_mut().insert(AdminUser { user_id });
            Ok(next.run(req).await)
        }
        // 状态检查失败（含 DB 故障 fail-closed）一律不给 admin 权限。
        Err(_) => Err(forbidden()),
    }
}

fn unauthorized(message: &str) -> Response {
    let body = json!({ "error": { "code": "unauthorized", "message": message } });
    (axum::http::StatusCode::UNAUTHORIZED, Json(body)).into_response()
}

fn forbidden() -> Response {
    let body = json!({
        "error": { "code": "forbidden", "message": "admin privilege required" }
    });
    (axum::http::StatusCode::FORBIDDEN, Json(body)).into_response()
}

/// 账号状态类 403（封禁/注销/fail-closed），与权限不足的 forbidden 区分 code。
fn forbidden_account(message: &str) -> Response {
    let body = json!({
        "error": { "code": "account_restricted", "message": message }
    });
    (axum::http::StatusCode::FORBIDDEN, Json(body)).into_response()
}

#[cfg(test)]
mod tests {
    //! 守卫内核的 JWT 场景单测（issue #15 验收）：真 TokenSigner 签发的
    //! 有效 access token + stub 用户仓储，走完整 guard 链。
    use super::*;
    use rovortex_common::{AuditError, AuditRepository, LoginGuard, LoginGuardError, MailError, MailSender, NewAuditLog};
    use rovortex_users::{
        EmailVerificationRepository, ExternalIdentity,
        NewEmailVerification, NewExternalIdentity, NewRefreshToken, OauthIdentityRepository,
        ProfilePatch, RefreshTokenRepository, SessionView, VerificationPurpose,
    };
    use rovortex_users::{NewUser as DomainNewUser, User as DomainUser};
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::Mutex;
    use uuid::Uuid;

    // ---- 最小 stub 仓储：只实现 find_by_id 的真实逻辑 ----

    struct StubRepo(Mutex<HashMap<Uuid, DomainUser>>);

    impl StubRepo {
        fn insert(&self, user: DomainUser) {
            self.0.lock().unwrap().insert(user.id, user);
        }
    }

    fn test_user(id: Uuid, status: i16, is_admin: bool) -> DomainUser {
        DomainUser {
            id,
            username: "u".into(),
            email: "u@example.com".into(),
            password_hash: None,
            email_verified: true,
            is_admin,
            status,
            deleted_at: None,
            display_name: None,
            avatar_url: None,
            bio: None,
            website_url: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        }
    }

    #[async_trait::async_trait]
    impl rovortex_users::UserRepository for StubRepo {
        async fn create(&self, _: DomainNewUser) -> Result<DomainUser, UserError> {
            unimplemented!()
        }
        async fn find_by_username(&self, _: &str) -> Result<Option<DomainUser>, UserError> {
            Ok(None)
        }
        async fn find_by_email(&self, _: &str) -> Result<Option<DomainUser>, UserError> {
            Ok(None)
        }
        async fn find_by_login(&self, _: &str) -> Result<Option<DomainUser>, UserError> {
            Ok(None)
        }
        async fn find_by_id(&self, id: Uuid) -> Result<Option<DomainUser>, UserError> {
            Ok(self.0.lock().unwrap().get(&id).cloned())
        }
        async fn update_password_hash(&self, _: Uuid, _: &str) -> Result<(), UserError> {
            unimplemented!()
        }
        async fn mark_email_verified(&self, _: Uuid) -> Result<(), UserError> {
            unimplemented!()
        }
        async fn update_email(&self, _: Uuid, _: &str) -> Result<(), UserError> {
            unimplemented!()
        }
        async fn update_username(&self, _: Uuid, _: &str) -> Result<(), UserError> {
            unimplemented!()
        }
        async fn update_profile(&self, _: Uuid, _: &ProfilePatch) -> Result<(), UserError> {
            unimplemented!()
        }
        async fn is_admin(&self, _: Uuid) -> Result<bool, UserError> {
            unimplemented!()
        }
        async fn list_users(
            &self,
            _: Option<&str>,
            _: i64,
            _: i64,
        ) -> Result<Vec<DomainUser>, UserError> {
            unimplemented!()
        }
        async fn count_users(&self, _: Option<&str>) -> Result<i64, UserError> {
            unimplemented!()
        }
        async fn set_status(&self, _: Uuid, _: i16) -> Result<(), UserError> {
            unimplemented!()
        }
        async fn soft_delete(&self, _: Uuid) -> Result<(), UserError> {
            unimplemented!()
        }
        async fn restore(&self, _: Uuid) -> Result<(), UserError> {
            unimplemented!()
        }
        async fn promote_admin(&self, _: Uuid) -> Result<(), UserError> {
            unimplemented!()
        }
        async fn count_audit_by_action(
            &self,
            _: chrono::DateTime<chrono::Utc>,
        ) -> Result<Vec<(String, i64)>, UserError> {
            unimplemented!()
        }
        async fn purge_deleted_before(
            &self,
            _: chrono::DateTime<chrono::Utc>,
        ) -> Result<u64, UserError> {
            unimplemented!()
        }
    }

    // 各剩余 trait 的 no-op 桩（守卫链不触达，unimplemented! 即可）。
    struct StubOther;
    #[async_trait::async_trait]
    impl RefreshTokenRepository for StubOther {
        async fn insert(&self, _: NewRefreshToken) -> Result<(), UserError> { unimplemented!() }
        async fn find_active_by_hash(&self, _: &str) -> Result<Option<(Uuid, String)>, UserError> { unimplemented!() }
        async fn consume_and_rotate(&self, _: &str, _: NewRefreshToken) -> Result<Option<rovortex_users::ConsumedSession>, UserError> { unimplemented!() }
        async fn revoke_by_hash(&self, _: &str) -> Result<(), UserError> { unimplemented!() }
        async fn revoke_all_for_user(&self, _: Uuid) -> Result<u64, UserError> { unimplemented!() }
        async fn list_active_for_user(&self, _: Uuid) -> Result<Vec<SessionView>, UserError> { unimplemented!() }
        async fn revoke_by_id(&self, _: Uuid, _: Uuid) -> Result<bool, UserError> { unimplemented!() }
        async fn purge_expired_before(&self, _: chrono::DateTime<chrono::Utc>) -> Result<u64, UserError> { unimplemented!() }
    }
    #[async_trait::async_trait]
    impl EmailVerificationRepository for StubOther {
        async fn insert(&self, _: NewEmailVerification) -> Result<(), UserError> { unimplemented!() }
        async fn consume_by_hash(&self, _: &str) -> Result<Option<(String, VerificationPurpose, Option<Uuid>)>, UserError> { unimplemented!() }
        async fn purge_stale_before(&self, _: chrono::DateTime<chrono::Utc>) -> Result<u64, UserError> { unimplemented!() }
    }
    #[async_trait::async_trait]
    impl MailSender for StubOther {
        async fn send(&self, _: &str, _: &str, _: &str) -> Result<(), MailError> { unimplemented!() }
    }
    #[async_trait::async_trait]
    impl LoginGuard for StubOther {
        async fn check(&self, _: &str) -> Result<(), LoginGuardError> { unimplemented!() }
        async fn record_failure(&self, _: &str) {}
        async fn record_success(&self, _: &str) {}
    }
    #[async_trait::async_trait]
    impl AuditRepository for StubOther {
        async fn append(&self, _: NewAuditLog) -> Result<(), AuditError> { unimplemented!() }
        async fn list_for_user(&self, _: Uuid, _: i64) -> Result<Vec<rovortex_common::AuditEntry>, AuditError> { unimplemented!() }
    }
    #[async_trait::async_trait]
    impl OauthIdentityRepository for StubOther {
        async fn find_by_external(&self, _: &str, _: &str) -> Result<Option<ExternalIdentity>, UserError> { unimplemented!() }
        async fn create_for_user(&self, _: NewExternalIdentity) -> Result<ExternalIdentity, UserError> { unimplemented!() }
        async fn list_for_user(&self, _: Uuid) -> Result<Vec<ExternalIdentity>, UserError> { unimplemented!() }
        async fn remove(&self, _: Uuid, _: &str) -> Result<(), UserError> { unimplemented!() }
        async fn update_raw_profile(&self, _: Uuid, _: &str, _: Option<serde_json::Value>) -> Result<(), UserError> { unimplemented!() }
    }

    fn service_with(users: &[DomainUser]) -> (rovortex_users::TokenSigner, rovortex_users::UserService) {
        let repo = Arc::new(StubRepo(Mutex::new(users.iter().map(|u| (u.id, u.clone())).collect())));
        let svc = rovortex_users::UserService::new(
            repo as Arc<dyn rovortex_users::UserRepository>,
            Arc::new(StubOther) as Arc<dyn RefreshTokenRepository>,
            Arc::new(StubOther),
            Arc::new(StubOther) as Arc<dyn MailSender>,
            Arc::new(StubOther) as Arc<dyn LoginGuard>,
            Arc::new(StubOther) as Arc<dyn AuditRepository>,
            Arc::new(StubOther) as Arc<dyn OauthIdentityRepository>,
            "http://localhost:8080".to_string(),
        );
        (rovortex_users::TokenSigner::new("test-secret"), svc)
    }

    fn status_ok() -> i16 {
        0
    }

    /// 把中间件挂到最小 Router 上发起请求（axum 0.8 无 Next::new，
    /// oneshot 是标准测法）；返回 (status, 错误码)。
    async fn guard_via_router(
        tokens: rovortex_users::TokenSigner,
        users: rovortex_users::UserService,
        admin: bool,
        token: &str,
    ) -> (axum::http::StatusCode, serde_json::Value) {
        use tower::ServiceExt;

        let state = AppState::for_guard_test(tokens, Arc::new(users));
        let app = if admin {
            axum::Router::new()
                .route("/t", axum::routing::get(|| async { "ok" }))
                .layer(axum::middleware::from_fn_with_state(
                    state.clone(),
                    require_admin,
                ))
                .with_state(state)
        } else {
            axum::Router::new()
                .route("/t", axum::routing::get(|| async { "ok" }))
                .layer(axum::middleware::from_fn_with_state(
                    state.clone(),
                    require_auth,
                ))
                .with_state(state)
        };

        let resp = app
            .oneshot(
                axum::http::Request::builder()
                    .header(axum::http::header::AUTHORIZATION, format!("Bearer {token}"))
                    .uri("/t")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let body = serde_json::from_slice(&bytes).unwrap_or(serde_json::json!({}));
        (status, body)
    }

    // ---- 测试：有效 JWT + 各账号状态（issue #15 验收标准）----

    #[tokio::test]
    async fn guard_active_allows_valid_token_of_active_user() {
        let uid = Uuid::now_v7();
        let (tokens, users) = service_with(&[test_user(uid, status_ok(), false)]);
        let jwt = tokens.sign(uid).unwrap();
        let (status, _) = guard_via_router(tokens, users, false, &jwt).await;
        assert_eq!(status, axum::http::StatusCode::OK);
    }

    #[tokio::test]
    async fn guard_active_rejects_banned_user_with_valid_jwt() {
        let uid = Uuid::now_v7();
        let (tokens, users) = service_with(&[test_user(uid, 1, false)]); // 1 = banned
        let jwt = tokens.sign(uid).unwrap();
        let (status, body) = guard_via_router(tokens, users, false, &jwt).await;
        assert_eq!(status, axum::http::StatusCode::FORBIDDEN);
        assert_eq!(body["error"]["code"], "account_restricted");
    }

    #[tokio::test]
    async fn guard_active_rejects_deleted_user_with_valid_jwt() {
        let uid = Uuid::now_v7();
        let (tokens, users) = service_with(&[test_user(uid, 2, false)]); // 2 = deleted
        let jwt = tokens.sign(uid).unwrap();
        let (status, body) = guard_via_router(tokens, users, false, &jwt).await;
        assert_eq!(status, axum::http::StatusCode::FORBIDDEN);
        assert_eq!(body["error"]["code"], "account_restricted");
    }

    #[tokio::test]
    async fn guard_active_rejects_token_of_missing_user() {
        let (tokens, users) = service_with(&[]);
        let jwt = tokens.sign(Uuid::now_v7()).unwrap();
        let (status, _) = guard_via_router(tokens, users, false, &jwt).await;
        assert_eq!(status, axum::http::StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn guard_active_rejects_garbage_token() {
        let (tokens, users) = service_with(&[]);
        let (status, _) = guard_via_router(tokens, users, false, "not-a-jwt").await;
        assert_eq!(status, axum::http::StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn guard_active_rejects_missing_token() {
        use tower::ServiceExt;

        let (tokens, users) = service_with(&[]);
        let state = AppState::for_guard_test(tokens, Arc::new(users));
        let app = axum::Router::new()
            .route("/t", axum::routing::get(|| async { "ok" }))
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                require_auth,
            ))
            .with_state(state);
        let resp = app
            .oneshot(
                axum::http::Request::builder()
                    .uri("/t")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn guard_admin_allows_active_admin() {
        let uid = Uuid::now_v7();
        let (tokens, users) = service_with(&[test_user(uid, status_ok(), true)]);
        let jwt = tokens.sign(uid).unwrap();
        let (status, _) = guard_via_router(tokens, users, true, &jwt).await;
        assert_eq!(status, axum::http::StatusCode::OK);
    }

    #[tokio::test]
    async fn guard_admin_rejects_banned_admin() {
        let uid = Uuid::now_v7();
        let (tokens, users) = service_with(&[test_user(uid, 1, true)]);
        let jwt = tokens.sign(uid).unwrap();
        let (status, _) = guard_via_router(tokens, users, true, &jwt).await;
        assert_eq!(status, axum::http::StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn guard_admin_rejects_non_admin() {
        let uid = Uuid::now_v7();
        let (tokens, users) = service_with(&[test_user(uid, status_ok(), false)]);
        let jwt = tokens.sign(uid).unwrap();
        let (status, _) = guard_via_router(tokens, users, true, &jwt).await;
        assert_eq!(status, axum::http::StatusCode::FORBIDDEN);
    }
}
