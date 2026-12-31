//! 管理端服务配置（.env）查看与编辑。
//!
//! 容器把宿主机 `/srv/rovortex` 以 rw 挂到 `/app/config`（docker-compose.yml），
//! `.env` 即 `/app/config/.env`。GET 解析展示，PUT 整体写回 + 写审计。
//! 生效仍需重启容器：重启接口写 marker 文件，由宿主机 systemd path unit
//! 执行实际重启（无 docker.sock，issue #18）。
//!
//! 安全边界：仅 require_admin 可达；secret 值 GET 时脱敏，
//! PUT 时「仍为脱敏占位符」的 secret 字段保留原值不覆盖。

use std::collections::BTreeMap;
use std::path::PathBuf;

use axum::Json;
use axum::extract::State;
use serde::{Deserialize, Serialize};

use crate::error::ApiError;
use crate::routes::auth::AdminUser;
use crate::state::AppState;
use rovortex_common::{AuditAction, NewAuditLog};

/// 宿主机 .env 在容器内的挂载路径。
const ENV_FILE: &str = "/app/config/.env";
/// compose 里 ${VAR} 引用、但只该由宿主层掌握的键：不展示也不可改。
const HIDDEN_KEYS: &[&str] = &["DB_PASSWORD"];

/// GET 时脱敏的 secret 键：值替换为占位符。
const SECRET_KEYS: &[&str] = &[
    "ROVORTEX_JWT_SECRET",
    "RESEND_API_KEY",
    "OAUTH_GITHUB_CLIENT_SECRET",
    "OAUTH_GOOGLE_CLIENT_SECRET",
    "OAUTH_MICROSOFT_CLIENT_SECRET",
    "OAUTH_DISCORD_CLIENT_SECRET",
];
/// 脱敏占位符；PUT 回传该值 = 用户没改，保留磁盘原值。
pub const REDACTED: &str = "••••••••（未修改）";

/// 已知配置键的说明（前端展示用）；未知键仍展示但说明为空。
pub const KEY_DOCS: &[(&str, &str)] = &[
    (
        "ROVORTEX_JWT_SECRET",
        "JWT HS256 签名密钥。改了所有已登录 token 立即失效",
    ),
    ("RESEND_API_KEY", "Resend 发信 API key（re_ 开头）"),
    ("ROVORTEX_MAIL_FROM", "发件人地址，如 noreply@lokahe.top"),
    ("ROVORTEX_VERIFY_URL_BASE", "验证邮件确认链接前缀"),
    ("OAUTH_GITHUB_CLIENT_ID", "GitHub OAuth App Client ID"),
    (
        "OAUTH_GITHUB_CLIENT_SECRET",
        "GitHub OAuth App Client Secret",
    ),
    ("OAUTH_GOOGLE_CLIENT_ID", "Google OAuth Client ID"),
    ("OAUTH_GOOGLE_CLIENT_SECRET", "Google OAuth Client Secret"),
    (
        "OAUTH_MICROSOFT_CLIENT_ID",
        "Microsoft OAuth Client ID（Azure 应用）",
    ),
    (
        "OAUTH_MICROSOFT_CLIENT_SECRET",
        "Microsoft OAuth Client Secret",
    ),
    ("OAUTH_DISCORD_CLIENT_ID", "Discord OAuth Client ID"),
    ("OAUTH_DISCORD_CLIENT_SECRET", "Discord OAuth Client Secret"),
    (
        "ROVORTEX_ADMIN_EMAILS",
        "管理员邮箱名单（逗号分隔；启动时提升 is_admin）",
    ),
    (
        "ROVORTEX_CORS_ORIGINS",
        "跨域允许来源（逗号分隔；空 = 拒绝所有跨域）",
    ),
    ("ROVORTEX_LOGIN_MAX_FAILURES", "登录失败锁定阈值（次）"),
    ("ROVORTEX_LOGIN_LOCK_WINDOW_SECS", "登录锁定时长（秒）"),
    ("ROVORTEX_MAIL_MIN_INTERVAL_SECS", "同类邮件最小间隔（秒）"),
    ("ROVORTEX_MAIL_HOURLY_LIMIT", "每小时邮件上限（封）"),
    ("ROVORTEX_MAIL_HOURLY_WINDOW_SECS", "每小时限额窗口（秒）"),
    ("ROVORTEX_LOG_BUFFER_CAPACITY", "内存日志环形缓冲条数"),
    ("ROVORTEX_REFRESH_TTL_DAYS", "refresh token 有效期（天）"),
    (
        "ROVORTEX_EMAIL_VERIFICATION_TTL_MINS",
        "验证链接/验证码有效期（分钟）",
    ),
    ("ROVORTEX_DELETION_GRACE_DAYS", "注销冷静期（天）"),
    ("ROVORTEX_PASSWORD_MIN_LENGTH", "密码最小长度"),
    ("ROVORTEX_PASSWORD_MAX_LENGTH", "密码最大长度"),
    ("EMAIL_CHANNEL_CODE", "验证邮件含验证码：1 开 0 关"),
    ("EMAIL_CHANNEL_PC_LINK", "验证邮件含网页链接：1 开 0 关"),
    ("EMAIL_CHANNEL_APP_LINK", "验证邮件含 App 深链：1 开 0 关"),
    ("EMAIL_APP_LINK_SCHEME", "App 深链 scheme（如 rovortex）"),
    (
        "EMAIL_APP_LINK_PACKAGE",
        "App 包名（intent:// 唤起用，如 com.lokahe.androidmvvm）",
    ),
];

/// 配置分组：key → (组名, 组内排序)。前端按此渲染分组 Tabs；
/// 未列出的键归入「其他」。顺序即展示顺序。
pub const KEY_GROUPS: &[(&str, &str)] = &[
    // ── 安全凭据 ──
    ("ROVORTEX_JWT_SECRET", "安全凭据"),
    ("RESEND_API_KEY", "安全凭据"),
    ("OAUTH_GITHUB_CLIENT_SECRET", "安全凭据"),
    ("OAUTH_GOOGLE_CLIENT_SECRET", "安全凭据"),
    ("OAUTH_MICROSOFT_CLIENT_SECRET", "安全凭据"),
    ("OAUTH_DISCORD_CLIENT_SECRET", "安全凭据"),
    // ── 邮件 ──
    ("ROVORTEX_MAIL_FROM", "邮件"),
    ("ROVORTEX_VERIFY_URL_BASE", "邮件"),
    ("EMAIL_CHANNEL_CODE", "邮件"),
    ("EMAIL_CHANNEL_PC_LINK", "邮件"),
    ("EMAIL_CHANNEL_APP_LINK", "邮件"),
    ("EMAIL_APP_LINK_SCHEME", "邮件"),
    ("EMAIL_APP_LINK_PACKAGE", "邮件"),
    ("ROVORTEX_MAIL_MIN_INTERVAL_SECS", "邮件"),
    ("ROVORTEX_MAIL_HOURLY_LIMIT", "邮件"),
    ("ROVORTEX_MAIL_HOURLY_WINDOW_SECS", "邮件"),
    // ── OAuth 登录 ──
    ("OAUTH_GITHUB_CLIENT_ID", "OAuth 登录"),
    ("OAUTH_GOOGLE_CLIENT_ID", "OAuth 登录"),
    ("OAUTH_MICROSOFT_CLIENT_ID", "OAuth 登录"),
    ("OAUTH_DISCORD_CLIENT_ID", "OAuth 登录"),
    // ── 会话与账号 ──
    ("ROVORTEX_REFRESH_TTL_DAYS", "会话与账号"),
    ("ROVORTEX_EMAIL_VERIFICATION_TTL_MINS", "会话与账号"),
    ("ROVORTEX_DELETION_GRACE_DAYS", "会话与账号"),
    ("ROVORTEX_PASSWORD_MIN_LENGTH", "会话与账号"),
    ("ROVORTEX_PASSWORD_MAX_LENGTH", "会话与账号"),
    ("ROVORTEX_ADMIN_EMAILS", "会话与账号"),
    // ── 安全与限流 ──
    ("ROVORTEX_LOGIN_MAX_FAILURES", "安全与限流"),
    ("ROVORTEX_LOGIN_LOCK_WINDOW_SECS", "安全与限流"),
    ("ROVORTEX_CORS_ORIGINS", "安全与限流"),
    // ── 运行参数 ──
    ("ROVORTEX_LOG_BUFFER_CAPACITY", "运行参数"),
];

#[derive(Debug, Serialize)]
pub struct ConfigEntry {
    pub key: String,
    /// 脱敏后的值；secret 键为占位符。
    pub value: String,
    /// 是否 secret（脱敏展示）。
    pub secret: bool,
    pub doc: String,
    /// 该键是否被 compose 透传给容器（没透传的改了也不生效）。
    pub wired: bool,
    /// 分组名（KEY_GROUPS 未列出的键 = "其他"）。
    pub group: String,
}

#[derive(Debug, Serialize)]
pub struct ConfigResponse {
    /// .env 文件里实际有的键（K-V，脱敏后）。
    pub entries: Vec<ConfigEntry>,
    /// 容器已知的全部可透传键（含 .env 里还没配的），前端补全输入建议。
    pub available_keys: Vec<String>,
    /// .env 文件最后修改时间（RFC3339）。
    pub modified_at: Option<String>,
}

/// compose 透传给容器的键（与 docker-compose.yml environment 对齐）。
const WIRED_KEYS: &[&str] = &[
    "ROVORTEX_JWT_SECRET",
    "RESEND_API_KEY",
    "ROVORTEX_MAIL_FROM",
    "ROVORTEX_VERIFY_URL_BASE",
    "OAUTH_GITHUB_CLIENT_ID",
    "OAUTH_GITHUB_CLIENT_SECRET",
    "OAUTH_GOOGLE_CLIENT_ID",
    "OAUTH_GOOGLE_CLIENT_SECRET",
    "OAUTH_MICROSOFT_CLIENT_ID",
    "OAUTH_MICROSOFT_CLIENT_SECRET",
    "OAUTH_DISCORD_CLIENT_ID",
    "OAUTH_DISCORD_CLIENT_SECRET",
    "ROVORTEX_ADMIN_EMAILS",
    "ROVORTEX_CORS_ORIGINS",
    "ROVORTEX_LOGIN_MAX_FAILURES",
    "ROVORTEX_LOGIN_LOCK_WINDOW_SECS",
    "ROVORTEX_MAIL_MIN_INTERVAL_SECS",
    "ROVORTEX_MAIL_HOURLY_LIMIT",
    "ROVORTEX_MAIL_HOURLY_WINDOW_SECS",
    "ROVORTEX_LOG_BUFFER_CAPACITY",
    "ROVORTEX_REFRESH_TTL_DAYS",
    "ROVORTEX_EMAIL_VERIFICATION_TTL_MINS",
    "ROVORTEX_DELETION_GRACE_DAYS",
    "ROVORTEX_PASSWORD_MIN_LENGTH",
    "ROVORTEX_PASSWORD_MAX_LENGTH",
    "EMAIL_CHANNEL_CODE",
    "EMAIL_CHANNEL_PC_LINK",
    "EMAIL_CHANNEL_APP_LINK",
    "EMAIL_APP_LINK_SCHEME",
    "EMAIL_APP_LINK_PACKAGE",
];

/// .env 在容器内的挂载路径；本地测试可用 ROVORTEX_ENV_FILE 覆盖。
fn env_path() -> PathBuf {
    std::env::var("ROVORTEX_ENV_FILE")
        .unwrap_or_else(|_| ENV_FILE.to_string())
        .into()
}

/// 解析 .env 文本为有序 K-V（保留重复键的最后值；行注释跳过）。
/// 返回 (键值对, 原始行结构)，写回时按键重排，注释不保留（配置页管理一切）。
fn parse_env(text: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        map.insert(k.trim().to_string(), v.trim().to_string());
    }
    map
}

fn render_env(map: &BTreeMap<String, String>) -> String {
    let mut out = String::from("# rovortex 服务配置（admin 配置页维护；改完需重启容器生效）\n\n");
    for (k, v) in map {
        out.push_str(&format!("{k}={v}\n"));
    }
    out
}

fn group_of(key: &str) -> String {
    KEY_GROUPS
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, g)| g.to_string())
        .unwrap_or_else(|| "其他".to_string())
}

/// GET /api/admin/config —— 读取 .env（secret 脱敏）。
pub async fn get_config(
    State(_state): State<AppState>,
    _admin: AdminUser,
) -> Result<Json<ConfigResponse>, ApiError> {
    let path = env_path();
    let text = std::fs::read_to_string(&path)
        .map_err(|e| ApiError::internal(format!("cannot read {ENV_FILE}: {e}")))?;
    let modified_at = std::fs::metadata(&path)
        .and_then(|m| m.modified())
        .ok()
        .map(|t| {
            let dt: chrono::DateTime<chrono::Utc> = t.into();
            dt.to_rfc3339()
        });

    let map = parse_env(&text);
    let mut entries = Vec::new();
    for (k, v) in &map {
        if HIDDEN_KEYS.contains(&k.as_str()) {
            continue;
        }
        let secret = SECRET_KEYS.contains(&k.as_str());
        let shown = if secret {
            REDACTED.to_string()
        } else {
            v.clone()
        };
        let doc = KEY_DOCS
            .iter()
            .find(|(dk, _)| *dk == k)
            .map(|(_, d)| d.to_string())
            .unwrap_or_default();
        entries.push(ConfigEntry {
            key: k.clone(),
            value: shown,
            secret,
            doc,
            wired: WIRED_KEYS.contains(&k.as_str()),
            group: group_of(k),
        });
    }
    // KEY_DOCS 里已透传但 .env 未配置的键：提示可添加。
    for (k, d) in KEY_DOCS {
        if map.contains_key(*k) || HIDDEN_KEYS.contains(k) {
            continue;
        }
        if WIRED_KEYS.contains(k) || k.starts_with("EMAIL_") || k.starts_with("ROVORTEX_") {
            entries.push(ConfigEntry {
                key: k.to_string(),
                value: String::new(),
                secret: SECRET_KEYS.contains(k),
                doc: d.to_string(),
                wired: WIRED_KEYS.contains(k),
                group: group_of(k),
            });
        }
    }

    let available_keys = KEY_DOCS.iter().map(|(k, _)| k.to_string()).collect();
    Ok(Json(ConfigResponse {
        entries,
        available_keys,
        modified_at,
    }))
}

#[derive(Debug, Deserialize)]
pub struct UpdateConfigRequest {
    /// key → 新值（secret 键传占位符 = 保留原值）。
    pub values: BTreeMap<String, String>,
}

/// 校验单条值的合法性（只挡格式明显错的，不做语义校验）。
fn validate_value(key: &str, value: &str) -> Result<(), ApiError> {
    if key.is_empty()
        || !key
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
    {
        return Err(ApiError::bad_request(format!("invalid key: {key}")));
    }
    if value.contains('\n') || value.contains('\r') {
        return Err(ApiError::bad_request(format!("{key}: 值不能包含换行")));
    }
    // 数字型键必须是正整数。
    if key.starts_with("ROVORTEX_")
        && (key.contains("SECS")
            || key.contains("DAYS")
            || key.contains("MINS")
            || key.ends_with("_LENGTH")
            || key.ends_with("_LIMIT")
            || key.ends_with("_FAILURES")
            || key.ends_with("_CAPACITY"))
    {
        if value.parse::<u64>().is_err() {
            return Err(ApiError::bad_request(format!("{key}: 需要正整数")));
        }
    }
    if key == "EMAIL_CHANNEL_CODE"
        || key == "EMAIL_CHANNEL_PC_LINK"
        || key == "EMAIL_CHANNEL_APP_LINK"
    {
        if value != "0" && value != "1" {
            return Err(ApiError::bad_request(format!("{key}: 只能是 0 或 1")));
        }
    }
    Ok(())
}

/// PUT /api/admin/config —— 整体写回 .env + 审计。不重启；重启走 POST /restart。
pub async fn update_config(
    State(state): State<AppState>,
    admin: AdminUser,
    Json(req): Json<UpdateConfigRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let path = env_path();
    let old_text = std::fs::read_to_string(&path)
        .map_err(|e| ApiError::internal(format!("cannot read {ENV_FILE}: {e}")))?;
    let old_map = parse_env(&old_text);
    let mut map = old_map.clone();

    for (k, v) in &req.values {
        if HIDDEN_KEYS.contains(&k.as_str()) {
            return Err(ApiError::bad_request(format!("{k} 不可通过配置页修改")));
        }
        validate_value(k, v)?;
        if SECRET_KEYS.contains(&k.as_str()) && v == REDACTED {
            continue; // 占位符 = 未修改，保留磁盘值
        }
        map.insert(k.clone(), v.clone());
    }

    let new_text = render_env(&map);
    std::fs::write(&path, new_text)
        .map_err(|e| ApiError::internal(format!("cannot write {ENV_FILE}: {e}")))?;

    // 审计：变更的键名（secret 值不落审计）。与写盘前的旧值对比。
    let changed: Vec<String> = req
        .values
        .iter()
        .filter(|(k, v)| {
            !(SECRET_KEYS.contains(&k.as_str()) && v.as_str() == REDACTED)
                && old_map.get(*k).map(|old| old != *v).unwrap_or(true)
        })
        .map(|(k, _)| k.clone())
        .collect();
    let changed_keys = changed.join(",");
    let _ = state
        .audit
        .append(NewAuditLog {
            user_id: Some(admin.user_id),
            action: AuditAction::AdminConfigUpdate,
            detail: format!("keys={changed_keys}"),
            client_ip: String::new(),
        })
        .await;

    Ok(Json(serde_json::json!({ "updated": changed.len() })))
}

#[derive(Debug, Serialize)]
pub struct RestartResponse {
    pub restarted: bool,
}

/// 重启请求 marker 文件（写在 /app/config 即挂载目录内，宿主机侧 systemd
/// path unit 监听到出现后执行 `docker compose up -d rovortex` 并删除该文件）。
/// 宿主机侧没装 path unit 时文件无人消费，API 轮询超时返回错误——静默失败显性化。
const RESTART_MARKER: &str = ".restart-request";
/// 消费确认轮询：间隔与总时长。
const RESTART_POLL_INTERVAL_SECS: u64 = 1;
const RESTART_POLL_MAX_SECS: u64 = 10;

/// POST /api/admin/config/restart —— 请求重启自身容器（无 docker.sock，issue #18）。
/// 只写 marker 文件，真正的重启由宿主机 systemd path unit 完成。
/// 自身重启 = 请求方连接会断，前端要按「请求发出即成功」处理。
pub async fn restart_container(
    State(_state): State<AppState>,
    _admin: AdminUser,
) -> Result<Json<RestartResponse>, ApiError> {
    let marker = env_path().join(RESTART_MARKER);
    // 阻塞 IO 扔 blocking 线程（含消费确认轮询）
    let restart = tokio::task::spawn_blocking(move || request_restart_via_marker(&marker))
        .await
        .map_err(|e| ApiError::internal(format!("restart task failed: {e}")))?;
    restart.map(|_| Json(RestartResponse { restarted: true }))
}

/// 写 marker 文件并等待宿主机消费（文件消失 = path unit 已接手重启）。
/// 纯文件 IO，跨平台（生产 Linux 容器 + 本地 Windows 测试）。
fn request_restart_via_marker(marker: &std::path::Path) -> Result<(), ApiError> {
    std::fs::write(marker, b"restart\n")
        .map_err(|e| ApiError::internal(format!("cannot write {RESTART_MARKER}: {e}")))?;
    // 消费确认：轮询文件消失。若 10s 内没被删，说明宿主机没装 path unit，
    // 报错而不是假装成功。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(RESTART_POLL_MAX_SECS);
    while std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_secs(RESTART_POLL_INTERVAL_SECS));
        if !marker.exists() {
            return Ok(());
        }
    }
    let _ = std::fs::remove_file(marker);
    Err(ApiError::internal(format!(
        "{RESTART_MARKER} not consumed within {RESTART_POLL_MAX_SECS}s \
         — host systemd path unit missing? (deploy/rovortex-restart.path)"
    )))
}

#[cfg(test)]
mod restart_marker_tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn writes_marker_file() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join(RESTART_MARKER);
        // 模拟 path unit 已接手：写盘后立刻在另一线程删掉文件
        let consumer = marker.clone();
        let deleter = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            std::fs::remove_file(&consumer).unwrap();
        });
        let result = request_restart_via_marker(&marker);
        deleter.join().unwrap();
        assert!(result.is_ok(), "marker consumed in time → Ok");
        assert!(!marker.exists());
    }

    #[test]
    fn times_out_when_marker_not_consumed() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join(RESTART_MARKER);
        let result = request_restart_via_marker(&marker);
        // 超时路径会清掉 marker（不留垃圾文件），并报「宿主机没装 path unit」
        assert!(result.is_err());
        let msg = format!("{:?}", result.unwrap_err());
        assert!(msg.contains("not consumed"), "unexpected: {msg}");
        assert!(msg.contains("rovortex-restart.path"), "unexpected: {msg}");
        assert!(!marker.exists(), "timeout path must clean up marker");
    }

    #[test]
    fn write_failure_is_reported() {
        // 不可写的位置：一个不存在的目录
        let marker = std::path::Path::new("/nonexistent-dir-rovortex/.restart-request");
        let result = request_restart_via_marker(marker);
        assert!(result.is_err());
        let msg = format!("{:?}", result.unwrap_err());
        assert!(msg.contains("cannot write"), "unexpected: {msg}");
    }
}
