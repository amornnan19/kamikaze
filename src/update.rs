//! `kamikaze --update`: reinstall from GitHub when a newer commit exists.

use std::env;
use std::path::PathBuf;
use std::process::{Command, Stdio};

pub const REPO: &str = "https://github.com/amornnan19/kamikaze";

/// Commit this binary was built from, empty when unknown.
pub const COMMIT: &str = env!("KAMIKAZE_COMMIT");

pub fn version() -> String {
    let short = COMMIT.get(..7).unwrap_or("unknown");
    format!("kamikaze {} ({short})", env!("CARGO_PKG_VERSION"))
}

/// Latest commit on GitHub's default branch.
fn latest_commit() -> Result<String, String> {
    let out = Command::new("git")
        .args(["ls-remote", REPO, "HEAD"])
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| format!("could not run git: {e}"))?;
    if !out.status.success() {
        return Err("git ls-remote failed, are you online?".into());
    }
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .filter(|s| s.len() == 40)
        .map(str::to_string)
        .ok_or_else(|| "could not read the latest commit".into())
}

/// The install root that holds this binary, e.g. `~/.local` for
/// `~/.local/bin/kamikaze`, so the update replaces it in place.
fn install_root() -> Result<PathBuf, String> {
    let exe = env::current_exe()
        .and_then(|p| p.canonicalize())
        .map_err(|e| format!("could not locate this binary: {e}"))?;
    let bin = exe
        .parent()
        .filter(|d| d.file_name().is_some_and(|n| n == "bin"));
    match bin.and_then(|b| b.parent()) {
        Some(root) => Ok(root.to_path_buf()),
        None => Err(format!(
            "{} is not inside a bin/ folder, reinstall with:\n  cargo install --git {REPO} --locked --root <prefix>",
            exe.display()
        )),
    }
}

pub fn run() -> Result<(), String> {
    println!("current: {}", version());
    let latest = latest_commit()?;
    if latest == COMMIT {
        println!("already up to date");
        return Ok(());
    }
    let root = install_root()?;
    println!("updating to {} in {} ...", &latest[..7], root.display());
    let status = Command::new("cargo")
        .args(["install", "--git", REPO, "--locked", "--force", "--root"])
        .arg(&root)
        .status()
        .map_err(|e| format!("could not run cargo, is Rust installed? {e}"))?;
    if !status.success() {
        return Err("cargo install failed, the current version is unchanged".into());
    }
    let new = Command::new(root.join("bin").join("kamikaze"))
        .arg("--version")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    println!("updated: {new}");
    Ok(())
}
