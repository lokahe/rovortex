//! GitHub / Google / Microsoft / Discord OAuth 登录：authorize 跳转 + callback 换会话。
//!
//! 协议细节只住本模块；业务层只见 `(provider, provider_uid, email)` 三元组。

use axum::Json;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use rovortex_users::ExternalProfile;
use serde::Deserialize;
use std::net::SocketAddr;

use crate::state::AppState;

/// GitHub OAuth App 凭据（组合根从环境变量注入）。
#[derive(Clone)]
pub struct GithubOAuthConfig {
    pub client_id: String,
    pub client_secret: String,
}

const AUTHORIZE_URL: &str = "https://github.com/login/oauth/authorize";
const TOKEN_URL: &str = "https://github.com/login/oauth/access_token";
const USER_URL: &str = "https://api.github.com/user";
const EMAILS_URL: &str = "https://api.github.com/user/emails";
const STATE_COOKIE: &str = "rovortex_oauth_state";
/// state cookie 的存活时间：覆盖「跳转授权 → 用户操作 → 回调」全程。
const STATE_COOKIE_MAX_AGE_SECS: i64 = 600;

/// GET /api/auth/oauth/github —— 302 跳 GitHub 授权页。
///
/// 生成随机 state 存入短命 HttpOnly cookie，回调时比对防 CSRF。
pub async fn github_authorize(State(state): State<AppState>) -> Result<Response, ApiError> {
    let config = state.oauth_github.as_ref().ok_or(ApiError::not_found())?;
    let oauth_state = new_oauth_state();

    // scope=user:email 让 GitHub 报告邮箱（可能含私有邮箱）
    let redirect = format!(
        "{AUTHORIZE_URL}?client_id={}&redirect_uri={}&state={}&scope=user%3Aemail&allow_signup=true",
        urlencode(&config.client_id),
        urlencode(&callback_url()),
        urlencode(&oauth_state),
    );

    let mut response = Redirect::to(&redirect).into_response();
    let cookie = format!(
        "{STATE_COOKIE}={oauth_state}; Path=/; HttpOnly; SameSite=Lax; Max-Age={STATE_COOKIE_MAX_AGE_SECS}"
    );
    response.headers_mut().append(
        header::SET_COOKIE,
        header::HeaderValue::from_str(&cookie)
            .map_err(|_| ApiError::internal("bad cookie".into()))?,
    );
    Ok(response)
}

#[derive(Deserialize)]
pub struct CallbackQuery {
    pub code: String,
    pub state: String,
    /// 用户拒绝授权时 GitHub 回传 error（无 code）。
    pub error: Option<String>,
}

/// GET /api/auth/oauth/github/callback?code=...&state=...
pub async fn github_callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    axum::extract::Query(query): axum::extract::Query<CallbackQuery>,
) -> Result<Response, ApiError> {
    let config = state.oauth_github.as_ref().ok_or(ApiError::not_found())?;

    // 用户拒绝授权：GitHub 常规做法是 302 回前端错误页；这里统一 422 简化
    if query.error.is_some() {
        return Err(ApiError::bad_request("oauth denied".into()));
    }

    // CSRF：cookie 里的 state 必须与回调一致
    let cookie_state = read_cookie(&headers, STATE_COOKIE)
        .ok_or(ApiError::bad_request("missing oauth state".into()))?;
    if !constant_time_eq(cookie_state.as_bytes(), query.state.as_bytes()) {
        return Err(ApiError::bad_request("oauth state mismatch".into()));
    }

    // code → access token
    let access_token = exchange_code(config, &query.code).await?;

    // access token → 用户信息
    let github_user = fetch_github_user(&access_token).await?;
    // GitHub 的 email 可能为 null（用户设了私有邮箱）：走 /user/emails 拿 verified 主邮箱
    let email = match github_user.email {
        Some(e) => Some(e),
        None => fetch_primary_email(&access_token).await?,
    }
    .map(|e| e.to_string());

    // 平台资料 → 规范字段映射 + raw JSON 缓存（裁剪掉无关长字段）
    let raw = serde_json::json!({
        "login": github_user.login,
        "name": github_user.name,
        "avatar_url": github_user.avatar_url,
        "bio": github_user.bio,
        "blog": github_user.blog,
    });
    let profile = ExternalProfile {
        display_name: Some(
            github_user
                .name
                .unwrap_or_else(|| github_user.login.clone()),
        ),
        avatar_url: Some(github_user.avatar_url),
        bio: github_user.bio,
        website_url: normalize_url(github_user.blog),
        raw: Some(raw),
    };

    let session = state
        .users
        .login_with_identity(
            "github",
            &github_user.id.to_string(),
            email.as_deref(),
            Some(&profile),
            "oauth",
            &crate::routes::users::session_context(&headers, addr),
        )
        .await?;

    let auth = auth_response(
        &state.tokens,
        session.user,
        session.refresh_token,
        session.refresh_expires_at,
    )?;
    Ok((StatusCode::OK, Json(auth)).into_response())
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
}

#[derive(Deserialize)]
struct GithubUser {
    id: i64,
    /// GitHub 私有邮箱需要 user:email scope；未设置公共邮箱时可能为 None。
    email: Option<String>,
    /// GitHub 登录名（@handle），用于 display_name fallback 与用户名生成。
    login: String,
    /// 用户设置的显示名。
    name: Option<String>,
    /// 头像 URL（GitHub 恒有）。
    avatar_url: String,
    /// 简介。
    bio: Option<String>,
    /// 个人主页（可能无协议，如 "example.com"）。
    blog: Option<String>,
}

/// 补全无协议的 URL；空串/非法值丢弃。只做归一，不做可达性校验。
fn normalize_url(url: Option<String>) -> Option<String> {
    let u = url?.trim().to_string();
    if u.is_empty() {
        return None;
    }
    if u.starts_with("http://") || u.starts_with("https://") {
        Some(u)
    } else {
        Some(format!("https://{u}"))
    }
}

async fn exchange_code(config: &GithubOAuthConfig, code: &str) -> Result<String, ApiError> {
    let client = reqwest_client();
    let redirect_uri = callback_url();
    let params = [
        ("client_id", config.client_id.as_str()),
        ("client_secret", config.client_secret.as_str()),
        ("code", code),
        ("redirect_uri", redirect_uri.as_str()),
    ];
    let resp = client
        .post(TOKEN_URL)
        .header("Accept", "application/json")
        .form(&params)
        .send()
        .await
        .map_err(|e| ApiError::internal(format!("github token request failed: {e}")))?;
    if !resp.status().is_success() {
        return Err(ApiError::bad_request("oauth code invalid".into()));
    }
    let token: TokenResponse = resp
        .json()
        .await
        .map_err(|e| ApiError::internal(format!("github token parse failed: {e}")))?;
    Ok(token.access_token)
}

async fn fetch_github_user(access_token: &str) -> Result<GithubUser, ApiError> {
    let client = reqwest_client();
    let resp = client
        .get(USER_URL)
        .header("Authorization", format!("Bearer {access_token}"))
        .header("User-Agent", "rovortex-api")
        .send()
        .await
        .map_err(|e| ApiError::internal(format!("github user request failed: {e}")))?;
    if !resp.status().is_success() {
        return Err(ApiError::bad_request("oauth token invalid".into()));
    }
    resp.json()
        .await
        .map_err(|e| ApiError::internal(format!("github user parse failed: {e}")))
}

#[derive(Deserialize)]
struct GithubEmail {
    email: String,
    primary: bool,
    verified: bool,
}

/// GET /user/emails：返回用户全部邮箱，取 primary 且 verified 的那条。
/// 设计约束：所有 provider 必须报告 verified email 才允许绑定（AUTH_V2.md §3）。
async fn fetch_primary_email(access_token: &str) -> Result<Option<String>, ApiError> {
    let client = reqwest_client();
    let resp = client
        .get(EMAILS_URL)
        .header("Authorization", format!("Bearer {access_token}"))
        .header("User-Agent", "rovortex-api")
        .send()
        .await
        .map_err(|e| ApiError::internal(format!("github emails request failed: {e}")))?;
    if !resp.status().is_success() {
        tracing::warn!(status = %resp.status(), "github /user/emails failed");
        return Ok(None);
    }
    let emails: Vec<GithubEmail> = resp
        .json()
        .await
        .map_err(|e| ApiError::internal(format!("github emails parse failed: {e}")))?;
    Ok(emails
        .into_iter()
        .find(|e| e.primary && e.verified)
        .map(|e| e.email))
}

fn callback_url() -> String {
    let base = std::env::var("ROVORTEX_VERIFY_URL_BASE")
        .unwrap_or_else(|_| "http://localhost:8080".into());
    format!("{base}/api/auth/oauth/github/callback")
}

/// 128 位随机 state，URL 安全 Base64。
fn new_oauth_state() -> String {
    use base64::Engine as _;
    use rand_core::{OsRng, RngCore};
    let mut buf = [0u8; 16];
    OsRng.fill_bytes(&mut buf);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(buf)
}

fn read_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    raw.split(';').find_map(|pair| {
        let pair = pair.trim();
        let (k, v) = pair.split_once('=')?;
        (k == name).then(|| v.to_string())
    })
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter()
        .zip(b.iter())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn reqwest_client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(5))
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .expect("reqwest client")
}

// ---- Google OAuth（OIDC）----

/// Google OAuth Client 凭据（组合根从环境变量注入）。
#[derive(Clone)]
pub struct GoogleOAuthConfig {
    pub client_id: String,
    pub client_secret: String,
}

const GOOGLE_AUTHORIZE_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const GOOGLE_USERINFO_URL: &str = "https://openidconnect.googleapis.com/v1/userinfo";
const GOOGLE_STATE_COOKIE: &str = "rovortex_oauth_state_google";

/// GET /api/auth/oauth/google —— 302 跳 Google 授权页。
pub async fn google_authorize(State(state): State<AppState>) -> Result<Response, ApiError> {
    let config = state.oauth_google.as_ref().ok_or(ApiError::not_found())?;
    let oauth_state = new_oauth_state();

    // scope=openid email profile；access_type=online（不取 refresh token，只登录用）
    let redirect = format!(
        "{GOOGLE_AUTHORIZE_URL}?client_id={}&redirect_uri={}&response_type=code&state={}&scope=openid%20email%20profile&access_type=online",
        urlencode(&config.client_id),
        urlencode(&google_callback_url()),
        urlencode(&oauth_state),
    );

    let mut response = Redirect::to(&redirect).into_response();
    let cookie = format!(
        "{GOOGLE_STATE_COOKIE}={oauth_state}; Path=/; HttpOnly; SameSite=Lax; Max-Age={STATE_COOKIE_MAX_AGE_SECS}"
    );
    response.headers_mut().append(
        header::SET_COOKIE,
        header::HeaderValue::from_str(&cookie)
            .map_err(|_| ApiError::internal("bad cookie".into()))?,
    );
    Ok(response)
}

/// GET /api/auth/oauth/google/callback?code=...&state=...
pub async fn google_callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    axum::extract::Query(query): axum::extract::Query<GoogleCallbackQuery>,
) -> Result<Response, ApiError> {
    let config = state.oauth_google.as_ref().ok_or(ApiError::not_found())?;

    if query.error.is_some() {
        return Err(ApiError::bad_request("oauth denied".into()));
    }

    let cookie_state = read_cookie(&headers, GOOGLE_STATE_COOKIE)
        .ok_or(ApiError::bad_request("missing oauth state".into()))?;
    if !constant_time_eq(cookie_state.as_bytes(), query.state.as_bytes()) {
        return Err(ApiError::bad_request("oauth state mismatch".into()));
    }

    let access_token = exchange_google_code(config, &query.code).await?;
    let google_user = fetch_google_user(&access_token).await?;

    // 设计约束：所有 provider 必须报告 verified email 才允许绑定（AUTH_V2.md §3）。
    if !google_user.email_verified {
        return Err(ApiError::bad_request("google email not verified".into()));
    }

    let raw = serde_json::json!({
        "sub": google_user.sub,
        "name": google_user.name,
        "picture": google_user.picture,
        "email": google_user.email,
    });
    let profile = ExternalProfile {
        display_name: Some(
            google_user
                .name
                .clone()
                .unwrap_or_else(|| google_user.email.clone()),
        ),
        avatar_url: google_user.picture.clone(),
        bio: None,
        website_url: None,
        raw: Some(raw),
    };

    let session = state
        .users
        .login_with_identity(
            "google",
            &google_user.sub,
            Some(&google_user.email),
            Some(&profile),
            "oauth",
            &crate::routes::users::session_context(&headers, addr),
        )
        .await?;

    let auth = auth_response(
        &state.tokens,
        session.user,
        session.refresh_token,
        session.refresh_expires_at,
    )?;
    Ok((StatusCode::OK, Json(auth)).into_response())
}

#[derive(Deserialize)]
pub struct GoogleCallbackQuery {
    pub code: String,
    pub state: String,
    pub error: Option<String>,
}

// ---- Google id_token 登录（移动端 Credential Manager 流程）----

/// POST /api/auth/oauth/google/id-token —— App 拿 Credential Manager 的
/// id_token 直接换会话；与授权码 callback 复用同一套 login_with_identity。
#[derive(Deserialize)]
pub struct GoogleIdTokenRequest {
    pub id_token: String,
}

#[derive(Deserialize)]
#[allow(dead_code)] // aud 由 Validation::set_audience 消费，字段只为完整反序列化
struct GoogleIdClaims {
    iss: String,
    /// aud 恒为 Web Client ID（Credential Manager serverClientId 必须一致）。
    aud: String,
    sub: String,
    email: Option<String>,
    email_verified: Option<bool>,
    name: Option<String>,
    picture: Option<String>,
}

/// Google JWKS 缓存：keys 极少轮换，进程内缓存一小时足够。
async fn google_jwks() -> Result<jsonwebtoken::jwk::JwkSet, ApiError> {
    static CACHE: tokio::sync::RwLock<Option<(std::time::Instant, jsonwebtoken::jwk::JwkSet)>> =
        tokio::sync::RwLock::const_new(None);
    let read = CACHE.read().await;
    if let Some((at, keys)) = read.as_ref() {
        if at.elapsed() < std::time::Duration::from_secs(3600) {
            return Ok(keys.clone());
        }
    }
    drop(read);
    let client = reqwest_client();
    let resp = client
        .get("https://www.googleapis.com/oauth2/v3/certs")
        .send()
        .await
        .map_err(|e| ApiError::internal(format!("google jwks request failed: {e}")))?;
    if !resp.status().is_success() {
        return Err(ApiError::internal("google jwks unavailable".into()));
    }
    let keys: jsonwebtoken::jwk::JwkSet = resp
        .json()
        .await
        .map_err(|e| ApiError::internal(format!("google jwks parse failed: {e}")))?;
    *CACHE.write().await = Some((std::time::Instant::now(), keys.clone()));
    Ok(keys)
}

/// POST /api/auth/oauth/google/id-token —— 200 OK（AuthResponse）。
pub async fn google_id_token(
    State(state): State<AppState>,
    headers: HeaderMap,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Json(req): Json<GoogleIdTokenRequest>,
) -> Result<Json<AuthResponse>, ApiError> {
    let config = state.oauth_google.as_ref().ok_or(ApiError::not_found())?;

    // 验签：kid → JWKS 公钥；aud = 本服务 Web Client ID；iss = accounts.google.com。
    let header = jsonwebtoken::decode_header(&req.id_token)
        .map_err(|_| ApiError::bad_request("invalid id token".into()))?;
    let kid = header.kid.ok_or_else(|| ApiError::bad_request("invalid id token".into()))?;
    let jwks = google_jwks().await?;
    let jwk = jwks
        .find(&kid)
        .ok_or_else(|| ApiError::bad_request("invalid id token".into()))?;
    // jsonwebtoken 9 没有 Jwk::to_decoding_key；Google JWKS 全是 RSA，
    // 从 n/e 组件直接构造验签密钥。
    let jsonwebtoken::jwk::AlgorithmParameters::RSA(rsa) = &jwk.algorithm else {
        return Err(ApiError::bad_request("invalid id token".into()));
    };
    let key = jsonwebtoken::DecodingKey::from_rsa_components(&rsa.n, &rsa.e)
        .map_err(|_| ApiError::bad_request("invalid id token".into()))?;
    let mut validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::RS256);
    validation.set_audience(&[&config.client_id]);
    validation.validate_exp = true;
    validation.leeway = 30;
    let claims = jsonwebtoken::decode::<GoogleIdClaims>(&req.id_token, &key, &validation)
        .map_err(|_| ApiError::bad_request("invalid id token".into()))?
        .claims;
    // iss 两种合法值：accounts.google.com / https://accounts.google.com
    let iss_ok = claims.iss == "accounts.google.com"
        || claims.iss == "https://accounts.google.com";
    if !iss_ok {
        return Err(ApiError::bad_request("invalid id token".into()));
    }

    let email = claims.email.ok_or_else(|| ApiError::bad_request("google email not reported".into()))?;
    // 设计约束：所有 provider 必须报告 verified email 才允许绑定（AUTH_V2.md §3）。
    // Google id_token 的 email_verified 由 Google 保证，与 userinfo 端点同源。
    if claims.email_verified != Some(true) {
        return Err(ApiError::bad_request("google email not verified".into()));
    }

    let raw = serde_json::json!({
        "sub": claims.sub,
        "name": claims.name,
        "picture": claims.picture,
        "email": email,
    });
    let profile = ExternalProfile {
        display_name: Some(claims.name.clone().unwrap_or_else(|| email.clone())),
        avatar_url: claims.picture.clone(),
        bio: None,
        website_url: None,
        raw: Some(raw),
    };

    let session = state
        .users
        .login_with_identity(
            "google",
            &claims.sub,
            Some(&email),
            Some(&profile),
            "oauth",
            &crate::routes::users::session_context(&headers, addr),
        )
        .await?;

    let auth = auth_response(
        &state.tokens,
        session.user,
        session.refresh_token,
        session.refresh_expires_at,
    )?;
    Ok(Json(auth))
}

#[derive(Deserialize)]
struct GoogleUser {
    /// Google 账号稳定 ID（OIDC sub），永不变化。
    sub: String,
    email: String,
    /// Google 报告的邮箱验证状态；未验证一律拒绝绑定。
    email_verified: bool,
    name: Option<String>,
    picture: Option<String>,
}

fn google_callback_url() -> String {
    let base = std::env::var("ROVORTEX_VERIFY_URL_BASE")
        .unwrap_or_else(|_| "http://localhost:8080".into());
    format!("{base}/api/auth/oauth/google/callback")
}

#[derive(Deserialize)]
struct GoogleTokenResponse {
    access_token: String,
}

async fn exchange_google_code(config: &GoogleOAuthConfig, code: &str) -> Result<String, ApiError> {
    let client = reqwest_client();
    let redirect_uri = google_callback_url();
    let params = [
        ("client_id", config.client_id.as_str()),
        ("client_secret", config.client_secret.as_str()),
        ("code", code),
        ("redirect_uri", redirect_uri.as_str()),
        ("grant_type", "authorization_code"),
    ];
    let resp = client
        .post(GOOGLE_TOKEN_URL)
        .form(&params)
        .send()
        .await
        .map_err(|e| ApiError::internal(format!("google token request failed: {e}")))?;
    if !resp.status().is_success() {
        return Err(ApiError::bad_request("oauth code invalid".into()));
    }
    let token: GoogleTokenResponse = resp
        .json()
        .await
        .map_err(|e| ApiError::internal(format!("google token parse failed: {e}")))?;
    Ok(token.access_token)
}

async fn fetch_google_user(access_token: &str) -> Result<GoogleUser, ApiError> {
    let client = reqwest_client();
    let resp = client
        .get(GOOGLE_USERINFO_URL)
        .header("Authorization", format!("Bearer {access_token}"))
        .send()
        .await
        .map_err(|e| ApiError::internal(format!("google userinfo request failed: {e}")))?;
    if !resp.status().is_success() {
        return Err(ApiError::bad_request("oauth token invalid".into()));
    }
    resp.json()
        .await
        .map_err(|e| ApiError::internal(format!("google user parse failed: {e}")))
}

use crate::error::ApiError;
use crate::routes::session::auth_response;
use crate::routes::users::AuthResponse;

// ---- Microsoft OAuth（OIDC，Azure AD v2.0 端点）----

/// Microsoft OAuth Client 凭据（组合根从环境变量注入）。
#[derive(Clone)]
pub struct MicrosoftOAuthConfig {
    pub client_id: String,
    pub client_secret: String,
}

/// tenant=common：个人 Microsoft 账号 + Azure AD 组织账号都可登录。
const MICROSOFT_AUTHORIZE_URL: &str =
    "https://login.microsoftonline.com/common/oauth2/v2.0/authorize";
const MICROSOFT_TOKEN_URL: &str = "https://login.microsoftonline.com/common/oauth2/v2.0/token";
const MICROSOFT_USERINFO_URL: &str = "https://graph.microsoft.com/oidc/userinfo";
const MICROSOFT_STATE_COOKIE: &str = "rovortex_oauth_state_microsoft";

/// GET /api/auth/oauth/microsoft —— 302 跳 Microsoft 授权页。
pub async fn microsoft_authorize(State(state): State<AppState>) -> Result<Response, ApiError> {
    let config = state.oauth_microsoft.as_ref().ok_or(ApiError::not_found())?;
    let oauth_state = new_oauth_state();

    // scope=openid email profile；response_mode=query（code 回在 query string）
    let redirect = format!(
        "{MICROSOFT_AUTHORIZE_URL}?client_id={}&redirect_uri={}&response_type=code&scope=openid%20email%20profile&response_mode=query&state={}",
        urlencode(&config.client_id),
        urlencode(&microsoft_callback_url()),
        urlencode(&oauth_state),
    );

    let mut response = Redirect::to(&redirect).into_response();
    let cookie = format!(
        "{MICROSOFT_STATE_COOKIE}={oauth_state}; Path=/; HttpOnly; SameSite=Lax; Max-Age={STATE_COOKIE_MAX_AGE_SECS}"
    );
    response.headers_mut().append(
        header::SET_COOKIE,
        header::HeaderValue::from_str(&cookie)
            .map_err(|_| ApiError::internal("bad cookie".into()))?,
    );
    Ok(response)
}

/// GET /api/auth/oauth/microsoft/callback?code=...&state=...
pub async fn microsoft_callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    axum::extract::Query(query): axum::extract::Query<MicrosoftCallbackQuery>,
) -> Result<Response, ApiError> {
    let config = state.oauth_microsoft.as_ref().ok_or(ApiError::not_found())?;

    if query.error.is_some() {
        return Err(ApiError::bad_request("oauth denied".into()));
    }

    let cookie_state = read_cookie(&headers, MICROSOFT_STATE_COOKIE)
        .ok_or(ApiError::bad_request("missing oauth state".into()))?;
    if !constant_time_eq(cookie_state.as_bytes(), query.state.as_bytes()) {
        return Err(ApiError::bad_request("oauth state mismatch".into()));
    }

    let access_token = exchange_microsoft_code(config, &query.code).await?;
    let ms_user = fetch_microsoft_user(&access_token).await?;

    // 设计约束：所有 provider 必须报告 verified email 才允许绑定（AUTH_V2.md §3）。
    if !ms_user.email_verified {
        return Err(ApiError::bad_request("microsoft email not verified".into()));
    }

    let raw = serde_json::json!({
        "sub": ms_user.sub,
        "name": ms_user.name,
        "picture": ms_user.picture,
        "email": ms_user.email,
    });
    let profile = ExternalProfile {
        display_name: Some(
            ms_user
                .name
                .clone()
                .unwrap_or_else(|| ms_user.email.clone()),
        ),
        avatar_url: ms_user.picture.clone(),
        bio: None,
        website_url: None,
        raw: Some(raw),
    };

    let session = state
        .users
        .login_with_identity(
            "microsoft",
            &ms_user.sub,
            Some(&ms_user.email),
            Some(&profile),
            "oauth",
            &crate::routes::users::session_context(&headers, addr),
        )
        .await?;

    let auth = auth_response(
        &state.tokens,
        session.user,
        session.refresh_token,
        session.refresh_expires_at,
    )?;
    Ok((StatusCode::OK, Json(auth)).into_response())
}

#[derive(Deserialize)]
pub struct MicrosoftCallbackQuery {
    pub code: String,
    pub state: String,
    pub error: Option<String>,
}

#[derive(Deserialize)]
struct MicrosoftTokenResponse {
    access_token: String,
}

#[derive(Deserialize)]
struct MicrosoftUser {
    /// Microsoft 账号稳定 ID（OIDC sub），永不变化。
    sub: String,
    email: String,
    /// v2.0 userinfo 报告的邮箱验证状态；未验证一律拒绝绑定。
    email_verified: bool,
    name: Option<String>,
    picture: Option<String>,
}

fn microsoft_callback_url() -> String {
    let base = std::env::var("ROVORTEX_VERIFY_URL_BASE")
        .unwrap_or_else(|_| "http://localhost:8080".into());
    format!("{base}/api/auth/oauth/microsoft/callback")
}

async fn exchange_microsoft_code(
    config: &MicrosoftOAuthConfig,
    code: &str,
) -> Result<String, ApiError> {
    let client = reqwest_client();
    let redirect_uri = microsoft_callback_url();
    let params = [
        ("client_id", config.client_id.as_str()),
        ("client_secret", config.client_secret.as_str()),
        ("code", code),
        ("redirect_uri", redirect_uri.as_str()),
        ("grant_type", "authorization_code"),
    ];
    let resp = client
        .post(MICROSOFT_TOKEN_URL)
        .form(&params)
        .send()
        .await
        .map_err(|e| ApiError::internal(format!("microsoft token request failed: {e}")))?;
    if !resp.status().is_success() {
        return Err(ApiError::bad_request("oauth code invalid".into()));
    }
    let token: MicrosoftTokenResponse = resp
        .json()
        .await
        .map_err(|e| ApiError::internal(format!("microsoft token parse failed: {e}")))?;
    Ok(token.access_token)
}

async fn fetch_microsoft_user(access_token: &str) -> Result<MicrosoftUser, ApiError> {
    let client = reqwest_client();
    let resp = client
        .get(MICROSOFT_USERINFO_URL)
        .header("Authorization", format!("Bearer {access_token}"))
        .send()
        .await
        .map_err(|e| ApiError::internal(format!("microsoft userinfo request failed: {e}")))?;
    if !resp.status().is_success() {
        return Err(ApiError::bad_request("oauth token invalid".into()));
    }
    resp.json()
        .await
        .map_err(|e| ApiError::internal(format!("microsoft user parse failed: {e}")))
}

// ---- Discord OAuth（OAuth2）----

/// Discord OAuth App 凭据（组合根从环境变量注入）。
#[derive(Clone)]
pub struct DiscordOAuthConfig {
    pub client_id: String,
    pub client_secret: String,
}

const DISCORD_AUTHORIZE_URL: &str = "https://discord.com/oauth2/authorize";
const DISCORD_TOKEN_URL: &str = "https://discord.com/api/oauth2/token";
const DISCORD_USER_URL: &str = "https://discord.com/api/users/@me";
const DISCORD_STATE_COOKIE: &str = "rovortex_oauth_state_discord";

/// GET /api/auth/oauth/discord —— 302 跳 Discord 授权页。
pub async fn discord_authorize(State(state): State<AppState>) -> Result<Response, ApiError> {
    let config = state.oauth_discord.as_ref().ok_or(ApiError::not_found())?;
    let oauth_state = new_oauth_state();

    // scope=identify email：identify 取用户资料，email 让 /users/@me 报告邮箱。
    // Discord 注册即验证邮箱，/users/@me 只返回已验证邮箱（未验证则无该字段）。
    let redirect = format!(
        "{DISCORD_AUTHORIZE_URL}?client_id={}&redirect_uri={}&response_type=code&scope=identify%20email&state={}",
        urlencode(&config.client_id),
        urlencode(&discord_callback_url()),
        urlencode(&oauth_state),
    );

    let mut response = Redirect::to(&redirect).into_response();
    let cookie = format!(
        "{DISCORD_STATE_COOKIE}={oauth_state}; Path=/; HttpOnly; SameSite=Lax; Max-Age={STATE_COOKIE_MAX_AGE_SECS}"
    );
    response.headers_mut().append(
        header::SET_COOKIE,
        header::HeaderValue::from_str(&cookie)
            .map_err(|_| ApiError::internal("bad cookie".into()))?,
    );
    Ok(response)
}

/// GET /api/auth/oauth/discord/callback?code=...&state=...
pub async fn discord_callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    axum::extract::Query(query): axum::extract::Query<DiscordCallbackQuery>,
) -> Result<Response, ApiError> {
    let config = state.oauth_discord.as_ref().ok_or(ApiError::not_found())?;

    if query.error.is_some() {
        return Err(ApiError::bad_request("oauth denied".into()));
    }

    let cookie_state = read_cookie(&headers, DISCORD_STATE_COOKIE)
        .ok_or(ApiError::bad_request("missing oauth state".into()))?;
    if !constant_time_eq(cookie_state.as_bytes(), query.state.as_bytes()) {
        return Err(ApiError::bad_request("oauth state mismatch".into()));
    }

    let access_token = exchange_discord_code(config, &query.code).await?;
    let discord_user = fetch_discord_user(&access_token).await?;

    // Discord 未验证邮箱时 /users/@me 不带 verified 字段且 email 可能为 null：
    // 设计约束要求 verified email 才允许绑定（AUTH_V2.md §3）。
    let Some(email) = discord_user.email else {
        return Err(ApiError::bad_request("discord email not available".into()));
    };
    if !discord_user.verified.unwrap_or(false) {
        return Err(ApiError::bad_request("discord email not verified".into()));
    }

    // Discord 头像 CDN：有 avatar 时拼 URL；无则用默认头像（按 user id 计算）。
    let avatar_url = match discord_user.avatar {
        Some(hash) => Some(format!(
            "https://cdn.discordapp.com/avatars/{}/{}.png",
            discord_user.id, hash
        )),
        None => Some(format!(
            "https://cdn.discordapp.com/embed/avatars/{}.png",
            (discord_user.id >> 22) % 6
        )),
    };
    let raw = serde_json::json!({
        "id": discord_user.id,
        "username": discord_user.username,
        "global_name": discord_user.global_name,
        "email": email,
    });
    let profile = ExternalProfile {
        display_name: Some(
            discord_user
                .global_name
                .clone()
                .unwrap_or_else(|| discord_user.username.clone()),
        ),
        avatar_url,
        bio: None,
        website_url: None,
        raw: Some(raw),
    };

    let session = state
        .users
        .login_with_identity(
            "discord",
            &discord_user.id.to_string(),
            Some(&email),
            Some(&profile),
            "oauth",
            &crate::routes::users::session_context(&headers, addr),
        )
        .await?;

    let auth = auth_response(
        &state.tokens,
        session.user,
        session.refresh_token,
        session.refresh_expires_at,
    )?;
    Ok((StatusCode::OK, Json(auth)).into_response())
}

#[derive(Deserialize)]
pub struct DiscordCallbackQuery {
    pub code: String,
    pub state: String,
    pub error: Option<String>,
}

#[derive(Deserialize)]
struct DiscordTokenResponse {
    access_token: String,
}

#[derive(Deserialize)]
struct DiscordUser {
    /// Discord 用户 ID（雪花，转字符串当 provider_uid）。
    id: i64,
    /// Discord 用户名（唯一，不区分大小写）。
    username: String,
    /// 全局显示名（2023 起，可为 null）。
    global_name: Option<String>,
    /// 头像 hash（null = 无自定义头像）。
    avatar: Option<String>,
    email: Option<String>,
    /// 邮箱验证状态（需要 email scope）。
    verified: Option<bool>,
}

fn discord_callback_url() -> String {
    let base = std::env::var("ROVORTEX_VERIFY_URL_BASE")
        .unwrap_or_else(|_| "http://localhost:8080".into());
    format!("{base}/api/auth/oauth/discord/callback")
}

async fn exchange_discord_code(
    config: &DiscordOAuthConfig,
    code: &str,
) -> Result<String, ApiError> {
    let client = reqwest_client();
    let redirect_uri = discord_callback_url();
    let params = [
        ("client_id", config.client_id.as_str()),
        ("client_secret", config.client_secret.as_str()),
        ("code", code),
        ("redirect_uri", redirect_uri.as_str()),
        ("grant_type", "authorization_code"),
    ];
    let resp = client
        .post(DISCORD_TOKEN_URL)
        .form(&params)
        .send()
        .await
        .map_err(|e| ApiError::internal(format!("discord token request failed: {e}")))?;
    if !resp.status().is_success() {
        return Err(ApiError::bad_request("oauth code invalid".into()));
    }
    let token: DiscordTokenResponse = resp
        .json()
        .await
        .map_err(|e| ApiError::internal(format!("discord token parse failed: {e}")))?;
    Ok(token.access_token)
}

async fn fetch_discord_user(access_token: &str) -> Result<DiscordUser, ApiError> {
    let client = reqwest_client();
    let resp = client
        .get(DISCORD_USER_URL)
        .header("Authorization", format!("Bearer {access_token}"))
        .send()
        .await
        .map_err(|e| ApiError::internal(format!("discord user request failed: {e}")))?;
    if !resp.status().is_success() {
        return Err(ApiError::bad_request("oauth token invalid".into()));
    }
    resp.json()
        .await
        .map_err(|e| ApiError::internal(format!("discord user parse failed: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AppState;

    fn stub_state() -> AppState {
        // /ready 单测的同款构造：全 NullRepo，不触 DB，oauth 配置全 None
        AppState::for_guard_test_stub_users()
    }

    #[tokio::test]
    async fn microsoft_authorize_returns_404_when_unconfigured() {
        let state = stub_state();
        let err = microsoft_authorize(State(state)).await.unwrap_err();
        let resp = err.into_response();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn discord_authorize_returns_404_when_unconfigured() {
        let state = stub_state();
        let err = discord_authorize(State(state)).await.unwrap_err();
        let resp = err.into_response();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn microsoft_authorize_redirects_with_state_cookie() {
        let mut state = stub_state();
        state.oauth_microsoft = Some(MicrosoftOAuthConfig {
            client_id: "test-client-id".into(),
            client_secret: "test-secret".into(),
        });
        let resp = microsoft_authorize(State(state)).await.unwrap();
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        let location = resp
            .headers()
            .get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(location.starts_with(MICROSOFT_AUTHORIZE_URL));
        assert!(location.contains("scope=openid"));
        assert!(location.contains("response_mode=query"));
        let set_cookie = resp
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(set_cookie.starts_with(MICROSOFT_STATE_COOKIE));
        assert!(set_cookie.contains("HttpOnly"));
        assert!(set_cookie.contains("SameSite=Lax"));
    }

    #[tokio::test]
    async fn discord_authorize_redirects_with_state_cookie() {
        let mut state = stub_state();
        state.oauth_discord = Some(DiscordOAuthConfig {
            client_id: "test-client-id".into(),
            client_secret: "test-secret".into(),
        });
        let resp = discord_authorize(State(state)).await.unwrap();
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        let location = resp
            .headers()
            .get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(location.starts_with(DISCORD_AUTHORIZE_URL));
        assert!(location.contains("scope=identify"));
        assert!(location.contains("email"));
        let set_cookie = resp
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(set_cookie.starts_with(DISCORD_STATE_COOKIE));
    }
}
