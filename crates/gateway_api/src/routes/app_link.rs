//! App 深链中转页。
//!
//! 邮箱 HTML sanitizer 只放行 http/https，邮件里裸 scheme（rovortex://...）的
//! href 会被替换成 javascript:void(0)，点击无效。因此邮件 App 按钮改发
//! `GET /link/{purpose}?code=...`（https 不会被剥），本页再用 JS 跳
//! `{scheme}://{purpose}?code=...` 唤起 App；App 未装则停留提示手动输码。

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use serde::Deserialize;

use crate::state::AppState;

/// 允许的中转目的：与邮件模板三处 app_link_block 调用点一一对应。
const PURPOSES: &[&str] = &["signup", "entry", "password-reset"];

#[derive(Deserialize)]
pub struct RelayQuery {
    code: Option<String>,
}

pub async fn relay(
    State(state): State<AppState>,
    Path(purpose): Path<String>,
    Query(q): Query<RelayQuery>,
) -> Response {
    if !PURPOSES.contains(&purpose.as_str()) {
        return StatusCode::NOT_FOUND.into_response();
    }
    // 三种码均为数字（6 位）；白名单 [A-Za-z0-9] 同时杜绝反射 XSS 与任意查询透传。
    let Some(code) = q.code.filter(|c| {
        (4..=64).contains(&c.len()) && c.chars().all(|ch| ch.is_ascii_alphanumeric())
    }) else {
        return StatusCode::BAD_REQUEST.into_response();
    };

    let Some(scheme) = state
        .app_link_scheme
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
    else {
        // dp 未配置（本地开发等）：仍返回引导页，不尝试跳转。
        return Html(relay_page(None, None)).into_response();
    };
    // 自动跳转用裸 scheme；按钮优先 intent://——邮件 App 的内置 WebView
    // （Gmail 等）不响应裸 custom scheme，只有 intent:// 两边通吃。
    let deep_link = format!("{scheme}://{purpose}?code={code}");
    let open_link = state
        .app_link_package
        .as_deref()
        .filter(|p| !p.is_empty())
        .map(|pkg| format!("intent://{purpose}?code={code}#Intent;scheme={scheme};package={pkg};end"))
        .unwrap_or_else(|| deep_link.clone());
    Html(relay_page(Some(&deep_link), Some(&open_link))).into_response()
}

fn relay_page(auto_link: Option<&str>, open_link: Option<&str>) -> String {
    // purpose 已白名单、code 已限字母数字，可安全拼进 JS 字符串、href 与 meta refresh。
    let script = auto_link.map(|link| {
        format!(
            r#"  <script>
    setTimeout(function () {{ location.replace("{link}"); }}, 300);
  </script>
  <meta http-equiv="refresh" content="2;url={link}">"#
        )
    });
    // 自动跳转（location.replace/meta refresh）是非手势导航，Chrome 会拦外部 scheme；
    // 用户点按的 <a href> 是手势触发，必定放行——按钮才是可靠通道。
    let button = open_link.map(|link| {
        format!(
            r#"  <p><a href="{link}" style="display:inline-block;padding:12px 36px;background:#4f46e5;color:#fff;border-radius:8px;text-decoration:none;font-weight:600;font-size:16px">打开 App</a></p>"#
        )
    });
    let hint = if open_link.is_some() {
        "点击下方按钮打开 App（自动跳转仅部分浏览器支持）；或打开 App 输入邮件中的验证码。"
    } else {
        "请打开 App，输入邮件中的验证码继续。"
    };
    format!(
        r#"<!DOCTYPE html>
<html>
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width,initial-scale=1">
  <title>Rovortex</title>
{script}
</head>
<body style="font-family:sans-serif;background:#f6f7fb;margin:0">
  <div style="max-width:480px;margin:80px auto;text-align:center;padding:0 16px">
    <h2 style="color:#4f46e5">正在打开 Rovortex…</h2>
    <p style="color:#555">{hint}</p>
{button}
    <p style="color:#999;font-size:13px">链接仅用于唤起应用，请勿泄露给他人。</p>
  </div>
</body>
</html>"#,
        script = script.unwrap_or_default(),
        button = button.unwrap_or_default(),
        hint = hint,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use axum::routing::get;
    use axum::Router;
    use tower::ServiceExt;

    fn router(scheme: Option<&str>) -> Router {
        router_with_package(scheme, None)
    }

    fn router_with_package(scheme: Option<&str>, package: Option<&str>) -> Router {
        let mut state = AppState::for_guard_test_stub_users();
        state.app_link_scheme = scheme.map(str::to_string);
        state.app_link_package = package.map(str::to_string);
        Router::new().route("/link/{purpose}", get(relay)).with_state(state)
    }

    async fn get_html_with(
        scheme: Option<&str>,
        package: Option<&str>,
        path: &str,
    ) -> (StatusCode, String) {
        let resp = router_with_package(scheme, package)
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    async fn get_html(scheme: Option<&str>, path: &str) -> (StatusCode, String) {
        get_html_with(scheme, None, path).await
    }

    #[tokio::test]
    async fn redirects_to_configured_scheme() {
        let (status, html) = get_html(Some("rovortex"), "/link/signup?code=123456").await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains(r#"location.replace("rovortex://signup?code=123456")"#));
        assert!(html.contains(r#"url=rovortex://signup?code=123456"#), "meta fallback");
        // 手势按钮：<a href> 才是 Chrome 放行外部 scheme 的可靠通道
        assert!(html.contains(r#"<a href="rovortex://signup?code=123456""#), "gesture button");
    }

    #[tokio::test]
    async fn package_configured_uses_intent_link() {
        // 按钮 intent://（Chrome 与邮件内置 WebView 都认）；自动跳转仍裸 scheme。
        let (status, html) = get_html_with(
            Some("rovortex"),
            Some("com.lokahe.androidmvvm"),
            "/link/signup?code=123456",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains(
            r#"<a href="intent://signup?code=123456#Intent;scheme=rovortex;package=com.lokahe.androidmvvm;end""#
        ));
        assert!(html.contains(r#"location.replace("rovortex://signup?code=123456")"#));
    }

    #[tokio::test]
    async fn rejects_unknown_purpose() {
        let (status, _) = get_html(Some("rovortex"), "/link/evil?code=123456").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn rejects_non_alnum_code() {
        for path in [
            "/link/signup?code=%3Cscript%3E",
            "/link/signup?code=12%2656",
            "/link/signup?code=",
            "/link/signup?code=12345678901234567890123456789012345678901234567890123456789012345",
        ] {
            let (status, _) = get_html(Some("rovortex"), path).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "path: {path}");
        }
    }

    #[tokio::test]
    async fn missing_code_is_bad_request() {
        let (status, _) = get_html(Some("rovortex"), "/link/entry").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn unconfigured_scheme_still_serves_guidance() {
        let (status, html) = get_html(None, "/link/signup?code=123456").await;
        assert_eq!(status, StatusCode::OK);
        assert!(!html.contains("rovortex://"), "no deep link without scheme");
        assert!(html.contains("输入邮件中的验证码"), "guidance shown");
        assert!(!html.contains("location.replace"), "no redirect script");
    }
}
