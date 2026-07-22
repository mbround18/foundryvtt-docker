use anyhow::{Context, Result};
use lazy_static::lazy_static;
use std::env;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tracing::{debug, info, warn};

pub mod paths {
    use super::*;

    lazy_static! {
        /// Base application directory where the Foundry VTT application is installed
        pub static ref APPLICATION_DIR: String = env::var("APPLICATION_DIR")
            .unwrap_or_else(|_| "/foundryvtt".to_string());

        /// Data directory for user data
        pub static ref DATA_DIR: String = env::var("DATA_DIR")
            .unwrap_or_else(|_| "/foundrydata".to_string());
    }
}

/// Candidate locations for Foundry's main.js, in priority order. Base is wherever
/// extraction actually writes to (config::get_target_directory - honors TARGET_DIR,
/// falling back to APPLICATION_DIR, then cwd/tmp), NOT paths::APPLICATION_DIR
/// directly - those two can diverge (e.g. TARGET_DIR override for local dev) and
/// searching the wrong one means main.js is "never found" even though it's on disk.
/// Some archives also extract with an extra top-level "app" wrapper directory
/// instead of placing "resources" straight under the target dir, so both layouts
/// are checked.
pub fn foundry_script_candidates() -> Vec<PathBuf> {
    let base = PathBuf::from(crate::config::get_target_directory());
    vec![
        base.join("resources").join("app").join("main.js"),
        base.join("app")
            .join("resources")
            .join("app")
            .join("main.js"),
        base.join("app").join("main.js"),
        base.join("main.js"),
    ]
}

/// Returns the first candidate path where main.js actually exists, if any.
pub fn find_foundry_script() -> Option<PathBuf> {
    foundry_script_candidates().into_iter().find(|p| p.exists())
}

/// Reads the "version" field out of Foundry's package.json, which sits next to
/// whichever main.js was found (e.g. .../resources/app/package.json).
pub fn foundry_version() -> Option<String> {
    let main_js = find_foundry_script()?;
    let package_json = main_js.parent()?.join("package.json");
    let contents = std::fs::read_to_string(package_json).ok()?;
    let value: serde_json::Value = serde_json::from_str(&contents).ok()?;
    value.get("version")?.as_str().map(|s| s.to_string())
}

/// Ensures the instrumentation shim sits next to `main_js` and is required by
/// it. This is idempotent, so it's safe to call before every launch attempt -
/// not just right after extraction. That matters because copying/patching only
/// at extraction time misses the "Foundry already installed, launch directly at
/// boot" path (and any restart after a volume/container recreate that keeps
/// main.js's patched `require(...)` but loses the sibling shim file).
pub async fn ensure_instrumentation_shim(main_js: &Path) {
    let Some(dir) = main_js.parent() else {
        return;
    };

    // CARGO_MANIFEST_DIR is already .../server (where this crate's Cargo.toml
    // lives), so the resources dir is a direct child - no extra "server/" segment.
    let shim_src = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/resources/foundry_instrument.js"
    );
    let shim_dest = dir.join("foundry_instrument.js");
    if !shim_dest.exists() {
        match tokio::fs::copy(shim_src, &shim_dest).await {
            Ok(_) => info!("Copied instrumentation shim to {}", shim_dest.display()),
            Err(e) => {
                warn!("Failed to copy instrumentation shim: {}", e);
                return;
            }
        }
    }

    let Ok(contents) = tokio::fs::read_to_string(main_js).await else {
        return;
    };
    if contents.contains("foundry_instrument.js") {
        return;
    }

    // node only strips a shebang when it's the first two bytes of the file, so
    // the require() must go *after* it, not before - otherwise
    // `#!/usr/bin/env node` ends up on line 2 and node fails to parse it as JS.
    let patched = if let Some(rest) = contents.strip_prefix("#!") {
        let mut parts = rest.splitn(2, '\n');
        let shebang_rest = parts.next().unwrap_or_default();
        let remainder = parts.next().unwrap_or_default();
        format!(
            "#!{}\nrequire(\"./foundry_instrument.js\");\n{}",
            shebang_rest, remainder
        )
    } else {
        format!("require(\"./foundry_instrument.js\");\n{}", contents)
    };

    match tokio::fs::write(main_js, patched).await {
        Ok(_) => info!("Patched main.js to load instrumentation shim"),
        Err(e) => warn!("Failed to patch main.js with shim: {}", e),
    }
}

/// Run a system command and return its output
pub fn run_command(command: &str, args: &[&str]) -> Result<String> {
    debug!("Running command: {} {:?}", command, args);

    let output: Output = Command::new(command)
        .args(args)
        .output()
        .with_context(|| format!("Failed to execute command: {} {:?}", command, args))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        debug!(
            "Command failed with status code {:?}: {}",
            output.status.code(),
            stderr.trim()
        );
    }

    // Return stdout as string
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    Ok(stdout)
}
