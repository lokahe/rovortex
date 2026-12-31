//! 全部环境变量配置的唯一读取点（组合根用）。
//!
//! 约定：
//! - 每个参数一段：变量名、默认值、解析失败静默回退默认（除密码上下限颠倒 fail fast）
//! - 各业务模块只持有值（config struct），不做环境读取，测试显式传值保持确定性
//! - 重启读取（进程启动时一次），不做热加载

use std::time::Duration;

use rovortex_users::UserServiceConfig;

use crate::mail_rate_limit::MailRateLimitConfig;
use crate::rate_limit::LoginGuardConfig;

// ---- 默认值（与各模块语义绑定，集中列出便于审阅）----

pub const DEFAULT_LOGIN_MAX_FAILURES: u32 = 9;
pub const DEFAULT_LOGIN_LOCK_WINDOW: Duration = Duration::from_secs(15 * 60);
pub const DEFAULT_MAIL_MIN_INTERVAL: Duration = Duration::from_secs(60);
pub const DEFAULT_MAIL_HOURLY_LIMIT: usize = 5;
pub const DEFAULT_MAIL_HOURLY_WINDOW: Duration = Duration::from_secs(3600);
pub const DEFAULT_POST_MIN_INTERVAL: Duration = Duration::from_secs(30);
pub const DEFAULT_POST_HOURLY_LIMIT: usize = 10;
pub const DEFAULT_REPLY_MIN_INTERVAL: Duration = Duration::from_secs(5);
pub const DEFAULT_REPLY_HOURLY_LIMIT: usize = 60;
pub const DEFAULT_LOG_BUFFER_CAPACITY: usize = 1000;
pub const DEFAULT_REFRESH_TTL_DAYS: i64 = 30;
pub const DEFAULT_EMAIL_VERIFICATION_TTL_MINS: i64 = 5;
pub const DEFAULT_DELETION_GRACE_DAYS: i64 = 30;
pub const DEFAULT_PASSWORD_MIN_LENGTH: usize = 8;
pub const DEFAULT_PASSWORD_MAX_LENGTH: usize = 128;

/// 解析单个环境变量为可解析类型；未配置或非法返回 None（调用方回退默认）。
fn env_parse<T: std::str::FromStr>(key: &str) -> Option<T> {
    std::env::var(key).ok().and_then(|v| v.parse().ok())
}

pub fn login_guard_config() -> LoginGuardConfig {
    LoginGuardConfig {
        max_failures: env_parse("ROVORTEX_LOGIN_MAX_FAILURES")
            .filter(|&n| n > 0)
            .unwrap_or(DEFAULT_LOGIN_MAX_FAILURES),
        lock_window: env_parse::<u64>("ROVORTEX_LOGIN_LOCK_WINDOW_SECS")
            .map(Duration::from_secs)
            .filter(|d| !d.is_zero())
            .unwrap_or(DEFAULT_LOGIN_LOCK_WINDOW),
    }
}

pub fn mail_rate_limit_config() -> MailRateLimitConfig {
    MailRateLimitConfig {
        min_interval: env_parse::<u64>("ROVORTEX_MAIL_MIN_INTERVAL_SECS")
            .map(Duration::from_secs)
            .unwrap_or(DEFAULT_MAIL_MIN_INTERVAL),
        hourly_limit: env_parse("ROVORTEX_MAIL_HOURLY_LIMIT")
            .filter(|&n| n > 0)
            .unwrap_or(DEFAULT_MAIL_HOURLY_LIMIT),
        hourly_window: env_parse::<u64>("ROVORTEX_MAIL_HOURLY_WINDOW_SECS")
            .map(Duration::from_secs)
            .unwrap_or(DEFAULT_MAIL_HOURLY_WINDOW),
    }
}

/// 社区发帖/回帖限流（与 mail 同构：min_interval + 滑窗每小时上限）。
pub fn community_config() -> rovortex_community::CommunityConfig {
    let rate = |prefix: &str, default_min: Duration, default_hourly: usize| {
        rovortex_common::RateLimitConfig {
            min_interval: env_parse::<u64>(&format!("{prefix}_MIN_INTERVAL_SECS"))
                .map(Duration::from_secs)
                .unwrap_or(default_min),
            hourly_limit: env_parse(&format!("{prefix}_HOURLY_LIMIT"))
                .filter(|&n| n > 0)
                .unwrap_or(default_hourly),
            hourly_window: env_parse::<u64>(&format!("{prefix}_HOURLY_WINDOW_SECS"))
                .map(Duration::from_secs)
                .unwrap_or(Duration::from_secs(3600)),
        }
    };
    rovortex_community::CommunityConfig {
        post_limit: rate("ROVORTEX_POST", DEFAULT_POST_MIN_INTERVAL, DEFAULT_POST_HOURLY_LIMIT),
        reply_limit: rate("ROVORTEX_REPLY", DEFAULT_REPLY_MIN_INTERVAL, DEFAULT_REPLY_HOURLY_LIMIT),
    }
}

pub fn log_buffer_capacity() -> usize {
    env_parse("ROVORTEX_LOG_BUFFER_CAPACITY")
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_LOG_BUFFER_CAPACITY)
}

pub fn users_service_config() -> UserServiceConfig {
    let cfg = UserServiceConfig {
        refresh_ttl_days: env_parse("ROVORTEX_REFRESH_TTL_DAYS")
            .filter(|&n| n > 0)
            .unwrap_or(DEFAULT_REFRESH_TTL_DAYS),
        email_verification_ttl_mins: env_parse("ROVORTEX_EMAIL_VERIFICATION_TTL_MINS")
            .filter(|&n| n > 0)
            .unwrap_or(DEFAULT_EMAIL_VERIFICATION_TTL_MINS),
        deletion_grace_days: env_parse("ROVORTEX_DELETION_GRACE_DAYS")
            .filter(|&n| n > 0)
            .unwrap_or(DEFAULT_DELETION_GRACE_DAYS),
        password_min_length: env_parse("ROVORTEX_PASSWORD_MIN_LENGTH")
            .filter(|&n| n > 0)
            .unwrap_or(DEFAULT_PASSWORD_MIN_LENGTH),
        password_max_length: env_parse("ROVORTEX_PASSWORD_MAX_LENGTH")
            .filter(|&n| n > 0)
            .unwrap_or(DEFAULT_PASSWORD_MAX_LENGTH),
        email_channels: email_channels_config(),
    };
    if cfg.password_min_length > cfg.password_max_length {
        // 上下限配置颠倒时快速失败，避免带病启动。
        panic!("ROVORTEX_PASSWORD_MIN_LENGTH must be <= ROVORTEX_PASSWORD_MAX_LENGTH");
    }
    cfg
}

/// 验证邮件通道开关：`0`/`1`（其余值视为非法回退默认）。
/// dp 段额外要求 EMAIL_APP_LINK_SCHEME 非空，否则即使开关=1 也不渲染。
fn email_channels_config() -> rovortex_users::EmailChannels {
    use rovortex_users::EmailChannels;
    let default = EmailChannels::default();
    let flag = |key: &str, fallback: bool| -> bool {
        std::env::var(key)
            .ok()
            .and_then(|v| v.trim().parse::<u8>().ok())
            .map(|n| n != 0)
            .unwrap_or(fallback)
    };
    let code = flag("EMAIL_CHANNEL_CODE", default.code);
    let pc_link = flag("EMAIL_CHANNEL_PC_LINK", default.pc_link);
    let app_link = flag("EMAIL_CHANNEL_APP_LINK", default.app_link);
    let app_link_scheme = std::env::var("EMAIL_APP_LINK_SCHEME")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let app_link_package = std::env::var("EMAIL_APP_LINK_PACKAGE")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    // 全关兜底：邮件不能是空壳，至少保留验证码。
    let (code, pc_link) = if !code && !pc_link && !app_link {
        (true, pc_link)
    } else {
        (code, pc_link)
    };
    EmailChannels {
        code,
        pc_link,
        app_link,
        app_link_scheme,
        app_link_package,
    }
}

// ---- JWT 签名密钥校验（issue #17）----
// HS256 的信任边界完全押在密钥随机性上：弱密钥 = 攻击者拿一个真 token 即可
// 离线穷举出密钥并伪造任意用户身份。所以启动时 fail-fast，绝不带病上线。

/// HS256 要求的最小密钥长度（字符）：≥32 ≈ 256 位熵下限。
const JWT_SECRET_MIN_LEN: usize = 32;

/// 已知占位/示例值黑名单（小写**包含**匹配）。命中即拒绝——照抄示例上线是
/// 最常见事故，占位值加个随机后缀也应该拒。词表刻意收窄为明确的占位短语，
/// 避免误杀恰好含 "secret"/"test" 等常见词的真实随机密钥。
const JWT_SECRET_PLACEHOLDER_PHRASES: &[&str] = &[
    "change-me",
    "changeme",
    "change_me",
    "your-secret",
    "your_secret",
    "your-jwt-secret",
    "placeholder",
    "todo-change",
];

/// 校验 JWT 密钥强度。Err 信息只描述失败原因与生成指引，**不回显实际值**
/// （panic 消息会进容器日志，密钥不能泄漏在那里）。
pub fn validate_jwt_secret(raw: Option<&str>) -> Result<String, String> {
    let Some(value) = raw else {
        return Err("ROVORTEX_JWT_SECRET is not set. Generate one with: openssl rand -base64 48".into());
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        // compose 的 ${VAR:-} 会把空串注入环境——这是空值进生产的现实路径。
        return Err("ROVORTEX_JWT_SECRET is empty. Generate one with: openssl rand -base64 48".into());
    }
    let lowered = trimmed.to_lowercase();
    if JWT_SECRET_PLACEHOLDER_PHRASES.iter().any(|p| lowered.contains(p)) {
        return Err("ROVORTEX_JWT_SECRET looks like a placeholder/example value. Generate a random one with: openssl rand -base64 48".into());
    }
    if trimmed.chars().count() < JWT_SECRET_MIN_LEN {
        return Err(format!(
            "ROVORTEX_JWT_SECRET is too short (min {JWT_SECRET_MIN_LEN} characters for HS256). Generate one with: openssl rand -base64 48"
        ));
    }
    Ok(trimmed.to_string())
}

/// 从环境读取并校验 JWT 密钥（组合根启动路径）。校验失败 panic 拒绝启动。
pub fn jwt_secret_from_env() -> String {
    match validate_jwt_secret(std::env::var("ROVORTEX_JWT_SECRET").ok().as_deref()) {
        Ok(s) => s,
        Err(msg) => panic!("{msg}"),
    }
}

#[cfg(test)]
mod jwt_secret_tests {
    use super::*;

    #[test]
    fn rejects_missing_value() {
        assert!(validate_jwt_secret(None).is_err());
    }

    #[test]
    fn rejects_empty_and_whitespace() {
        assert!(validate_jwt_secret(Some("")).is_err());
        assert!(validate_jwt_secret(Some("   ")).is_err());
    }

    #[test]
    fn rejects_known_placeholders() {
        for p in [
            "change-me-to-a-long-random-secret",
            "Change-Me-Please-0123456789-abcdefghijklmnop",
            "your_secret_here_0123456789_abcdefghijklmnop",
        ] {
            assert!(
                validate_jwt_secret(Some(p)).is_err(),
                "placeholder (with or without suffix) must be rejected: {p}"
            );
        }
    }

    #[test]
    fn accepts_strong_random_secret() {
        // openssl rand -base64 48 产出的形态：48 字符随机。
        let ok = "xK9mP2vQ7wL4nR8tY6uJ3hF5dS0aZ1cE9bV7gN4mQ2wL8rT5u";
        assert_eq!(validate_jwt_secret(Some(ok)).unwrap(), ok);
        // 带首尾空白的等价输入被 trim。
        assert_eq!(validate_jwt_secret(Some("  xK9mP2vQ7wL4nR8tY6uJ3hF5dS0aZ1cE9bV7gN4mQ2wL8rT5u  ")).unwrap(), ok);
        // 恰好 32 字符：下限通过。
        let exactly_min = "a".repeat(32);
        assert!(validate_jwt_secret(Some(&exactly_min)).is_ok());
    }

    #[test]
    fn error_messages_never_echo_the_value() {
        let secret_value = "my-actual-secret-value-0123456789abcdef";
        for input in [None, Some(""), Some("short"), Some(secret_value)] {
            if let Err(msg) = validate_jwt_secret(input) {
                assert!(
                    !msg.contains("my-actual-secret-value"),
                    "error message leaked the secret: {msg}"
                );
            }
        }
    }
}
