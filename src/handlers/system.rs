//! System endpoints: health, readiness, metrics and dev tools.

use std::net::SocketAddr;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{ConnectInfo, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use axum::Extension;
use serde_json::json;

use crate::app::SharedState;
use crate::crypto::constant_time_eq;
use crate::http::{error_json, json, json_ok, parse_json_body, ApiError, ApiResult};

pub async fn healthz() -> Response {
    json_ok(&json!({"status": "ok"}))
}

pub async fn readyz(State(state): State<SharedState>) -> Response {
    match tokio::time::timeout(Duration::from_secs(2), state.db.ping()).await {
        Ok(Ok(())) => json_ok(&json!({"status": "ready"})),
        _ => json(
            StatusCode::SERVICE_UNAVAILABLE,
            &json!({"status": "unavailable"}),
        ),
    }
}

fn authorization_bearer(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?.trim();
    let (scheme, value) = raw.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("Bearer") {
        return None;
    }
    let value = value.trim();
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

fn unauthorized_metrics() -> Response {
    let mut resp = error_json(StatusCode::UNAUTHORIZED, "invalid metrics token");
    resp.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        HeaderValue::from_static("Bearer realm=\"metrics\""),
    );
    resp
}

pub async fn metrics_endpoint(
    State(state): State<SharedState>,
    headers: HeaderMap,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
) -> Response {
    let auth_header = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().to_string())
        .unwrap_or_default();
    let mut got = authorization_bearer(&headers).unwrap_or_default();
    if got.is_empty() {
        got = headers
            .get("x-metrics-token")
            .and_then(|v| v.to_str().ok())
            .map(|v| v.trim().to_string())
            .unwrap_or_default();
    }
    let want = state.cfg.metrics.token.trim();
    if want.is_empty() {
        if !auth_header.is_empty() {
            return unauthorized_metrics();
        }
        let is_loopback = peer
            .as_ref()
            .map(|Extension(ConnectInfo(addr))| addr.ip().is_loopback())
            .unwrap_or(false);
        if !is_loopback {
            return error_json(StatusCode::FORBIDDEN, "metrics are restricted to loopback");
        }
    } else if got.is_empty() || !constant_time_eq(got.as_bytes(), want.as_bytes()) {
        return unauthorized_metrics();
    }
    let body = crate::metrics::global().render();
    let mut resp = Response::new(axum::body::Body::from(body));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; version=0.0.4; charset=utf-8"),
    );
    resp
}

pub async fn dev_upstream_down_get(State(state): State<SharedState>) -> Response {
    json_ok(&json!({"down": state.upstream_is_down()}))
}

pub async fn dev_upstream_down_put(State(state): State<SharedState>, body: Bytes) -> ApiResult {
    #[derive(serde::Deserialize)]
    struct Body {
        down: bool,
    }
    let body: Body = parse_json_body(&body, 64 << 10)
        .map_err(|_| ApiError::bad_request("expected {\"down\": bool}"))?;
    state.set_upstream_down(body.down);
    Ok(json_ok(&json!({"down": body.down})))
}

pub fn is_upstream_route(template: &str) -> bool {
    matches!(
        template,
        "/api/gallery/{id}/{token}"
            | "/api/gallery/{id}/{token}/details"
            | "/api/gallery/{id}/{token}/pages"
            | "/api/gallery/{id}/{token}/torrents"
            | "/api/gallery/{id}/{token}/torrents/{gtid}/info"
            | "/api/gallery/{id}/{token}/torrents/{gtid}/download"
            | "/api/galleries"
            | "/api/search"
            | "/api/watched"
            | "/api/popular"
    )
}
