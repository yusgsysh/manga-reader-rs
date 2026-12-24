//! Prometheus instrumentation for upstream traffic, the HTTP surface and cache
//! lookups. Kept in one registry so exposition is deterministic and isolated.

use std::sync::{LazyLock, OnceLock};
use std::time::Duration;

use prometheus::{
    Encoder, HistogramOpts, HistogramVec, IntCounterVec, IntGauge, Opts, Registry, TextEncoder,
};

pub struct Metrics {
    registry: Registry,
    requests_total: IntCounterVec,
    request_duration: HistogramVec,
    response_bytes: IntCounterVec,
    retries_total: IntCounterVec,
    inflight_requests: IntGauge,
    classification_total: IntCounterVec,
    fetch_cache_requests: IntCounterVec,
    fetch_cache_entries: IntGauge,
    image_cache_requests: IntCounterVec,
    gallery_cache_requests: IntCounterVec,
    minio_cache_requests: IntCounterVec,
    minio_cache_duration: HistogramVec,
    http_requests_total: IntCounterVec,
    http_request_duration: HistogramVec,
}

static METRICS: LazyLock<Metrics> = LazyLock::new(Metrics::new);

pub fn global() -> &'static Metrics {
    &METRICS
}

impl Metrics {
    fn new() -> Self {
        let registry = Registry::new();
        let requests_total = IntCounterVec::new(
            Opts::new(
                "exhentai_upstream_requests_total",
                "Upstream requests by endpoint, method, status code and transport-level outcome.",
            ),
            &["endpoint", "method", "status_code", "outcome"],
        )
        .unwrap();
        let request_duration = HistogramVec::new(
            HistogramOpts::new(
                "exhentai_upstream_request_duration_seconds",
                "Upstream request latency from send to response headers.",
            )
            .buckets(vec![0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 20.0, 30.0]),
            &["endpoint", "method"],
        )
        .unwrap();
        let response_bytes = IntCounterVec::new(
            Opts::new(
                "exhentai_upstream_response_bytes_total",
                "Upstream response body bytes read by callers (transparent gunzip is counted decompressed).",
            ),
            &["endpoint"],
        )
        .unwrap();
        let retries_total = IntCounterVec::new(
            Opts::new(
                "exhentai_upstream_retries_total",
                "Retried upstream attempts after a failed first try, by endpoint and retry reason.",
            ),
            &["endpoint", "reason"],
        )
        .unwrap();
        let inflight_requests = IntGauge::new(
            "exhentai_upstream_inflight_requests",
            "Upstream requests currently in flight (from send to response headers).",
        )
        .unwrap();
        let classification_total = IntCounterVec::new(
            Opts::new(
                "exhentai_upstream_classification_total",
                "Content-level classification of upstream documents (sad panda, IP ban, HTTP status errors, document parse failures) with the observed HTTP status code.",
            ),
            &["endpoint", "outcome", "code"],
        )
        .unwrap();
        let fetch_cache_requests = IntCounterVec::new(
            Opts::new(
                "exhentai_fetchcache_requests_total",
                "Shared document fetches by cache result: hit, miss, or coalesced onto an in-flight fetch.",
            ),
            &["result"],
        )
        .unwrap();
        let fetch_cache_entries = IntGauge::new(
            "exhentai_fetchcache_entries",
            "Current number of entries in the short-lived shared document cache.",
        )
        .unwrap();
        let image_cache_requests = IntCounterVec::new(
            Opts::new(
                "image_cache_requests_total",
                "MinIO read-through image cache lookups by object kind and result.",
            ),
            &["kind", "result"],
        )
        .unwrap();
        let gallery_cache_requests = IntCounterVec::new(
            Opts::new(
                "gallery_cache_requests_total",
                "Gallery metadata cache lookups by kind and result.",
            ),
            &["kind", "result"],
        )
        .unwrap();
        let minio_cache_requests = IntCounterVec::new(
            Opts::new(
                "minio_cache_requests_total",
                "MinIO cache operations by operation and result (ok, not_found, error).",
            ),
            &["op", "result"],
        )
        .unwrap();
        let minio_cache_duration = HistogramVec::new(
            HistogramOpts::new(
                "minio_cache_operation_duration_seconds",
                "MinIO cache operation latency from call start to completion, by operation.",
            )
            .buckets(vec![
                0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0,
            ]),
            &["op"],
        )
        .unwrap();
        let http_requests_total = IntCounterVec::new(
            Opts::new(
                "http_requests_total",
                "HTTP requests served by this app by method, route template and status code.",
            ),
            &["method", "route", "status_code"],
        )
        .unwrap();
        let http_request_duration = HistogramVec::new(
            HistogramOpts::new(
                "http_request_duration_seconds",
                "HTTP request latency from middleware entry to response completion, by route template.",
            )
            .buckets(vec![0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0]),
            &["method", "route"],
        )
        .unwrap();

        registry.register(Box::new(requests_total.clone())).unwrap();
        registry
            .register(Box::new(request_duration.clone()))
            .unwrap();
        registry.register(Box::new(response_bytes.clone())).unwrap();
        registry.register(Box::new(retries_total.clone())).unwrap();
        registry
            .register(Box::new(inflight_requests.clone()))
            .unwrap();
        registry
            .register(Box::new(classification_total.clone()))
            .unwrap();
        registry
            .register(Box::new(fetch_cache_requests.clone()))
            .unwrap();
        registry
            .register(Box::new(fetch_cache_entries.clone()))
            .unwrap();
        registry
            .register(Box::new(image_cache_requests.clone()))
            .unwrap();
        registry
            .register(Box::new(gallery_cache_requests.clone()))
            .unwrap();
        registry
            .register(Box::new(minio_cache_requests.clone()))
            .unwrap();
        registry
            .register(Box::new(minio_cache_duration.clone()))
            .unwrap();
        registry
            .register(Box::new(http_requests_total.clone()))
            .unwrap();
        registry
            .register(Box::new(http_request_duration.clone()))
            .unwrap();

        Self {
            registry,
            requests_total,
            request_duration,
            response_bytes,
            retries_total,
            inflight_requests,
            classification_total,
            fetch_cache_requests,
            fetch_cache_entries,
            image_cache_requests,
            gallery_cache_requests,
            minio_cache_requests,
            minio_cache_duration,
            http_requests_total,
            http_request_duration,
        }
    }

    pub fn render(&self) -> String {
        let encoder = TextEncoder::new();
        let mut buf = Vec::new();
        let metrics = self.registry.gather();
        if encoder.encode(&metrics, &mut buf).is_err() {
            return String::new();
        }
        String::from_utf8(buf).unwrap_or_default()
    }
}

pub fn endpoint(raw_url: &str) -> &'static str {
    if raw_url.contains("api.e-hentai.org") {
        return "api";
    }
    let path = raw_url.split('?').next().unwrap_or(raw_url);
    if path.contains("/s/") {
        "page_image"
    } else if path.contains("/g/") {
        "gallery"
    } else if raw_url.contains("f_search=") {
        "search"
    } else if path.ends_with("/watched") || path.ends_with("/popular") {
        "listing"
    } else if path.contains(".jpg")
        || path.contains(".png")
        || path.contains(".webp")
        || path.contains(".gif")
        || path.contains("hath")
    {
        "image_cdn"
    } else if path.ends_with('/') || path.ends_with("/exhentai.org") {
        "listing"
    } else {
        "other"
    }
}

pub fn observe_upstream_request(
    endpoint: &str,
    method: &str,
    status: Option<u16>,
    outcome: &str,
    elapsed: Duration,
) {
    let m = global();
    let code = status
        .map(|c| c.to_string())
        .unwrap_or_else(|| "0".to_string());
    m.requests_total
        .with_label_values(&[endpoint, method, &code, outcome])
        .inc();
    m.request_duration
        .with_label_values(&[endpoint, method])
        .observe(elapsed.as_secs_f64());
}

pub fn upstream_inflight(delta: i64) {
    let m = global();
    if delta >= 0 {
        m.inflight_requests.add(delta);
    } else {
        m.inflight_requests.sub(-delta);
    }
}

pub fn observe_response_bytes(endpoint: &str, bytes: usize) {
    if bytes > 0 {
        global()
            .response_bytes
            .with_label_values(&[endpoint])
            .inc_by(bytes as u64);
    }
}

pub fn observe_classification(endpoint: &str, outcome: &str, code: u16) {
    global()
        .classification_total
        .with_label_values(&[endpoint, outcome, &code.to_string()])
        .inc();
}

pub fn observe_upstream_retry(endpoint: &str, reason: &str) {
    global()
        .retries_total
        .with_label_values(&[endpoint, reason])
        .inc();
}

pub fn observe_minio_cache(op: &str, result: &str, elapsed: Duration) {
    let m = global();
    m.minio_cache_requests
        .with_label_values(&[op, result])
        .inc();
    m.minio_cache_duration
        .with_label_values(&[op])
        .observe(elapsed.as_secs_f64());
}

pub fn observe_fetch_cache(result: &str) {
    global()
        .fetch_cache_requests
        .with_label_values(&[result])
        .inc();
}

pub fn set_fetch_cache_entries(n: usize) {
    global().fetch_cache_entries.set(n as i64);
}

pub fn observe_image_cache(kind: &str, result: &str) {
    global()
        .image_cache_requests
        .with_label_values(&[kind, result])
        .inc();
}

pub fn observe_gallery_cache(kind: &str, result: &str) {
    global()
        .gallery_cache_requests
        .with_label_values(&[kind, result])
        .inc();
}

pub fn observe_http(method: &str, route: &str, status: u16, elapsed: Duration, long_running: bool) {
    let m = global();
    m.http_requests_total
        .with_label_values(&[method, route, &status.to_string()])
        .inc();
    if !long_running {
        m.http_request_duration
            .with_label_values(&[method, route])
            .observe(elapsed.as_secs_f64());
    }
}

pub fn reset_for_test() {
    let m = global();
    for c in [
        &m.fetch_cache_requests,
        &m.image_cache_requests,
        &m.gallery_cache_requests,
        &m.minio_cache_requests,
        &m.http_requests_total,
    ] {
        c.reset();
    }
    m.fetch_cache_entries.set(0);
    m.inflight_requests.set(0);
}

static METRICS_TOKEN: OnceLock<String> = OnceLock::new();

pub fn set_metrics_token(token: String) {
    let _ = METRICS_TOKEN.set(token);
}

pub fn metrics_token() -> Option<&'static str> {
    METRICS_TOKEN.get().map(|s| s.as_str())
}
