use lazy_static::lazy_static;
use prometheus::{
    Encoder, Histogram, HistogramVec, IntCounter, IntCounterVec, IntGauge, Registry, TextEncoder,
};

lazy_static! {
    static ref REGISTRY: Registry = Registry::new_custom(Some("foundry".into()), None).unwrap();
    static ref UPLOAD_INSTALLS_TOTAL: IntCounter = IntCounter::new("upload_installs_total", "Number of installs triggered by upload").unwrap();
    static ref DOWNLOAD_INSTALLS_TOTAL: IntCounter = IntCounter::new("download_installs_total", "Number of installs triggered by download").unwrap();
    static ref FOUNDRY_PROCESS_UP: IntGauge = IntGauge::new("foundry_process_up", "1 if the Foundry process is running").unwrap();

    // HTTP metrics
    static ref HTTP_REQUESTS_TOTAL: IntCounterVec = IntCounterVec::new(
        prometheus::opts!("http_requests_total", "HTTP requests processed"),
        &["method", "status", "path"]
    ).unwrap();
    static ref HTTP_REQUEST_DURATION_SECONDS: HistogramVec = HistogramVec::new(
        prometheus::histogram_opts!("http_request_duration_seconds", "HTTP request durations in seconds"),
        &["method", "path"]
    ).unwrap();

    // Socket metrics
    static ref SOCKET_CONNECTIONS: IntCounter = IntCounter::new("socket_connections_total", "Total socket.io connections").unwrap();
    static ref SOCKET_ACTIVE: IntGauge = IntGauge::new("socket_active_connections", "Currently active socket.io connections").unwrap();
}

pub fn init() {
    let _ = REGISTRY.register(Box::new(UPLOAD_INSTALLS_TOTAL.clone()));
    let _ = REGISTRY.register(Box::new(DOWNLOAD_INSTALLS_TOTAL.clone()));
    let _ = REGISTRY.register(Box::new(FOUNDRY_PROCESS_UP.clone()));
    let _ = REGISTRY.register(Box::new(HTTP_REQUESTS_TOTAL.clone()));
    let _ = REGISTRY.register(Box::new(HTTP_REQUEST_DURATION_SECONDS.clone()));
    let _ = REGISTRY.register(Box::new(SOCKET_CONNECTIONS.clone()));
    let _ = REGISTRY.register(Box::new(SOCKET_ACTIVE.clone()));
}

pub fn inc_upload_install() {
    UPLOAD_INSTALLS_TOTAL.inc();
}

pub fn inc_download_install() {
    DOWNLOAD_INSTALLS_TOTAL.inc();
}

pub fn set_foundry_up(up: bool) {
    if up {
        FOUNDRY_PROCESS_UP.set(1);
    } else {
        FOUNDRY_PROCESS_UP.set(0);
    }
}

pub fn record_http(method: &str, path: &str, status: &str, duration_secs: f64) {
    HTTP_REQUESTS_TOTAL
        .with_label_values(&[method, status, path])
        .inc();
    HTTP_REQUEST_DURATION_SECONDS
        .with_label_values(&[method, path])
        .observe(duration_secs);
}

pub fn socket_connected() {
    SOCKET_CONNECTIONS.inc();
    SOCKET_ACTIVE.inc();
}

pub fn socket_disconnected() {
    SOCKET_ACTIVE.dec();
}

pub fn render_text_metrics() -> String {
    let encoder = TextEncoder::new();
    let metric_families = REGISTRY.gather();
    let mut buffer = Vec::new();
    encoder
        .encode(&metric_families, &mut buffer)
        .unwrap_or_default();
    String::from_utf8(buffer).unwrap_or_default()
}

/// Return the current integer value of the foundry_process_up gauge (0 or 1)
pub fn get_foundry_up() -> i64 {
    FOUNDRY_PROCESS_UP.get() as i64
}
