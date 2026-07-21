mod config;
mod downloader;
mod events;
mod extractor;
mod handlers;
mod initialization;
mod launch;
mod server;
mod utils;
mod metrics;
mod openapi;

use crate::utils::paths;
use tokio::sync::oneshot;
use tracing::{Level, error, info};

use tracing_opentelemetry::OpenTelemetryLayer;
use tracing_subscriber::{layer::SubscriberExt, Registry};
use opentelemetry_otlp::WithExportConfig;

#[actix_web::main]
async fn main() -> std::io::Result<()> {
    // Initialize Prometheus metrics registry
    crate::metrics::init();

    // Initialize tracing with OTEL if configured
    let otel_endpoint = std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT").ok().or_else(|| std::env::var("OTEL_ENDPOINT").ok());
    if let Some(endpoint) = otel_endpoint {
        // Configure OTLP exporter over tonic gRPC
        let exporter = opentelemetry_otlp::new_exporter()
            .tonic()
            .with_endpoint(endpoint.clone());

        match opentelemetry_otlp::new_pipeline().tracing().with_exporter(exporter).install_simple() {
            Ok(tracer) => {
                let otel_layer = tracing_opentelemetry::layer().with_tracer(tracer);
                let fmt_layer = tracing_subscriber::fmt::layer();
                let subscriber = Registry::default().with(fmt_layer).with(otel_layer);
                tracing::subscriber::set_global_default(subscriber).expect("Failed to set global subscriber");
                info!("OTEL configured to {}", endpoint);
            }
            Err(e) => {
                tracing_subscriber::fmt()
                    .with_max_level(Level::DEBUG)
                    .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
                    .with_writer(std::io::stdout)
                    .init();
                error!("Failed to initialize OTLP exporter: {}", e);
            }
        }
    } else {
        // No OTEL configured — regular tracing
        tracing_subscriber::fmt()
            .with_max_level(Level::DEBUG)
            .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
            .with_writer(std::io::stdout)
            .init();
    }

    info!("Logging initialized at DEBUG level");

    // Load application configuration
    let app_config = config::AppConfig::from_env();

    // Run initialization checks and setup from the old run.sh
    if let Err(e) = initialization::initialize(&app_config) {
        error!("Initialization failed: {}", e);
        return Err(std::io::Error::new(
            std::io::ErrorKind::Other,
            e.to_string(),
        ));
    }

    // If there's a cached last_installed.zip and REINSTALL_LAST_ZIP is enabled, extract it
    let reinstall_enabled = std::env::var("REINSTALL_LAST_ZIP").unwrap_or_else(|_| "1".to_string());
    let last_zip = format!("{}/last_installed.zip", &*paths::DATA_DIR);
    if reinstall_enabled != "0" && !paths::FOUNDRY_SCRIPT_PATH.exists() && std::path::Path::new(&last_zip).exists() {
        info!("Found cached installer at {} and no Foundry detected - reinstall enabled", last_zip);
        let target = app_config.target_dir.clone();
        // Create a temporary event channel for extraction progress (no subscribers)
        let (event_tx, _event_rx) = tokio::sync::broadcast::channel::<crate::events::ProgressEvent>(10);
        match crate::extractor::ExtractorService::extract_zip(last_zip.clone(), target, event_tx).await {
            Ok(_) => info!("Reinstalled from cached archive: {}", last_zip),
            Err(e) => {
                error!("Failed to reinstall from cached archive {}: {}", last_zip, e);
                // Avoid retry loops on a bad cached ZIP: rename the file so it's not retried automatically
                let failed_name = format!("{}/last_installed.zip.failed-{}", &*paths::DATA_DIR, chrono::Utc::now().format("%Y%m%dT%H%M%SZ"));
                if let Err(rename_err) = std::fs::rename(&last_zip, &failed_name) {
                    error!("Failed to rename bad cached archive {} -> {}: {}", last_zip, failed_name, rename_err);
                } else {
                    info!("Renamed bad cached archive to {} to avoid repeated failed reinstalls", failed_name);
                }
            }
        }
    }

    // Check if we should directly launch Foundry
    if paths::FOUNDRY_SCRIPT_PATH.exists() {
        info!("Foundry main.js detected, skipping Actix server and launching Foundry directly");
        launch::launch_foundry_process(None, &app_config).await;
        return Ok(());
    }

    // Log configuration settings
    info!("Serving static files from: {}", app_config.static_files_dir);
    info!("Downloading files to: {}", app_config.target_dir);

    // Create a channel for shutting down Foundry when needed
    let (_foundry_tx, foundry_rx) = oneshot::channel::<()>();

    // Pre-flight port availability check to provide clearer error messages when ports are already in use
    let addr = format!("{}:{}", app_config.server_host, app_config.server_port);
    match std::net::TcpListener::bind(&addr) {
        Ok(l) => {
            // Successfully bound — drop the listener immediately to free the port for Actix
            drop(l);
        }
        Err(e) => {
            error!("Port {} is unavailable: {}. Is another instance running?", addr, e);
            return Err(std::io::Error::new(std::io::ErrorKind::AddrInUse, format!("Port {} is unavailable: {}", addr, e)));
        }
    }
    // Also check mgmt port (server_port + 1)
    let mgmt_addr = format!("{}:{}", app_config.server_host, app_config.server_port + 1);
    match std::net::TcpListener::bind(&mgmt_addr) {
        Ok(l) => drop(l),
        Err(e) => {
            error!("Management port {} is unavailable: {}. Is another instance running?", mgmt_addr, e);
            return Err(std::io::Error::new(std::io::ErrorKind::AddrInUse, format!("Management port {} is unavailable: {}", mgmt_addr, e)));
        }
    }

    // Start the HTTP server
    let server_handle = server::start_server(&app_config).await?;

    // Wait for the server to complete (after receiving shutdown signal)
    // Fix: Explicitly acknowledge the Result with let _
    let _ = server_handle.await?;
    info!("Actix server has terminated, launching Foundry VTT");

    // After server stops, launch Foundry directly with the shutdown channel
    launch::launch_foundry_process(Some(foundry_rx), &app_config).await;

    Ok(())
}
