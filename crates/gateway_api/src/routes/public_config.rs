//! 公开远程配置下发：GET /api/config（匿名只读，304 协商）+ SSE 变更通知。
//!
//! SSE 只推 revision 不推配置体：broadcast 事件可丢（lag），
//! revision 全局单调 → 客户端回拉 GET 幂等追平——推送是加速器，拉取是事实源。

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::extract::{ConnectInfo, Query, State};
use axum::http::header::{CACHE_CONTROL, ETAG, IF_NONE_MATCH};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::response::{Response, sse::{Event as SseEvent, KeepAlive, Sse}};
use futures_util::{Stream, StreamExt};
use serde::Deserialize;
use tokio::sync::broadcast;

use crate::error::ApiError;
use crate::routes::users::client_ip;
use crate::state::AppState;

#[derive(Debug, Deserialize)]
pub struct ConfigQuery {
    platform: Option<String>,
}

/// GET /api/config?platform=android —— enabled 且平台匹配的项，值统一字符串。
/// 带匹配当前 revision 的 If-None-Match → 304 + ETag。
pub async fn get_config(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<ConfigQuery>,
) -> Response {
    let platform = q
        .platform
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("web")
        .to_lowercase();
    let (revision, values) = state.remote_config.values_for_platform(&platform).await;
    let etag = format!("\"{revision}\"");

    let matches = headers
        .get(IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.split(',').any(|c| c.trim() == etag || c.trim() == "*"))
        .unwrap_or(false);
    if matches {
        return (StatusCode::NOT_MODIFIED, [(ETAG, etag)]).into_response();
    }

    (
        [(ETAG, etag), (CACHE_CONTROL, "no-cache".to_string())],
        Json(serde_json::json!({ "revision": revision, "values": values })),
    )
        .into_response()
}

/// 每 IP 并发 SSE 上限：频率限流防不了长连接堆积（一次握手占用一条直到断开）。
/// 每条连接持有 [`SseConnGuard`]，流结束（客户端断开/通道关闭）自动释放。
pub struct SseConcurrencyLimiter {
    max_per_ip: usize,
    conns: Mutex<HashMap<String, usize>>,
}

pub struct SseConnGuard {
    limiter: Arc<SseConcurrencyLimiter>,
    ip: String,
}

impl SseConcurrencyLimiter {
    pub fn new(max_per_ip: usize) -> Self {
        Self {
            max_per_ip,
            conns: Mutex::new(HashMap::new()),
        }
    }

    /// 超出该 IP 并发额度返回 None（路由层映射 429）。
    pub fn try_acquire(self: &Arc<Self>, ip: &str) -> Option<SseConnGuard> {
        let mut conns = self.conns.lock().unwrap();
        let count = conns.entry(ip.to_string()).or_insert(0);
        if *count >= self.max_per_ip {
            return None;
        }
        *count += 1;
        Some(SseConnGuard {
            limiter: self.clone(),
            ip: ip.to_string(),
        })
    }
}

impl Drop for SseConnGuard {
    fn drop(&mut self) {
        let mut conns = self.limiter.conns.lock().unwrap();
        if let Some(count) = conns.get_mut(&self.ip) {
            *count -= 1;
            if *count == 0 {
                conns.remove(&self.ip);
            }
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct StreamQuery {
    /// 客户端已知的 revision；相同则连上不推首条。
    since: Option<i64>,
}

/// GET /api/config/stream?since=N —— SSE，只推 `event: config` + `{"revision":N}`。
/// 连接即推当前 revision（与 since 相同则不推）；每 IP 并发超限 → 429。
pub async fn stream_config(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<StreamQuery>,
) -> Response {
    let ip = client_ip(&headers, addr);
    let Some(guard) = state.config_sse_limiter.try_acquire(&ip) else {
        return ApiError::too_many_requests("sse connection limit exceeded").into_response();
    };

    let current = state.remote_config.revision().await;
    let initial = if q.since == Some(current) {
        None
    } else {
        Some(current)
    };

    let rx = state.remote_config.subscribe();
    let service = state.remote_config.clone();
    let stream = futures_util::stream::unfold(
        (rx, service, guard),
        |(mut rx, service, guard)| async move {
            match rx.recv().await {
                Ok(revision) => Some((Ok(config_event(revision)), (rx, service, guard))),
                // 慢消费者丢事件：补一条当前 revision，客户端回拉即追平。
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    let revision = service.revision().await;
                    Some((Ok(config_event(revision)), (rx, service, guard)))
                }
                // 服务关闭（进程退出）才到这；guard 在此 drop → 释放并发额度。
                Err(broadcast::error::RecvError::Closed) => None,
            }
        },
    );

    let stream: std::pin::Pin<Box<dyn Stream<Item = Result<SseEvent, Infallible>> + Send>> =
        match initial {
            Some(revision) => Box::pin(futures_util::stream::once(async move {
                Ok(config_event(revision))
            })
            .chain(stream)),
            None => Box::pin(stream),
        };

    Sse::new(stream).keep_alive(KeepAlive::default()).into_response()
}

fn config_event(revision: i64) -> SseEvent {
    SseEvent::default()
        .event("config")
        .data(serde_json::json!({ "revision": revision }).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rovortex_remote_config::{ConfigValueType, NewRemoteConfig};

    fn new_cfg(key: &str, value: &str, platform: &str, enabled: bool) -> NewRemoteConfig {
        NewRemoteConfig {
            key: key.into(),
            value: value.into(),
            value_type: ConfigValueType::String,
            platform: platform.into(),
            group_name: "general".into(),
            description: String::new(),
            enabled,
        }
    }

    async fn test_state() -> AppState {
        let mut state = AppState::for_guard_test_stub_users();
        let svc = rovortex_remote_config::RemoteConfigService::in_memory_for_test();
        svc.upsert(&new_cfg("feat.android", "on", "android", true), "a")
            .await
            .unwrap();
        svc.upsert(&new_cfg("feat.all", "1", "all", true), "a").await.unwrap();
        svc.upsert(&new_cfg("feat.off", "x", "all", false), "a").await.unwrap();
        state.remote_config = Arc::new(svc);
        state
    }

    async fn body_json(resp: axum::response::Response) -> serde_json::Value {
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn platform_filter_and_disabled_excluded() {
        let state = test_state().await;
        let resp = get_config(
            State(state.clone()),
            HeaderMap::new(),
            Query(ConfigQuery { platform: Some("android".into()) }),
        )
        .await;
        let json = body_json(resp).await;
        assert_eq!(json["revision"], 3); // 三个 seed 条目各 bump 一次
        let values = json["values"].as_object().unwrap();
        assert_eq!(values.len(), 2);
        assert!(values.contains_key("feat.android"));
        assert!(values.contains_key("feat.all"));
        assert!(!values.contains_key("feat.off"));
    }

    #[tokio::test]
    async fn etag_roundtrip_gives_304() {
        let state = test_state().await;
        let first = get_config(State(state.clone()), HeaderMap::new(), Query(ConfigQuery { platform: None })).await;
        let etag = first
            .headers()
            .get(ETAG)
            .and_then(|v| v.to_str().ok())
            .unwrap()
            .to_string();
        let json = body_json(first).await;
        assert_eq!(json["revision"], 3);

        let mut headers = HeaderMap::new();
        headers.insert(IF_NONE_MATCH, etag.parse().unwrap());
        let second = get_config(State(state.clone()), headers, Query(ConfigQuery { platform: None })).await;
        assert_eq!(second.status(), StatusCode::NOT_MODIFIED);
        let bytes = axum::body::to_bytes(second.into_body(), 1 << 20).await.unwrap();
        assert!(bytes.is_empty());
    }

    #[tokio::test]
    async fn stale_etag_gets_200_with_new_revision() {
        let state = test_state().await;
        let mut headers = HeaderMap::new();
        headers.insert(IF_NONE_MATCH, "\"999\"".parse().unwrap());
        let resp = get_config(State(state.clone()), headers, Query(ConfigQuery { platform: None })).await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn sse_pushes_initial_and_changes() {
        let state = test_state().await;
        let svc = state.remote_config.clone();

        let router = axum::Router::new()
            .route("/api/config/stream", axum::routing::get(stream_config))
            .with_state(state);

        let res = tower::ServiceExt::oneshot(
            router,
            axum::http::Request::builder()
                .uri("/api/config/stream")
                // oneshot 不经过 into_make_service_with_connect_info：手动补扩展
                .extension(axum::extract::ConnectInfo(
                    "127.0.0.1:40000".parse::<SocketAddr>().unwrap(),
                ))
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(
            res.headers()
                .get(axum::http::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap(),
            "text/event-stream"
        );

        let mut stream = res.into_body().into_data_stream();
        let first = tokio::time::timeout(std::time::Duration::from_secs(2), stream.next())
            .await
            .expect("initial event timed out")
            .unwrap()
            .unwrap();
        let text = String::from_utf8(first.to_vec()).unwrap();
        assert!(text.contains("event: config"), "got: {text}");
        assert!(text.contains("\"revision\":3"), "got: {text}");

        // admin 写入 → 订阅者秒收新 revision
        svc.upsert(&new_cfg("feat.new", "v", "all", true), "a").await.unwrap();
        let second = tokio::time::timeout(std::time::Duration::from_secs(2), stream.next())
            .await
            .expect("change event timed out")
            .unwrap()
            .unwrap();
        let text = String::from_utf8(second.to_vec()).unwrap();
        assert!(text.contains("\"revision\":4"), "got: {text}");
    }

    #[test]
    fn sse_limiter_caps_per_ip() {
        let limiter = Arc::new(SseConcurrencyLimiter::new(2));
        let g1 = limiter.try_acquire("1.2.3.4");
        assert!(g1.is_some());
        let g2 = limiter.try_acquire("1.2.3.4");
        assert!(g2.is_some());
        assert!(limiter.try_acquire("1.2.3.4").is_none());
        // 其他 IP 不受影响
        let other = limiter.try_acquire("5.6.7.8");
        assert!(other.is_some());
        // 释放后可再获取
        drop(g2);
        assert!(limiter.try_acquire("1.2.3.4").is_some());
    }
}
