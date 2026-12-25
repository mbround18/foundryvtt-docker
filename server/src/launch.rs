use crate::config::AppConfig;
use crate::utils;
use std::process::Stdio;
use std::os::unix::fs::PermissionsExt;
use tokio::process::Command;
use tokio::sync::watch;
use tokio::time::{Duration, sleep};
use tracing::{debug, error, info, warn};

/// Launch Foundry and update metrics about its status. This runs in-process and
/// will set the foundry process gauge to 1 while the process runs and 0 otherwise.
pub async fn launch_foundry_process(shutdown_rx: watch::Receiver<bool>, config: &AppConfig) {
    // Convert string args to &str for the launch_foundry function
    let args: Vec<&str> = config.foundry_args.iter().map(|s| s.as_str()).collect();

    launch_foundry(&args, shutdown_rx).await;
}

/// Waits `dur`, but returns early (with `true`) if shutdown is signalled first.
async fn sleep_or_shutdown(dur: Duration, shutdown_rx: &mut watch::Receiver<bool>) -> bool {
    if *shutdown_rx.borrow() {
        return true;
    }
    tokio::select! {
        _ = sleep(dur) => false,
        _ = shutdown_rx.changed() => true,
    }
}

pub async fn launch_foundry(args: &[&str], mut shutdown_rx: watch::Receiver<bool>) {
    loop {
        if *shutdown_rx.borrow() {
            info!("Shutdown already requested, not launching FoundryVTT");
            return;
        }

        // Wait until main.js turns up at one of the known extraction layouts
        let script_path = match utils::find_foundry_script() {
            Some(path) => path,
            None => {
                warn!("⚠️ Foundry main.js not found yet, waiting...");
                crate::metrics::set_foundry_up(false);
                if sleep_or_shutdown(Duration::from_secs(10), &mut shutdown_rx).await {
                    info!("Shutdown requested while waiting for Foundry to be installed");
                    return;
                }
                continue;
            }
        };

        // Re-check (and re-apply if needed) on every launch attempt, not just
        // right after extraction - a "Foundry already installed, launch
        // directly" boot skips extraction entirely, so main.js referencing the
        // shim doesn't guarantee the shim file itself is actually there.
        utils::ensure_instrumentation_shim(&script_path).await;
        crate::foundry_options::ensure_proxy_options(std::path::Path::new(
            utils::paths::DATA_DIR.as_str(),
        ));

        let script_path_owned = script_path.to_string_lossy().to_string();

        if let Some(version) = utils::foundry_version() {
            info!(
                "🚀 Launching FoundryVTT v{} with script: {}",
                version, script_path_owned
            );
        } else {
            info!("🚀 Launching FoundryVTT with script: {}", script_path_owned);
        }
        debug!(
            "Launch command: node {} with args: {:?}",
            script_path_owned, args
        );

        // Find the absolute path to `node` (avoid relying on shell PATH semantics inside containers)
        fn find_executable(name: &str) -> Option<String> {
            // Check common absolute locations first
            let common = ["/usr/local/bin", "/usr/bin", "/bin", "/usr/sbin", "/sbin"];
            for dir in &common {
                let p = std::path::Path::new(dir).join(name);
                if p.exists() && p.metadata().map(|m| m.permissions().mode() & 0o111 != 0).unwrap_or(false) {
                    return Some(p.to_string_lossy().to_string());
                }
            }
            // Then scan PATH env
            if let Ok(path) = std::env::var("PATH") {
                for part in path.split(':') {
                    let p = std::path::Path::new(part).join(name);
                    if p.exists() && p.metadata().map(|m| m.permissions().mode() & 0o111 != 0).unwrap_or(false) {
                        return Some(p.to_string_lossy().to_string());
                    }
                }
            }
            None
        }

        let node_exec = find_executable("node");
        let node_cmd = match node_exec {
            Some(ref p) => p.as_str(),
            None => {
                error!("Node runtime not found in image PATH or common locations; cannot launch FoundryVTT");
                crate::metrics::set_foundry_up(false);
                if sleep_or_shutdown(Duration::from_secs(5), &mut shutdown_rx).await {
                    return;
                }
                continue;
            }
        };

        // Invoke node directly rather than through `npx --yes node ...`: npx forks
        // its own `sh -c "node" ...` wrapper around the real process, so killing
        // the immediate child (npx) on shutdown left the actual Foundry `node`
        // process running as an orphan, still bound to the port. node's presence
        // is already required and checked at startup (initialization.rs), so npx
        // added nothing here beyond an extra process layer to lose track of.
        let mut cmd = Command::new(node_cmd);
        cmd.arg(&script_path_owned)
            .args(args)
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            // Belt-and-suspenders: if this process ever goes away without the
            // graceful kill below running (e.g. a panic), don't orphan Foundry.
            .kill_on_drop(true);

        debug!("Full command: {:?}", cmd);

        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) => {
                error!("❌ Failed to spawn FoundryVTT: {}", e);
                crate::metrics::set_foundry_up(false);
                if sleep_or_shutdown(Duration::from_secs(5), &mut shutdown_rx).await {
                    return;
                }
                continue;
            }
        };

        info!("FoundryVTT process started");
        crate::metrics::set_foundry_up(true);

        let child_id = child.id();
        tokio::select! {
            exit_status = child.wait() => {
                crate::metrics::set_foundry_up(false);
                match exit_status {
                    Ok(exit) => {
                        warn!("⚠️ FoundryVTT exited with: {}", exit);
                    }
                    Err(e) => {
                        error!("❌ Failed to wait for FoundryVTT: {}", e);
                    }
                }
            },
            _ = shutdown_rx.changed() => {
                info!("Received shutdown signal, terminating FoundryVTT process");
                if let Some(pid) = child_id {
                    info!("Sending SIGTERM to FoundryVTT process (PID: {})", pid);
                    if let Err(e) = child.kill().await {
                        error!("Failed to kill FoundryVTT process: {}", e);
                    }
                }
                // Wait for child process to exit after kill signal
                if let Err(e) = child.wait().await {
                    error!("Error waiting for FoundryVTT to exit: {}", e);
                }
                info!("FoundryVTT process terminated");
                crate::metrics::set_foundry_up(false);
                return; // Exit the function, don't restart
            }
        }

        // Retry after 5 seconds if the script or process exits (only if we didn't get a shutdown signal)
        if sleep_or_shutdown(Duration::from_secs(5), &mut shutdown_rx).await {
            return;
        }
    }
}
