//! Filesystem scanning: find build outputs and dependency dirs of Rust,
//! Node.js, Next.js, NestJS and Laravel projects, plus global caches.

use std::collections::HashSet;
use std::env;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// An artifact untouched for this long is recommended for deletion.
pub const STALE_AFTER: Duration = Duration::from_secs(30 * 24 * 3600);

/// Project ecosystem an artifact belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Category {
    Rust,
    Node,
    Next,
    Nest,
    Laravel,
}

impl Category {
    pub const ALL: [Category; 5] = [
        Category::Rust,
        Category::Node,
        Category::Next,
        Category::Nest,
        Category::Laravel,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Category::Rust => "Rust",
            Category::Node => "Node.js",
            Category::Next => "Next.js",
            Category::Nest => "NestJS",
            Category::Laravel => "Laravel",
        }
    }

    /// What gets cleaned, shown in the category picker.
    pub fn describe(self) -> &'static str {
        match self {
            Category::Rust => "target/",
            Category::Node => "node_modules/",
            Category::Next => ".next/, node_modules/",
            Category::Nest => "dist/, node_modules/",
            Category::Laravel => "vendor/, node_modules/, storage/framework/{views,cache}",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "rust" => Some(Category::Rust),
            "node" | "nodejs" | "node.js" => Some(Category::Node),
            "next" | "nextjs" | "next.js" => Some(Category::Next),
            "nest" | "nestjs" => Some(Category::Nest),
            "laravel" | "php" => Some(Category::Laravel),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Found {
    pub category: Category,
    /// Short artifact label, e.g. "target", "node_modules", ".next".
    pub kind: &'static str,
    pub path: PathBuf,
    /// The project that owns the artifact (or the cache dir itself).
    pub project: PathBuf,
    pub size: u64,
    /// Most recent activity in the artifact (project artifacts only).
    pub last_used: Option<SystemTime>,
    /// Why this entry is recommended for deletion, if it is.
    pub recommend: Option<String>,
    /// Project artifacts can be deleted from the TUI, global caches cannot.
    pub deletable: bool,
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

/// Which JS/PHP ecosystem a project dir belongs to, if any.
pub fn project_category(dir: &Path) -> Option<Category> {
    if dir.join("artisan").is_file() && dir.join("composer.json").is_file() {
        return Some(Category::Laravel);
    }
    let pkg = fs::read_to_string(dir.join("package.json")).ok()?;
    let has_next_config = ["js", "mjs", "cjs", "ts"]
        .iter()
        .any(|ext| dir.join(format!("next.config.{ext}")).is_file());
    if has_next_config || pkg.contains("\"next\"") {
        return Some(Category::Next);
    }
    if dir.join("nest-cli.json").is_file() || pkg.contains("\"@nestjs/core\"") {
        return Some(Category::Nest);
    }
    Some(Category::Node)
}

/// Artifact dirs (relative path, label) a project of `cat` may have.
fn artifacts(cat: Category) -> &'static [(&'static str, &'static str)] {
    match cat {
        Category::Rust => &[],
        Category::Node => &[("node_modules", "node_modules")],
        Category::Next => &[("node_modules", "node_modules"), (".next", ".next")],
        Category::Nest => &[("node_modules", "node_modules"), ("dist", "dist")],
        Category::Laravel => &[
            ("vendor", "vendor"),
            ("node_modules", "node_modules"),
            ("storage/framework/views", "views cache"),
            ("storage/framework/cache/data", "data cache"),
        ],
    }
}

/// Names never descended into while looking for projects.
fn is_artifact_name(name: &str) -> bool {
    matches!(
        name,
        "node_modules" | ".next" | "vendor" | ".git" | ".Trash" | "dist" | "storage"
    )
}

/// Does `path` still look like an artifact we are allowed to delete?
pub fn still_deletable(f: &Found) -> bool {
    match f.category {
        Category::Rust => is_cargo_target(&f.path),
        cat => {
            project_category(&f.project).is_some_and(|c| c == cat)
                && artifacts(cat)
                    .iter()
                    .any(|(rel, _)| f.project.join(rel) == f.path)
                && f.path.is_dir()
        }
    }
}

/// Latest mtime among a dir and its direct subdirs, a cheap "last used" proxy.
fn last_activity(dir: &Path) -> Option<SystemTime> {
    let mut dirs = vec![dir.to_path_buf()];
    if let Ok(rd) = fs::read_dir(dir) {
        dirs.extend(rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()));
    }
    dirs.iter()
        .filter_map(|d| fs::metadata(d).and_then(|m| m.modified()).ok())
        .max()
}

fn recommendation(
    cat: Category,
    project: &Path,
    last_used: Option<SystemTime>,
    now: SystemTime,
) -> Option<String> {
    if cat == Category::Rust && !project.join("Cargo.toml").is_file() {
        return Some("no Cargo.toml next to it".into());
    }
    let age = now.duration_since(last_used?).ok()?;
    (age >= STALE_AFTER).then(|| format!("unused for {} days", age.as_secs() / 86400))
}

fn push(
    out: &mut Vec<Found>,
    seen: &mut Seen,
    category: Category,
    kind: &'static str,
    path: PathBuf,
    project: PathBuf,
) {
    let now = SystemTime::now();
    let size = dir_size(&path, seen);
    let last_used = last_activity(&path);
    let recommend = recommendation(category, &project, last_used, now);
    out.push(Found {
        category,
        kind,
        path,
        project,
        size,
        last_used,
        recommend,
        deletable: true,
    });
}

/// Find artifacts of the wanted categories below `root`.
pub fn scan(root: &Path, want: &HashSet<Category>, out: &mut Vec<Found>, seen: &mut Seen) {
    let home = home();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if let Some(cat) = project_category(&dir).filter(|c| want.contains(c)) {
            for (rel, kind) in artifacts(cat) {
                let p = dir.join(rel);
                if p.is_dir() && !p.is_symlink() {
                    push(out, seen, cat, kind, p, dir.clone());
                }
            }
        }
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            if !e.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let p = e.path();
            if is_cargo_target(&p) {
                if want.contains(&Category::Rust) {
                    let project = dir.clone();
                    push(out, seen, Category::Rust, "target", p, project);
                }
                continue; // never descend into a target dir
            }
            let name = e.file_name();
            if name.to_str().is_some_and(is_artifact_name)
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
pub fn global_caches(want: &HashSet<Category>, out: &mut Vec<Found>, seen: &mut Seen) {
    let Some(h) = home() else { return };
    let cargo = env::var_os("CARGO_HOME").map_or_else(|| h.join(".cargo"), PathBuf::from);
    let rustup = env::var_os("RUSTUP_HOME").map_or_else(|| h.join(".rustup"), PathBuf::from);
    let candidates = [
        (Category::Rust, "registry", cargo.join("registry")),
        (Category::Rust, "git-deps", cargo.join("git")),
        (Category::Rust, "toolchain", rustup.join("toolchains")),
        (Category::Rust, "rustup-dl", rustup.join("downloads")),
        (
            Category::Rust,
            "sccache",
            h.join("Library/Caches/Mozilla.sccache"),
        ),
        (Category::Rust, "sccache", h.join(".cache/sccache")),
        (Category::Node, "npm cache", h.join(".npm/_cacache")),
        (Category::Node, "pnpm store", h.join("Library/pnpm/store")),
        (Category::Node, "yarn cache", h.join("Library/Caches/Yarn")),
        (
            Category::Laravel,
            "composer",
            h.join("Library/Caches/composer"),
        ),
        (Category::Laravel, "composer", h.join(".composer/cache")),
    ];
    for (category, kind, p) in candidates {
        if want.contains(&category) && p.is_dir() {
            let size = dir_size(&p, seen);
            out.push(Found {
                category,
                kind,
                project: p.clone(),
                path: p,
                size,
                last_used: None,
                recommend: None,
                deletable: false,
            });
        }
    }
}

/// Scan all roots for the wanted categories, biggest first.
pub fn scan_all(roots: &[PathBuf], want: &HashSet<Category>, global: bool) -> Vec<Found> {
    let mut found = Vec::new();
    let mut seen = Seen::new();
    for r in roots {
        scan(r, want, &mut found, &mut seen);
    }
    if global {
        global_caches(want, &mut found, &mut seen);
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
    match d.as_secs() / 86400 {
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

    fn all() -> HashSet<Category> {
        Category::ALL.into_iter().collect()
    }

    fn rel(found: &[Found], root: &Path) -> Vec<(String, &'static str)> {
        let mut v: Vec<_> = found
            .iter()
            .map(|f| {
                let p = f.path.strip_prefix(root).unwrap().display().to_string();
                (p, f.category.label())
            })
            .collect();
        v.sort();
        v
    }

    #[test]
    fn finds_rust_targets_and_recommends_orphans() {
        let root = tmp("scan");
        fs::create_dir_all(root.join("a/target/debug")).unwrap();
        fs::write(root.join("a/Cargo.toml"), "").unwrap();
        fs::write(root.join("a/target/debug/x"), vec![0u8; 8192]).unwrap();
        fs::create_dir_all(root.join("b/target")).unwrap();
        fs::write(root.join("b/target/.rustc_info.json"), "{}").unwrap();
        fs::create_dir_all(root.join("c/target/debug")).unwrap();

        let found = scan_all(std::slice::from_ref(&root), &all(), false);
        assert_eq!(
            rel(&found, &root),
            [("a/target".into(), "Rust"), ("b/target".into(), "Rust")]
        );
        let a = found.iter().find(|f| f.path.ends_with("a/target")).unwrap();
        assert!(a.recommend.is_none());
        assert!(a.size >= 8192);
        let b = found.iter().find(|f| f.path.ends_with("b/target")).unwrap();
        assert!(b.recommend.is_some());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn classifies_js_and_laravel_projects() {
        let root = tmp("eco");
        let mk = |p: &str| fs::create_dir_all(root.join(p)).unwrap();
        let wr = |p: &str, s: &str| fs::write(root.join(p), s).unwrap();
        mk("plain/node_modules/left-pad");
        wr("plain/package.json", "{}");
        mk("web/node_modules");
        mk("web/.next/cache");
        wr("web/package.json", r#"{"dependencies":{"next":"15"}}"#);
        mk("api/node_modules");
        mk("api/dist");
        wr("api/package.json", "{}");
        wr("api/nest-cli.json", "{}");
        mk("shop/vendor/laravel");
        mk("shop/node_modules");
        mk("shop/storage/framework/views");
        wr("shop/artisan", "");
        wr("shop/composer.json", "{}");
        wr("shop/package.json", "{}");
        // A dist dir in a plain Node project is not ours to delete.
        mk("plain/dist");

        let found = scan_all(std::slice::from_ref(&root), &all(), false);
        assert_eq!(
            rel(&found, &root),
            [
                ("api/dist".into(), "NestJS"),
                ("api/node_modules".into(), "NestJS"),
                ("plain/node_modules".into(), "Node.js"),
                ("shop/node_modules".into(), "Laravel"),
                ("shop/storage/framework/views".into(), "Laravel"),
                ("shop/vendor".into(), "Laravel"),
                ("web/.next".into(), "Next.js"),
                ("web/node_modules".into(), "Next.js"),
            ]
        );
        assert!(found.iter().all(still_deletable));

        let only_next: HashSet<_> = [Category::Next].into_iter().collect();
        let found = scan_all(std::slice::from_ref(&root), &only_next, false);
        assert_eq!(found.len(), 2);
        assert!(found.iter().all(|f| f.category == Category::Next));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stale_threshold() {
        let now = SystemTime::now();
        let root = tmp("stale");
        fs::write(root.join("Cargo.toml"), "").unwrap();
        let day = Duration::from_secs(86400);
        assert!(recommendation(Category::Rust, &root, Some(now - day), now).is_none());
        let r = recommendation(Category::Node, &root, Some(now - STALE_AFTER - day), now);
        assert_eq!(r.as_deref(), Some("unused for 31 days"));
        fs::remove_dir_all(root).unwrap();
    }
}
