//! Magic Link 发信频率限制：同邮箱 1 分钟 1 条、1 小时 5 条（进程内实现）。
//!
//! 限流内核已泛化上移 `rovortex_common::rate_limit`（community 发帖/回帖限流
//! 共用同一实现），本模块只是 mail 语义的薄包装，保持既有调用点不变。
//! 间隔/上限由组合根注入（`config::mail_rate_limit_config`），本模块不读环境变量。

use rovortex_common::RateLimiter;

/// mail 限流参数与通用限流同构（字段名沿用：min_interval/hourly_limit/hourly_window）。
pub type MailRateLimitConfig = rovortex_common::RateLimitConfig;

pub struct MailRateLimiter {
    inner: RateLimiter,
}

impl MailRateLimiter {
    pub fn with_config(config: MailRateLimitConfig) -> Self {
        Self {
            inner: RateLimiter::with_config(config),
        }
    }

    /// 允许发信返回 Ok；超限返回 Err（附原因，HTTP 映射为 429）。
    pub fn check(&self, email: &str) -> Result<(), &'static str> {
        self.inner.check(email)
    }
}

impl Default for MailRateLimiter {
    fn default() -> Self {
        Self::with_config(crate::config::mail_rate_limit_config())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn second_send_within_interval_is_rejected() {
        let limiter = MailRateLimiter::with_config(MailRateLimitConfig {
            min_interval: Duration::from_secs(60),
            hourly_limit: 5,
            hourly_window: Duration::from_secs(3600),
        });
        assert!(limiter.check("a@b.com").is_ok(), "first send allowed");
        let err = limiter
            .check("a@b.com")
            .expect_err("second send within interval must be rejected");
        assert!(err.contains("slow down"));
        // 其他邮箱不受影响
        assert!(limiter.check("other@b.com").is_ok());
    }

    #[test]
    fn hourly_limit_is_enforced() {
        // 间隔 0 秒：连发直到窗口上限（滑窗历史伪造测试移至 common::rate_limit）
        let limiter = MailRateLimiter::with_config(MailRateLimitConfig {
            min_interval: Duration::from_secs(0),
            hourly_limit: 2,
            hourly_window: Duration::from_secs(3600),
        });
        assert!(limiter.check("c@d.com").is_ok());
        assert!(limiter.check("c@d.com").is_ok());
        assert!(limiter.check("c@d.com").is_err());
    }
}
