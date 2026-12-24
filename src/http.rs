//! Small axum response/cookie/body/query helpers.

use axum::http::header::{HeaderMap, HeaderValue, SET_COOKIE};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Serialize;

#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: StatusCode,
    pub message: String,
}

impl ApiError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }
    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, message)
    }
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, message)
    }
    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, message)
    }
    pub fn bad_gateway(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_GATEWAY, message)
    }
    pub fn service_unavailable(message: impl Into<String>) -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, message)
    }
    pub fn precondition_failed(message: impl Into<String>) -> Self {
        Self::new(StatusCode::PRECONDITION_FAILED, message)
    }
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, message)
    }
    pub fn too_many(message: impl Into<String>) -> Self {
        Self::new(StatusCode::TOO_MANY_REQUESTS, message)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = serde_json::json!({ "error": self.message });
        let mut resp = (self.status, axum::Json(body)).into_response();
        resp.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
        resp
    }
}

pub type ApiResult = Result<Response, ApiError>;

pub fn json<T: Serialize>(status: StatusCode, value: &T) -> Response {
    let body =
        serde_json::to_vec(value).unwrap_or_else(|_| b"{\"error\":\"serialize failed\"}".to_vec());
    let mut resp = Response::new(axum::body::Body::from(body));
    *resp.status_mut() = status;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    resp
}

pub fn json_ok<T: Serialize>(value: &T) -> Response {
    json(StatusCode::OK, value)
}

pub fn json_created<T: Serialize>(value: &T) -> Response {
    json(StatusCode::CREATED, value)
}

pub fn json_accepted<T: Serialize>(value: &T) -> Response {
    json(StatusCode::ACCEPTED, value)
}

pub fn error_json(status: StatusCode, message: &str) -> Response {
    ApiError::new(status, message).into_response()
}

pub fn with_header(mut resp: Response, name: &'static str, value: &str) -> Response {
    if let Ok(v) = HeaderValue::from_str(value) {
        resp.headers_mut()
            .insert(header::HeaderName::from_static(name), v);
    }
    resp
}

pub fn append_set_cookie(resp: &mut Response, cookie: String) {
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().append(SET_COOKIE, v);
    }
}

pub fn cookie_header_value(cookie: &str, name: &str) -> Option<String> {
    for part in cookie.split(';') {
        if let Some((k, v)) = part.trim().split_once('=') {
            if k.trim() == name {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

pub fn request_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    let mut out = None;
    for value in headers.get_all(header::COOKIE) {
        if let Ok(s) = value.to_str() {
            if let Some(v) = cookie_header_value(s, name) {
                out = Some(v);
            }
        }
    }
    out
}

pub fn make_cookie(
    name: &str,
    value: &str,
    path: &str,
    max_age: i64,
    secure: bool,
    expires_unix: Option<i64>,
) -> String {
    let mut c = format!(
        "{}={}; Path={}; HttpOnly; SameSite=Lax",
        name,
        value,
        if path.is_empty() { "/" } else { path }
    );
    if secure {
        c.push_str("; Secure");
    }
    if max_age == -1 {
        c.push_str("; Max-Age=0; Expires=Thu, 01 Jan 1970 00:00:00 GMT");
    } else {
        c.push_str(&format!("; Max-Age={max_age}"));
        if let Some(ts) = expires_unix {
            if let Some(dt) = chrono::DateTime::from_timestamp(ts, 0) {
                c.push_str(&format!(
                    "; Expires={}",
                    dt.format("%a, %d %b %Y %H:%M:%S GMT")
                ));
            }
        }
    }
    c
}

pub fn html_response(
    status: StatusCode,
    content_type: &str,
    body: impl Into<axum::body::Body>,
) -> Response {
    let mut resp = Response::new(body.into());
    *resp.status_mut() = status;
    if let Ok(v) = HeaderValue::from_str(content_type) {
        resp.headers_mut().insert(header::CONTENT_TYPE, v);
    }
    resp
}

pub fn parse_json_body<T: serde::de::DeserializeOwned>(
    body: &[u8],
    max: usize,
) -> Result<T, ApiError> {
    if body.len() > max {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "request body too large",
        ));
    }
    let trimmed = trim_ascii(body);
    if trimmed.is_empty() {
        return Err(ApiError::bad_request("invalid request body"));
    }
    serde_json::from_slice(trimmed).map_err(|_| ApiError::bad_request("invalid request body"))
}

fn trim_ascii(mut b: &[u8]) -> &[u8] {
    while let Some((first, rest)) = b.split_first() {
        if first.is_ascii_whitespace() {
            b = rest;
        } else {
            break;
        }
    }
    while let Some((last, rest)) = b.split_last() {
        if last.is_ascii_whitespace() {
            b = rest;
        } else {
            break;
        }
    }
    b
}
