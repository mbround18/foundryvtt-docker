use crate::config::AppConfig;
use crate::events::{self, ProgressEvent};
use crate::handlers;
use actix_files::Files;
use actix_web::dev::ServiceResponse;
use actix_web::http::{StatusCode, header};
use actix_web::middleware::{ErrorHandlerResponse, ErrorHandlers};
use actix_web::{App, HttpResponse, HttpServer, Result, web};
use std::sync::{Arc, Mutex};
use tokio::sync::{broadcast, oneshot, watch};
use tokio::task::JoinHandle;
use tracing::{debug, info};
use tracing_actix_web::TracingLogger;

pub struct AppState {
    pub shutdown_sender: Arc<Mutex<Option<oneshot::Sender<()>>>>,
    pub event_channel: broadcast::Sender<ProgressEvent>,
}

pub async fn start_server(
    config: &AppConfig,
    process_shutdown_rx: watch::Receiver<bool>,
) -> std::io::Result<JoinHandle<std::io::Result<()>>> {
    // Create a channel for shutting down the server
    let (tx, rx) = oneshot::channel::<()>();

    // Wrap the Sender in Arc<Mutex<Option<...>>> so it can be shared and taken
    let shared_tx = Arc::new(Mutex::new(Some(tx)));

    // Create a broadcast channel for SSE events
    let (event_tx, _) = broadcast::channel::<ProgressEvent>(100);

    let app_state = web::Data::new(AppState {
        shutdown_sender: Arc::clone(&shared_tx),
        event_channel: event_tx.clone(),
    });

    info!(
        "Server is running on {}:{}",
        config.server_host, config.server_port
    );
    debug!("Debug logging is enabled");

    // Clone the values we need inside the closure to avoid lifetime issues
    let static_files_dir = config.static_files_dir.clone();
    let server_host = config.server_host.clone();
    let server_port = config.server_port;

    // Prepare a mgmt URL clone so the closure doesn't move `server_host`
    let server_host_for_closure = server_host.clone();
    let primary_docs_mgmt_url = format!(
        "http://{}:{}/api/v1/docs",
        server_host_for_closure,
        server_port + 1
    );

    // Primary application server
    let app_state_for_server = app_state.clone();
    let server = HttpServer::new(move || {
        let mgmt_redirect = primary_docs_mgmt_url.clone();
        App::new()
            // Logging for Actix with more details
            .wrap(TracingLogger::default())
            // Add error handlers for 404 Not Found errors to redirect to root
            .wrap(ErrorHandlers::new().handler(StatusCode::NOT_FOUND, redirect_to_root))
            // Allow CORS for all origins (simple wildcard)
            .wrap(
                actix_web::middleware::DefaultHeaders::new()
                    .add(("Access-Control-Allow-Origin", "*")),
            )
            // Store the app state
            .app_data(app_state_for_server.clone())
            // Serve the download endpoint and static files
            .route("/download", web::post().to(handlers::download_and_extract))
            .route("/upload", web::post().to(handlers::upload_and_extract))
            .route("/events", web::get().to(events::sse_events))
            // Legacy dev-info redirects to API v1
            .route(
                "/dev-info",
                web::get().to(|| async {
                    actix_web::HttpResponse::Found()
                        .insert_header((actix_web::http::header::LOCATION, "/api/v1/info"))
                        .finish()
                }),
            )
            // Redirect primary /api/v1/docs to management server (+1 port)
            .route(
                "/api/v1/docs",
                web::get().to({
                    let mgmt_url = mgmt_redirect.clone();
                    move || {
                        let url = mgmt_url.clone();
                        async move {
                            actix_web::HttpResponse::Found()
                                .insert_header((actix_web::http::header::LOCATION, url))
                                .finish()
                        }
                    }
                }),
            )
            .service(Files::new("/", &static_files_dir).index_file("index.html"))
    })
    // We handle SIGINT/SIGTERM ourselves (see main.rs's shutdown watch channel) so
    // that receiving one gracefully kills the Foundry child too, not just this
    // server. Actix's own default signal handling would otherwise race with (and
    // can appear to swallow) that, since it does its own internal graceful
    // shutdown without ending the process.
    .disable_signals()
    .bind((server_host.clone(), server_port))?
    .run();

    let server_handle = server.handle();

    // Management server on port + 1 providing lifecycle, status and metrics
    let mgmt = build_mgmt_server(config, app_state.clone())?;
    let mgmt_handle = mgmt.handle();

    // Spawn a task to wait for the shutdown signal for the primary server
    let server_handle_clone = server_handle.clone();
    tokio::spawn(async move {
        if rx.await.is_ok() {
            info!("Received shutdown signal, stopping Actix server");
            server_handle_clone.stop(true).await;
            info!("Actix server stopped, transitioning to process management mode");
        }
    });

    // Also stop both servers on a process-wide shutdown (SIGINT/SIGTERM)
    let mut sig_rx_primary = process_shutdown_rx.clone();
    let server_handle_for_sig = server_handle.clone();
    tokio::spawn(async move {
        if sig_rx_primary.changed().await.is_ok() && *sig_rx_primary.borrow() {
            info!("Shutdown requested, stopping installer server");
            server_handle_for_sig.stop(true).await;
        }
    });
    let mut sig_rx_mgmt = process_shutdown_rx.clone();
    let mgmt_handle_for_sig = mgmt_handle.clone();
    tokio::spawn(async move {
        if sig_rx_mgmt.changed().await.is_ok() && *sig_rx_mgmt.borrow() {
            info!("Shutdown requested, stopping management server");
            mgmt_handle_for_sig.stop(true).await;
        }
    });

    // Spawn management server concurrently
    tokio::spawn(async move {
        if let Err(e) = mgmt.await {
            tracing::error!("Management server exited with error: {}", e);
        } else {
            tracing::info!("Management server exited");
        }
    });

    // Generate OpenAPI JSON at startup and write to static/openapi.json for the docs UI
    // Use the OpenApi trait provided by utoipa
    use utoipa::OpenApi as _;
    if let Ok(openapi_json) = serde_json::to_string_pretty(&crate::openapi::ApiDoc::openapi()) {
        let _ = tokio::fs::write("server/static/openapi.json", openapi_json).await;
    }

    // Friendly startup summary for users (log before serve)
    let mgmt_port = server_port + 1;
    info!("──────────────────────────────────────────────────────────");
    info!("Foundry watcher running:");
    info!(
        "  - App UI:        http://{}:{}/  (static files)",
        server_host, server_port
    );
    info!(
        "  - Events (SSE):  http://{}:{}/events",
        server_host, server_port
    );
    info!(
        "  - Uploader API:  http://{}:{}/upload",
        server_host, server_port
    );
    info!(
        "  - API docs:      http://{}:{}/api/v1/docs (OpenAPI at http://{}:{}/api/v1/openapi.json)",
        server_host, mgmt_port, server_host, mgmt_port
    );
    info!(
        "  - Management:    http://{}:{}/api/v1/manage/status",
        server_host, mgmt_port
    );
    info!(
        "  - Metrics:       http://{}:{}/api/v1/manage/metrics",
        server_host, mgmt_port
    );
    info!(
        "  - Ingest:        http://{}:{}/api/v1/manage/ingest  (shim posts here)",
        server_host, mgmt_port
    );
    info!("──────────────────────────────────────────────────────────");

    // Start serving now
    Ok(tokio::spawn(server))
}

/// Builds (binds, but does not spawn) the management server: status, metrics,
/// k8s probes, ingest, and API docs. Shared by `start_server` (normal boot,
/// alongside the primary installer server) and `start_mgmt_only` (Foundry
/// already installed - we skip the primary server entirely since Foundry binds
/// the same port itself, but monitoring should stay up either way).
fn build_mgmt_server(
    config: &AppConfig,
    app_state: web::Data<AppState>,
) -> std::io::Result<actix_web::dev::Server> {
    let mgmt_port = config.server_port + 1;
    let mgmt_server_host = config.server_host.clone();

    let mgmt = HttpServer::new(move || {
        actix_web::App::new()
            .wrap(TracingLogger::default())
            .wrap(
                actix_web::middleware::DefaultHeaders::new()
                    .add(("Access-Control-Allow-Origin", "*")),
            )
            .app_data(app_state.clone())
            .route(
                "/api/v1/manage/status",
                web::get().to(|| async {
                    actix_web::HttpResponse::Ok()
                        .json(serde_json::json!({"status":"ok","message":"server running"}))
                }),
            )
            .route(
                "/api/v1/manage/metrics",
                web::get().to(|| async {
                    let body = crate::metrics::render_text_metrics();
                    actix_web::HttpResponse::Ok()
                        .insert_header((
                            actix_web::http::header::CONTENT_TYPE,
                            "text/plain; version=0.0.4",
                        ))
                        .body(body)
                }),
            )
            // Ingest endpoint for Foundry shim to POST fine-grained metrics/events
            .route(
                "/api/v1/manage/ingest",
                web::post().to(handlers::ingest_metric),
            )
            // Kubernetes probes
            .route("/api/v1/k8s/live", web::get().to(handlers::k8s_live))
            .route("/api/v1/k8s/ready", web::get().to(handlers::k8s_ready))
            .route("/api/v1/k8s/startup", web::get().to(handlers::k8s_startup))
            .route("/api/v1/status", web::get().to(handlers::status))
            // API docs and OpenAPI
            .route(
                "/api/v1/openapi.json",
                web::get().to(|| async {
                    match tokio::fs::read_to_string("server/static/openapi.json").await {
                        Ok(s) => actix_web::HttpResponse::Ok()
                            .insert_header((
                                actix_web::http::header::CONTENT_TYPE,
                                "application/json",
                            ))
                            .body(s),
                        Err(_) => actix_web::HttpResponse::NotFound().finish(),
                    }
                }),
            )
            .route(
                "/api/v1/docs",
                web::get().to(|| async {
                    match tokio::fs::read_to_string("server/static/docs.html").await {
                        Ok(s) => actix_web::HttpResponse::Ok()
                            .insert_header((
                                actix_web::http::header::CONTENT_TYPE,
                                "text/html; charset=utf-8",
                            ))
                            .body(s),
                        Err(_) => actix_web::HttpResponse::NotFound().finish(),
                    }
                }),
            )
            .route("/api/v1/info", web::get().to(handlers::info))
    })
    .disable_signals()
    .bind((mgmt_server_host, mgmt_port))?
    .run();

    Ok(mgmt)
}

/// Starts only the management server (status/metrics/k8s probes/docs), with no
/// installer state (nothing to shut down - `shutdown_sender` is `None`, so
/// `k8s_ready` falls back to the `foundry_process_up` gauge). Used when main.js
/// is already present at boot: we skip the primary/installer server (Foundry
/// will bind the same `server_port` itself) but monitoring should stay up.
pub async fn start_mgmt_only(
    config: &AppConfig,
    process_shutdown_rx: watch::Receiver<bool>,
) -> std::io::Result<JoinHandle<std::io::Result<()>>> {
    let app_state = web::Data::new(AppState {
        shutdown_sender: Arc::new(Mutex::new(None)),
        event_channel: broadcast::channel::<ProgressEvent>(100).0,
    });

    let mgmt = build_mgmt_server(config, app_state)?;
    let mgmt_handle = mgmt.handle();

    let mut sig_rx = process_shutdown_rx;
    tokio::spawn(async move {
        if sig_rx.changed().await.is_ok() && *sig_rx.borrow() {
            info!("Shutdown requested, stopping management server");
            mgmt_handle.stop(true).await;
        }
    });

    use utoipa::OpenApi as _;
    if let Ok(openapi_json) = serde_json::to_string_pretty(&crate::openapi::ApiDoc::openapi()) {
        let _ = tokio::fs::write("server/static/openapi.json", openapi_json).await;
    }

    info!(
        "Management server running (Foundry already installed - status/metrics/probes only) on {}:{}",
        config.server_host,
        config.server_port + 1
    );

    Ok(tokio::spawn(mgmt))
}

// Function to redirect 404 responses to the root path
fn redirect_to_root<B>(res: ServiceResponse<B>) -> Result<ErrorHandlerResponse<B>> {
    let response = HttpResponse::Found()
        .insert_header((header::LOCATION, "/"))
        .finish()
        .map_into_right_body();

    Ok(ErrorHandlerResponse::Response(res.into_response(response)))
}
