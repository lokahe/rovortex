//! 崩溃报告接收端：rustkv 客户端遗言上报（公开端点，匿名可报）。
//!
//! POST /api/crash，body 即 rustkv `build_report()` 的 JSON
//! （crash_event / timeline / final_state / app 四段）。
//!
//! 设计要点：
//! - 防滥用：每 IP 限流（10 次/分钟 + 100 次/小时），崩溃风暴不至于打爆库；
//! - 去重：payload SHA-256 指纹落库唯一索引，重复上报 200 + `deduplicated: true`；
//! - 可选归属：带 `Authorization: Bearer <jwt>` 时解出 user_id 关联（无效 token 不拒，
//!   崩溃上报不该因鉴权失败丢失——降级为匿名）；
//! - 恒 200/400：接收路径不因存储故障打 500（仓储层已吞错，这里防御性处理）。

use axum::Json;
use axum::extract::{ConnectInfo, State};
use axum::http::HeaderMap;
use serde::Deserialize;
use serde_json::Value;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rovortex_monitor::{NewCrashReport, fingerprint_of};

use crate::error::ApiError;
use crate::routes::users::client_ip;
use crate::state::AppState;

#[derive(Debug, Deserialize)]
pub struct CrashReportRequest {
    /// rustkv 报告本体（四段结构，见 kv-telemetry::report）。
    pub payload: Value,
}

/// 崩溃上报限流（每 IP 滑窗，进程内——与 mail limiter 同款结构）。
pub struct CrashRateLimiter {
    min_interval: Duration,
    hourly_limit: usize,
    hourly_window: Duration,
    hits: std::sync::Mutex<std::collections::HashMap<String, std::collections::VecDeque<Instant>>>,
}

impl CrashRateLimiter {
    pub fn with_config(min_interval: Duration, hourly_limit: usize) -> Self {
        Self {
            min_interval,
            hourly_limit,
            hourly_window: Duration::from_secs(3600),
            hits: std::sync::Mutex::new(std::collections::HashMap::new()),
        }
    }

    pub fn check(&self, key: &str) -> Result<(), &'static str> {
        let now = Instant::now();
        let mut hits = self.hits.lock().unwrap();
        let hist = hits.entry(key.to_string()).or_default();
        while hist
            .front()
            .is_some_and(|t| now.duration_since(*t) > self.hourly_window)
        {
            hist.pop_front();
        }
        if hist.len() >= self.hourly_limit {
            return Err("crash report rate limit exceeded");
        }
        if let Some(last) = hist.back() {
            if now.duration_since(*last) < self.min_interval {
                return Err("crash report sent too frequently");
            }
        }
        hist.push_back(now);
        hits.retain(|_, h| {
            h.back()
                .is_some_and(|t| now.duration_since(*t) <= self.hourly_window)
        });
        Ok(())
    }
}

impl Default for CrashRateLimiter {
    fn default() -> Self {
        // 1 次/10 秒 + 100 次/小时：单 App 崩溃风暴（反复闪退重启）也在限内。
        Self::with_config(Duration::from_secs(10), 100)
    }
}

/// POST /api/crash —— 接收崩溃报告。
///
/// 200 = 已入库或指纹重复（对客户端等价：都可以清遗言区）。
pub async fn report(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<CrashReportRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let ip = client_ip(&headers, addr);
    if let Err(reason) = state.crash_limiter.check(&ip) {
        return Err(ApiError::too_many_requests(reason));
    }

    // 最小校验：crash_event 段必须存在且非空——空报告没有取证价值，
    // 且能挡住扫端点的垃圾流量（四段结构任意缺失都算 malformed）。
    let crash_event_empty = req
        .payload
        .get("crash_event")
        .and_then(|v| v.as_array())
        .is_none_or(|a| a.is_empty());
    if crash_event_empty {
        return Err(ApiError::bad_request(
            "payload.crash_event must be a non-empty array".to_string(),
        ));
    }

    // 可选归属：带有效 Bearer 就关联用户；无效/缺失一律匿名，绝不 401。
    let user_id = bearer_user_id(&headers, &state);

    let (app_name, app_version) =
        rovortex_monitor::extract_app_summary(&req.payload);
    let report = NewCrashReport {
        fingerprint: fingerprint_of(&req.payload),
        payload: req.payload.clone(),
        app_name,
        app_version,
        user_id,
        client_ip: ip.clone(),
    };

    match state.crash_reports.insert(&report).await {
        Ok(inserted) => {
            if !inserted {
                tracing::debug!(%ip, "crash report deduplicated by fingerprint");
            }
            Ok(Json(serde_json::json!({
                "received": true,
                "deduplicated": !inserted,
            })))
        }
        Err(e) => {
            // 存储故障：记日志但仍然 200——崩溃上报是尽力而为语义，
            // 客户端拿到 200 会清遗言区（丢一份损坏存储的报告可接受，
            // 反复 500 让客户端重试风暴不可接受）。
            tracing::warn!(%ip, "crash report insert failed: {e}");
            Ok(Json(serde_json::json!({ "received": false })))
        }
    }
}

/// 从 Authorization 头解 user_id（无效 token → None，不报错）。
fn bearer_user_id(headers: &HeaderMap, state: &AppState) -> Option<uuid::Uuid> {
    let token = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))?;
    state.tokens.verify(token).ok()
}

// 供 state.rs 组装默认限流器。
pub(crate) fn default_crash_limiter() -> Arc<CrashRateLimiter> {
    Arc::new(CrashRateLimiter::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limiter_blocks_burst() {
        let limiter = CrashRateLimiter::with_config(Duration::from_secs(0), 3);
        assert!(limiter.check("1.2.3.4").is_ok());
        assert!(limiter.check("1.2.3.4").is_ok());
        assert!(limiter.check("1.2.3.4").is_ok());
        assert!(limiter.check("1.2.3.4").is_err());
        // 其他 IP 不受影响
        assert!(limiter.check("5.6.7.8").is_ok());
    }

    #[test]
    fn limiter_min_interval() {
        let limiter = CrashRateLimiter::with_config(Duration::from_secs(60), 100);
        assert!(limiter.check("1.2.3.4").is_ok());
        assert!(limiter.check("1.2.3.4").is_err());
    }
}
