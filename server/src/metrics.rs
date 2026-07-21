use lazy_static::lazy_static;
use std::sync::atomic::{AtomicU64, Ordering};

lazy_static! {
    pub static ref UPLOAD_INSTALLS_TOTAL: AtomicU64 = AtomicU64::new(0);
    pub static ref DOWNLOAD_INSTALLS_TOTAL: AtomicU64 = AtomicU64::new(0);
}

pub fn inc_upload_install() {
    UPLOAD_INSTALLS_TOTAL.fetch_add(1, Ordering::Relaxed);
}

pub fn inc_download_install() {
    DOWNLOAD_INSTALLS_TOTAL.fetch_add(1, Ordering::Relaxed);
}

pub fn render_text_metrics() -> String {
    format!(
        "# HELP foundry_upload_installs_total Number of installs triggered by upload\n# TYPE foundry_upload_installs_total counter\nfoundry_upload_installs_total {}\n# HELP foundry_download_installs_total Number of installs triggered by download\n# TYPE foundry_download_installs_total counter\nfoundry_download_installs_total {}\n",
        UPLOAD_INSTALLS_TOTAL.load(Ordering::Relaxed),
        DOWNLOAD_INSTALLS_TOTAL.load(Ordering::Relaxed)
    )
}
