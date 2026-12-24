//! Process-level middleware: request ids, access metrics/logging and the dev
//! upstream-outage simulator.

use std::time::Instant;

use axum::extract::{MatchedPath, Request, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::Response;

use crate::app::SharedState;
use crate::handlers::system::is_upstream_route;
use crate::http::error_json;

const REQUEST_ID_HEADER: &str = "x-request-id";

fn sanitize_request_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 || trimmed.contains(['\r', '\n']) {
        return None;
    }
    Some(trimmed.to_string())
}

pub async fn request_id_middleware(mut req: Request, next: Next) -> Response {
    let id = req
        .headers()
        .get(REQUEST_ID_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(sanitize_request_id)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    req.extensions_mut().insert(RequestId(id.clone()));
    let mut resp = next.run(req).await;
    if let Ok(v) = HeaderValue::from_str(&id) {
        resp.headers_mut().insert(REQUEST_ID_HEADER, v);
    }
    resp
}

#[derive(Clone)]
pub struct RequestId(pub String);

/// Explicit route label attached by the SPA fallback (which has no axum
/// MatchedPath) so static and shell responses do not fold into `unmatched`.
#[derive(Clone, Copy)]
pub struct RouteLabel(pub &'static str);

pub async fn metrics_middleware(req: Request, next: Next) -> Response {
    let start = Instant::now();
    let method = req.method().as_str().to_string();
    let matched_route = req
        .extensions()
        .get::<MatchedPath>()
        .map(|m| m.as_str().to_string());
    let path = req.uri().path().to_string();
    let resp = next.run(req).await;
    let route = matched_route.unwrap_or_else(|| {
        resp.extensions()
            .get::<RouteLabel>()
            .map(|label| label.0.to_string())
            .unwrap_or_else(|| "unmatched".to_string())
    });
    let request_id = resp
        .headers()
        .get(REQUEST_ID_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.to_string())
        .unwrap_or_default();
    let status = resp.status().as_u16();
    let elapsed = start.elapsed();
    let long_running = matches!(
        resp.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some(ct) if ct.contains("text/event-stream") || ct.contains("application/x-ndjson")
    );
    crate::metrics::observe_http(&method, &route, status, elapsed, long_running);
    crate::log_event!(
        Info,
        "request",
        "request_id" => request_id,
        "method" => method,
        "path" => path,
        "status" => status,
        "duration_ms" => elapsed.as_millis() as u64
    );
    resp
}

pub async fn upstream_simulation_middleware(
    State(state): State<SharedState>,
    req: Request,
    next: Next,
) -> Response {
    if state.dev_tools_enabled() && state.upstream_is_down() {
        if let Some(matched) = req.extensions().get::<MatchedPath>() {
            if is_upstream_route(matched.as_str()) {
                return error_json(StatusCode::BAD_GATEWAY, "simulated upstream outage");
            }
        }
    }
    next.run(req).await
}

/// Convert handler panics into a 500 JSON response so the outer metrics
/// middleware still records the request (mirrors gin.Recovery placement).
pub async fn recovery_middleware(req: Request, next: Next) -> Response {
    use futures_util::FutureExt;
    let outcome = std::panic::AssertUnwindSafe(next.run(req))
        .catch_unwind()
        .await;
    match outcome {
        Ok(resp) => resp,
        Err(_) => error_json(StatusCode::INTERNAL_SERVER_ERROR, "internal server error"),
    }
}
