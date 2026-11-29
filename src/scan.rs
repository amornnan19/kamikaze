//! Filesystem scanning: find Cargo target dirs and global Rust caches.

use std::collections::HashSet;
use std::env;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// A target dir untouched for this long is recommended for deletion.
pub const STALE_AFTER: Duration = Duration::from_secs(30 * 24 * 3600);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Target,
    Registry,
    GitDeps,
    Toolchain,
    RustupDownloads,
    Sccache,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Target => "target",
            Kind::Registry => "registry",
            Kind::GitDeps => "git-deps",
            Kind::Toolchain => "toolchain",
            Kind::RustupDownloads => "rustup-dl",
            Kind::Sccache => "sccache",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Found {
    pub kind: Kind,
    pub path: PathBuf,
    pub size: u64,
    /// Most recent build activity (target dirs only).
    pub last_used: Option<SystemTime>,
    /// Why this entry is recommended for deletion, if it is.
    pub recommend: Option<String>,
}

impl Found {
    /// The project that owns a target dir (its parent directory).
    pub fn project(&self) -> &Path {
        match self.kind {
            Kind::Target => self.path.parent().unwrap_or(&self.path),
            _ => &self.path,
        }
    }
}

pub type Seen = HashSet<(u64, u64)>;

/// Disk usage of a tree in bytes (allocated blocks, hard links counted once).
pub fn dir_size(root: &Path, seen: &mut Seen) -> u64 {
    let mut total = 0;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let Ok(md) = e.path().symlink_metadata() else {
                continue;
            };
            if md.is_dir() {
                stack.push(e.path());
            } else if seen.insert((md.dev(), md.ino())) {
                total += md.blocks() * 512;
            }
        }
    }
    total
}

/// Is `dir` a Cargo target directory?
pub fn is_cargo_target(dir: &Path) -> bool {
    if dir.join(".rustc_info.json").is_file() {
        return true;
    }
    if fs::read_to_string(dir.join("CACHEDIR.TAG")).is_ok_and(|t| t.contains("cargo")) {
        return true;
    }
    dir.file_name().is_some_and(|n| n == "target")
        && dir.parent().is_some_and(|p| p.join("Cargo.toml").is_file())
        && (dir.join("debug").is_dir() || dir.join("release").is_dir())
}

/// Latest mtime among the target dir and its profile dirs, a cheap proxy for
/// "last built".
fn last_build(target: &Path) -> Option<SystemTime> {
    let mut dirs = vec![target.to_path_buf()];
    if let Ok(rd) = fs::read_dir(target) {
        dirs.extend(rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()));
    }
    dirs.iter()
        .filter_map(|d| fs::metadata(d).and_then(|m| m.modified()).ok())
        .max()
}

fn recommendation(path: &Path, last_used: Option<SystemTime>, now: SystemTime) -> Option<String> {
    let project = path.parent()?;
    if !project.join("Cargo.toml").is_file() {
        return Some("no Cargo.toml next to it".into());
    }
    let age = now.duration_since(last_used?).ok()?;
    (age >= STALE_AFTER).then(|| format!("not built for {} days", age.as_secs() / 86400))
}

/// Find every Cargo target dir below `root`.
pub fn scan(root: &Path, out: &mut Vec<Found>, seen: &mut Seen) {
    let home = home();
    let now = SystemTime::now();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            if !e.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let p = e.path();
            if is_cargo_target(&p) {
                let size = dir_size(&p, seen);
                let last_used = last_build(&p);
                let recommend = recommendation(&p, last_used, now);
                out.push(Found {
                    kind: Kind::Target,
                    path: p,
                    size,
                    last_used,
                    recommend,
                });
                continue; // never descend into a target dir
            }
            let name = e.file_name();
            if matches!(name.to_str(), Some("node_modules" | ".git" | ".Trash"))
                || (name == "Library" && Some(&dir) == home.as_ref())
            {
                continue;
            }
            stack.push(p);
        }
    }
}

pub fn home() -> Option<PathBuf> {
    env::var_os("HOME").map(PathBuf::from)
}

/// Report global caches shared by all projects.
pub fn global_caches(out: &mut Vec<Found>, seen: &mut Seen) {
    let Some(h) = home() else { return };
    let cargo = env::var_os("CARGO_HOME").map_or_else(|| h.join(".cargo"), PathBuf::from);
    let rustup = env::var_os("RUSTUP_HOME").map_or_else(|| h.join(".rustup"), PathBuf::from);
    let candidates = [
        (Kind::Registry, cargo.join("registry")),
        (Kind::GitDeps, cargo.join("git")),
        (Kind::Toolchain, rustup.join("toolchains")),
        (Kind::RustupDownloads, rustup.join("downloads")),
        (Kind::Sccache, h.join("Library/Caches/Mozilla.sccache")),
        (Kind::Sccache, h.join(".cache/sccache")),
    ];
    for (kind, p) in candidates {
        if p.is_dir() {
            let size = dir_size(&p, seen);
            out.push(Found {
                kind,
                path: p,
                size,
                last_used: None,
                recommend: None,
            });
        }
    }
}

/// Scan all roots, biggest first.
pub fn scan_all(roots: &[PathBuf], global: bool) -> Vec<Found> {
    let mut found = Vec::new();
    let mut seen = Seen::new();
    for r in roots {
        scan(r, &mut found, &mut seen);
    }
    if global {
        global_caches(&mut found, &mut seen);
    }
    found.sort_by_key(|f| std::cmp::Reverse(f.size));
    found
}

pub fn human(b: u64) -> String {
    const U: [&str; 5] = ["B", "K", "M", "G", "T"];
    #[allow(clippy::cast_precision_loss)]
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{b} B")
    } else {
        format!("{v:.1} {}", U[i])
    }
}

pub fn age(t: Option<SystemTime>) -> String {
    let Some(d) = t.and_then(|t| SystemTime::now().duration_since(t).ok()) else {
        return "-".into();
    };
    let days = d.as_secs() / 86400;
    match days {
        0 => "today".into(),
        1 => "1 day".into(),
        n => format!("{n} days"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = env::temp_dir().join(format!("rust-cleaner-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn finds_target_and_recommends_orphans() {
        let root = tmp("scan");
        // Active project.
        fs::create_dir_all(root.join("a/target/debug")).unwrap();
        fs::write(root.join("a/Cargo.toml"), "").unwrap();
        fs::write(root.join("a/target/debug/x"), vec![0u8; 8192]).unwrap();
        // Orphaned target (has rustc_info but no Cargo.toml).
        fs::create_dir_all(root.join("b/target")).unwrap();
        fs::write(root.join("b/target/.rustc_info.json"), "{}").unwrap();
        // Not a target.
        fs::create_dir_all(root.join("c/target/debug")).unwrap();

        let found = scan_all(&[root.clone()], false);
        let mut paths: Vec<_> = found
            .iter()
            .map(|f| f.path.strip_prefix(&root).unwrap().to_owned())
            .collect();
        paths.sort();
        assert_eq!(
            paths,
            [PathBuf::from("a/target"), PathBuf::from("b/target")]
        );
        let a = found.iter().find(|f| f.path.ends_with("a/target")).unwrap();
        assert!(a.recommend.is_none());
        assert!(a.size >= 8192);
        let b = found.iter().find(|f| f.path.ends_with("b/target")).unwrap();
        assert!(b.recommend.is_some());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stale_threshold() {
        let now = SystemTime::now();
        let root = tmp("stale");
        fs::write(root.join("Cargo.toml"), "").unwrap();
        let t = root.join("target");
        assert!(recommendation(&t, Some(now - Duration::from_secs(86400)), now).is_none());
        let r = recommendation(
            &t,
            Some(now - STALE_AFTER - Duration::from_secs(86400)),
            now,
        );
        assert_eq!(r.as_deref(), Some("not built for 31 days"));
        fs::remove_dir_all(root).unwrap();
    }
}
