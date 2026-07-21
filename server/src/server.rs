use crate::config::AppConfig;
use crate::events::{self, ProgressEvent};
use crate::handlers;
use actix_files::Files;
use actix_web::dev::ServiceResponse;
use actix_web::http::{StatusCode, header};
use actix_web::middleware::{ErrorHandlerResponse, ErrorHandlers};
use actix_web::{App, HttpResponse, HttpServer, Result, web};
use std::sync::{Arc, Mutex};
use tokio::sync::{broadcast, oneshot};
use tokio::task::JoinHandle;
use tracing::{debug, info};
use tracing_actix_web::TracingLogger;

pub struct AppState {
    pub shutdown_sender: Arc<Mutex<Option<oneshot::Sender<()>>>>,
    pub event_channel: broadcast::Sender<ProgressEvent>,
}

pub async fn start_server(config: &AppConfig) -> std::io::Result<JoinHandle<std::io::Result<()>>> {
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
    let primary_docs_mgmt_url = format!("http://{}:{}/api/v1/docs", server_host_for_closure, server_port + 1);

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
            .wrap(actix_web::middleware::DefaultHeaders::new().add(("Access-Control-Allow-Origin", "*")))
            // Store the app state
            .app_data(app_state_for_server.clone())
            // Serve the download endpoint and static files
            .route("/download", web::post().to(handlers::download_and_extract))
            .route("/upload", web::post().to(handlers::upload_and_extract))
            .route("/events", web::get().to(events::sse_events))
            // Legacy dev-info redirects to API v1
            .route("/dev-info", web::get().to(|| async {
                actix_web::HttpResponse::Found().insert_header((actix_web::http::header::LOCATION, "/api/v1/dev-info")).finish()
            }))
            // Redirect primary /api/v1/docs to management server (+1 port)
            .route("/api/v1/docs", web::get().to({
                let mgmt_url = mgmt_redirect.clone();
                move || {
                    let url = mgmt_url.clone();
                    async move { actix_web::HttpResponse::Found().insert_header((actix_web::http::header::LOCATION, url)).finish() }
                }
            }))
            .service(Files::new("/", &static_files_dir).index_file("index.html"))
    })
    .bind((server_host.clone(), server_port))?
    .run();

    let server_handle = server.handle();

    // Management server on port + 1 providing lifecycle, status and metrics
    let mgmt_port = server_port + 1;
    let mgmt_server_host = server_host.clone();
    let mgmt_app_state = app_state.clone();
    // Absolute docs URL on the primary server so the management redirect points to a served file
    let docs_url = format!("http://{}:{}/docs.html", server_host, server_port);
    let mgmt = HttpServer::new(move || {
        actix_web::App::new()
            .wrap(TracingLogger::default())
            .wrap(actix_web::middleware::DefaultHeaders::new().add(("Access-Control-Allow-Origin", "*")))
            .app_data(mgmt_app_state.clone())
            .route("/api/v1/manage/status", web::get().to(|| async {
                actix_web::HttpResponse::Ok().json(serde_json::json!({"status":"ok","message":"server running"}))
            }))
            .route("/api/v1/manage/metrics", web::get().to(|| async {
                let body = crate::metrics::render_text_metrics();
                actix_web::HttpResponse::Ok()
                    .insert_header((actix_web::http::header::CONTENT_TYPE, "text/plain; version=0.0.4"))
                    .body(body)
            }))
            // Ingest endpoint for Foundry shim to POST fine-grained metrics/events
            .route("/api/v1/manage/ingest", web::post().to(handlers::ingest_metric))
            // Kubernetes lifecycle and status
            .route("/api/v1/k8s/deploy", web::post().to(handlers::k8s_deploy))
            .route("/api/v1/k8s/scale", web::post().to(handlers::k8s_scale))
            .route("/api/v1/k8s/delete", web::post().to(handlers::k8s_delete))
            .route("/api/v1/k8s/{name}/status", web::get().to(handlers::k8s_status))
            .route("/api/v1/status", web::get().to(handlers::status))
            // API docs and OpenAPI
            .route("/api/v1/openapi.json", web::get().to(|| async {
                match tokio::fs::read_to_string("server/static/openapi.json").await {
                    Ok(s) => actix_web::HttpResponse::Ok().insert_header((actix_web::http::header::CONTENT_TYPE, "application/json")).body(s),
                    Err(_) => actix_web::HttpResponse::NotFound().finish(),
                }
            }))
            .route("/api/v1/docs", web::get().to(|| async {
                match tokio::fs::read_to_string("server/static/docs.html").await {
                    Ok(s) => actix_web::HttpResponse::Ok().insert_header((actix_web::http::header::CONTENT_TYPE, "text/html; charset=utf-8")).body(s),
                    Err(_) => actix_web::HttpResponse::NotFound().finish(),
                }
            }))
            .route("/api/v1/dev-info", web::get().to(handlers::info))
    })
    .bind((mgmt_server_host, mgmt_port))?
    .run();

    // Spawn a task to wait for the shutdown signal for the primary server
    let server_handle_clone = server_handle.clone();
    tokio::spawn(async move {
        if rx.await.is_ok() {
            info!("Received shutdown signal, stopping Actix server");
            server_handle_clone.stop(true).await;
            info!("Actix server stopped, transitioning to process management mode");
        }
    });

    // Spawn management server concurrently
    let _mgmt_handle = mgmt.handle();
    tokio::spawn(async move {
        if let Err(e) = mgmt.await {
            tracing::error!("Management server exited with error: {}", e);
        } else {
            tracing::info!("Management server exited");
        }
    });

    // Setup signal handlers for SIGTERM and SIGINT
    setup_signal_handlers();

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
    info!("  - App UI:        http://{}:{}/  (static files)", server_host, server_port);
    info!("  - Events (SSE):  http://{}:{}/events", server_host, server_port);
    info!("  - Uploader API:  http://{}:{}/upload", server_host, server_port);
    info!("  - API docs:      http://{}:{}/api/v1/docs (OpenAPI at http://{}:{}/api/v1/openapi.json)", server_host, mgmt_port, server_host, mgmt_port);
    info!("  - Management:    http://{}:{}/api/v1/manage/status", server_host, mgmt_port);
    info!("  - Metrics:       http://{}:{}/api/v1/manage/metrics", server_host, mgmt_port);
    info!("  - Ingest:        http://{}:{}/api/v1/manage/ingest  (shim posts here)", server_host, mgmt_port);
    info!("──────────────────────────────────────────────────────────");

    // Start serving now
    Ok(tokio::spawn(server))
}

// Function to redirect 404 responses to the root path
fn redirect_to_root<B>(res: ServiceResponse<B>) -> Result<ErrorHandlerResponse<B>> {
    let response = HttpResponse::Found()
        .insert_header((header::LOCATION, "/"))
        .finish()
        .map_into_right_body();

    Ok(ErrorHandlerResponse::Response(res.into_response(response)))
}

fn setup_signal_handlers() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        use tracing::info;

        // Handle SIGTERM
        tokio::spawn(async move {
            let mut sigterm = signal(SignalKind::terminate()).unwrap();
            sigterm.recv().await;
            info!("Received SIGTERM, initiating shutdown");
            std::process::exit(0);
        });

        // Handle SIGINT
        tokio::spawn(async move {
            let mut sigint = signal(SignalKind::interrupt()).unwrap();
            sigint.recv().await;
            info!("Received SIGINT, initiating shutdown");
            std::process::exit(0);
        });
    }
}
