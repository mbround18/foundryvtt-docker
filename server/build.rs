use std::process::Command;

/// Reads an env var, treating an empty string as unset.
fn env_var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// Runs a git command and returns trimmed stdout, if it succeeds. Only works
/// locally - Docker builds exclude .git from the build context (.dockerignore),
/// so in CI these values must come from GITHUB_* build args instead.
fn git_output(args: &[&str]) -> Option<String> {
    Command::new("git")
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

fn main() {
    println!("cargo:rerun-if-env-changed=GITHUB_SHA");
    println!("cargo:rerun-if-env-changed=GITHUB_REF_NAME");
    println!("cargo:rerun-if-env-changed=GITHUB_REPOSITORY");

    let sha = env_var("GITHUB_SHA")
        .or_else(|| git_output(&["rev-parse", "HEAD"]))
        .unwrap_or_else(|| "unknown".to_string());

    // GITHUB_REF_NAME is the branch/tag name; `git rev-parse --abbrev-ref HEAD`
    // is the local fallback (returns "HEAD" for a detached checkout, which is
    // what Actions' own checkout normally leaves anyway - GITHUB_REF_NAME is
    // what should be used in CI).
    let git_ref = env_var("GITHUB_REF_NAME")
        .or_else(|| git_output(&["rev-parse", "--abbrev-ref", "HEAD"]))
        .unwrap_or_else(|| "unknown".to_string());

    let repository = env_var("GITHUB_REPOSITORY").unwrap_or_else(|| "unknown".to_string());

    println!("cargo:rustc-env=BUILD_GIT_SHA={}", sha);
    println!("cargo:rustc-env=BUILD_GIT_REF={}", git_ref);
    println!("cargo:rustc-env=BUILD_REPOSITORY={}", repository);
}
