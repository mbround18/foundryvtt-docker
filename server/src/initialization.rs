use anyhow::{Context, Result, anyhow};
use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use tracing::{debug, error, info, warn};

use crate::config::AppConfig;
use crate::utils::{paths, run_command};

pub fn initialize(app_config: &AppConfig) -> Result<()> {
    print_banner()?;
    print_system_info()?;
    check_required_env()?;
    validate_env()?;
    ensure_directories()?;

    info!("Configuration Summary:");
    info!("  - Application directory: {}", app_config.target_dir);
    info!("  - Data directory: {}", *paths::DATA_DIR);
    info!(
        "  - Host: {}",
        env::var("APPLICATION_HOST").unwrap_or_else(|_| "foundry.vtt".to_string())
    );
    info!(
        "  - SSL Proxy: {}",
        env::var("SSL_PROXY").unwrap_or_else(|_| "false".to_string())
    );
    info!(
        "  - Port: {}",
        env::var("APPLICATION_PORT").unwrap_or_else(|_| "4444".to_string())
    );
    info!(
        "  - Empty App Dir On Start: {}",
        env::var("EMPTY_APP_DIR_ON_START").unwrap_or_else(|_| "false".to_string())
    );

    info!("──────────────────────────────────────────────────────────");
    Ok(())
}

fn print_banner() -> Result<()> {
    info!("──────────────────────────────────────────────────────────");
    info!(
        "🎲 FoundryVTT - {}",
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
    );
    info!("──────────────────────────────────────────────────────────");
    Ok(())
}

fn print_system_info() -> Result<()> {
    // Prefer reading kernel files and /etc rather than running external commands,
    // because distroless images often don't include coreutils.
    let hostname = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .or_else(|| env::var("APPLICATION_HOST").ok())
        .unwrap_or_else(|| "unknown".to_string());

    let os = std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|contents| {
            for line in contents.lines() {
                if let Some(rest) = line.strip_prefix("PRETTY_NAME=") {
                    return Some(rest.trim().trim_matches('"').to_string());
                }
            }
            None
        })
        .unwrap_or_else(|| "unknown".to_string());

    info!("System: host='{}' os='{}'", hostname, os);

    // Detailed diagnostics are logged at debug level. Use /proc or /sys where possible.
    debug!("Collecting detailed system diagnostics (debug level)");

    if let Ok(kernel) = std::fs::read_to_string("/proc/sys/kernel/osrelease") {
        debug!("Kernel: {}", kernel.trim());
    }

    if let Ok(cpuinfo) = std::fs::read_to_string("/proc/cpuinfo") {
        // Look for 'model name' (Linux) or 'Processor' as fallbacks.
        let model = cpuinfo
            .lines()
            .find_map(|l| {
                if let Some(rest) = l.strip_prefix("model name\t: ") {
                    Some(rest.trim().to_string())
                } else if let Some(rest) = l.strip_prefix("Processor\t: ") {
                    Some(rest.trim().to_string())
                } else {
                    None
                }
            })
            .unwrap_or_else(|| "unknown".to_string());
        debug!("CPU: {}", model);
    }

    // Node/NPM versions are runtime binaries; avoid executing them in distroless.
    debug!("Node Version: {}", "unknown");
    debug!("NPM Version: {}", "unknown");

    Ok(())
}

fn check_required_env() -> Result<()> {
    let required_vars = ["APPLICATION_DIR", "DATA_DIR", "APPLICATION_HOST"];
    let mut missing = false;

    info!("Checking environment variables");
    for var in required_vars {
        match env::var(var) {
            Ok(value) => debug!("{} = {}", var, value),
            Err(_) => {
                error!("{} is required but not set!", var);
                missing = true;
            }
        }
    }

    if missing {
        return Err(anyhow!("Missing required environment variables"));
    }

    Ok(())
}

fn validate_env() -> Result<()> {
    let app_dir = &*paths::APPLICATION_DIR;
    let data_dir = &*paths::DATA_DIR;

    if app_dir == data_dir {
        error!("APPLICATION_DIR and DATA_DIR cannot be the same!");
        error!("   Application: {}", app_dir);
        error!("   Data: {}", data_dir);
        return Err(anyhow!("APPLICATION_DIR and DATA_DIR cannot be the same"));
    }

    let app_port = env::var("APPLICATION_PORT").unwrap_or_else(|_| "4444".to_string());
    if app_port.parse::<u32>().is_err() {
        error!("APPLICATION_PORT must be a number: {}", app_port);
        return Err(anyhow!("Invalid APPLICATION_PORT"));
    }

    Ok(())
}

fn ensure_directories() -> Result<()> {
    info!("Validating directories");

    let app_dir = &*paths::APPLICATION_DIR;
    let data_dir = &*paths::DATA_DIR;

    // Check if we should empty the application directory
    let empty_app_dir = env::var("EMPTY_APP_DIR_ON_START")
        .unwrap_or_else(|_| "false".to_string())
        .to_lowercase()
        == "true";

    if empty_app_dir {
        let path = Path::new(app_dir);
        if path.exists() {
            info!("EMPTY_APP_DIR_ON_START is set to true, emptying application directory");
            for entry in fs::read_dir(path)? {
                let entry = entry?;
                let path = entry.path();

                if path.is_dir() {
                    debug!("Removing directory: {:?}", path);
                    fs::remove_dir_all(&path)?;
                } else {
                    debug!("Removing file: {:?}", path);
                    fs::remove_file(&path)?;
                }
            }
            info!("Application directory emptied successfully");
        }
    }

    for dir in &[app_dir, data_dir] {
        let path = Path::new(dir);

        if !path.exists() {
            info!("Creating directory: {} (missing)", dir);
            fs::create_dir_all(path).with_context(|| format!("Failed to create {}", dir))?;
        }

        // Check if directory is writable
        let metadata = fs::metadata(path)?;
        let permissions = metadata.permissions();
        let is_writable = permissions.mode() & 0o200 != 0;

        if !is_writable {
            warn!("Directory not writable: {}. This might cause issues.", dir);
        }

        // Print detailed directory info only at debug level
        debug!("Directory details for {}:", dir);
        debug!(
            "  - Status: {}",
            if path.exists() {
                "Exists"
            } else {
                "Does not exist"
            }
        );
        debug!("  - Writable: {}", if is_writable { "Yes" } else { "No" });

        if path.is_dir() {
            let file_count = fs::read_dir(path)?
                .filter(|entry| entry.as_ref().map(|e| e.path().is_file()).unwrap_or(false))
                .count();

            let dir_count = fs::read_dir(path)?
                .filter(|entry| entry.as_ref().map(|e| e.path().is_dir()).unwrap_or(false))
                .count();

            debug!(
                "  - Contents: {} files, {} directories",
                file_count, dir_count
            );
        }
    }

    // Network configuration - simplified for INFO level
    // Try `id -u` first; if missing (distroless), fall back to parsing /proc/self/status or APPLICATION_HOST
    let user_info = match run_command("id", &["-u"]) {
        Ok(u) => u.trim().to_string(),
        Err(_) => {
            match std::fs::read_to_string("/proc/self/status") {
                Ok(contents) => {
                    let uid_line = contents
                        .lines()
                        .find(|l| l.starts_with("Uid:"))
                        .and_then(|l| l.split_whitespace().nth(1))
                        .map(|s| s.to_string());
                    uid_line.unwrap_or_else(|| "unknown".to_string())
                }
                Err(_) => env::var("UID").unwrap_or_else(|_| "unknown".to_string()),
            }
        }
    };
    info!("Running as UID: {}", user_info);

    // Network configuration: collect only when explicitly enabled to avoid noisy startup logs.
    // Enable by setting VERBOSE_DIAGNOSTICS=1 in the environment.
    let verbose_diags =
        std::env::var("VERBOSE_DIAGNOSTICS").unwrap_or_else(|_| "0".to_string()) == "1";
    if verbose_diags {
        debug!("Network configuration (verbose):");
        if Command::new("ip").arg("addr").arg("show").status().is_ok() {
            let network_info = run_command("ip", &["addr", "show"])?;
            debug!("{}", network_info);
        }

        if Command::new("netstat").arg("-tulpn").status().is_ok() {
            let ports_info = run_command("netstat", &["-tulpn"])?;
            debug!("{}", ports_info);
        } else if Command::new("ss").arg("-tulpn").status().is_ok() {
            let ports_info = run_command("ss", &["-tulpn"])?;
            debug!("{}", ports_info);
        }
    }

    Ok(())
}
