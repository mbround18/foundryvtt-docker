use crate::events::ProgressEvent;
use std::fs::File;
use std::path::Path;
use std::sync::Arc;
use tokio::fs;
use tokio::sync::broadcast;
use tokio::task;
use tracing::{debug, error, info, warn};
use zip::read::ZipArchive;

pub struct ExtractorService;

impl ExtractorService {
    /// Extract ZIP at `archive_path` into `target_directory` using a blocking task.
    pub async fn extract_zip(
        archive_path: String,
        target_directory: String,
        event_tx: broadcast::Sender<ProgressEvent>,
    ) -> Result<(), std::io::Error> {
        info!("Starting extraction of archive: {}", archive_path);

        // Verify file exists before attempting extraction
        if !Path::new(&archive_path).exists() {
            let err_msg = format!("Archive file not found at path: {}", archive_path);
            error!("{}", err_msg);
            let _ = event_tx.send(ProgressEvent::new("error", &err_msg, None));
            return Err(std::io::Error::new(std::io::ErrorKind::NotFound, err_msg));
        }

        // Ensure target directory exists
        if !Path::new(&target_directory).exists() {
            info!("Creating target directory: {}", &target_directory);
            fs::create_dir_all(&target_directory).await?;
        }

        // Get file size for logging
        let _file_size = match fs::metadata(&archive_path).await {
            Ok(metadata) => {
                let size_mb = metadata.len() as f64 / 1_048_576.0;
                debug!("Archive file size: {:.2} MB", size_mb);
                Some(size_mb)
            }
            Err(e) => {
                warn!("Could not get archive file size: {}", e);
                None
            }
        };

        // Clone the target_directory for use after the spawn_blocking closure
        let target_directory_clone = target_directory.clone();
        let event_tx_clone = event_tx.clone();
        let event_tx_for_task = Arc::new(event_tx);

        task::spawn_blocking(move || {
            // Print normalized paths for debugging
            let archive_path_obj = Path::new(&archive_path);
            let target_dir_obj = Path::new(&target_directory);

            debug!(
                "Extracting from canonical path: {}",
                archive_path_obj.display()
            );
            debug!("Extracting to canonical path: {}", target_dir_obj.display());

            // Open and extract the file
            let file = match File::open(&archive_path) {
                Ok(f) => f,
                Err(e) => {
                    error!("Failed to open archive file: {}", e);
                    let _ = event_tx_for_task.send(ProgressEvent::new(
                        "error",
                        &format!("Failed to open archive file: {}", e),
                        None,
                    ));
                    return Err(e);
                }
            };

            let mut archive = match ZipArchive::new(file) {
                Ok(a) => {
                    let file_count = a.len();
                    debug!("Successfully opened ZIP archive with {} files", file_count);
                    let _ = event_tx_for_task.send(ProgressEvent::new(
                        "extracting",
                        &format!("Extracting {} files...", file_count),
                        Some(65.0),
                    ));
                    a
                }
                Err(e) => {
                    error!("Failed to read ZIP archive: {}", e);
                    let _ = event_tx_for_task.send(ProgressEvent::new(
                        "error",
                        &format!("Invalid ZIP file: {}", e),
                        None,
                    ));
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("Invalid ZIP file: {}", e),
                    ));
                }
            };

            // Custom extraction to handle symlinks and provide robust fallback
            // Iterate entries and extract manually, skipping symlinks if they can't be created
            use std::io::Read;
            let mut extract_err: Option<std::io::Error> = None;
            for i in 0..archive.len() {
                match archive.by_index(i) {
                    Ok(mut entry) => {
                        let outpath = match entry.enclosed_name() {
                            Some(p) => target_dir_obj.join(p),
                            None => {
                                // Unsafe path in ZIP; skip it
                                warn!(
                                    "Skipping unsafe path in ZIP entry: {}",
                                    String::from_utf8_lossy(entry.name_raw())
                                );
                                let _ = event_tx_for_task.send(ProgressEvent::new(
                                    "warning",
                                    &format!(
                                        "Skipping unsafe path in ZIP entry: {}",
                                        String::from_utf8_lossy(entry.name_raw())
                                    ),
                                    None,
                                ));
                                continue;
                            }
                        };

                        if entry.is_dir() {
                            if let Err(e) = std::fs::create_dir_all(&outpath) {
                                error!("Failed to create directory {}: {}", outpath.display(), e);
                                extract_err = Some(std::io::Error::new(
                                    std::io::ErrorKind::Other,
                                    format!("Failed to create directory: {}", e),
                                ));
                                break;
                            }
                            continue;
                        }

                        // Detect symlink by unix_mode if available
                        let is_symlink = entry
                            .unix_mode()
                            .map(|m| (m & 0o170000) == 0o120000)
                            .unwrap_or(false);
                        if is_symlink {
                            // Try to read symlink target from the entry contents
                            let mut target_text = String::new();
                            if let Err(e) = entry.read_to_string(&mut target_text) {
                                warn!(
                                    "Failed to read symlink target for {}: {}",
                                    outpath.display(),
                                    e
                                );
                            }
                            warn!(
                                "Skipping symlink {} -> {}",
                                outpath.display(),
                                target_text.trim()
                            );
                            let _ = event_tx_for_task.send(ProgressEvent::new(
                                "warning",
                                &format!(
                                    "Skipping symlink {} -> {}",
                                    outpath.display(),
                                    target_text.trim()
                                ),
                                None,
                            ));
                            // Do not attempt to create symlink in environments where targets may be invalid
                            continue;
                        }

                        if let Some(parent) = outpath.parent() {
                            if let Err(e) = std::fs::create_dir_all(parent) {
                                error!(
                                    "Failed to create parent directory {}: {}",
                                    parent.display(),
                                    e
                                );
                                extract_err = Some(std::io::Error::new(
                                    std::io::ErrorKind::Other,
                                    format!("Failed to create parent dir: {}", e),
                                ));
                                break;
                            }
                        }

                        // Write file contents
                        match std::fs::File::create(&outpath) {
                            Ok(mut outfile) => {
                                if let Err(e) = std::io::copy(&mut entry, &mut outfile) {
                                    error!("Failed to write file {}: {}", outpath.display(), e);
                                    extract_err = Some(std::io::Error::new(
                                        std::io::ErrorKind::Other,
                                        format!("Failed to write file: {}", e),
                                    ));
                                    break;
                                }
                            }
                            Err(e) => {
                                error!("Failed to create file {}: {}", outpath.display(), e);
                                extract_err = Some(std::io::Error::new(
                                    std::io::ErrorKind::Other,
                                    format!("Failed to create file: {}", e),
                                ));
                                break;
                            }
                        }

                        // Restore permissions if present
                        if let Some(mode) = entry.unix_mode() {
                            #[cfg(unix)]
                            {
                                use std::os::unix::fs::PermissionsExt;
                                let _ = std::fs::set_permissions(
                                    &outpath,
                                    std::fs::Permissions::from_mode(mode),
                                );
                            }
                        }
                    }
                    Err(e) => {
                        error!("Failed to read ZIP entry at index {}: {}", i, e);
                        extract_err = Some(std::io::Error::new(
                            std::io::ErrorKind::Other,
                            format!("Failed to read zip entry: {}", e),
                        ));
                        break;
                    }
                }
            }

            if let Some(e) = extract_err {
                let _ = event_tx_for_task.send(ProgressEvent::new(
                    "error",
                    &format!("Extraction failed: {}", e),
                    None,
                ));
                Err(e)
            } else {
                debug!("ZIP extraction completed successfully (manual extraction)");
                let _ = event_tx_for_task.send(ProgressEvent::new(
                    "extracted",
                    "ZIP extraction completed successfully",
                    Some(85.0),
                ));
                Ok(())
            }
        })
        .await
        .unwrap_or_else(|e| {
            error!("Blocking task panicked during extraction: {}", e);
            let _ = event_tx_clone.send(ProgressEvent::new(
                "error",
                &format!("Extraction thread panicked: {}", e),
                None,
            ));
            Err(std::io::Error::new(
                std::io::ErrorKind::Other,
                format!("Extraction thread panicked: {}", e),
            ))
        })?;

        info!(
            "Extraction completed successfully to {}",
            target_directory_clone
        );
        Ok(())
    }
}
