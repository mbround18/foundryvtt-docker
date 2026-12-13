use crate::downloader::DownloadService;
use crate::events::ProgressEvent;
use crate::extractor::ExtractorService;
use crate::server::AppState;
use actix_multipart::Multipart;
use actix_web::{HttpResponse, Responder, web};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;
use tokio::fs;
use tokio::io::AsyncWriteExt;
use tokio::sync::broadcast;
use tracing::{debug, error, info, warn};
use utoipa::ToSchema;

#[derive(Deserialize, ToSchema)]
pub struct UrlPayload {
    pub url: String,
}

#[derive(Serialize, ToSchema)]
pub struct SuccessResponse {
    pub message: String,
}

#[derive(Serialize, ToSchema)]
pub struct ErrorResponse {
    pub error: String,
}

#[derive(Deserialize, ToSchema)]
pub struct IngestMetric {
    #[schema(example = "http")]
    pub r#type: Option<String>,
    pub method: Option<String>,
    pub path: Option<String>,
    pub status: Option<u16>,
    pub duration_ms: Option<f64>,
    pub event: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct BuildInfo {
    /// Git commit SHA this binary was built from (GITHUB_SHA in CI)
    pub sha: String,
    /// Git branch or tag this binary was built from (GITHUB_REF_NAME in CI)
    pub r#ref: String,
    /// GitHub "owner/repo" this binary was built from (GITHUB_REPOSITORY in CI)
    pub repository: String,
}

#[utoipa::path(
    get,
    path = "/api/v1/info",
    responses(
        (status = 200, description = "Build info: git sha, ref, and repository", body = BuildInfo)
    )
)]
pub async fn info() -> impl Responder {
    // Baked in at compile time by build.rs - see server/build.rs. Only the
    // non-sensitive GITHUB_* values (sha, ref, repository) are captured; no
    // other env vars or secrets are read or exposed here.
    HttpResponse::Ok().json(BuildInfo {
        sha: env!("BUILD_GIT_SHA").to_string(),
        r#ref: env!("BUILD_GIT_REF").to_string(),
        repository: env!("BUILD_REPOSITORY").to_string(),
    })
}

// Helper functions to reduce code duplication

/// Ensures the target directory exists and returns its path
async fn ensure_target_directory(
    event_tx: &broadcast::Sender<ProgressEvent>,
) -> Result<String, HttpResponse> {
    let target_directory = crate::config::get_target_directory();
    debug!("Target directory for extraction: {}", target_directory);

    // Ensure target directory exists
    if !Path::new(&target_directory).exists() {
        if let Err(e) = fs::create_dir_all(&target_directory).await {
            error!("Failed to create target directory: {}", e);
            let _ = event_tx.send(ProgressEvent::new(
                "error",
                &format!("Failed to create target directory: {}", e),
                None,
            ));
            return Err(HttpResponse::InternalServerError().json(ErrorResponse {
                error: format!("Failed to create target directory: {}", e),
            }));
        }
        info!("Created target directory: {}", target_directory);
    }

    Ok(target_directory)
}

/// Extracts a ZIP archive and cleans up the source file
async fn extract_and_cleanup(
    archive_path: String,
    target_directory: String,
    event_tx: broadcast::Sender<ProgressEvent>,
) -> Result<(), HttpResponse> {
    // Send extraction started event
    let _ = event_tx.send(ProgressEvent::new(
        "extracting",
        "Extracting archive...",
        Some(60.0),
    ));

    // Extract the archive
    if let Err(e) = ExtractorService::extract_zip(
        archive_path.clone(),
        target_directory.clone(),
        event_tx.clone(),
    )
    .await
    {
        error!("Extraction error: {}", e);
        let _ = event_tx.send(ProgressEvent::new(
            "error",
            &format!("Failed to extract file: {}", e),
            None,
        ));
        return Err(HttpResponse::InternalServerError().json(ErrorResponse {
            error: format!("Failed to extract file: {}", e),
        }));
    }

    // Cleanup just the zip file, not other content
    let _ = event_tx.send(ProgressEvent::new(
        "cleanup",
        "Cleaning up temporary files...",
        Some(90.0),
    ));

    // Optionally cache the last installed zip into the DATA_DIR for reinstall-on-restart
    let cache_enabled = std::env::var("CACHE_LAST_ZIP").unwrap_or_else(|_| "1".to_string());
    if cache_enabled != "0" {
        let data_dir = &*crate::utils::paths::DATA_DIR;
        let dest = format!("{}/last_installed.zip", data_dir);
        match fs::copy(&archive_path, &dest).await {
            Ok(_) => info!("Cached last installed archive to {}", dest),
            Err(e) => warn!("Failed to cache last installed archive to {}: {}", dest, e),
        }

        // Inject the instrumentation shim into the extracted Foundry app. This also
        // runs again before every launch (see launch.rs) since a fresh extraction
        // isn't the only path to a runnable main.js - restarts with an
        // already-installed Foundry skip straight to launching.
        if let Some(foundry_script) = crate::utils::find_foundry_script() {
            crate::utils::ensure_instrumentation_shim(&foundry_script).await;
        }
    }

    if let Err(e) = fs::remove_file(&archive_path).await {
        error!("Failed to delete temporary zip file: {}", e);
        // Continue despite cleanup failure
    } else {
        info!("Deleted temporary zip file: {}", archive_path);
    }

    Ok(())
}

#[utoipa::path(
    post,
    path = "/api/v1/manage/ingest",
    request_body = IngestMetric,
    responses(
        (status = 200, description = "Ingested", body = SuccessResponse)
    )
)]
pub async fn ingest_metric(body: web::Json<Value>) -> impl Responder {
    // Accepts simple events from the Foundry shim, e.g. {"type":"http","method":"GET","path":"/","status":"200","duration_ms":12}
    if let Some(t) = body.get("type").and_then(|v| v.as_str()) {
        match t {
            "http" => {
                let method = body.get("method").and_then(|v| v.as_str()).unwrap_or("GET");
                let path = body.get("path").and_then(|v| v.as_str()).unwrap_or("/");
                let status = body
                    .get("status")
                    .and_then(|v| v.as_u64())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "0".to_string());
                let duration_ms = body
                    .get("duration_ms")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0);
                crate::metrics::record_http(method, path, &status, duration_ms / 1000.0);
            }
            "socket" => {
                if let Some(ev) = body.get("event").and_then(|v| v.as_str()) {
                    match ev {
                        "connect" => crate::metrics::socket_connected(),
                        "disconnect" => crate::metrics::socket_disconnected(),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    HttpResponse::Ok().json(SuccessResponse {
        message: "ingested".to_string(),
    })
}

/// Completes the installation process by checking for Foundry and shutting down the installer
async fn complete_installation(
    event_tx: broadcast::Sender<ProgressEvent>,
    app_state: web::Data<AppState>,
    success_message: &str,
) -> HttpResponse {
    // Check for foundry script existence at whichever layout the archive extracted to,
    // and parse its version out of the sibling package.json if possible.
    let foundry_script_path = crate::utils::find_foundry_script();
    let foundry_version = crate::utils::foundry_version();
    match (&foundry_script_path, &foundry_version) {
        (Some(path), Some(version)) => {
            info!(
                "Foundry VTT v{} detected after extraction: {}",
                version,
                path.display()
            );
            let _ = event_tx.send(ProgressEvent::new(
                "installing",
                &format!("Installing Foundry VTT v{}...", version),
                Some(95.0),
            ));
        }
        (Some(path), None) => {
            info!(
                "Foundry main.js detected after extraction: {} (version unknown)",
                path.display()
            );
        }
        (None, _) => {
            warn!("Foundry main.js not found at any known path after extraction");
        }
    }

    // Send completion event
    let complete_message = match &foundry_version {
        Some(version) => format!(
            "Download and extraction complete! Installed Foundry VTT v{}.",
            version
        ),
        None => "Download and extraction complete!".to_string(),
    };
    let _ = event_tx.send(ProgressEvent::new(
        "complete",
        &complete_message,
        Some(100.0),
    ));

    // Tell clients we're handing off to Foundry, then shut the installer server
    // down so main.rs falls through to launch_foundry_process(). The frontend
    // waits 30s after the "complete" event before it starts polling for Foundry,
    // so a short grace period here just ensures this response and the SSE
    // "transition" message make it out before the server stops accepting requests.
    let _ = event_tx.send(ProgressEvent::new(
        "transition",
        "Installation complete — restarting to launch Foundry",
        Some(100.0),
    ));

    let shutdown_sender = app_state.shutdown_sender.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        let sender = shutdown_sender.lock().unwrap().take();
        if let Some(sender) = sender {
            info!("Installation complete, shutting down installer server to launch Foundry");
            let _ = sender.send(());
        } else {
            warn!("Shutdown sender already taken; skipping duplicate shutdown trigger");
        }
    });

    let final_message = match &foundry_version {
        Some(version) => format!("{} (Foundry VTT v{})", success_message, version),
        None => success_message.to_string(),
    };

    HttpResponse::Ok().json(SuccessResponse {
        message: final_message,
    })
}

#[utoipa::path(
    post,
    path = "/download",
    request_body = UrlPayload,
    responses(
        (status = 200, description = "Download started", body = SuccessResponse),
        (status = 500, description = "Error", body = ErrorResponse)
    )
)]
pub async fn download_and_extract(
    url_payload: web::Json<UrlPayload>,
    app_state: web::Data<AppState>,
) -> impl Responder {
    let url = url_payload.url.clone();
    let event_tx = app_state.event_channel.clone();

    info!("Received request to download and extract from URL: {}", url);

    // Send initial progress event
    let _ = event_tx.send(ProgressEvent::new(
        "start",
        &format!("Starting download from {}", url),
        Some(0.0),
    ));

    // Ensure target directory exists
    let target_directory = match ensure_target_directory(&event_tx).await {
        Ok(dir) => dir,
        Err(response) => return response,
    };

    let archive_path = format!("{}/archive.zip", target_directory);
    debug!("Archive will be saved to: {}", archive_path);

    // Send download started event
    let _ = event_tx.send(ProgressEvent::new(
        "downloading",
        "Downloading archive...",
        Some(10.0),
    ));

    // Download the archive
    if let Err(e) =
        DownloadService::download_file_from_url(&url, &archive_path, event_tx.clone()).await
    {
        error!("Download error: {}", e);
        let _ = event_tx.send(ProgressEvent::new(
            "error",
            &format!("Failed to download file: {}", e),
            None,
        ));
        return HttpResponse::InternalServerError().json(ErrorResponse {
            error: format!("Failed to download file: {}", e),
        });
    }

    // Verify file exists and has content before extraction
    match fs::metadata(&archive_path).await {
        Ok(metadata) => {
            let size_bytes = metadata.len();
            if size_bytes == 0 {
                error!("Downloaded file is empty (0 bytes)");
                let _ = event_tx.send(ProgressEvent::new(
                    "error",
                    "Downloaded file is empty",
                    None,
                ));
                return HttpResponse::InternalServerError().json(ErrorResponse {
                    error: "Downloaded file is empty".to_string(),
                });
            }
            info!("Downloaded file size: {} bytes", size_bytes);
            let _ = event_tx.send(ProgressEvent::new(
                "downloaded",
                &format!("Download complete: {} bytes", size_bytes),
                Some(50.0),
            ));
        }
        Err(e) => {
            error!("Failed to check downloaded file: {}", e);
            let _ = event_tx.send(ProgressEvent::new(
                "error",
                &format!("Failed to verify downloaded file: {}", e),
                None,
            ));
            return HttpResponse::InternalServerError().json(ErrorResponse {
                error: format!("Failed to verify downloaded file: {}", e),
            });
        }
    }

    // Extract and cleanup
    if let Err(response) = extract_and_cleanup(
        archive_path.clone(),
        target_directory.clone(),
        event_tx.clone(),
    )
    .await
    {
        return response;
    }

    info!(
        "Successfully downloaded and extracted content from: {}",
        url
    );

    // Increment download metric
    crate::metrics::inc_download_install();

    // Complete installation
    complete_installation(
        event_tx,
        app_state,
        &format!("Downloaded and extracted content from: {}", url),
    )
    .await
}

#[utoipa::path(
    post,
    path = "/upload",
    responses(
        (status = 200, description = "Upload accepted", body = SuccessResponse),
        (status = 400, description = "Bad Request", body = ErrorResponse),
        (status = 500, description = "Error", body = ErrorResponse),
    )
)]
pub async fn upload_and_extract(
    mut payload: Multipart,
    app_state: web::Data<AppState>,
) -> impl Responder {
    let event_tx = app_state.event_channel.clone();

    info!("Received file upload request");

    // Send initial progress event
    let _ = event_tx.send(ProgressEvent::new(
        "start",
        "Starting file upload process",
        Some(0.0),
    ));

    // Ensure target directory exists
    let target_directory = match ensure_target_directory(&event_tx).await {
        Ok(dir) => dir,
        Err(response) => return response,
    };

    let archive_path = format!("{}/archive.zip", target_directory);
    debug!("Archive will be saved to: {}", archive_path);

    // Process the uploaded file
    let mut file = match fs::File::create(&archive_path).await {
        Ok(file) => file,
        Err(e) => {
            error!("Failed to create file: {}", e);
            let _ = event_tx.send(ProgressEvent::new(
                "error",
                &format!("Failed to create file: {}", e),
                None,
            ));
            return HttpResponse::InternalServerError().json(ErrorResponse {
                error: format!("Failed to create file: {}", e),
            });
        }
    };

    let mut total_bytes = 0;
    let mut field_name = String::new();

    // Process uploaded file chunks
    while let Some(field_result) = payload.next().await {
        let mut field = match field_result {
            Ok(field) => field,
            Err(e) => {
                error!("Error getting multipart field: {}", e);
                let _ = event_tx.send(ProgressEvent::new(
                    "error",
                    &format!("Upload error: {}", e),
                    None,
                ));
                return HttpResponse::InternalServerError().json(ErrorResponse {
                    error: format!("Upload error: {}", e),
                });
            }
        };

        field_name = field.name().unwrap_or("unknown").to_string();
        let _ = event_tx.send(ProgressEvent::new(
            "uploading",
            "Uploading file...",
            Some(10.0),
        ));

        // Process uploaded chunks
        let mut field_bytes = 0;
        while let Some(chunk) = field.next().await {
            let data = match chunk {
                Ok(data) => data,
                Err(e) => {
                    error!("Error getting next chunk: {}", e);
                    let _ = event_tx.send(ProgressEvent::new(
                        "error",
                        &format!("Upload error: {}", e),
                        None,
                    ));
                    return HttpResponse::InternalServerError().json(ErrorResponse {
                        error: format!("Upload error: {}", e),
                    });
                }
            };

            field_bytes += data.len() as u64;
            total_bytes += data.len() as u64;

            // Write chunk to file
            if let Err(e) = file.write_all(&data).await {
                error!("Failed to write to file: {}", e);
                let _ = event_tx.send(ProgressEvent::new(
                    "error",
                    &format!("Error writing to file: {}", e),
                    None,
                ));
                return HttpResponse::InternalServerError().json(ErrorResponse {
                    error: format!("Error writing to file: {}", e),
                });
            }

            // Update progress (scaling between 10-50%)
            if field_bytes % (512 * 1024) == 0 {
                // Update every 512KB
                let progress = 10.0 + (field_bytes as f32 / 1024.0 / 1024.0); // Rough estimate
                let scaled_progress = if progress > 50.0 { 50.0 } else { progress };
                let _ = event_tx.send(ProgressEvent::new(
                    "uploading",
                    &format!("Uploaded: {:.1} MB", field_bytes as f32 / 1024.0 / 1024.0),
                    Some(scaled_progress),
                ));
            }
        }
    }

    if total_bytes == 0 {
        error!("Uploaded file is empty");
        let _ = event_tx.send(ProgressEvent::new("error", "Uploaded file is empty", None));
        return HttpResponse::BadRequest().json(ErrorResponse {
            error: "Uploaded file is empty".to_string(),
        });
    }

    info!(
        "Upload complete: {} bytes in field '{}'",
        total_bytes, field_name
    );
    let _ = event_tx.send(ProgressEvent::new(
        "uploaded",
        &format!(
            "Upload complete: {:.2} MB",
            total_bytes as f32 / 1024.0 / 1024.0
        ),
        Some(50.0),
    ));

    // Verify file exists and has content before extraction
    match fs::metadata(&archive_path).await {
        Ok(metadata) => {
            let size_bytes = metadata.len();
            if size_bytes == 0 {
                error!("Uploaded file is empty (0 bytes)");
                let _ = event_tx.send(ProgressEvent::new("error", "Uploaded file is empty", None));
                return HttpResponse::InternalServerError().json(ErrorResponse {
                    error: "Uploaded file is empty".to_string(),
                });
            }
            info!("Uploaded file size: {} bytes", size_bytes);
        }
        Err(e) => {
            error!("Failed to check uploaded file: {}", e);
            let _ = event_tx.send(ProgressEvent::new(
                "error",
                &format!("Failed to verify uploaded file: {}", e),
                None,
            ));
            return HttpResponse::InternalServerError().json(ErrorResponse {
                error: format!("Failed to verify uploaded file: {}", e),
            });
        }
    }

    // Extract and cleanup
    if let Err(response) = extract_and_cleanup(
        archive_path.clone(),
        target_directory.clone(),
        event_tx.clone(),
    )
    .await
    {
        return response;
    }

    info!("Successfully extracted uploaded content");

    // Increment upload metric
    crate::metrics::inc_upload_install();

    // Complete installation
    complete_installation(
        event_tx,
        app_state,
        "Successfully uploaded and extracted content",
    )
    .await
}

// --- Kubernetes probe endpoints (module scope) ---
// This container doesn't orchestrate Kubernetes (no client, no manifests) - it just
// needs to answer the standard probes so a Deployment/StatefulSet can supervise it.

#[utoipa::path(
    get,
    path = "/api/v1/k8s/live",
    responses((status = 200, description = "Process is alive"))
)]
pub async fn k8s_live() -> impl Responder {
    // Reaching this handler at all proves the process is alive and the
    // management server's event loop is responsive.
    HttpResponse::Ok().json(serde_json::json!({"status": "ok"}))
}

#[utoipa::path(
    get,
    path = "/api/v1/k8s/startup",
    responses((status = 200, description = "Startup sequence complete"))
)]
pub async fn k8s_startup() -> impl Responder {
    // main.rs runs initialization::initialize() and binds both servers before
    // this route is ever reachable, so a 200 here already means startup finished.
    HttpResponse::Ok().json(serde_json::json!({"status": "ok"}))
}

#[utoipa::path(
    get,
    path = "/api/v1/k8s/ready",
    responses(
        (status = 200, description = "Ready to serve traffic"),
        (status = 503, description = "Handing off from installer to Foundry")
    )
)]
pub async fn k8s_ready(app_state: web::Data<AppState>) -> impl Responder {
    // Ready except for the brief window between "installer triggered shutdown
    // to hand off to Foundry" and "Foundry process is actually up".
    let installer_serving = app_state.shutdown_sender.lock().unwrap().is_some();
    let foundry_up = crate::metrics::get_foundry_up() == 1;
    if installer_serving || foundry_up {
        HttpResponse::Ok().json(serde_json::json!({"status": "ready"}))
    } else {
        HttpResponse::ServiceUnavailable().json(serde_json::json!({"status": "not_ready"}))
    }
}

#[utoipa::path(
    get,
    path = "/api/v1/status",
    responses((status = 200, description = "Server status", body = SuccessResponse))
)]
pub async fn status() -> impl Responder {
    // Build a simple status including foundry_process_up gauge and, if Foundry
    // is installed, the version parsed from its package.json
    let foundry_up = crate::metrics::get_foundry_up();
    let foundry_version = crate::utils::foundry_version();
    HttpResponse::Ok().json(serde_json::json!({
        "status": "ok",
        "foundry_process_up": foundry_up,
        "foundry_version": foundry_version,
    }))
}
