//! 通用进程内滑窗限流器：按 key（用户 id / 邮箱 / IP）限制动作频率。
//!
//! 原 mail_rate_limit 的泛化版（mail 与 community 各持实例各配参数）：
//! 同 key 最小间隔 + 滑动窗口内次数上限。量大再换 Redis，结构只在本模块。
//! 间隔/上限由调用方注入，本模块不读环境变量。

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// 限流参数（值对象；环境读取在组合根 config 层）。
#[derive(Debug, Clone, Copy)]
pub struct RateLimitConfig {
    /// 同 key 两次动作的最小间隔。
    pub min_interval: Duration,
    /// 窗口内允许的最大次数。
    pub hourly_limit: usize,
    /// 滑动窗口长度。
    pub hourly_window: Duration,
}

#[derive(Default)]
struct KeyHistory {
    /// 最近动作时刻（滑窗计数用）。
    recent: VecDeque<Instant>,
}

pub struct RateLimiter {
    min_interval: Duration,
    hourly_limit: usize,
    hourly_window: Duration,
    histories: Mutex<HashMap<String, KeyHistory>>,
}

impl RateLimiter {
    pub fn with_config(config: RateLimitConfig) -> Self {
        Self {
            min_interval: config.min_interval,
            hourly_limit: config.hourly_limit,
            hourly_window: config.hourly_window,
            histories: Mutex::new(HashMap::new()),
        }
    }

    /// 允许动作返回 Ok；超限返回 Err（附原因，调用方映射为 429）。
    /// 预检成功即记账（调用失败不回滚——宁严勿松）。
    pub fn check(&self, key: &str) -> Result<(), &'static str> {
        let now = Instant::now();
        let mut histories = self.histories.lock().unwrap();
        let hist = histories.entry(key.to_string()).or_default();

        // 清理滑窗外的旧记录
        while hist
            .recent
            .front()
            .is_some_and(|t| now.duration_since(*t) > self.hourly_window)
        {
            hist.recent.pop_front();
        }

        if hist.recent.len() >= self.hourly_limit {
            return Err("rate limit exceeded, try again later");
        }
        if let Some(last) = hist.recent.back()
            && now.duration_since(*last) < self.min_interval {
                return Err("please slow down and try again later");
            }

        hist.recent.push_back(now);

        // GC：条目全部过期后移除，防内存增长
        histories.retain(|_, h| {
            h.recent
                .back()
                .is_some_and(|t| now.duration_since(*t) <= self.hourly_window)
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_action_within_interval_is_rejected() {
        let limiter = RateLimiter::with_config(RateLimitConfig {
            min_interval: Duration::from_secs(60),
            hourly_limit: 5,
            hourly_window: Duration::from_secs(3600),
        });
        assert!(limiter.check("a").is_ok(), "first action allowed");
        let err = limiter
            .check("a")
            .expect_err("second action within interval must be rejected");
        assert!(err.contains("slow down"));
        // 其他 key 不受影响
        assert!(limiter.check("other").is_ok());
    }

    #[test]
    fn hourly_limit_is_enforced() {
        let limiter = RateLimiter::with_config(RateLimitConfig {
            min_interval: Duration::from_secs(1),
            hourly_limit: 5,
            hourly_window: Duration::from_secs(3600),
        });
        // 伪造滑窗历史直接测上限
        let mut histories = limiter.histories.lock().unwrap();
        let hist = histories.entry("x".to_string()).or_default();
        for i in 0..5 {
            hist.recent
                .push_back(Instant::now() - Duration::from_secs(120 * (i as u64 + 1)));
        }
        drop(histories);
        let err = limiter
            .check("x")
            .expect_err("6th action within window must be rejected");
        assert!(err.contains("rate limit"));
    }

    #[test]
    fn custom_config_changes_behavior() {
        // 间隔 0 秒：连发多条都允许，直到窗口上限
        let limiter = RateLimiter::with_config(RateLimitConfig {
            min_interval: Duration::from_secs(0),
            hourly_limit: 2,
            hourly_window: Duration::from_secs(3600),
        });
        assert!(limiter.check("c").is_ok());
        assert!(limiter.check("c").is_ok());
        assert!(limiter.check("c").is_err());
    }
}
