use lazy_static::lazy_static;
use prometheus::{Encoder, TextEncoder, IntCounter, IntGauge, Registry};

lazy_static! {
    static ref REGISTRY: Registry = Registry::new_custom(Some("foundry".into()), None).unwrap();
    static ref UPLOAD_INSTALLS_TOTAL: IntCounter = IntCounter::new("upload_installs_total", "Number of installs triggered by upload").unwrap();
    static ref DOWNLOAD_INSTALLS_TOTAL: IntCounter = IntCounter::new("download_installs_total", "Number of installs triggered by download").unwrap();
    static ref FOUNDRY_PROCESS_UP: IntGauge = IntGauge::new("foundry_process_up", "1 if the Foundry process is running").unwrap();
}

pub fn init() {
    let _ = REGISTRY.register(Box::new(UPLOAD_INSTALLS_TOTAL.clone()));
    let _ = REGISTRY.register(Box::new(DOWNLOAD_INSTALLS_TOTAL.clone()));
    let _ = REGISTRY.register(Box::new(FOUNDRY_PROCESS_UP.clone()));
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

pub fn render_text_metrics() -> String {
    let encoder = TextEncoder::new();
    let metric_families = REGISTRY.gather();
    let mut buffer = Vec::new();
    encoder.encode(&metric_families, &mut buffer).unwrap_or_default();
    String::from_utf8(buffer).unwrap_or_default()
}
