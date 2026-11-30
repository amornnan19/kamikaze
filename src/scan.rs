//! Filesystem scanning: find build outputs and dependency dirs of Rust,
//! Node.js, Next.js, NestJS and Laravel projects, plus global caches.

use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::lockfile;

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
    Python,
    Go,
    Flutter,
    Jvm,
    Apple,
    Dotnet,
}

impl Category {
    pub const ALL: [Category; 11] = [
        Category::Rust,
        Category::Node,
        Category::Next,
        Category::Nest,
        Category::Laravel,
        Category::Python,
        Category::Go,
        Category::Flutter,
        Category::Jvm,
        Category::Apple,
        Category::Dotnet,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Category::Rust => "Rust",
            Category::Node => "Node.js",
            Category::Next => "Next.js",
            Category::Nest => "NestJS",
            Category::Laravel => "Laravel",
            Category::Python => "Python",
            Category::Go => "Go",
            Category::Flutter => "Flutter",
            Category::Jvm => "JVM",
            Category::Apple => "Apple",
            Category::Dotnet => ".NET",
        }
    }

    /// What gets cleaned, shown in the category picker.
    pub fn describe(self) -> &'static str {
        match self {
            Category::Rust => "target/",
            Category::Node => "node_modules/",
            Category::Next => ".next/, node_modules/",
            Category::Nest => "dist/, node_modules/",
            Category::Laravel => "vendor/, node_modules/, storage/framework/views",
            Category::Python => ".venv/, venv/, tool caches, __pycache__",
            Category::Go => "vendor/",
            Category::Flutter => "build/, .dart_tool/",
            Category::Jvm => "build/, .gradle/, target/ (Maven)",
            Category::Apple => "Pods/, .build/ (SwiftPM)",
            Category::Dotnet => "bin/, obj/",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "rust" => Some(Category::Rust),
            "node" | "nodejs" | "node.js" => Some(Category::Node),
            "next" | "nextjs" | "next.js" => Some(Category::Next),
            "nest" | "nestjs" => Some(Category::Nest),
            "laravel" | "php" => Some(Category::Laravel),
            "python" | "py" => Some(Category::Python),
            "go" | "golang" => Some(Category::Go),
            "flutter" | "dart" => Some(Category::Flutter),
            "jvm" | "java" | "kotlin" | "gradle" | "maven" => Some(Category::Jvm),
            "apple" | "xcode" | "ios" | "swift" => Some(Category::Apple),
            "dotnet" | ".net" | "net" | "csharp" | "fsharp" => Some(Category::Dotnet),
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
    /// Dirs a delete removes. Equal to `[path]` for every row except a grouped
    /// one (`__pycache__`), whose path is only its project for display.
    pub parts: Vec<PathBuf>,
    /// The project that owns the artifact (or the cache dir itself).
    pub project: PathBuf,
    pub size: u64,
    /// Most recent activity in the artifact (project artifacts only).
    pub last_used: Option<SystemTime>,
    /// Why this entry is recommended for deletion, if it is.
    pub recommend: Option<String>,
    /// Why this entry must not be deleted, if it must not. Only entries with
    /// `None` can be deleted: their next build/install recreates them exactly.
    pub blocked: Option<String>,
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

/// Bytes deleting `root` would give back: a file counts only when every hard
/// link to it is inside `root` (pnpm's node_modules links into a shared store,
/// so those files free nothing).
pub fn reclaimable_size(root: &Path) -> u64 {
    // (dev, ino) -> (link count, links seen inside root, bytes)
    let mut files: HashMap<(u64, u64), (u64, u64, u64)> = HashMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let Ok(md) = e.path().symlink_metadata() else {
                continue;
            };
            if md.is_dir() {
                stack.push(e.path());
            } else {
                let entry =
                    files
                        .entry((md.dev(), md.ino()))
                        .or_insert((md.nlink(), 0, md.blocks() * 512));
                entry.1 += 1;
            }
        }
    }
    files
        .values()
        .filter(|(nlink, seen, _)| seen >= nlink)
        .map(|(_, _, bytes)| bytes)
        .sum()
}

/// First line of any `CACHEDIR.TAG` (see https://bford.info/cachedir/). It is
/// generic, not cargo specific, so it only counts together with
/// `.rustc_info.json`, which only cargo writes.
const CACHEDIR_SIGNATURE: &str = "Signature: 8a477f597d28d172789f06886806bc55";

/// Is `dir` a Cargo target directory? A dir named `target` next to a
/// `Cargo.toml` with a `debug/` or `release/` build counts. A dir with any
/// other name (a custom or shared target-dir) must carry both markers cargo
/// writes: `.rustc_info.json` and a `CACHEDIR.TAG` with the cache signature.
pub fn is_cargo_target(dir: &Path) -> bool {
    let tagged = fs::read_to_string(dir.join("CACHEDIR.TAG"))
        .is_ok_and(|t| t.starts_with(CACHEDIR_SIGNATURE));
    if tagged && dir.join(".rustc_info.json").is_file() {
        return true;
    }
    dir.file_name().is_some_and(|n| n == "target")
        && dir.parent().is_some_and(|p| p.join("Cargo.toml").is_file())
        && (dir.join("debug").is_dir() || dir.join("release").is_dir())
}

/// Every ecosystem a project dir belongs to. The JS/PHP family is one
/// exclusive pick (Laravel > Next > Nest > Node); independent ecosystems are
/// added next to it.
pub fn project_categories(dir: &Path) -> Vec<Category> {
    let mut cats = Vec::new();
    cats.extend(js_php_category(dir));
    let has = |names: &[&str]| names.iter().any(|n| dir.join(n).is_file());
    if has(&["pyproject.toml", "requirements.txt", "setup.py", "Pipfile"]) {
        cats.push(Category::Python);
    }
    if has(&["go.mod"]) {
        cats.push(Category::Go);
    }
    if has(&["pubspec.yaml"]) {
        cats.push(Category::Flutter);
    }
    if has(&GRADLE_FILES) || has(&["pom.xml"]) {
        cats.push(Category::Jvm);
    }
    if has(&["Podfile", "Package.swift"]) {
        cats.push(Category::Apple);
    }
    if has_dotnet_project(dir) {
        cats.push(Category::Dotnet);
    }
    cats
}

/// The .NET project file (`.csproj`, `.fsproj` or `.vbproj`) in `dir`, the
/// first by name when there are several. A `.sln` alone is not a project.
fn dotnet_project_file(dir: &Path) -> Option<PathBuf> {
    fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .is_some_and(|x| matches!(x.to_str(), Some("csproj" | "fsproj" | "vbproj")))
        })
        .min()
}

fn has_dotnet_project(dir: &Path) -> bool {
    dotnet_project_file(dir).is_some()
}

/// Which JS/PHP ecosystem a project dir belongs to, if any.
fn js_php_category(dir: &Path) -> Option<Category> {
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

/// Is `kind` one of the Python virtualenv dir names?
fn is_venv_kind(kind: &str) -> bool {
    matches!(kind, ".venv" | "venv")
}

/// Files that mark a Gradle build.
const GRADLE_FILES: [&str; 4] = [
    "build.gradle",
    "build.gradle.kts",
    "settings.gradle",
    "settings.gradle.kts",
];

fn has_gradle_file(project: &Path) -> bool {
    GRADLE_FILES.iter().any(|f| project.join(f).is_file())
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
        ],
        Category::Python => &[
            (".venv", ".venv"),
            ("venv", "venv"),
            (".pytest_cache", ".pytest_cache"),
            (".mypy_cache", ".mypy_cache"),
            (".ruff_cache", ".ruff_cache"),
            (".tox", ".tox"),
            (".nox", ".nox"),
        ],
        Category::Go => &[("vendor", "go vendor")],
        Category::Flutter => &[("build", "build"), (".dart_tool", ".dart_tool")],
        Category::Jvm => &[
            ("build", "build"),
            (".gradle", ".gradle"),
            ("target", "maven target"),
        ],
        Category::Apple => &[("Pods", "Pods"), (".build", "swiftpm")],
        Category::Dotnet => &[("bin", "bin"), ("obj", "obj")],
    }
}

/// Does the artifact at `path` really exist as `kind` for this project? Some
/// names are only artifacts with a marker: any `venv/` dir is not a
/// virtualenv unless it holds a `pyvenv.cfg`, and `build/` is only Gradle's
/// next to a Gradle build file.
fn artifact_present(cat: Category, kind: &str, project: &Path, path: &Path) -> bool {
    match (cat, kind) {
        (Category::Python, k) if is_venv_kind(k) => path.join("pyvenv.cfg").is_file(),
        (Category::Go, "go vendor") => path.join("modules.txt").is_file(),
        (Category::Jvm, "build" | ".gradle") => has_gradle_file(project),
        (Category::Jvm, "maven target") => project.join("pom.xml").is_file(),
        (Category::Apple, "Pods") => project.join("Podfile").is_file(),
        (Category::Apple, "swiftpm") => project.join("Package.swift").is_file(),
        _ => true,
    }
}

/// Names never descended into while looking for projects.
fn always_skip(name: &str) -> bool {
    matches!(
        name,
        "node_modules" | ".next" | ".git" | ".Trash" | "__pycache__"
    )
}

/// First path components of the artifacts `cats` claim in `dir`, which are
/// never descended into: they hold dependencies, not projects. A name shared
/// with ordinary folders (`build`, `vendor`, `venv`) only counts when it
/// really is the artifact; a nested path such as `storage/framework/views`
/// always does.
fn artifact_roots(dir: &Path, cats: &[Category]) -> Vec<&'static str> {
    cats.iter()
        .flat_map(|&cat| {
            artifacts(cat)
                .iter()
                .filter(move |(rel, kind)| {
                    rel.contains('/') || artifact_present(cat, kind, dir, &dir.join(rel))
                })
                .filter_map(|(rel, _)| rel.split('/').next())
        })
        .collect()
}

/// What a walk below a project does with a subdir.
#[derive(Debug, PartialEq, Eq)]
enum Descent {
    Enter,
    /// Never entered: skipped names, `~/Library`, artifact dirs.
    Skip,
    /// A cargo target dir: never entered, but it is an artifact itself.
    CargoTarget,
}

/// The one rule for descending into `child`, an entry of `dir` called `name`,
/// shared by `scan()` and the `__pycache__` walk. `roots` are the artifact
/// roots of `dir` and `home` is the user's home dir.
fn descent(
    dir: &Path,
    name: &std::ffi::OsStr,
    child: &Path,
    roots: &[&str],
    home: Option<&Path>,
) -> Descent {
    if is_cargo_target(child) {
        return Descent::CargoTarget;
    }
    let skipped = name
        .to_str()
        .is_some_and(|n| always_skip(n) || roots.contains(&n))
        || (name == "Library" && Some(dir) == home);
    if skipped {
        Descent::Skip
    } else {
        Descent::Enter
    }
}

/// Artifacts touched this recently are probably in use by a running build
/// or dev server, so deleting them now could break it.
pub const IN_USE_WINDOW: Duration = Duration::from_secs(10 * 60);

/// Does `path` still look like an artifact that is safe to delete?
pub fn still_deletable(f: &Found) -> bool {
    // A grouped row: `path` is only the project, so the single-path shape
    // checks do not apply. The parts are checked one by one instead.
    if f.kind == PYCACHE {
        return f.category == Category::Python
            && project_categories(&f.project).contains(&Category::Python)
            && f.path == f.project
            && !f.parts.is_empty()
            && f.blocked.is_none()
            && pycache_reason(&f.project, &f.parts).is_none();
    }
    let shape_ok = match f.category {
        Category::Rust => is_cargo_target(&f.path),
        cat => {
            project_categories(&f.project).contains(&cat)
                && artifacts(cat).iter().any(|(rel, kind)| {
                    f.project.join(rel) == f.path
                        && artifact_present(cat, kind, &f.project, &f.path)
                })
        }
    };
    f.blocked.is_none()
        && shape_ok
        && f.parts.as_slice() == std::slice::from_ref(&f.path)
        && f.path.is_dir()
        && !f.path.is_symlink()
        && safety_all(f.category, f.kind, &f.project, &f.path).is_none()
}

/// Kind of the grouped row that holds every `__pycache__` of a Python project.
const PYCACHE: &str = "__pycache__";

/// Every `__pycache__` dir of a Python project, sorted. Symlinks are not
/// followed. The walk keeps `scan()`'s boundaries (see `descent`) and also
/// stays out of virtualenvs (anything with a `pyvenv.cfg`, whatever its name),
/// nested repos, and subdirs that are Python projects with a row of their own.
fn pycache_dirs(project: &Path, home: Option<&Path>) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![project.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let roots = artifact_roots(&dir, &project_categories(&dir));
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            // `DirEntry::file_type` does not follow symlinks.
            if !e.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let p = e.path();
            let name = e.file_name();
            if name == PYCACHE {
                found.push(p);
            } else if descent(&dir, &name, &p, &roots, home) == Descent::Enter
                && !p.join("pyvenv.cfg").is_file()
                && p.join(".git").symlink_metadata().is_err()
                && !project_categories(&p).contains(&Category::Python)
            {
                stack.push(p);
            }
        }
    }
    found.sort();
    found
}

/// Why a project's `__pycache__` dirs must not be deleted: the first problem
/// found across `parts`, `None` when every one is safe to remove.
fn pycache_reason(project: &Path, parts: &[PathBuf]) -> Option<String> {
    parts.iter().find_map(|part| {
        if !is_plain_pycache(project, part) {
            return Some("not a plain __pycache__ dir".to_string());
        }
        let Ok(rd) = fs::read_dir(part) else {
            return Some("part of it cannot be read, cannot check it".to_string());
        };
        let only_pyc = rd.into_iter().all(|e| {
            e.is_ok_and(|e| {
                e.file_type().is_ok_and(|t| t.is_file())
                    && matches!(
                        Path::new(&e.file_name())
                            .extension()
                            .and_then(|x| x.to_str()),
                        Some("pyc" | "pyo")
                    )
            })
        });
        if !only_pyc {
            return Some("holds files other than .pyc, a run would not recreate them".to_string());
        }
        // Ask git from the part's own dir: a repo nested in the project can
        // track a `.pyc` that the project's own repo knows nothing about.
        safety(
            Category::Python,
            PYCACHE,
            part.parent().unwrap_or(project),
            part,
        )
    })
}

/// Is `part` a real `__pycache__` dir inside `project`, reached without
/// passing a symlink, `.git`, `node_modules` or a virtualenv?
fn is_plain_pycache(project: &Path, part: &Path) -> bool {
    let is_real_dir = |p: &Path| p.symlink_metadata().is_ok_and(|m| m.is_dir());
    let Ok(rel) = part.strip_prefix(project) else {
        return false;
    };
    // `..` or `.` would let a part name something outside the project, and an
    // empty path would make the project itself the part.
    if rel.as_os_str().is_empty()
        || rel
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return false;
    }
    if part.file_name().is_none_or(|n| n != PYCACHE) || !is_real_dir(part) {
        return false;
    }
    let mut cur = project.to_path_buf();
    let between = rel.parent().into_iter().flat_map(Path::components);
    for c in between {
        cur.push(c);
        let bad_name = cur
            .file_name()
            .is_some_and(|n| n == ".git" || n == "node_modules");
        if bad_name || !is_real_dir(&cur) || cur.join("pyvenv.cfg").is_file() {
            return false;
        }
    }
    true
}

/// What `delete` did: the bytes given back by the parts that went, and one
/// message per part that did not.
#[derive(Debug, Default)]
pub struct Deleted {
    pub freed: u64,
    pub errors: Vec<String>,
}

/// Delete an artifact after re-running every check. Removes only `f.parts`,
/// and tries every part even when one fails.
pub fn delete(f: &Found) -> Deleted {
    let mut done = Deleted::default();
    if !still_deletable(f) {
        done.errors.push(format!(
            "{}: no longer safe to delete, skipped",
            show(&f.path)
        ));
        return done;
    }
    for part in &f.parts {
        // A single part is the row itself, whose size is already known.
        let size = if f.parts.len() == 1 {
            f.size
        } else {
            reclaimable_size(part)
        };
        match fs::remove_dir_all(part) {
            Ok(()) => done.freed += size,
            Err(e) => done.errors.push(format!("{}: {e}", show(part))),
        }
    }
    done
}

/// Every (category, kind) of `project` whose artifact is `path`. A dir can be
/// claimed twice, e.g. `vendor/` in a Laravel app that also has a `go.mod`.
fn claimants(project: &Path, path: &Path) -> Vec<(Category, &'static str)> {
    project_categories(project)
        .into_iter()
        .flat_map(|cat| {
            artifacts(cat)
                .iter()
                .filter(move |(rel, kind)| {
                    project.join(rel) == path && artifact_present(cat, kind, project, path)
                })
                .map(move |(_, kind)| (cat, *kind))
        })
        .collect()
}

/// `safety()` for the listed owner and every other category that claims the
/// same dir: the row shows once, but each claimant's rules must pass.
fn safety_all(cat: Category, kind: &str, project: &Path, path: &Path) -> Option<String> {
    std::iter::once((cat, kind))
        .chain(
            claimants(project, path)
                .into_iter()
                .filter(|&(c, k)| (c, k) != (cat, kind)),
        )
        .find_map(|(c, k)| safety(c, k, project, path))
}

const JS_LOCKS: [&str; 6] = [
    "package-lock.json",
    "npm-shrinkwrap.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "bun.lock",
    "bun.lockb",
];

/// Look for a lockfile in `dir` and its ancestors and return its path. A
/// lockfile only counts next to its manifest (`package.json` /
/// `composer.json`), so a monorepo's root lockfile counts but a stray one does
/// not. The search stops at the repository root (a dir with `.git`) and never
/// reaches `$HOME` or above.
fn find_up(dir: &Path, manifest: &str, locks: &[&str]) -> Option<PathBuf> {
    let home = home();
    for d in dir.ancestors() {
        if home.as_deref().is_some_and(|h| h.starts_with(d)) {
            return None;
        }
        if d.join(manifest).is_file()
            && let Some(lock) = locks.iter().map(|n| d.join(n)).find(|l| l.is_file())
        {
            return Some(lock);
        }
        if d.join(".git").exists() {
            return None;
        }
    }
    None
}

/// Edits to a manifest more than this much after its lockfile was written mean
/// the lockfile no longer matches, so a reinstall may resolve other versions.
/// The slack absorbs a checkout writing both files a moment apart.
const LOCK_SLACK: Duration = Duration::from_secs(2);

/// Was `manifest` modified more than `LOCK_SLACK` after `lock`?
fn lock_is_stale(manifest: &Path, lock: &Path) -> bool {
    let mtime = |p: &Path| fs::metadata(p).and_then(|m| m.modified()).ok();
    match (mtime(manifest), mtime(lock)) {
        (Some(m), Some(l)) => m.duration_since(l).is_ok_and(|d| d > LOCK_SLACK),
        _ => false,
    }
}

/// Whether an install of the artifact itself can clear a newer input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Settle {
    /// Only a newer lockfile clears it.
    Never,
    /// A finished install does (`settled_by_install`).
    Marker,
    /// A finished install does, but only while the workspace file's catalogs
    /// and overrides still match what the lockfile recorded: `pnpm install
    /// --lockfile=false` rewrites the marker and leaves the lockfile behind.
    MarkerIfAgrees,
}

/// One thing besides the project's own package.json that decides what an
/// install resolves. It must be no newer than the lockfile, or the lockfile may
/// no longer describe the next install.
#[derive(Debug)]
enum Input {
    /// A file, and the name shown when it is the reason for a lock. A file
    /// that `settles` can be cleared by an install of its own (see
    /// `settled_by_install` for which ones); the rest only by a newer lockfile.
    File {
        path: PathBuf,
        label: String,
        settles: Settle,
    },
    /// Something names an input that cannot be read (a `pnpmfile=` with no
    /// value, a malformed `patchedDependencies` entry, a patches dir that
    /// cannot be walked). Counts as newer: when unsure, lock. The text says
    /// what it was.
    Unsure(String),
}

/// A config file is read only when it is a plain file of a sane size.
const MAX_CONFIG_BYTES: u64 = 1024 * 1024;

/// Most files looked at under a `patches/` dir; more is treated as unsure.
const MAX_PATCH_FILES: usize = 10_000;

/// The text of config file `path`: `Ok(None)` when it does not exist, `Err`
/// when it exists but is a symlink, too big or unreadable (it is then also an
/// input that `input_is_newer` refuses, but what it names stays unknown).
fn read_config(path: &Path) -> Result<Option<String>, ()> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(()),
        Ok(md) if md.is_file() && md.len() <= MAX_CONFIG_BYTES => {
            fs::read_to_string(path).map(Some).map_err(|_| ())
        }
        Ok(_) => Err(()),
    }
}

/// Values of `pnpmfile=` lines in an `.npmrc`. `Err` for an empty value.
fn npmrc_pnpmfiles(text: &str) -> Vec<Result<String, ()>> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#') && !l.starts_with(';'))
        .filter_map(|l| l.split_once('='))
        .filter(|(k, _)| k.trim() == "pnpmfile")
        .map(|(_, v)| {
            let v = v.trim();
            let v = v
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .or_else(|| v.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
                .unwrap_or(v);
            if v.is_empty() {
                Err(())
            } else {
                Ok(v.to_string())
            }
        })
        .collect()
}

/// Top-level `pnpmfile: <path>` lines of a `pnpm-workspace.yaml`.
fn workspace_pnpmfiles(text: &str) -> Vec<Result<String, ()>> {
    text.lines()
        .filter_map(|l| l.strip_prefix("pnpmfile:"))
        .map(|v| lockfile::unquote(v).ok_or(()))
        .collect()
}

/// Paths under a top-level `patchedDependencies:` of a `pnpm-workspace.yaml`:
/// indent-2 `name: path` lines. A line of any other shape is an `Err`.
fn workspace_patches(text: &str) -> Vec<Result<String, ()>> {
    let mut out = Vec::new();
    let mut inside = false;
    for line in text.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let indent = line.len() - line.trim_start_matches(' ').len();
        if indent == 0 {
            inside = false;
            if let Some(rest) = line.strip_prefix("patchedDependencies:") {
                // `{}` is an empty map; anything else inline is not understood.
                match rest.trim() {
                    "" => inside = true,
                    "{}" => {}
                    _ => out.push(Err(())),
                }
            }
        } else if inside {
            let path = (indent == 2)
                .then(|| lockfile::split_key(&line[2..]))
                .flatten()
                .and_then(|(_, rest)| lockfile::unquote(rest));
            out.push(path.ok_or(()));
        }
    }
    out
}

/// Paths in `pnpm.patchedDependencies` of a package.json, resolved by the
/// caller. `Err` when the file cannot be understood or an entry is not a
/// string.
fn manifest_patches(text: &str) -> Vec<Result<String, ()>> {
    let Some(doc) = lockfile::parse_manifest(text) else {
        return vec![Err(())];
    };
    let Some(patched) = doc.get("pnpm").and_then(|p| p.get("patchedDependencies")) else {
        return Vec::new();
    };
    match patched.members() {
        Some(members) => members
            .iter()
            .map(|(_, v)| v.as_str().map(str::to_string).ok_or(()))
            .collect(),
        None => vec![Err(())],
    }
}

/// Every regular file under `dir`, without following symlinks. A symlinked or
/// unreadable dir, or too many files, is `Unsure`.
fn patch_dir_inputs(dir: &Path, out: &mut Vec<Input>) {
    let Ok(md) = dir.symlink_metadata() else {
        return; // no patches dir
    };
    if !md.is_dir() {
        out.push(Input::Unsure("patches".to_string()));
        return;
    }
    let mut stack = vec![dir.to_path_buf()];
    let mut files = 0;
    while let Some(d) = stack.pop() {
        let Ok(rd) = fs::read_dir(&d) else {
            out.push(Input::Unsure("patches/".to_string()));
            return;
        };
        for e in rd.flatten() {
            let Ok(t) = e.file_type() else {
                out.push(Input::Unsure("patches/".to_string()));
                return;
            };
            if t.is_dir() {
                stack.push(e.path());
                continue;
            }
            files += 1;
            if files > MAX_PATCH_FILES {
                out.push(Input::Unsure("patches/".to_string()));
                return;
            }
            out.push(Input::File {
                path: e.path(),
                label: "patches/".to_string(),
                settles: Settle::Never,
            });
        }
    }
}

/// The name of `p` for a message.
fn file_label(p: &Path) -> String {
    p.file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
}

/// `.npmrc` keys that cannot change what an install from a lockfile puts in
/// `node_modules`: the lockfile pins integrity hashes, so credentials, the
/// registry to fetch from, proxies and TLS settings only decide how to reach
/// the same files. An `.npmrc` with nothing but these (and blank or comment
/// lines) is not an input at all, so adding a token does not lock anything.
const IGNORABLE_NPMRC_KEYS: [&str; 12] = [
    "_auth",
    "_authToken",
    "email",
    "registry",
    "proxy",
    "https-proxy",
    "noproxy",
    "strict-ssl",
    "cafile",
    "ca",
    "cert",
    "key",
];

/// Per-host credential keys (`//host/:_authToken`), ignorable for the same
/// reason; and `@scope:registry` is a registry setting.
const IGNORABLE_NPMRC_HOST_SUFFIXES: [&str; 4] =
    [":_authToken", ":_auth", ":username", ":_password"];

/// The `key=value` pairs of an `.npmrc`, comments and blank lines dropped. A
/// line without `=` has an empty key, which nothing ignores.
fn npmrc_keys(text: &str) -> Vec<&str> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with(';'))
        .map(|l| l.split_once('=').map_or("", |(k, _)| k.trim()))
        .collect()
}

/// Does every setting in this `.npmrc` leave what is installed unchanged?
fn npmrc_is_ignorable(text: &str) -> bool {
    npmrc_keys(text).iter().all(|k| {
        IGNORABLE_NPMRC_KEYS.contains(k)
            || (k.starts_with("//") && IGNORABLE_NPMRC_HOST_SUFFIXES.iter().any(|s| k.ends_with(s)))
            || (k.starts_with('@') && k.ends_with(":registry"))
    })
}

/// Does this `.npmrc` set `lockfile` (to anything)? With `lockfile=false`
/// pnpm ignores the lockfile, so a reinstall says nothing about it.
fn npmrc_sets_lockfile(text: &str) -> bool {
    npmrc_keys(text).contains(&"lockfile")
}

/// What `resolution_inputs` found.
struct Inputs {
    list: Vec<Input>,
    /// An `.npmrc` among the inputs sets `lockfile`: no config input of this
    /// lockfile can be settled by an install.
    never_settled: bool,
}

/// The install marker pnpm writes into `node_modules` when it finishes. It is
/// always the artifact's own: `pnpm install --filter` rewrites the workspace
/// root's marker without installing every member. npm's hidden lockfile is not
/// used (see `settled_by_install`), and yarn and bun have no marker.
fn install_marker(project: &Path, lock: &Path) -> Option<PathBuf> {
    (lock.file_name()? == "pnpm-lock.yaml").then(|| project.join("node_modules/.modules.yaml"))
}

/// Does the workspace file `yaml` still match what `lock` recorded of its
/// catalogs and overrides? Both are read under the usual limits (regular
/// files, no symlinks, a size cap); anything unreadable is `false`.
fn yaml_agrees(yaml: &Path, lock: &Path) -> bool {
    let read = |p: &Path, cap: u64| {
        let md = p.symlink_metadata().ok()?;
        (md.is_file() && md.len() <= cap)
            .then(|| fs::read_to_string(p).ok())
            .flatten()
    };
    match (
        read(lock, lockfile::MAX_LOCK_BYTES),
        read(yaml, MAX_CONFIG_BYTES),
    ) {
        (Some(l), Some(y)) => lockfile::pnpm_yaml_agrees(&l, &y),
        _ => false,
    }
}

/// Has an install finished since `input` was last edited? The marker must be
/// a regular file (never a symlink) modified after `input`, which itself must
/// be a regular file.
///
/// Only inputs that a normal install leaves the lockfile alone for are settled
/// this way, because only then a newer lockfile cannot be expected:
/// - `pnpm-workspace.yaml` (only while it agrees with the lockfile, see
///   `yaml_agrees`) and an `.npmrc` with a pnpm lockfile: pnpm rewrites
///   the lockfile when `overrides` or a catalog change, and leaves it when a
///   setting such as `onlyBuiltDependencies` does, so a finished install shows
///   the edit was applied. (`lockfile=false` is excluded: pnpm then skips the
///   lockfile and the marker proves nothing.)
/// - a pnpmfile (`.pnpmfile.cjs`, `.mjs`, a custom path) is never settled:
///   its checksum is recorded in the lockfile, so an install that applied it
///   also rewrites the lockfile. A marker alone, as after `pnpm install
///   --lockfile=false`, would hide a lockfile that still pins old versions.
/// - an `.npmrc` with an npm lockfile is never settled: npm rewrites
///   `package-lock.json` on every install, so a newer lockfile is the proof.
/// - patch files and the workspace root `package.json` keep their own rules.
fn settled_by_install(input: &Path, marker: Option<&Path>) -> bool {
    let regular = |p: &Path| p.symlink_metadata().is_ok_and(|m| m.is_file());
    let mtime = |p: &Path| fs::metadata(p).and_then(|m| m.modified()).ok();
    let Some(marker) = marker else { return false };
    if !regular(input) || !regular(marker) {
        return false;
    }
    matches!((mtime(marker), mtime(input)), (Some(m), Some(i)) if m > i)
}

/// Files besides the project's own package.json that decide what an install
/// resolves, for the lockfile `lock` serving `project`. Each must be no newer
/// than the lockfile. A path may not exist; a missing file is not an input.
///
/// - any JS lockfile: `.npmrc` next to the lockfile and in the project;
/// - only `pnpm-lock.yaml`:
///   - `pnpm-workspace.yaml` (overrides, catalogs) and `.pnpmfile.cjs` (hooks)
///     next to the lockfile, and `pnpm-workspace.yaml` in every ancestor up to
///     the repo root, which still applies with `shared-workspace-lockfile=false`;
///   - a pnpmfile at a custom path (`pnpmfile=` in an `.npmrc`, `pnpmfile:` in
///     a workspace file);
///   - patch files: everything under `patches/`, and the paths named by
///     `patchedDependencies` in the workspace file or in package.json.
fn resolution_inputs(project: &Path, lock: &Path) -> Inputs {
    let Some(base) = lock.parent() else {
        return Inputs {
            list: vec![Input::Unsure("the lockfile's dir".to_string())],
            never_settled: true,
        };
    };
    let is_pnpm = lock.file_name().is_some_and(|n| n == "pnpm-lock.yaml");
    let npmrc_settle = if is_pnpm {
        Settle::Marker
    } else {
        Settle::Never
    };
    let input = |path: PathBuf, label: &str, settles: Settle| Input::File {
        path,
        label: label.to_string(),
        settles,
    };
    let mut out = Vec::new();
    let mut never_settled = false;
    let mut npmrcs = vec![base.join(".npmrc")];
    if project != base {
        npmrcs.push(project.join(".npmrc"));
    }
    for p in &npmrcs {
        match read_config(p) {
            Ok(None) => {}
            // Only settings that cannot change the install: not an input.
            Ok(Some(text)) if npmrc_is_ignorable(&text) => {}
            Ok(Some(text)) => {
                never_settled |= npmrc_sets_lockfile(&text);
                out.push(input(p.clone(), ".npmrc", npmrc_settle));
            }
            // A symlink or an unreadable file: judged by `input_is_newer`.
            Err(()) => {
                never_settled = true;
                out.push(input(p.clone(), ".npmrc", npmrc_settle));
            }
        }
    }
    if !is_pnpm {
        return Inputs {
            list: out,
            never_settled,
        };
    }

    // Workspace files: next to the lockfile, then each ancestor, with the stop
    // rules of `find_up`: never at or above $HOME, and not past a repo root.
    let home = home();
    let mut workspaces = vec![base.join("pnpm-workspace.yaml")];
    for d in base.ancestors() {
        if home.as_deref().is_some_and(|h| h.starts_with(d)) {
            break;
        }
        if d != base {
            workspaces.push(d.join("pnpm-workspace.yaml"));
        }
        if d.join(".git").exists() {
            break;
        }
    }
    for w in &workspaces {
        out.push(input(
            w.clone(),
            "pnpm-workspace.yaml",
            Settle::MarkerIfAgrees,
        ));
    }
    // pnpm loads either spelling of the hook file.
    for hook in [".pnpmfile.cjs", ".pnpmfile.mjs"] {
        out.push(input(base.join(hook), hook, Settle::Never));
    }

    // Paths named inside config files, each relative to the file naming it:
    // a custom pnpmfile or a patch file, neither settled by a marker.
    let mut named: Vec<(PathBuf, Result<String, ()>)> = Vec::new();
    let mut add = |file: &Path,
                   text: Result<Option<String>, ()>,
                   find: &dyn Fn(&str) -> Vec<Result<String, ()>>| {
        let dir = file.parent().unwrap_or(base).to_path_buf();
        let before = named.len();
        match text {
            Err(()) => named.push((dir, Err(()))),
            Ok(None) => {}
            Ok(Some(t)) => named.extend(find(&t).into_iter().map(|r| (dir.clone(), r))),
        }
        named.len() - before
    };
    for p in &npmrcs {
        add(p, read_config(p), &npmrc_pnpmfiles);
    }
    let mut patched = 0;
    for w in &workspaces {
        let text = read_config(w);
        add(w, text.clone(), &workspace_pnpmfiles);
        patched += add(w, text, &workspace_patches);
    }
    let manifest = base.join("package.json");
    patched += add(&manifest, read_config(&manifest), &manifest_patches);
    for (dir, path) in named {
        match path {
            Ok(rel) => {
                let p = dir.join(&rel);
                let in_patches = p.starts_with(base.join("patches"));
                let label = if in_patches {
                    "patches/".to_string()
                } else {
                    file_label(&p)
                };
                out.push(Input::File {
                    path: p,
                    label,
                    settles: Settle::Never,
                });
            }
            Err(()) => out.push(Input::Unsure(
                "an unreadable pnpmfile or patch entry".to_string(),
            )),
        }
    }
    // pnpm's default patches dir only matters when something is patched: an
    // unrelated `patches/` (a patch-package setup, say) is not an input.
    if patched > 0 {
        patch_dir_inputs(&base.join("patches"), &mut out);
    }
    Inputs {
        list: out,
        never_settled,
    }
}

/// Is `input` newer than `lock`, or impossible to judge? A missing file is
/// not an input at all. A symlink or an unreadable file counts as newer: its
/// age says nothing about when its target last changed.
fn input_is_newer(input: &Path, lock: &Path) -> bool {
    match input.symlink_metadata() {
        Ok(md) => md.file_type().is_symlink() || lock_is_stale(input, lock),
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    }
}

/// The reason to lock because a resolution input is newer than `lock`.
fn newer_input_reason(project: &Path, lock: &Path) -> Option<String> {
    let because = |what: &str| {
        format!(
            "{} older than {what}, reinstall may change versions",
            file_label(lock)
        )
    };
    let inputs = resolution_inputs(project, lock);
    let marker = install_marker(project, lock);
    inputs.list.iter().find_map(|i| match i {
        Input::File {
            path,
            label,
            settles,
        } => {
            let newer = input_is_newer(path, lock);
            // A config input an install has since processed is settled, unless
            // an `.npmrc` turns the lockfile off.
            let settled = !inputs.never_settled
                && match settles {
                    Settle::Never => false,
                    Settle::Marker => settled_by_install(path, marker.as_deref()),
                    Settle::MarkerIfAgrees => {
                        settled_by_install(path, marker.as_deref()) && yaml_agrees(path, lock)
                    }
                };
            (newer && !settled).then(|| because(label))
        }
        Input::Unsure(what) => Some(because(what)),
    })
}

/// The lock reason for `node_modules` of `project` given its lockfile.
fn js_lock_reason(project: &Path, lock: &Path) -> Option<String> {
    let manifest = project.join("package.json");
    if let Some(r) = newer_input_reason(project, lock) {
        return Some(r);
    }
    // The workspace root's package.json: `overrides`/`pnpm` keys and root
    // dependencies apply to every member. Newer is fine while its own
    // importer still matches (a version bump), and a root manifest that uses
    // a bail key never matches.
    if let Some(base) = lock.parent()
        && project != base
    {
        let root = base.join("package.json");
        if input_is_newer(&root, lock) && !lockfile_vouches(base, lock) {
            return Some(format!(
                "{} older than package.json (workspace root), reinstall may change versions",
                file_label(lock)
            ));
        }
    }
    if lock_is_stale(&manifest, lock) && lockfile_vouches(project, lock) {
        return None;
    }
    stale_reason(&manifest, lock)
}

/// Does the npm or pnpm lockfile `lock` record the same dependency specs as
/// the `package.json` of `project`? Other inputs are `resolution_inputs`, which
/// the caller has already checked. Any doubt (a symlink, a huge file, an
/// unreadable one, a project outside the lockfile's dir, a format that is not
/// understood) answers `false`, which keeps the lock.
fn lockfile_vouches(project: &Path, lock: &Path) -> bool {
    let manifest = project.join("package.json");
    let Some(rel) = lock
        .parent()
        .and_then(|base| project.strip_prefix(base).ok())
    else {
        return false;
    };
    let mut importer = Vec::new();
    for c in rel.components() {
        match c {
            std::path::Component::Normal(n) => match n.to_str() {
                Some(n) => importer.push(n),
                None => return false,
            },
            _ => return false,
        }
    }
    let read = |p: &Path| {
        let md = p.symlink_metadata().ok()?;
        (md.is_file() && md.len() <= lockfile::MAX_LOCK_BYTES)
            .then(|| fs::read_to_string(p).ok())
            .flatten()
    };
    match (read(lock), read(&manifest)) {
        (Some(l), Some(m)) => lockfile::lock_matches(lock, &l, &importer.join("/"), &m),
        _ => false,
    }
}

/// The lock reason when `lock` is older than `manifest`, if it is.
fn stale_reason(manifest: &Path, lock: &Path) -> Option<String> {
    let name = |p: &Path| {
        p.file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
    };
    lock_is_stale(manifest, lock).then(|| {
        format!(
            "{} older than {}, reinstall may change versions",
            name(lock),
            name(manifest)
        )
    })
}

/// What git says about the files under an artifact. Variants are ordered by
/// how strongly they lock, so the answer for several repos is their `max`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum GitState {
    /// Not inside a git repository.
    NoRepo,
    /// Inside a repository and git confirms nothing under the path is tracked.
    Untracked,
    /// Inside a repository, but git could not answer (failed to run, or
    /// exited non-zero, e.g. a worktree whose gitdir was pruned).
    Unknown,
    /// Git reports tracked files under the path.
    Tracked,
}

/// Does any repo enclosing `project` track a file under `path`? Deleting
/// tracked files would show up as changes and could lose uncommitted edits,
/// so those are locked. Every enclosing repo is asked, not just the nearest:
/// an outer repo can track files under a repo nested inside it.
fn git_state(project: &Path, path: &Path) -> GitState {
    project
        .ancestors()
        // `symlink_metadata`, not `exists`: a `.git` symlink to a missing
        // gitdir still means a repo is here, and git failing on it must lock.
        .filter(|d| d.join(".git").symlink_metadata().is_ok())
        .map(|repo| ls_files(repo, path))
        .max()
        .unwrap_or(GitState::NoRepo)
}

/// Ask the repo at `repo` whether it tracks any file under `path`.
fn ls_files(repo: &Path, path: &Path) -> GitState {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["ls-files", "-z", "--"])
        .arg(path)
        .stderr(std::process::Stdio::null())
        .output();
    match out {
        Err(_) => GitState::Unknown,
        // A bare repo has no working tree, so it tracks nothing below it.
        Ok(o) if !o.status.success() && is_bare(repo) => GitState::Untracked,
        Ok(o) if !o.status.success() => GitState::Unknown,
        Ok(o) if o.stdout.is_empty() => GitState::Untracked,
        Ok(_) => GitState::Tracked,
    }
}

/// Is the repo at `repo` (e.g. a dotfiles `git init --bare ~/.git`) bare?
fn is_bare(repo: &Path) -> bool {
    std::process::Command::new("git")
        .arg("-C")
        .arg(repo.join(".git"))
        .args(["rev-parse", "--is-bare-repository"])
        .stderr(std::process::Stdio::null())
        .output()
        .is_ok_and(|o| o.status.success() && o.stdout.starts_with(b"true"))
}

/// Why deleting this artifact would not be a clean, lossless rebuild.
/// `None` means it is safe: the next build/install recreates it exactly.
pub fn safety(cat: Category, kind: &str, project: &Path, path: &Path) -> Option<String> {
    let reason = match (cat, kind) {
        (Category::Rust, "target") if !project.join("Cargo.toml").is_file() => {
            if path.file_name().is_some_and(|n| n == "target") {
                Some("no Cargo.toml, could not be rebuilt".to_string())
            } else {
                Some("shared target dir, no Cargo.toml next to it".to_string())
            }
        }
        (Category::Node | Category::Next | Category::Nest | Category::Laravel, "node_modules") => {
            match find_up(project, "package.json", &JS_LOCKS) {
                None => Some("no lockfile, reinstall may change versions".to_string()),
                Some(lock) => js_lock_reason(project, &lock),
            }
        }
        (Category::Laravel, "vendor") => {
            match find_up(project, "composer.json", &["composer.lock"]) {
                None => Some("no composer.lock, reinstall may change versions".to_string()),
                Some(lock) => stale_reason(&project.join("composer.json"), &lock),
            }
        }
        (Category::Python, k) if is_venv_kind(k) => python_lock_reason(project),
        (Category::Flutter, "build" | ".dart_tool") => lock_reason(
            project,
            "pubspec.yaml",
            "pubspec.lock",
            "no pubspec.lock, pub get may change versions",
        ),
        (Category::Jvm, "build" | ".gradle") if !has_gradle_file(project) => {
            Some("no Gradle build file next to it".to_string())
        }
        (Category::Jvm, "maven target") if !project.join("pom.xml").is_file() => {
            Some("no pom.xml next to it".to_string())
        }
        (Category::Apple, "Pods") => lock_reason(
            project,
            "Podfile",
            "Podfile.lock",
            "no Podfile.lock, pod install may change versions",
        ),
        (Category::Apple, "swiftpm") => lock_reason(
            project,
            "Package.swift",
            "Package.resolved",
            "no Package.resolved, swift build may change versions",
        ),
        (Category::Dotnet, "obj") => dotnet_lock_reason(project),
        (Category::Dotnet, "bin") => dotnet_bin_reason(),
        (Category::Go, "go vendor") => lock_reason(
            project,
            "go.mod",
            "go.sum",
            "no go.sum, go mod vendor may change versions",
        ),
        (Category::Nest, "dist") if !project.join("src").is_dir() => {
            Some("no src/ to rebuild dist from".to_string())
        }
        _ => None,
    };
    if reason.is_some() {
        return reason;
    }
    let recent = last_activity(path)
        .and_then(|t| clock().duration_since(t).ok())
        .is_some_and(|age| age < IN_USE_WINDOW);
    if recent {
        return Some("changed in the last 10 min, may be in use".into());
    }
    match git_state(project, path) {
        GitState::Tracked => return Some("contains files tracked by git".into()),
        GitState::Unknown => {
            return Some("git could not read this repo, cannot prove nothing is tracked".into());
        }
        GitState::NoRepo | GitState::Untracked => {}
    }
    // SwiftPM re-clones its checkouts from `Package.resolved`, and edited
    // packages live in `Packages/`, outside `.build`.
    let skip: &[&str] = match (cat, kind) {
        (Category::Apple, "swiftpm") => &["checkouts", "repositories"],
        _ => &[],
    };
    match contains_git(path, skip) {
        GitInside::Found => {
            return Some("contains a git repo, its local commits would be lost".into());
        }
        GitInside::Unreadable => {
            return Some("part of it cannot be read, cannot check it".into());
        }
        GitInside::Absent => {}
    }
    None
}

/// What a search for `.git` under a dir turned up.
#[derive(Debug, PartialEq, Eq)]
enum GitInside {
    Found,
    Absent,
    /// Some part could not be read, so a `.git` there cannot be ruled out.
    Unreadable,
}

/// Is there a `.git` (dir, file or symlink) anywhere under `dir`? A repo
/// inside an artifact (e.g. `composer install --prefer-source`) can hold
/// local commits that no reinstall brings back. Symlinks are not followed.
/// Subdirs of `dir` itself named in `skip` are not searched. A found repo wins
/// over an unreadable part.
fn contains_git(dir: &Path, skip: &[&str]) -> GitInside {
    let mut unreadable = false;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = fs::read_dir(&d) else {
            unreadable = true;
            continue;
        };
        for e in rd {
            let Ok(e) = e else {
                unreadable = true;
                continue;
            };
            if e.file_name() == ".git" {
                return GitInside::Found;
            }
            let skipped = d == dir && skip.iter().any(|n| e.file_name() == *n);
            if !skipped && e.file_type().is_ok_and(|t| t.is_dir()) {
                stack.push(e.path());
            }
        }
    }
    if unreadable {
        GitInside::Unreadable
    } else {
        GitInside::Absent
    }
}

/// Why `obj/` could not be restored exactly: neither `packages.lock.json` nor
/// central package management, or a lockfile older than the project file.
fn dotnet_lock_reason(project: &Path) -> Option<String> {
    let lock = project.join("packages.lock.json");
    if lock.is_file() {
        let manifest = dotnet_project_file(project)?;
        return stale_reason(&manifest, &lock);
    }
    let central = find_up(
        project,
        "Directory.Packages.props",
        &["Directory.Packages.props"],
    );
    central
        .is_none()
        .then(|| "no packages.lock.json, restore may change versions".to_string())
}

/// `bin/` holds build output, but apps run from it also write runtime data
/// there (a SQLite file, logs, uploads) that no build recreates. Telling the
/// two apart needs MSBuild's own file list, so until then `bin/` is locked.
fn dotnet_bin_reason() -> Option<String> {
    Some("may hold app data a build does not recreate".to_string())
}

/// Lock reason for a project with one manifest and one lockfile next to it:
/// `missing` when the lockfile is absent, else the stale-lockfile reason.
fn lock_reason(project: &Path, manifest: &str, lock: &str, missing: &str) -> Option<String> {
    let lock = project.join(lock);
    if !lock.is_file() {
        return Some(missing.to_string());
    }
    stale_reason(&project.join(manifest), &lock)
}

/// Lockfiles a Python project may pin its virtualenv with, and the manifest
/// each one is checked against.
const PY_LOCKS: [(&str, &str); 4] = [
    ("uv.lock", "pyproject.toml"),
    ("poetry.lock", "pyproject.toml"),
    ("Pipfile.lock", "Pipfile"),
    ("pdm.lock", "pyproject.toml"),
];

/// Why a virtualenv could not be rebuilt exactly: no tool lockfile (a hand
/// written `requirements.txt` leaves transitive dependencies free, so it never
/// counts), or a lockfile older than its manifest.
fn python_lock_reason(project: &Path) -> Option<String> {
    match PY_LOCKS.iter().find(|(l, _)| project.join(l).is_file()) {
        Some((lock, manifest)) => stale_reason(&project.join(manifest), &project.join(lock)),
        None => Some("no lockfile, reinstall may change versions".to_string()),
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

fn recommendation(last_used: Option<SystemTime>, now: SystemTime) -> Option<String> {
    let age = now.duration_since(last_used?).ok()?;
    (age >= STALE_AFTER).then(|| format!("unused for {} days", age.as_secs() / 86400))
}

/// Current time. Tests run an hour ahead so fresh fixtures are not "in use".
fn clock() -> SystemTime {
    if cfg!(test) {
        SystemTime::now() + Duration::from_secs(3600)
    } else {
        SystemTime::now()
    }
}

fn push(
    out: &mut Vec<Found>,
    category: Category,
    kind: &'static str,
    path: PathBuf,
    project: PathBuf,
) {
    let now = clock();
    let size = reclaimable_size(&path);
    let last_used = last_activity(&path);
    let blocked = safety_all(category, kind, &project, &path);
    let recommend = if blocked.is_none() {
        recommendation(last_used, now)
    } else {
        None
    };
    out.push(Found {
        category,
        kind,
        parts: vec![path.clone()],
        path,
        project,
        size,
        last_used,
        recommend,
        blocked,
    });
}

/// Push the one `__pycache__` row of a Python project, if it has any.
fn push_pycache(out: &mut Vec<Found>, project: PathBuf, home: Option<&Path>) {
    let parts = pycache_dirs(&project, home);
    if parts.is_empty() {
        return;
    }
    let size = parts.iter().map(|p| reclaimable_size(p)).sum();
    let last_used = parts.iter().filter_map(|p| last_activity(p)).max();
    let blocked = pycache_reason(&project, &parts);
    let recommend = if blocked.is_none() {
        recommendation(last_used, clock())
    } else {
        None
    };
    out.push(Found {
        category: Category::Python,
        kind: PYCACHE,
        path: project.clone(),
        parts,
        project,
        size,
        last_used,
        recommend,
        blocked,
    });
}

/// Find artifacts of the wanted categories below `root`.
pub fn scan(root: &Path, want: &HashSet<Category>, out: &mut Vec<Found>, _seen: &mut Seen) {
    let home = home();
    let home = home.as_deref();
    // Paths already reported, so a dir claimed by two categories shows once.
    let mut listed: HashSet<PathBuf> = HashSet::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        // Artifact dirs of every detected category are never descended into,
        // wanted or not: they hold dependencies, not projects.
        let cats = project_categories(&dir);
        let roots = artifact_roots(&dir, &cats);
        for &cat in &cats {
            for (rel, kind) in artifacts(cat) {
                let p = dir.join(rel);
                if want.contains(&cat)
                    && p.is_dir()
                    && !p.is_symlink()
                    && !is_cargo_target(&p)
                    && artifact_present(cat, kind, &dir, &p)
                    && listed.insert(p.clone())
                {
                    push(out, cat, kind, p, dir.clone());
                }
            }
        }
        if want.contains(&Category::Python) && cats.contains(&Category::Python) {
            push_pycache(out, dir.clone(), home);
        }
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            if !e.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let p = e.path();
            match descent(&dir, &e.file_name(), &p, &roots, home) {
                Descent::Enter => stack.push(p),
                Descent::Skip => {}
                Descent::CargoTarget => {
                    if want.contains(&Category::Rust) && listed.insert(p.clone()) {
                        let project = dir.clone();
                        push(out, Category::Rust, "target", p, project);
                    }
                }
            }
        }
    }
}

pub fn home() -> Option<PathBuf> {
    env::var_os("HOME").map(PathBuf::from)
}

/// A path made safe to print: control characters in file names (which a
/// cloned repo could use to inject terminal escape codes) become `?`.
pub fn show(p: &Path) -> String {
    p.display()
        .to_string()
        .chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

/// Report global caches shared by all projects.
pub fn global_caches(want: &HashSet<Category>, out: &mut Vec<Found>, seen: &mut Seen) {
    let Some(h) = home() else { return };
    let cargo = env::var_os("CARGO_HOME").map_or_else(|| h.join(".cargo"), PathBuf::from);
    let rustup = env::var_os("RUSTUP_HOME").map_or_else(|| h.join(".rustup"), PathBuf::from);
    let go_cache = env::var_os("GOCACHE").map_or_else(
        || {
            if cfg!(target_os = "macos") {
                h.join("Library/Caches/go-build")
            } else {
                h.join(".cache/go-build")
            }
        },
        PathBuf::from,
    );
    let go_mod = env::var_os("GOMODCACHE").map_or_else(
        || {
            // GOPATH may list several dirs; modules are downloaded to the first.
            env::var_os("GOPATH")
                .and_then(|g| env::split_paths(&g).find(|p| !p.as_os_str().is_empty()))
                .unwrap_or_else(|| h.join("go"))
                .join("pkg/mod")
        },
        PathBuf::from,
    );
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
        (Category::Go, "go build", go_cache),
        (Category::Go, "go mod", go_mod),
        (Category::Jvm, "gradle", h.join(".gradle/caches")),
        (Category::Jvm, "maven", h.join(".m2/repository")),
        (Category::Dotnet, "nuget", h.join(".nuget/packages")),
        (
            Category::Apple,
            "DerivedData",
            h.join("Library/Developer/Xcode/DerivedData"),
        ),
        (
            Category::Apple,
            "simulator",
            h.join("Library/Developer/CoreSimulator/Caches"),
        ),
    ];
    for (category, kind, p) in candidates {
        if want.contains(&category) && p.is_dir() {
            let size = dir_size(&p, seen);
            out.push(Found {
                category,
                kind,
                parts: vec![p.clone()],
                project: p.clone(),
                path: p,
                size,
                last_used: None,
                recommend: None,
                blocked: Some("global cache, view only".into()),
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
        let d = env::temp_dir().join(format!("kamikaze-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn git_init(dir: &Path) {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["init", "-q"])
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git init {dir:?}");
    }

    /// Write the `CACHEDIR.TAG` cargo puts in a target dir.
    fn cargo_tag(dir: &Path) {
        fs::write(
            dir.join("CACHEDIR.TAG"),
            format!(
                "{CACHEDIR_SIGNATURE}\n# This file is a cache directory tag created by cargo.\n"
            ),
        )
        .unwrap();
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
    fn finds_rust_targets_and_blocks_orphans() {
        let root = tmp("scan");
        fs::create_dir_all(root.join("a/target/debug")).unwrap();
        fs::write(root.join("a/Cargo.toml"), "").unwrap();
        fs::write(root.join("a/target/debug/x"), vec![0u8; 8192]).unwrap();
        fs::create_dir_all(root.join("b/target")).unwrap();
        fs::write(root.join("b/target/.rustc_info.json"), "{}").unwrap();
        cargo_tag(&root.join("b/target"));
        fs::create_dir_all(root.join("c/target/debug")).unwrap();

        // A shared target dir (custom name) has both markers but no Cargo.toml.
        fs::create_dir_all(root.join("shared-out")).unwrap();
        fs::write(root.join("shared-out/.rustc_info.json"), "{}").unwrap();
        cargo_tag(&root.join("shared-out"));

        let found = scan_all(std::slice::from_ref(&root), &all(), false);
        assert_eq!(
            rel(&found, &root),
            [
                ("a/target".into(), "Rust"),
                ("b/target".into(), "Rust"),
                ("shared-out".into(), "Rust")
            ]
        );
        let a = found.iter().find(|f| f.path.ends_with("a/target")).unwrap();
        assert!(a.blocked.is_none());
        assert!(still_deletable(a));
        assert!(a.size >= 8192);
        // No Cargo.toml: its binaries could not be rebuilt, so it is locked.
        let b = found.iter().find(|f| f.path.ends_with("b/target")).unwrap();
        assert!(b.blocked.is_some());
        assert!(b.recommend.is_none());
        assert!(!still_deletable(b));
        let shared = found
            .iter()
            .find(|f| f.path.ends_with("shared-out"))
            .unwrap();
        assert!(
            shared
                .blocked
                .as_deref()
                .unwrap()
                .contains("shared target dir")
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn classifies_js_and_laravel_projects() {
        let root = tmp("eco");
        let mk = |p: &str| fs::create_dir_all(root.join(p)).unwrap();
        let wr = |p: &str, s: &str| fs::write(root.join(p), s).unwrap();
        git_init(&root);
        mk("plain/node_modules/left-pad");
        wr("plain/package.json", "{}");
        wr("plain/package-lock.json", "{}");
        mk("web/node_modules");
        mk("web/.next/cache");
        wr("web/package.json", r#"{"dependencies":{"next":"15"}}"#);
        wr("web/pnpm-lock.yaml", "");
        mk("api/node_modules");
        mk("api/dist");
        mk("api/src");
        wr("api/package.json", "{}");
        wr("api/nest-cli.json", "{}");
        wr("api/yarn.lock", "");
        mk("shop/vendor/laravel");
        mk("shop/node_modules");
        mk("shop/storage/framework/views");
        wr("shop/artisan", "");
        wr("shop/composer.json", "{}");
        wr("shop/composer.lock", "{}");
        wr("shop/package.json", "{}");
        wr("shop/package-lock.json", "{}");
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
    fn blocks_what_cannot_be_restored_exactly() {
        let root = tmp("safety");
        let mk = |p: &str| fs::create_dir_all(root.join(p)).unwrap();
        let wr = |p: &str, s: &str| fs::write(root.join(p), s).unwrap();
        git_init(&root);
        // No lockfile anywhere up to the repo root.
        mk("nolock/node_modules");
        wr("nolock/package.json", "{}");
        // Monorepo: lockfile only at the workspace root.
        mk("mono/apps/web/node_modules");
        wr("mono/pnpm-lock.yaml", "");
        wr("mono/package.json", "{}");
        wr("mono/apps/web/package.json", "{}");
        // Laravel without composer.lock.
        mk("shop/vendor");
        wr("shop/artisan", "");
        wr("shop/composer.json", "{}");
        // Nest dist without src/.
        mk("api/dist");
        wr("api/package.json", "{}");
        wr("api/nest-cli.json", "{}");

        let found = scan_all(std::slice::from_ref(&root), &all(), false);
        let blocked = |suffix: &str| {
            found
                .iter()
                .find(|f| f.path.ends_with(suffix))
                .unwrap_or_else(|| panic!("{suffix} not found"))
                .blocked
                .clone()
        };
        assert!(blocked("nolock/node_modules").unwrap().contains("lockfile"));
        assert!(blocked("apps/web/node_modules").is_none());
        assert!(blocked("shop/vendor").unwrap().contains("composer.lock"));
        assert!(blocked("api/dist").unwrap().contains("src/"));
        // The repo root bounds the search: a lockfile above it does not count.
        assert!(find_up(&root.join("nolock"), "package.json", &["pnpm-lock.yaml"]).is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stray_lockfile_without_manifest_does_not_count() {
        let root = tmp("stray");
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::create_dir_all(root.join("app/node_modules")).unwrap();
        fs::write(root.join("app/package.json"), "{}").unwrap();
        // Lockfile above the project but with no package.json next to it.
        fs::write(root.join("package-lock.json"), "{}").unwrap();
        assert!(find_up(&root.join("app"), "package.json", &JS_LOCKS).is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn git_tracked_artifacts_are_locked() {
        let root = tmp("git");
        let git = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(args)
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "git {args:?}");
        };
        git_init(&root);
        fs::create_dir_all(root.join("shop/vendor/pkg")).unwrap();
        fs::write(root.join("shop/vendor/pkg/a.php"), "<?php").unwrap();
        fs::write(root.join("shop/artisan"), "").unwrap();
        fs::write(root.join("shop/composer.json"), "{}").unwrap();
        fs::write(root.join("shop/composer.lock"), "{}").unwrap();
        let vendor = root.join("shop/vendor");
        let shop = root.join("shop");
        assert!(safety(Category::Laravel, "vendor", &shop, &vendor).is_none());
        git(&["add", "-f", "shop/vendor/pkg/a.php"]);
        let why = safety(Category::Laravel, "vendor", &shop, &vendor);
        assert!(why.unwrap().contains("tracked by git"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn outer_repo_tracking_under_a_nested_repo_locks() {
        let root = tmp("nested");
        let site = root.join("inner/site");
        fs::create_dir_all(site.join("node_modules/q")).unwrap();
        fs::write(site.join("node_modules/q/p.js"), "x").unwrap();
        fs::write(site.join("package.json"), "{}").unwrap();
        fs::write(site.join("package-lock.json"), "{}").unwrap();
        git_init(&root);
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["add", "-f", "inner/site/node_modules/q/p.js"])
            .status()
            .unwrap()
            .success();
        assert!(ok, "git add");
        // A repo created later inside the outer one does not track the file.
        git_init(&root.join("inner"));
        let nm = site.join("node_modules");
        let why = safety(Category::Node, "node_modules", &site, &nm);
        assert!(why.unwrap().contains("tracked by git"));
        // The outer repo cannot be read: still locked, even though the
        // nearest repo answers cleanly.
        fs::remove_dir_all(root.join(".git")).unwrap();
        fs::write(root.join(".git"), "gitdir: /nonexistent/kamikaze-test\n").unwrap();
        let why = safety(Category::Node, "node_modules", &site, &nm);
        assert!(why.unwrap().contains("git could not read"));
        // A bare repo at the outer `.git` (dotfiles style) tracks nothing
        // here, so it must not lock what the nearest repo calls untracked.
        fs::remove_file(root.join(".git")).unwrap();
        let ok = std::process::Command::new("git")
            .args(["init", "-q", "--bare"])
            .arg(root.join(".git"))
            .status()
            .unwrap()
            .success();
        assert!(ok, "git init --bare");
        assert!(safety(Category::Node, "node_modules", &site, &nm).is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn git_repo_inside_an_artifact_locks() {
        let root = tmp("innergit");
        git_init(&root);
        let shop = root.join("shop");
        let lib = shop.join("vendor/acme/lib");
        fs::create_dir_all(&lib).unwrap();
        for f in ["artisan", "composer.json", "composer.lock"] {
            fs::write(shop.join(f), "{}").unwrap();
        }
        let vendor = shop.join("vendor");
        let check = || safety(Category::Laravel, "vendor", &shop, &vendor);
        assert!(check().is_none());
        fs::create_dir(lib.join(".git")).unwrap();
        assert!(check().unwrap().contains("contains a git repo"));
        // A worktree or submodule has a `.git` file instead of a dir.
        fs::remove_dir(lib.join(".git")).unwrap();
        fs::write(lib.join(".git"), "gitdir: ../elsewhere\n").unwrap();
        assert!(check().unwrap().contains("contains a git repo"));
        // A symlink is not followed, but its name still counts.
        fs::remove_file(lib.join(".git")).unwrap();
        std::os::unix::fs::symlink(root.join("gone"), lib.join(".git")).unwrap();
        assert!(check().unwrap().contains("contains a git repo"));
        fs::remove_file(lib.join(".git")).unwrap();
        assert!(check().is_none());
        fs::remove_dir_all(root).unwrap();
    }

    fn set_mtime(path: &Path, t: SystemTime) {
        let f = if path.is_dir() {
            fs::File::open(path)
        } else {
            fs::File::options().write(true).open(path)
        };
        f.unwrap().set_modified(t).unwrap();
    }

    #[test]
    fn stale_lockfile_locks() {
        let root = tmp("stale");
        git_init(&root);
        let mk = |p: &str| fs::create_dir_all(root.join(p)).unwrap();
        let wr = |p: &str| fs::write(root.join(p), "{}").unwrap();
        let t = SystemTime::now() - Duration::from_secs(48 * 3600);
        let hour = Duration::from_secs(3600);
        let aged = |manifest: &str, lock: &str, gap: Duration| {
            set_mtime(&root.join(lock), t);
            set_mtime(&root.join(manifest), t + gap);
        };

        // Node: lockfile an hour older than package.json.
        mk("app/node_modules");
        wr("app/package.json");
        wr("app/pnpm-lock.yaml");
        let app = root.join("app");
        let nm = app.join("node_modules");
        let check = || safety(Category::Node, "node_modules", &app, &nm);
        aged("app/package.json", "app/pnpm-lock.yaml", hour);
        assert_eq!(
            check().as_deref(),
            Some("pnpm-lock.yaml older than package.json, reinstall may change versions")
        );
        // Within the slack the pair counts as written together.
        aged(
            "app/package.json",
            "app/pnpm-lock.yaml",
            Duration::from_secs(1),
        );
        assert!(check().is_none());

        // Laravel: composer.json an hour newer than composer.lock.
        mk("shop/vendor");
        for f in ["artisan", "composer.json", "composer.lock"] {
            wr(&format!("shop/{f}"));
        }
        let shop = root.join("shop");
        let vendor = shop.join("vendor");
        let check = || safety(Category::Laravel, "vendor", &shop, &vendor);
        assert!(check().is_none());
        aged("shop/composer.json", "shop/composer.lock", hour);
        assert!(
            check()
                .unwrap()
                .contains("composer.lock older than composer.json")
        );

        // Monorepo: the workspace's own package.json against the root lockfile.
        mk("mono/apps/web/node_modules");
        wr("mono/pnpm-lock.yaml");
        wr("mono/package.json");
        wr("mono/apps/web/package.json");
        let web = root.join("mono/apps/web");
        let nm = web.join("node_modules");
        let check = || safety(Category::Node, "node_modules", &web, &nm);
        assert!(check().is_none());
        aged("mono/apps/web/package.json", "mono/pnpm-lock.yaml", hour);
        assert!(
            check()
                .unwrap()
                .contains("pnpm-lock.yaml older than package.json")
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hard_links_outside_do_not_count() {
        let root = tmp("links");
        let nm = root.join("a/node_modules");
        fs::create_dir_all(&nm).unwrap();
        fs::create_dir_all(root.join("store")).unwrap();
        fs::write(nm.join("x"), vec![1u8; 8192]).unwrap();
        fs::hard_link(nm.join("x"), root.join("store/x")).unwrap();
        fs::write(nm.join("y"), vec![2u8; 8192]).unwrap();
        fs::write(nm.join("z"), vec![3u8; 8192]).unwrap();
        fs::hard_link(nm.join("z"), nm.join("z2")).unwrap();
        let bytes = |p: &str| nm.join(p).symlink_metadata().unwrap().blocks() * 512;
        let (x, y, z) = (bytes("x"), bytes("y"), bytes("z"));
        assert!(y + z >= 16384);
        let got = reclaimable_size(&nm);
        assert_eq!(got, y + z);
        assert!(got < y + z + x);
        fs::remove_dir_all(root).unwrap();
    }

    /// Create the files (empty) and dirs (trailing `/`) under `root`.
    fn layout(root: &Path, entries: &[&str]) {
        for e in entries {
            let p = root.join(e);
            if e.ends_with('/') {
                fs::create_dir_all(&p).unwrap();
            } else {
                fs::create_dir_all(p.parent().unwrap()).unwrap();
                fs::write(&p, "").unwrap();
            }
        }
    }

    fn find<'a>(found: &'a [Found], suffix: &str) -> &'a Found {
        found
            .iter()
            .find(|f| f.path.ends_with(suffix))
            .unwrap_or_else(|| panic!("{suffix} not found"))
    }

    #[test]
    fn finds_python_venvs_and_caches() {
        let root = tmp("py");
        layout(
            &root,
            &[
                "app/pyproject.toml",
                "app/uv.lock",
                "app/.venv/pyvenv.cfg",
                "app/.venv/lib/x.py",
                "app/.pytest_cache/v",
                "app/.mypy_cache/v",
                "app/.ruff_cache/v",
                "app/.tox/v",
                "app/.nox/v",
                // `venv` without pyvenv.cfg is just a folder.
                "app/venv/notes.txt",
                // No Python marker: not a project.
                "other/.venv/pyvenv.cfg",
            ],
        );
        let found = scan_all(std::slice::from_ref(&root), &all(), false);
        assert_eq!(
            rel(&found, &root),
            [
                ("app/.mypy_cache".into(), "Python"),
                ("app/.nox".into(), "Python"),
                ("app/.pytest_cache".into(), "Python"),
                ("app/.ruff_cache".into(), "Python"),
                ("app/.tox".into(), "Python"),
                ("app/.venv".into(), "Python"),
            ]
        );
        assert!(found.iter().all(still_deletable));
        // The marker is re-checked at delete time.
        let venv = find(&found, "app/.venv").clone();
        fs::remove_file(venv.path.join("pyvenv.cfg")).unwrap();
        assert!(!still_deletable(&venv));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn python_venv_needs_a_lockfile() {
        let root = tmp("pylock");
        let why = |name: &str| {
            let proj = root.join(name);
            safety(Category::Python, ".venv", &proj, &proj.join(".venv"))
        };
        let setup = |name: &str, files: &[&str]| {
            layout(&root.join(name), files);
            layout(&root.join(name), &[".venv/pyvenv.cfg"]);
        };
        setup("bare", &["pyproject.toml"]);
        assert!(why("bare").unwrap().contains("no lockfile"));
        // A fully pinned requirements.txt still leaves transitive deps free.
        setup("pinned", &["requirements.txt"]);
        fs::write(
            root.join("pinned/requirements.txt"),
            "flask==3.0\nrequests==2.31\n",
        )
        .unwrap();
        assert!(why("pinned").unwrap().contains("no lockfile"));
        for lock in ["uv.lock", "poetry.lock", "pdm.lock"] {
            setup(lock, &["pyproject.toml", lock]);
            assert!(why(lock).is_none(), "{lock}");
        }
        setup("pipenv", &["Pipfile", "Pipfile.lock"]);
        assert!(why("pipenv").is_none());
        // A lockfile older than its manifest locks.
        let old = SystemTime::now() - Duration::from_secs(7200);
        set_mtime(&root.join("uv.lock/uv.lock"), old);
        assert!(
            why("uv.lock")
                .unwrap()
                .contains("uv.lock older than pyproject.toml")
        );
        set_mtime(&root.join("pipenv/Pipfile.lock"), old);
        assert!(
            why("pipenv")
                .unwrap()
                .contains("Pipfile.lock older than Pipfile")
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn finds_go_vendor_dirs() {
        let root = tmp("go");
        layout(
            &root,
            &[
                "svc/go.mod",
                "svc/go.sum",
                "svc/vendor/modules.txt",
                "svc/vendor/x/y.go",
                // A vendor dir without modules.txt was not made by go.
                "plain/go.mod",
                "plain/go.sum",
                "plain/vendor/readme",
            ],
        );
        let found = scan_all(std::slice::from_ref(&root), &all(), false);
        assert_eq!(rel(&found, &root), [("svc/vendor".into(), "Go")]);
        assert!(still_deletable(&found[0]));
        fs::remove_file(root.join("svc/vendor/modules.txt")).unwrap();
        assert!(!still_deletable(&found[0]));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn go_vendor_needs_a_fresh_go_sum() {
        let root = tmp("golock");
        let why = || {
            let proj = root.join("svc");
            safety(Category::Go, "go vendor", &proj, &proj.join("vendor"))
        };
        layout(&root, &["svc/go.mod", "svc/vendor/modules.txt"]);
        assert!(why().unwrap().contains("no go.sum"));
        layout(&root, &["svc/go.sum"]);
        assert!(why().is_none());
        set_mtime(
            &root.join("svc/go.sum"),
            SystemTime::now() - Duration::from_secs(7200),
        );
        assert!(why().unwrap().contains("go.sum older than go.mod"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn finds_flutter_build_dirs() {
        let root = tmp("flutter");
        layout(
            &root,
            &[
                "app/pubspec.yaml",
                "app/pubspec.lock",
                "app/build/app.bin",
                "app/.dart_tool/package_config.json",
                // Pods and Android build dirs belong to Apple and JVM, not here.
                "app/ios/Pods/x",
                "app/android/build/x",
            ],
        );
        let found = scan_all(std::slice::from_ref(&root), &all(), false);
        assert_eq!(
            rel(&found, &root),
            [
                ("app/.dart_tool".into(), "Flutter"),
                ("app/build".into(), "Flutter")
            ]
        );
        assert!(found.iter().all(still_deletable));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn flutter_dirs_need_a_fresh_pubspec_lock() {
        let root = tmp("fllock");
        let why = |rel: &str, kind: &str| {
            let proj = root.join("app");
            safety(Category::Flutter, kind, &proj, &proj.join(rel))
        };
        layout(
            &root,
            &["app/pubspec.yaml", "app/build/x", "app/.dart_tool/x"],
        );
        assert!(why("build", "build").unwrap().contains("no pubspec.lock"));
        assert!(
            why(".dart_tool", ".dart_tool")
                .unwrap()
                .contains("no pubspec.lock")
        );
        layout(&root, &["app/pubspec.lock"]);
        assert!(why("build", "build").is_none());
        assert!(why(".dart_tool", ".dart_tool").is_none());
        set_mtime(
            &root.join("app/pubspec.lock"),
            SystemTime::now() - Duration::from_secs(7200),
        );
        assert!(
            why("build", "build")
                .unwrap()
                .contains("pubspec.lock older than pubspec.yaml")
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn finds_gradle_and_maven_outputs() {
        let root = tmp("jvm");
        layout(
            &root,
            &[
                "g/build.gradle.kts",
                "g/build/classes/A.class",
                "g/.gradle/x",
                "m/pom.xml",
                "m/target/classes/A.class",
                // `build/` next to only a pom.xml is not Gradle's.
                "m/build/notes",
                // A pom.xml and a Cargo.toml: cargo claims `target`.
                "both/pom.xml",
                "both/Cargo.toml",
                "both/target/debug/x",
            ],
        );
        let found = scan_all(std::slice::from_ref(&root), &all(), false);
        assert_eq!(
            rel(&found, &root),
            [
                ("both/target".into(), "Rust"),
                ("g/.gradle".into(), "JVM"),
                ("g/build".into(), "JVM"),
                ("m/target".into(), "JVM"),
            ]
        );
        assert_eq!(find(&found, "m/target").kind, "maven target");
        assert_eq!(find(&found, "both/target").kind, "target");
        assert!(found.iter().all(still_deletable));
        // Only the JVM category asked for: cargo's target is not ours.
        let jvm: HashSet<_> = [Category::Jvm].into_iter().collect();
        let found = scan_all(std::slice::from_ref(&root), &jvm, false);
        assert_eq!(found.len(), 3);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn jvm_dirs_need_their_build_file() {
        let root = tmp("jvmlock");
        layout(&root, &["a/build/x", "a/.gradle/x", "a/target/x"]);
        let a = root.join("a");
        let why = |kind: &str, rel: &str| safety(Category::Jvm, kind, &a, &a.join(rel));
        assert!(
            why("build", "build")
                .unwrap()
                .contains("no Gradle build file")
        );
        assert!(
            why(".gradle", ".gradle")
                .unwrap()
                .contains("no Gradle build file")
        );
        assert!(
            why("maven target", "target")
                .unwrap()
                .contains("no pom.xml")
        );
        layout(&root, &["a/settings.gradle", "a/pom.xml"]);
        assert!(why("build", "build").is_none());
        assert!(why(".gradle", ".gradle").is_none());
        assert!(why("maven target", "target").is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn finds_pods_and_swiftpm_builds() {
        let root = tmp("apple");
        layout(
            &root,
            &[
                "ios-app/Podfile",
                "ios-app/Podfile.lock",
                "ios-app/Pods/A/a.m",
                "lib/Package.swift",
                "lib/Package.resolved",
                "lib/.build/debug/x",
                // No Podfile: `Pods/` is just a folder.
                "other/Pods/x",
                "other/Package.swift",
            ],
        );
        let found = scan_all(std::slice::from_ref(&root), &all(), false);
        assert_eq!(
            rel(&found, &root),
            [
                ("ios-app/Pods".into(), "Apple"),
                ("lib/.build".into(), "Apple"),
            ]
        );
        assert!(found.iter().all(still_deletable));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn apple_dirs_need_a_fresh_lockfile() {
        let root = tmp("applelock");
        let why = |rel: &str, kind: &str| {
            let proj = root.join("p");
            safety(Category::Apple, kind, &proj, &proj.join(rel))
        };
        layout(
            &root,
            &["p/Podfile", "p/Package.swift", "p/Pods/x", "p/.build/x"],
        );
        assert!(why("Pods", "Pods").unwrap().contains("no Podfile.lock"));
        assert!(
            why(".build", "swiftpm")
                .unwrap()
                .contains("no Package.resolved")
        );
        layout(&root, &["p/Podfile.lock", "p/Package.resolved"]);
        assert!(why("Pods", "Pods").is_none());
        assert!(why(".build", "swiftpm").is_none());
        let old = SystemTime::now() - Duration::from_secs(7200);
        set_mtime(&root.join("p/Podfile.lock"), old);
        set_mtime(&root.join("p/Package.resolved"), old);
        assert!(
            why("Pods", "Pods")
                .unwrap()
                .contains("Podfile.lock older than Podfile")
        );
        assert!(
            why(".build", "swiftpm")
                .unwrap()
                .contains("Package.resolved older than Package.swift")
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn finds_dotnet_bin_and_obj() {
        let root = tmp("dotnet");
        layout(
            &root,
            &[
                "web/Web.csproj",
                "web/packages.lock.json",
                "web/bin/Debug/Web.dll",
                "web/obj/project.assets.json",
                "fs/Lib.fsproj",
                "fs/obj/x",
                "vb/App.vbproj",
                "vb/bin/x",
                // A solution file alone is not a project.
                "sln/All.sln",
                "sln/bin/x",
                // A dir named like a project file is not one.
                "dir/Fake.csproj/x",
                "dir/obj/x",
            ],
        );
        let found = scan_all(std::slice::from_ref(&root), &all(), false);
        assert_eq!(
            rel(&found, &root),
            [
                ("fs/obj".into(), ".NET"),
                ("vb/bin".into(), ".NET"),
                ("web/bin".into(), ".NET"),
                ("web/obj".into(), ".NET"),
            ]
        );
        // Only `web` has packages.lock.json, so only its obj/ is free; bin/
        // is always locked.
        assert!(find(&found, "web/obj").blocked.is_none());
        assert!(find(&found, "web/bin").blocked.is_some());
        assert!(find(&found, "vb/bin").blocked.is_some());
        assert!(find(&found, "fs/obj").blocked.is_some());
        assert!(still_deletable(find(&found, "web/obj")));
        assert!(!still_deletable(find(&found, "fs/obj")));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn dotnet_obj_needs_a_package_lock() {
        let root = tmp("dnlock");
        layout(&root, &["src/app/App.csproj", "src/app/obj/x"]);
        let app = root.join("src/app");
        let why = || safety(Category::Dotnet, "obj", &app, &app.join("obj"));
        assert!(why().unwrap().contains("no packages.lock.json"));
        // A props file in a sibling dir does not apply.
        layout(&root, &["src/other/Directory.Packages.props"]);
        assert!(why().is_some());
        // Central package management in an ancestor does.
        layout(&root, &["src/Directory.Packages.props"]);
        assert!(why().is_none());
        fs::remove_file(root.join("src/Directory.Packages.props")).unwrap();
        assert!(why().is_some());
        layout(&root, &["src/app/packages.lock.json"]);
        assert!(why().is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn dotnet_bin_is_always_locked() {
        let root = tmp("dnbin");
        let app = root.join("app");
        layout(
            &root,
            &[
                "app/App.csproj",
                "app/packages.lock.json",
                "app/obj/x",
                "app/bin/Debug/net8.0/App.dll",
                "app/bin/Debug/net8.0/app.db",
            ],
        );
        // A later build makes App.dll the newest file again, so no mtime
        // rule can tell app.db from output: bin/ stays locked.
        let why = safety(Category::Dotnet, "bin", &app, &app.join("bin"));
        assert!(why.unwrap().contains("may hold app data"));
        // obj/ in the same project, with a lockfile, is still deletable.
        assert!(safety(Category::Dotnet, "obj", &app, &app.join("obj")).is_none());
        // A stale project file against the lockfile locks obj/.
        set_mtime(
            &app.join("packages.lock.json"),
            SystemTime::now() - Duration::from_secs(3 * 3600),
        );
        let obj_why = safety(Category::Dotnet, "obj", &app, &app.join("obj"));
        assert!(obj_why.unwrap().contains("packages.lock.json older"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn swiftpm_checkouts_do_not_count_as_git_repos() {
        let root = tmp("spmgit");
        layout(
            &root,
            &[
                "p/Package.swift",
                "p/Package.resolved",
                "p/.build/checkouts/dep/.git/HEAD",
            ],
        );
        let p = root.join("p");
        let why = || safety(Category::Apple, "swiftpm", &p, &p.join(".build"));
        assert!(why().is_none());
        layout(&root, &["p/.build/repositories/dep/.git/HEAD"]);
        assert!(why().is_none());
        // A repo anywhere else under .build still locks.
        layout(&root, &["p/.build/other/.git/HEAD"]);
        assert!(why().unwrap().contains("contains a git repo"));
        fs::remove_dir_all(p.join(".build/other")).unwrap();
        // The skip is for `.build/checkouts` only, not any nested `checkouts`.
        layout(&root, &["p/.build/debug/checkouts/dep/.git/HEAD"]);
        assert!(why().unwrap().contains("contains a git repo"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unreadable_part_of_an_artifact_locks() {
        use std::os::unix::fs::PermissionsExt;
        let root = tmp("unread");
        layout(
            &root,
            &[
                "p/package.json",
                "p/package-lock.json",
                "p/node_modules/a/x",
                "p/node_modules/b/x",
            ],
        );
        let p = root.join("p");
        let nm = p.join("node_modules");
        let why = || safety(Category::Node, "node_modules", &p, &nm);
        assert!(why().is_none());
        let sub = nm.join("b");
        fs::set_permissions(&sub, fs::Permissions::from_mode(0o000)).unwrap();
        // Root can read anything, so there is nothing to test there.
        if fs::read_dir(&sub).is_err() {
            assert!(why().unwrap().contains("cannot be read"));
            // A repo that is found still wins over the unreadable part.
            layout(&root, &["p/node_modules/a/.git/HEAD"]);
            assert!(why().unwrap().contains("contains a git repo"));
        }
        fs::set_permissions(&sub, fs::Permissions::from_mode(0o755)).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn descends_into_dirs_that_only_share_an_artifact_name() {
        let root = tmp("shared");
        let node = ["package.json", "package-lock.json", "node_modules/x"];
        for (proj, dir, markers) in [
            ("mvn", "build/tools", &["pom.xml"]),
            ("gomod", "vendor/ui", &["go.mod"]),
            ("pyproj", "venv/web", &["pyproject.toml"]),
        ] {
            layout(&root, &[&format!("{proj}/{}", markers[0])]);
            for f in node {
                layout(&root, &[&format!("{proj}/{dir}/{f}")]);
            }
        }
        let found = scan_all(std::slice::from_ref(&root), &all(), false);
        assert_eq!(
            rel(&found, &root),
            [
                ("gomod/vendor/ui/node_modules".into(), "Node.js"),
                ("mvn/build/tools/node_modules".into(), "Node.js"),
                ("pyproj/venv/web/node_modules".into(), "Node.js"),
            ]
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_dir_claimed_by_two_categories_is_listed_once() {
        let root = tmp("dup");
        layout(
            &root,
            &[
                "app/pubspec.yaml",
                "app/pubspec.lock",
                "app/build.gradle",
                "app/build/x",
            ],
        );
        let found = scan_all(std::slice::from_ref(&root), &all(), false);
        // Flutter comes before JVM in `Category::ALL`, so it owns the row.
        assert_eq!(rel(&found, &root), [("app/build".into(), "Flutter")]);
        // Both claimants' rules pass, so it stays deletable.
        assert!(still_deletable(&found[0]));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn every_claimant_of_a_dir_must_allow_deleting_it() {
        let root = tmp("claim");
        // Laravel and Go both claim `vendor/`. Laravel is first and has its
        // composer.lock, but Go has no go.sum: the row must lock.
        layout(
            &root,
            &[
                "shop/artisan",
                "shop/composer.json",
                "shop/composer.lock",
                "shop/go.mod",
                "shop/vendor/modules.txt",
            ],
        );
        let found = scan_all(std::slice::from_ref(&root), &all(), false);
        let v = found
            .iter()
            .find(|f| f.path.ends_with("shop/vendor"))
            .unwrap();
        assert_eq!(v.category, Category::Laravel);
        assert!(v.blocked.as_deref().unwrap().contains("no go.sum"));
        assert!(!still_deletable(v));
        // With go.sum both rules pass.
        layout(&root, &["shop/go.sum"]);
        let found = scan_all(std::slice::from_ref(&root), &all(), false);
        let v = found
            .iter()
            .find(|f| f.path.ends_with("shop/vendor"))
            .unwrap();
        assert!(v.blocked.is_none());
        assert!(still_deletable(v));
        // go.sum goes away between the scan and the delete: the re-check
        // right before deleting must see Go's rule too.
        fs::remove_file(root.join("shop/go.sum")).unwrap();
        assert!(!still_deletable(v));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn delete_removes_only_the_artifact() {
        let root = tmp("delete");
        layout(
            &root,
            &[
                "app/package.json",
                "app/package-lock.json",
                "app/src/index.js",
                "app/node_modules/x/y.js",
                "locked/package.json",
                "locked/node_modules/x/y.js",
            ],
        );
        let found = scan_all(std::slice::from_ref(&root), &all(), false);
        let app = find(&found, "app/node_modules");
        let done = delete(app);
        assert!(done.errors.is_empty());
        assert_eq!(done.freed, app.size);
        assert!(!root.join("app/node_modules").exists());
        assert!(root.join("app/package.json").is_file());
        assert!(root.join("app/src/index.js").is_file());
        // No lockfile: locked, refused, and nothing is removed.
        let locked = find(&found, "locked/node_modules");
        assert!(locked.blocked.is_some());
        let done = delete(locked);
        assert!(!done.errors.is_empty());
        assert_eq!(done.freed, 0);
        assert!(root.join("locked/node_modules/x/y.js").is_file());
        fs::remove_dir_all(root).unwrap();
    }

    fn pycache_row(found: &[Found], project: &Path) -> Option<Found> {
        found
            .iter()
            .find(|f| f.kind == PYCACHE && f.project == project)
            .cloned()
    }

    #[test]
    fn finds_pycache_as_one_row_per_project() {
        let root = tmp("pycache");
        layout(
            &root,
            &[
                "pyproject.toml",
                "pkg/a/__pycache__/x.pyc",
                "pkg/b/__pycache__/y.pyc",
                "tests/__pycache__/z.pyc",
                ".venv/pyvenv.cfg",
                ".venv/lib/__pycache__/v.pyc",
                // A venv under any name is not ours to walk.
                "env/pyvenv.cfg",
                "env/lib/__pycache__/w.pyc",
                "sub/pyproject.toml",
                "sub/__pycache__/s.pyc",
            ],
        );
        fs::write(root.join("pkg/a/__pycache__/x.pyc"), vec![0u8; 8192]).unwrap();
        fs::write(root.join("tests/__pycache__/z.pyc"), vec![0u8; 8192]).unwrap();
        let found = scan_all(std::slice::from_ref(&root), &all(), false);
        let main = pycache_row(&found, &root).unwrap();
        let parts: Vec<_> = main
            .parts
            .iter()
            .map(|p| p.strip_prefix(&root).unwrap().display().to_string())
            .collect();
        assert_eq!(
            parts,
            [
                "pkg/a/__pycache__",
                "pkg/b/__pycache__",
                "tests/__pycache__"
            ]
        );
        assert_eq!(
            main.size,
            main.parts.iter().map(|p| reclaimable_size(p)).sum::<u64>()
        );
        assert!(main.size > 0);
        assert!(main.blocked.is_none());
        assert!(still_deletable(&main));
        let sub = pycache_row(&found, &root.join("sub")).unwrap();
        assert_eq!(sub.parts, [root.join("sub/__pycache__")]);
        assert!(still_deletable(&sub));
        // Only the rows asked for: Node.js alone finds none.
        let node: HashSet<_> = [Category::Node].into_iter().collect();
        assert!(scan_all(std::slice::from_ref(&root), &node, false).is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pycache_with_other_files_locks() {
        let root = tmp("pycacheother");
        layout(
            &root,
            &[
                "pyproject.toml",
                "a/__pycache__/x.pyc",
                "b/__pycache__/y.pyo",
                "b/__pycache__/notes.py",
            ],
        );
        let found = scan_all(std::slice::from_ref(&root), &all(), false);
        let row = pycache_row(&found, &root).unwrap();
        assert!(
            row.blocked
                .as_deref()
                .unwrap()
                .contains("holds files other than .pyc")
        );
        assert!(row.recommend.is_none());
        assert!(!still_deletable(&row));
        // A subdir inside a `__pycache__` is not a `.pyc` either.
        fs::remove_file(root.join("b/__pycache__/notes.py")).unwrap();
        let found = scan_all(std::slice::from_ref(&root), &all(), false);
        assert!(pycache_row(&found, &root).unwrap().blocked.is_none());
        layout(&root, &["b/__pycache__/sub/"]);
        let found = scan_all(std::slice::from_ref(&root), &all(), false);
        assert!(pycache_row(&found, &root).unwrap().blocked.is_some());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pycache_symlink_is_not_collected() {
        let root = tmp("pycachelink");
        let outside = tmp("pycacheout");
        layout(&root, &["pyproject.toml", "tests/__pycache__/z.pyc"]);
        layout(&outside, &["cache/q.pyc"]);
        fs::create_dir_all(root.join("pkg")).unwrap();
        std::os::unix::fs::symlink(outside.join("cache"), root.join("pkg/__pycache__")).unwrap();
        // A symlinked dir between the project and a `__pycache__` is not walked.
        std::os::unix::fs::symlink(&outside, root.join("linked")).unwrap();
        layout(&outside, &["deep/__pycache__/r.pyc"]);
        let found = scan_all(std::slice::from_ref(&root), &all(), false);
        let row = pycache_row(&found, &root).unwrap();
        assert_eq!(row.parts, [root.join("tests/__pycache__")]);
        assert!(delete(&row).errors.is_empty());
        assert!(outside.join("cache/q.pyc").is_file());
        assert!(outside.join("deep/__pycache__/r.pyc").is_file());
        // A symlink handed in directly is refused as not a plain dir.
        let sneaky = root.join("pkg/__pycache__");
        let why = pycache_reason(&root, &[sneaky]);
        assert!(why.unwrap().contains("not a plain __pycache__ dir"));
        let via_link = root.join("linked/deep/__pycache__");
        assert!(
            pycache_reason(&root, &[via_link])
                .unwrap()
                .contains("not a plain")
        );
        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(outside).unwrap();
    }

    #[test]
    fn tracked_pyc_locks_the_row() {
        let root = tmp("pycachegit");
        git_init(&root);
        layout(
            &root,
            &[
                "pyproject.toml",
                "a/__pycache__/x.pyc",
                "b/__pycache__/y.pyc",
            ],
        );
        let found = scan_all(std::slice::from_ref(&root), &all(), false);
        assert!(pycache_row(&found, &root).unwrap().blocked.is_none());
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["add", "-f", "b/__pycache__/y.pyc"])
            .status()
            .unwrap()
            .success();
        assert!(ok, "git add");
        let found = scan_all(std::slice::from_ref(&root), &all(), false);
        let row = pycache_row(&found, &root).unwrap();
        assert!(row.blocked.as_deref().unwrap().contains("tracked by git"));
        assert!(!still_deletable(&row));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pyc_tracked_by_a_nested_repo_locks() {
        let root = tmp("pycachenested");
        layout(
            &root,
            &["pyproject.toml", "libs/foo/__pycache__/foo.cpython-312.pyc"],
        );
        let foo = root.join("libs/foo");
        git_init(&foo);
        let part = foo.join("__pycache__");
        assert!(pycache_reason(&root, std::slice::from_ref(&part)).is_none());
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(&foo)
            .args(["add", "-f", "__pycache__/foo.cpython-312.pyc"])
            .status()
            .unwrap()
            .success();
        assert!(ok, "git add");
        // The project itself is not a repo, so only the nested one knows.
        let why = pycache_reason(&root, std::slice::from_ref(&part));
        assert!(why.unwrap().contains("tracked by git"));
        fs::remove_dir_all(root).unwrap();
    }

    fn pycache_parts(root: &Path, parts: &[PathBuf]) -> Vec<String> {
        parts
            .iter()
            .map(|p| p.strip_prefix(root).unwrap().display().to_string())
            .collect()
    }

    #[test]
    fn pycache_walk_skips_library_under_home() {
        let home = tmp("pycachehome");
        layout(
            &home,
            &[
                "requirements.txt",
                "pkg/__pycache__/y.pyc",
                "Library/Caches/x/__pycache__/l.pyc",
            ],
        );
        let parts = pycache_dirs(&home, Some(&home));
        assert_eq!(pycache_parts(&home, &parts), ["pkg/__pycache__"]);
        // Without it being the home dir, `Library` is an ordinary folder.
        let parts = pycache_dirs(&home, None);
        assert_eq!(parts.len(), 2);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn pycache_walk_keeps_scan_boundaries() {
        let root = tmp("pycachebounds");
        layout(
            &root,
            &[
                "pyproject.toml",
                "Cargo.toml",
                "build.gradle",
                "pkg/__pycache__/y.pyc",
                // Cargo's target and Gradle's build are other rows' business.
                "target/debug/deps/__pycache__/t.pyc",
                "build/classes/__pycache__/b.pyc",
                // A nested clone owns its own files.
                "libs/foo/.git/HEAD",
                "libs/foo/__pycache__/f.pyc",
                "libs/foo/pkg/__pycache__/g.pyc",
            ],
        );
        let parts = pycache_dirs(&root, None);
        assert_eq!(pycache_parts(&root, &parts), ["pkg/__pycache__"]);
        // The same through a scan: the Rust and Python rows share nothing.
        let found = scan_all(std::slice::from_ref(&root), &all(), false);
        let row = pycache_row(&found, &root).unwrap();
        assert_eq!(pycache_parts(&root, &row.parts), ["pkg/__pycache__"]);
        assert!(found.iter().any(|f| f.kind == "target"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_part_that_cannot_go_does_not_stop_the_others() {
        use std::os::unix::fs::PermissionsExt;
        let root = tmp("pycachepartial");
        layout(
            &root,
            &[
                "pyproject.toml",
                "a/__pycache__/x.pyc",
                "b/__pycache__/y.pyc",
                "c/__pycache__/z.pyc",
            ],
        );
        for f in [
            "a/__pycache__/x.pyc",
            "b/__pycache__/y.pyc",
            "c/__pycache__/z.pyc",
        ] {
            fs::write(root.join(f), vec![0u8; 8192]).unwrap();
        }
        let found = scan_all(std::slice::from_ref(&root), &all(), false);
        let row = pycache_row(&found, &root).unwrap();
        assert_eq!(row.parts.len(), 3);
        let size = |name: &str| reclaimable_size(&root.join(name).join("__pycache__"));
        let (a, c) = (size("a"), size("c"));
        // A read-only parent lets git and the walk see the part but not
        // remove it from there.
        let b = root.join("b");
        fs::set_permissions(&b, fs::Permissions::from_mode(0o555)).unwrap();
        // Root ignores permissions, so there is nothing to test there.
        if fs::write(b.join("probe"), "").is_err() {
            let done = delete(&row);
            assert!(!root.join("a/__pycache__").exists());
            assert!(!root.join("c/__pycache__").exists());
            assert!(b.join("__pycache__").exists());
            assert_eq!(done.freed, a + c);
            assert_eq!(done.errors.len(), 1);
            assert!(done.errors[0].contains("b/__pycache__"));
        }
        fs::set_permissions(&b, fs::Permissions::from_mode(0o755)).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_part_must_be_a_plain_path_inside_the_project() {
        let root = tmp("pycacheplain");
        layout(
            &root,
            &["pyproject.toml", "pkg/__pycache__/y.pyc", "other/x"],
        );
        let check = |part: PathBuf| pycache_reason(&root, &[part]);
        assert!(check(root.join("pkg/__pycache__")).is_none());
        let dotdot = root.join("pkg/../pkg/__pycache__");
        assert!(check(dotdot).unwrap().contains("not a plain"));
        // A project that is itself called `__pycache__` is not its own part.
        let odd = root.join("__pycache__");
        layout(&root, &["__pycache__/z.pyc"]);
        assert!(pycache_reason(&odd, std::slice::from_ref(&odd)).is_some());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn delete_removes_only_pycache_parts() {
        let root = tmp("pycachedel");
        layout(
            &root,
            &[
                "pyproject.toml",
                "uv.lock",
                "app.py",
                "pkg/a/__pycache__/x.pyc",
                "pkg/a/mod.py",
                "tests/__pycache__/z.pyc",
                "tests/test_a.py",
                ".venv/pyvenv.cfg",
                ".venv/lib/__pycache__/v.pyc",
            ],
        );
        let found = scan_all(std::slice::from_ref(&root), &all(), false);
        let row = pycache_row(&found, &root).unwrap();
        assert_eq!(row.parts.len(), 2);
        assert!(delete(&row).errors.is_empty());
        for gone in ["pkg/a/__pycache__", "tests/__pycache__"] {
            assert!(!root.join(gone).exists(), "{gone}");
        }
        for kept in [
            "pyproject.toml",
            "app.py",
            "pkg/a/mod.py",
            "tests/test_a.py",
            ".venv/lib/__pycache__/v.pyc",
        ] {
            assert!(root.join(kept).exists(), "{kept}");
        }
        assert!(root.is_dir());

        // Race: a file that is not `.pyc` appears after the scan. Nothing goes.
        layout(
            &root,
            &["pkg/a/__pycache__/x.pyc", "tests/__pycache__/z.pyc"],
        );
        let found = scan_all(std::slice::from_ref(&root), &all(), false);
        let row = pycache_row(&found, &root).unwrap();
        layout(&root, &["tests/__pycache__/added.py"]);
        assert!(!delete(&row).errors.is_empty());
        assert!(root.join("pkg/a/__pycache__/x.pyc").is_file());
        assert!(root.join("tests/__pycache__/z.pyc").is_file());
        fs::remove_dir_all(root).unwrap();
    }

    const NPM_LOCK: &str = r#"{"lockfileVersion": 3, "packages": {"": {"name": "app",
        "version": "1.0.0", "dependencies": {"left-pad": "^1.3.0"}}}}"#;
    const PNPM_LOCK: &str = "lockfileVersion: '9.0'\n\nimporters:\n\n  .:\n    dependencies:\n      left-pad:\n        specifier: ^1.3.0\n        version: 1.3.0\n";
    const PNPM_WS_LOCK: &str = "lockfileVersion: '9.0'\n\nimporters:\n\n  .: {}\n\n  apps/web:\n    dependencies:\n      left-pad:\n        specifier: ^1.3.0\n        version: 1.3.0\n\n  packages/ui: {}\n";

    fn pkg(version: &str, deps: &str) -> String {
        format!(r#"{{"name": "app", "version": "{version}", "dependencies": {{{deps}}}}}"#)
    }

    /// A project whose lockfile is `age` older than its package.json.
    fn stale_project(dir: &Path, lock_name: &str, lock: &str, manifest: &str) {
        layout(dir, &["node_modules/x/y.js"]);
        fs::write(dir.join(lock_name), lock).unwrap();
        fs::write(dir.join("package.json"), manifest).unwrap();
        let old = SystemTime::now() - Duration::from_secs(48 * 3600);
        set_mtime(&dir.join(lock_name), old);
        set_mtime(&dir.join("package.json"), old + Duration::from_secs(3600));
    }

    fn node_why(project: &Path) -> Option<String> {
        safety(
            Category::Node,
            "node_modules",
            project,
            &project.join("node_modules"),
        )
    }

    #[test]
    fn matching_lockfile_clears_a_stale_lock() {
        let root = tmp("vouch");
        let bump = pkg("1.0.1", r#""left-pad": "^1.3.0""#);
        let added = pkg("1.0.1", r#""left-pad": "^1.3.0", "lodash": "^4""#);
        let changed = pkg("1.0.1", r#""left-pad": "^1.4.0""#);
        let stale = "package-lock.json older than package.json";

        // A version bump only: npm and pnpm lockfiles still match.
        stale_project(&root.join("npm"), "package-lock.json", NPM_LOCK, &bump);
        assert!(node_why(&root.join("npm")).is_none());
        stale_project(&root.join("pnpm"), "pnpm-lock.yaml", PNPM_LOCK, &bump);
        assert!(node_why(&root.join("pnpm")).is_none());

        // A dependency the lockfile does not record keeps the lock.
        stale_project(&root.join("added"), "package-lock.json", NPM_LOCK, &added);
        assert!(node_why(&root.join("added")).unwrap().contains(stale));
        stale_project(
            &root.join("changed"),
            "package-lock.json",
            NPM_LOCK,
            &changed,
        );
        assert!(node_why(&root.join("changed")).unwrap().contains(stale));
        stale_project(&root.join("pnpmadd"), "pnpm-lock.yaml", PNPM_LOCK, &added);
        assert!(
            node_why(&root.join("pnpmadd"))
                .unwrap()
                .contains("pnpm-lock.yaml older")
        );

        // Formats that are not read keep going by age.
        stale_project(&root.join("bun"), "bun.lock", NPM_LOCK, &bump);
        assert!(
            node_why(&root.join("bun"))
                .unwrap()
                .contains("bun.lock older")
        );
        stale_project(&root.join("yarn"), "yarn.lock", "", &bump);
        assert!(
            node_why(&root.join("yarn"))
                .unwrap()
                .contains("yarn.lock older")
        );
        // A lockfile that cannot be parsed, and a manifest that cannot vouch.
        stale_project(&root.join("junk"), "package-lock.json", "{", &bump);
        assert!(node_why(&root.join("junk")).is_some());
        let overrides =
            format!(r#"{{"overrides": {{"a": "1"}}, "dependencies": {{"left-pad": "^1.3.0"}}}}"#);
        stale_project(
            &root.join("over"),
            "package-lock.json",
            NPM_LOCK,
            &overrides,
        );
        assert!(node_why(&root.join("over")).is_some());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_workspace_is_checked_against_its_own_importer() {
        let root = tmp("vouchws");
        layout(&root, &["package.json"]);
        fs::write(root.join("package.json"), r#"{"name": "root"}"#).unwrap();
        fs::write(root.join("pnpm-lock.yaml"), PNPM_WS_LOCK).unwrap();
        let old = SystemTime::now() - Duration::from_secs(48 * 3600);
        set_mtime(&root.join("pnpm-lock.yaml"), old);
        // The root manifest is no newer than the lockfile.
        set_mtime(&root.join("package.json"), old);
        let web = root.join("apps/web");
        layout(&web, &["node_modules/x/y.js"]);
        let ui = root.join("packages/ui");
        layout(&ui, &["node_modules/x/y.js"]);
        let newer = old + Duration::from_secs(3600);
        for (dir, manifest) in [
            (&web, pkg("2.0.0", r#""left-pad": "^1.3.0""#)),
            (&ui, r#"{"name": "ui", "version": "2.0.0"}"#.to_string()),
        ] {
            fs::write(dir.join("package.json"), manifest).unwrap();
            set_mtime(&dir.join("package.json"), newer);
        }
        assert!(node_why(&web).is_none());
        assert!(node_why(&ui).is_none());
        // The root workspace dir itself matches `.: {}`.
        layout(&root, &["node_modules/x/y.js"]);
        set_mtime(&root.join("package.json"), newer);
        assert!(node_why(&root).is_none());

        // A new dependency in apps/web, as after `pnpm install --filter api`.
        fs::write(
            web.join("package.json"),
            pkg("2.0.0", r#""left-pad": "^1.3.0", "lodash": "^4""#),
        )
        .unwrap();
        set_mtime(&web.join("package.json"), newer);
        assert!(
            node_why(&web)
                .unwrap()
                .contains("pnpm-lock.yaml older than package.json")
        );
        // A package the lockfile has no importer for.
        let other = root.join("apps/other");
        layout(&other, &["node_modules/x/y.js"]);
        fs::write(other.join("package.json"), r#"{"name": "o"}"#).unwrap();
        set_mtime(&other.join("package.json"), newer);
        assert!(node_why(&other).is_some());
        fs::remove_dir_all(root).unwrap();
    }

    /// A pnpm workspace with `apps/web` whose lockfile matches its manifest
    /// but is stale by mtime, plus the lock and root times for the cases.
    fn vouching_workspace(root: &Path) -> (PathBuf, SystemTime) {
        layout(root, &["node_modules/x/y.js"]);
        fs::write(root.join("package.json"), r#"{"name": "root"}"#).unwrap();
        fs::write(root.join("pnpm-lock.yaml"), PNPM_WS_LOCK).unwrap();
        let old = SystemTime::now() - Duration::from_secs(48 * 3600);
        set_mtime(&root.join("pnpm-lock.yaml"), old);
        set_mtime(&root.join("package.json"), old);
        let web = root.join("apps/web");
        layout(&web, &["node_modules/x/y.js"]);
        fs::write(
            web.join("package.json"),
            pkg("2.0.0", r#""left-pad": "^1.3.0""#),
        )
        .unwrap();
        set_mtime(&web.join("package.json"), old + Duration::from_secs(3600));
        (web, old)
    }

    #[test]
    fn a_resolution_input_newer_than_the_lockfile_keeps_the_lock() {
        let hour = Duration::from_secs(3600);
        // Inputs next to the lockfile, for a single project and a member.
        // Named here, not taken from the const, so emptying it fails the test.
        for name in ["pnpm-workspace.yaml", ".pnpmfile.cjs", ".npmrc"] {
            let root = tmp("inputs");
            let (web, old) = vouching_workspace(&root);
            let input = root.join(name);
            fs::write(&input, "x").unwrap();
            // Older than the lockfile: it was an input when it was written.
            set_mtime(&input, old - hour);
            assert!(node_why(&web).is_none(), "{name} older");
            // Newer: it may change what a reinstall resolves.
            set_mtime(&input, old + hour);
            let why = node_why(&web);
            assert!(
                why.unwrap().contains("pnpm-lock.yaml older"),
                "{name} newer"
            );
            // The same for the project that is the lockfile's own dir.
            let single = tmp("inputsingle");
            stale_project(
                &single,
                "pnpm-lock.yaml",
                PNPM_LOCK,
                &pkg("1.0.1", r#""left-pad": "^1.3.0""#),
            );
            let input = single.join(name);
            fs::write(&input, "x").unwrap();
            let lock_time = fs::metadata(single.join("pnpm-lock.yaml"))
                .unwrap()
                .modified()
                .unwrap();
            set_mtime(&input, lock_time - hour);
            assert!(node_why(&single).is_none(), "{name} single older");
            set_mtime(&input, lock_time + hour);
            assert!(node_why(&single).is_some(), "{name} single newer");
            fs::remove_dir_all(root).unwrap();
            fs::remove_dir_all(single).unwrap();
        }
    }

    #[test]
    fn a_workspace_member_depends_on_the_root_manifest_and_its_own_npmrc() {
        let hour = Duration::from_secs(3600);
        let root = tmp("rootpkg");
        let (web, old) = vouching_workspace(&root);
        assert!(node_why(&web).is_none());
        // The root gained `overrides` or `pnpm` after the lock was written.
        fs::write(
            root.join("package.json"),
            r#"{"name": "root", "pnpm": {"overrides": {"a": "2"}}}"#,
        )
        .unwrap();
        set_mtime(&root.join("package.json"), old + hour);
        assert!(node_why(&web).unwrap().contains("pnpm-lock.yaml older"));
        // The same root, no newer than the lockfile, is a past input: it
        // does not lock, whatever it says.
        set_mtime(&root.join("package.json"), old - hour);
        assert!(node_why(&web).is_none());
        // The member's own .npmrc counts too.
        fs::write(web.join(".npmrc"), "x").unwrap();
        set_mtime(&web.join(".npmrc"), old + hour);
        assert!(node_why(&web).is_some());
        set_mtime(&web.join(".npmrc"), old - hour);
        assert!(node_why(&web).is_none());
        // A project that is the lockfile's own dir has no separate root.
        fs::write(root.join("package.json"), pkg("2.0.0", "")).unwrap();
        set_mtime(&root.join("package.json"), old + hour);
        layout(&root, &["node_modules/x/y.js"]);
        assert!(node_why(&root).is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_symlinked_resolution_input_keeps_the_lock() {
        let root = tmp("inputlink");
        let (web, old) = vouching_workspace(&root);
        let real = root.join("real-workspace.yaml");
        fs::write(&real, "packages: []").unwrap();
        // The target is older than the lockfile; the link still cannot say
        // when it last changed.
        set_mtime(&real, old - Duration::from_secs(3600));
        std::os::unix::fs::symlink(&real, root.join("pnpm-workspace.yaml")).unwrap();
        assert!(node_why(&web).unwrap().contains("pnpm-lock.yaml older"));
        fs::remove_file(root.join("pnpm-workspace.yaml")).unwrap();
        assert!(node_why(&web).is_none());
        fs::remove_dir_all(root).unwrap();
    }

    /// A project whose lockfile is newer than its package.json, so the age
    /// rule alone would not lock it. Returns the lockfile's mtime.
    fn fresh_project(dir: &Path, lock_name: &str, lock: &str, manifest: &str) -> SystemTime {
        layout(dir, &["node_modules/x/y.js"]);
        fs::write(dir.join(lock_name), lock).unwrap();
        fs::write(dir.join("package.json"), manifest).unwrap();
        let t = SystemTime::now() - Duration::from_secs(48 * 3600);
        set_mtime(&dir.join(lock_name), t);
        set_mtime(&dir.join("package.json"), t - Duration::from_secs(3600));
        t
    }

    /// Write `rel` under `dir` and set its mtime `delta` before (negative) or
    /// after (positive) `t`.
    fn input_at(dir: &Path, rel: &str, text: &str, t: SystemTime, newer: bool) {
        let path = dir.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        let hour = Duration::from_secs(3600);
        set_mtime(&path, if newer { t + hour } else { t - hour });
    }

    #[test]
    fn a_newer_resolution_input_locks_by_name() {
        let root = tmp("inputsrule");
        let manifest = pkg("1.0.0", r#""left-pad": "^1.3.0""#);
        let cases = [
            ("pnpm-workspace.yaml", "catalog:\n  left-pad: ^1.3.0\n"),
            (".pnpmfile.cjs", "module.exports = {}\n"),
            (".npmrc", "lockfile=false\n"),
        ];
        for (name, text) in cases {
            let dir = root.join(format!("pnpm{}", name.replace('.', "")));
            let t = fresh_project(&dir, "pnpm-lock.yaml", PNPM_LOCK, &manifest);
            assert!(node_why(&dir).is_none(), "{name} absent");
            input_at(&dir, name, text, t, false);
            assert!(node_why(&dir).is_none(), "{name} older");
            input_at(&dir, name, text, t, true);
            let why = node_why(&dir).unwrap();
            let want = format!("pnpm-lock.yaml older than {name}, reinstall may change versions");
            assert_eq!(why, want);
        }
        // `.npmrc` counts for an npm lockfile too, and a member's own one.
        let npm = root.join("npm");
        let t = fresh_project(&npm, "package-lock.json", NPM_LOCK, &manifest);
        input_at(&npm, ".npmrc", "x", t, true);
        assert!(
            node_why(&npm)
                .unwrap()
                .contains("package-lock.json older than .npmrc")
        );
        // pnpm's own files mean nothing to npm.
        let npm2 = root.join("npm2");
        let t = fresh_project(&npm2, "package-lock.json", NPM_LOCK, &manifest);
        input_at(&npm2, "pnpm-workspace.yaml", "catalog:\n  a: 1\n", t, true);
        input_at(&npm2, ".pnpmfile.cjs", "x", t, true);
        input_at(&npm2, "patches/a.patch", "x", t, true);
        assert!(node_why(&npm2).is_none());
        // The lockfile is stale by age as well: the input is named first.
        let both = root.join("both");
        stale_project(
            &both,
            "pnpm-lock.yaml",
            PNPM_LOCK,
            &pkg("1.0.1", r#""left-pad": "^1.3.0""#),
        );
        let t = fs::metadata(both.join("pnpm-lock.yaml"))
            .unwrap()
            .modified()
            .unwrap();
        input_at(&both, "pnpm-workspace.yaml", "x", t, true);
        assert!(
            node_why(&both)
                .unwrap()
                .contains("older than pnpm-workspace.yaml")
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_parent_workspace_applies_up_to_the_repo_root() {
        let root = tmp("parentws");
        let manifest = pkg("1.0.0", r#""left-pad": "^1.3.0""#);
        // A member with its own lockfile (`shared-workspace-lockfile=false`).
        let member = root.join("mono/apps/m");
        let t = fresh_project(&member, "pnpm-lock.yaml", PNPM_LOCK, &manifest);
        assert!(node_why(&member).is_none());
        input_at(
            &root.join("mono"),
            "pnpm-workspace.yaml",
            "overrides:\n  a: 2\n",
            t,
            true,
        );
        assert!(
            node_why(&member)
                .unwrap()
                .contains("older than pnpm-workspace.yaml")
        );
        input_at(
            &root.join("mono"),
            "pnpm-workspace.yaml",
            "overrides:\n  a: 2\n",
            t,
            false,
        );
        assert!(node_why(&member).is_none());

        // A repo root between the member and the workspace file stops the walk.
        let inner = root.join("outer/repo/m");
        let t = fresh_project(&inner, "pnpm-lock.yaml", PNPM_LOCK, &manifest);
        git_init(&root.join("outer/repo"));
        input_at(
            &root.join("outer"),
            "pnpm-workspace.yaml",
            "overrides:\n  a: 2\n",
            t,
            true,
        );
        assert!(node_why(&inner).is_none());
        // At the repo root itself it still counts.
        input_at(
            &root.join("outer/repo"),
            "pnpm-workspace.yaml",
            "overrides:\n  a: 2\n",
            t,
            true,
        );
        assert!(node_why(&inner).is_some());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_custom_pnpmfile_is_an_input() {
        let root = tmp("pnpmfile");
        let manifest = pkg("1.0.0", r#""left-pad": "^1.3.0""#);
        for (cfg, text) in [
            (".npmrc", "registry=x\npnpmfile=hooks/p.cjs\n"),
            (".npmrc", "pnpmfile = \"hooks/p.cjs\"\n"),
            ("pnpm-workspace.yaml", "pnpmfile: hooks/p.cjs\n"),
            ("pnpm-workspace.yaml", "pnpmfile: 'hooks/p.cjs'\n"),
        ] {
            let dir = root.join(format!("{}-{}", cfg.trim_start_matches('.'), text.len()));
            let t = fresh_project(&dir, "pnpm-lock.yaml", PNPM_LOCK, &manifest);
            // The config file itself is older than the lockfile.
            input_at(&dir, cfg, text, t, false);
            input_at(&dir, "hooks/p.cjs", "x", t, false);
            assert!(node_why(&dir).is_none(), "{cfg} {text:?} older");
            input_at(&dir, "hooks/p.cjs", "x", t, true);
            let why = node_why(&dir).unwrap();
            assert!(why.contains("older than p.cjs"), "{cfg} {text:?}: {why}");
        }
        // A value that names nothing cannot be checked: locked.
        for (cfg, text) in [
            (".npmrc", "pnpmfile=\n"),
            ("pnpm-workspace.yaml", "pnpmfile:\n"),
            ("pnpm-workspace.yaml", "pnpmfile: [a]\n"),
        ] {
            let dir = root.join(format!(
                "bad-{}-{}",
                cfg.trim_start_matches('.'),
                text.len()
            ));
            let t = fresh_project(&dir, "pnpm-lock.yaml", PNPM_LOCK, &manifest);
            input_at(&dir, cfg, text, t, false);
            assert!(node_why(&dir).is_some(), "{cfg} {text:?}");
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn patch_files_are_inputs() {
        let root = tmp("patches");
        let manifest = pkg("1.0.0", r#""left-pad": "^1.3.0""#);
        let patched = |dir: &str, cfg: &str, text: &str, patch: &str| {
            let dir = root.join(dir);
            let t = fresh_project(&dir, "pnpm-lock.yaml", PNPM_LOCK, &manifest);
            input_at(&dir, cfg, text, t, false);
            if !patch.is_empty() {
                input_at(&dir, patch, "x", t, false);
            }
            assert!(node_why(&dir).is_none(), "{dir:?} older");
            if !patch.is_empty() {
                input_at(&dir, patch, "x", t, true);
            }
            node_why(&dir)
        };
        // pnpm's default dir, once something is patched.
        let dir = root.join("default");
        let t = fresh_project(&dir, "pnpm-lock.yaml", PNPM_LOCK, &manifest);
        input_at(
            &dir,
            "pnpm-workspace.yaml",
            "patchedDependencies:\n  a: custom/z.patch\n",
            t,
            false,
        );
        input_at(&dir, "custom/z.patch", "x", t, false);
        input_at(&dir, "patches/a@1.patch", "x", t, false);
        assert!(node_why(&dir).is_none());
        input_at(&dir, "patches/sub/b.patch", "x", t, true);
        let why = node_why(&dir).unwrap();
        assert!(why.contains("older than patches/,"), "{why}");
        // Paths named by `patchedDependencies`, in both places.
        let yaml = "patchedDependencies:\n  left-pad@1.3.0: custom/x.patch\n  '@s/x@1': \"custom/y.patch\"\n\nother: 1\n";
        let why = patched("yaml", "pnpm-workspace.yaml", yaml, "custom/x.patch").unwrap();
        assert!(why.contains("older than x.patch"), "{why}");
        let json = r#"{"name":"app","version":"1.0.0","dependencies":{"left-pad":"^1.3.0"},"pnpm":{"patchedDependencies":{"left-pad@1.3.0":"custom/x.patch"}}}"#;
        let dir = root.join("json");
        let t = fresh_project(&dir, "pnpm-lock.yaml", PNPM_LOCK, json);
        input_at(&dir, "custom/x.patch", "x", t, false);
        assert!(node_why(&dir).is_none());
        input_at(&dir, "custom/x.patch", "x", t, true);
        assert!(node_why(&dir).unwrap().contains("older than x.patch"));
        // An entry that cannot be read locks, even with every file old.
        for (name, text) in [
            ("m1", "patchedDependencies:\n  - custom/x.patch\n"),
            ("m2", "patchedDependencies:\n    a@1: custom/x.patch\n"),
            ("m3", "patchedDependencies: custom/x.patch\n"),
            ("m4", "patchedDependencies:\n  a@1:\n"),
        ] {
            let dir = root.join(name);
            let t = fresh_project(&dir, "pnpm-lock.yaml", PNPM_LOCK, &manifest);
            input_at(&dir, "pnpm-workspace.yaml", text, t, false);
            assert!(node_why(&dir).is_some(), "{text:?}");
        }
        let dir = root.join("m5");
        fresh_project(
            &dir,
            "pnpm-lock.yaml",
            PNPM_LOCK,
            r#"{"name":"app","version":"1.0.0","dependencies":{"left-pad":"^1.3.0"},"pnpm":{"patchedDependencies":{"a@1":3}}}"#,
        );
        assert!(node_why(&dir).is_some());
        // A symlinked patches dir is not followed, and cannot be judged.
        let dir = root.join("linkdir");
        let t = fresh_project(&dir, "pnpm-lock.yaml", PNPM_LOCK, &manifest);
        input_at(
            &dir,
            "pnpm-workspace.yaml",
            "patchedDependencies:\n  a: custom/z.patch\n",
            t,
            false,
        );
        input_at(&dir, "custom/z.patch", "x", t, false);
        fs::create_dir_all(root.join("elsewhere")).unwrap();
        std::os::unix::fs::symlink(root.join("elsewhere"), dir.join("patches")).unwrap();
        assert!(node_why(&dir).is_some());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_patches_dir_matters_only_when_something_is_patched() {
        let root = tmp("patchesunused");
        let manifest = pkg("1.0.0", r#""left-pad": "^1.3.0""#);
        let dir = root.join("unrelated");
        let t = fresh_project(&dir, "pnpm-lock.yaml", PNPM_LOCK, &manifest);
        input_at(&dir, "patches/a.patch", "x", t, true);
        assert!(node_why(&dir).is_none());
        // An empty `patchedDependencies` patches nothing either.
        input_at(
            &dir,
            "pnpm-workspace.yaml",
            "patchedDependencies: {}\n",
            t,
            false,
        );
        assert!(node_why(&dir).is_none());
        // Naming one patch, in the workspace file or package.json, turns the
        // whole dir on.
        input_at(
            &dir,
            "pnpm-workspace.yaml",
            "patchedDependencies:\n  a: custom/z.patch\n",
            t,
            false,
        );
        assert!(node_why(&dir).unwrap().contains("older than patches/"));
        let json = r#"{"name":"app","version":"1.0.0","dependencies":{"left-pad":"^1.3.0"},"pnpm":{"patchedDependencies":{"a@1":"custom/z.patch"}}}"#;
        let other = root.join("json");
        let t = fresh_project(&other, "pnpm-lock.yaml", PNPM_LOCK, json);
        input_at(&other, "patches/a.patch", "x", t, true);
        assert!(node_why(&other).unwrap().contains("older than patches/"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_root_manifest_edit_locks_members_only_when_it_changes_resolution() {
        let hour = Duration::from_secs(3600);
        let root = tmp("rootbump");
        let (web, old) = vouching_workspace(&root);
        let set_root = |text: &str| {
            fs::write(root.join("package.json"), text).unwrap();
            set_mtime(&root.join("package.json"), old + hour);
        };
        // A version bump at the root: its importer still matches.
        set_root(r#"{"name": "root", "version": "9.9.9"}"#);
        assert!(node_why(&web).is_none());
        // A new dependency at the root: the lockfile has no entry for it.
        set_root(r#"{"name": "root", "dependencies": {"lodash": "^4"}}"#);
        assert!(
            node_why(&web)
                .unwrap()
                .contains("older than package.json (workspace root)")
        );
        // Bail keys at the root change resolution for every member.
        for bail in [
            r#"{"name": "root", "pnpm": {"overrides": {"a": "2"}}}"#,
            r#"{"name": "root", "overrides": {"a": "2"}}"#,
            r#"{"name": "root", "resolutions": {"a": "2"}}"#,
            r#"{"name": "root", "workspaces": ["apps/*"]}"#,
        ] {
            set_root(bail);
            assert!(node_why(&web).is_some(), "{bail}");
        }
        // A root that cannot be parsed.
        set_root("{");
        assert!(node_why(&web).is_some());
        // Not newer: whatever it says was an input when the lock was written.
        fs::write(
            root.join("package.json"),
            r#"{"name": "root", "pnpm": {"overrides": {"a": "2"}}}"#,
        )
        .unwrap();
        set_mtime(&root.join("package.json"), old - hour);
        assert!(node_why(&web).is_none());
        fs::remove_dir_all(root).unwrap();
    }

    /// The file an install writes into `node_modules` when it finishes.
    fn marker_at(dir: &Path, rel: &str, t: SystemTime, delta: i64) {
        let path = dir.join("node_modules").join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "x").unwrap();
        let secs = Duration::from_secs(delta.unsigned_abs() * 60);
        set_mtime(&path, if delta >= 0 { t + secs } else { t - secs });
    }

    #[test]
    fn an_install_settles_a_config_input() {
        let root = tmp("settle");
        let manifest = pkg("1.0.0", r#""left-pad": "^1.3.0""#);
        let hoist = "shamefully-hoist=true\n";
        // pnpm: an `.npmrc` edit is settled by an install of the artifact.
        let dir = root.join("pnpm-npmrc");
        let t = fresh_project(&dir, "pnpm-lock.yaml", PNPM_LOCK, &manifest);
        // The input is 60 min past the lockfile.
        input_at(&dir, ".npmrc", hoist, t, true);
        assert!(node_why(&dir).unwrap().contains("older than .npmrc"));
        // An install that finished before the edit settles nothing.
        marker_at(&dir, ".modules.yaml", t, 30);
        assert!(node_why(&dir).is_some(), "older marker");
        // One that finished after it does.
        marker_at(&dir, ".modules.yaml", t, 90);
        assert!(node_why(&dir).is_none(), "newer marker");
        // npm's marker is no marker for a pnpm lockfile.
        fs::remove_file(dir.join("node_modules/.modules.yaml")).unwrap();
        marker_at(&dir, ".package-lock.json", t, 90);
        assert!(node_why(&dir).is_some(), "wrong marker");

        // pnpm-workspace.yaml settles the same way.
        let dir = root.join("pnpm-workspace");
        let t = fresh_project(&dir, "pnpm-lock.yaml", PNPM_LOCK, &manifest);
        input_at(
            &dir,
            "pnpm-workspace.yaml",
            "onlyBuiltDependencies:\n  - a\n",
            t,
            true,
        );
        assert!(
            node_why(&dir)
                .unwrap()
                .contains("older than pnpm-workspace.yaml")
        );
        marker_at(&dir, ".modules.yaml", t, 90);
        assert!(node_why(&dir).is_none());

        // A pnpmfile is never settled: pnpm rewrites the lockfile when it
        // applies one, so only a newer lockfile clears it.
        for (name, text) in [
            (".pnpmfile.cjs", "module.exports = {}\n"),
            (".pnpmfile.mjs", "export default {}\n"),
        ] {
            let dir = root.join(format!("pnpm{}", name.replace('.', "")));
            let t = fresh_project(&dir, "pnpm-lock.yaml", PNPM_LOCK, &manifest);
            input_at(&dir, name, text, t, true);
            marker_at(&dir, ".modules.yaml", t, 90);
            assert!(
                node_why(&dir)
                    .unwrap()
                    .contains(&format!("older than {name}")),
                "{name} stays locked"
            );
        }
        // Nor is a custom pnpmfile, however it is named.
        for (cfg, text) in [
            (".npmrc", "pnpmfile=hooks/p.cjs\n"),
            ("pnpm-workspace.yaml", "pnpmfile: hooks/p.cjs\n"),
        ] {
            let dir = root.join(format!("custom{}", cfg.len()));
            let t = fresh_project(&dir, "pnpm-lock.yaml", PNPM_LOCK, &manifest);
            input_at(&dir, cfg, text, t, false);
            input_at(&dir, "hooks/p.cjs", "x", t, true);
            marker_at(&dir, ".modules.yaml", t, 90);
            assert!(
                node_why(&dir).unwrap().contains("older than p.cjs"),
                "{cfg}"
            );
        }
        // And an `.npmrc` with an npm lockfile: npm rewrites package-lock.json
        // on every install, so its marker proves nothing the lockfile would not.
        let dir = root.join("npm");
        let t = fresh_project(&dir, "package-lock.json", NPM_LOCK, &manifest);
        input_at(&dir, ".npmrc", hoist, t, true);
        marker_at(&dir, ".package-lock.json", t, 90);
        assert!(
            node_why(&dir)
                .unwrap()
                .contains("package-lock.json older than .npmrc")
        );
        // Yarn and bun write no marker, so a config edit keeps the lock.
        let dir = root.join("yarn");
        let t = fresh_project(&dir, "yarn.lock", "", &manifest);
        input_at(&dir, ".npmrc", hoist, t, true);
        marker_at(&dir, ".modules.yaml", t, 90);
        marker_at(&dir, ".package-lock.json", t, 90);
        assert!(
            node_why(&dir)
                .unwrap()
                .contains("yarn.lock older than .npmrc")
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_marker_must_be_a_regular_file_and_an_input_too() {
        let root = tmp("settlelink");
        let manifest = pkg("1.0.0", r#""left-pad": "^1.3.0""#);
        let dir = root.join("marker");
        let t = fresh_project(&dir, "pnpm-lock.yaml", PNPM_LOCK, &manifest);
        input_at(&dir, ".npmrc", "shamefully-hoist=true\n", t, true);
        marker_at(&dir, "real", t, 90);
        std::os::unix::fs::symlink(
            dir.join("node_modules/real"),
            dir.join("node_modules/.modules.yaml"),
        )
        .unwrap();
        assert!(node_why(&dir).is_some());
        // A symlinked input cannot be judged by its own age.
        let dir = root.join("input");
        let t = fresh_project(&dir, "pnpm-lock.yaml", PNPM_LOCK, &manifest);
        input_at(&dir, "real-npmrc", "shamefully-hoist=true\n", t, false);
        std::os::unix::fs::symlink(dir.join("real-npmrc"), dir.join(".npmrc")).unwrap();
        marker_at(&dir, ".modules.yaml", t, 90);
        assert!(node_why(&dir).is_some());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_member_is_not_settled_by_the_workspace_root_marker() {
        let root = tmp("settleroot");
        let (web, old) = vouching_workspace(&root);
        input_at(&root, ".npmrc", "shamefully-hoist=true\n", old, true);
        assert!(node_why(&web).unwrap().contains("older than .npmrc"));
        // `pnpm install --filter` rewrites the root's marker alone.
        marker_at(&root, ".modules.yaml", old, 90);
        assert!(node_why(&web).is_some());
        // The member's own marker settles it.
        marker_at(&web, ".modules.yaml", old, 90);
        assert!(node_why(&web).is_none());
        // A member's own .npmrc too.
        input_at(&web, ".npmrc", "shamefully-hoist=true\n", old, true);
        marker_at(&web, ".modules.yaml", old, 30);
        assert!(node_why(&web).is_some());
        marker_at(&web, ".modules.yaml", old, 120);
        assert!(node_why(&web).is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_npmrc_that_sets_lockfile_is_never_settled() {
        let root = tmp("settlelockfile");
        let manifest = pkg("1.0.0", r#""left-pad": "^1.3.0""#);
        for (i, text) in [
            "lockfile=false\n",
            "lockfile = true\n",
            "# note\nlockfile=\nregistry=https://r.example\n",
            "registry=x\nlockfile=false\n",
        ]
        .into_iter()
        .enumerate()
        {
            let dir = root.join(format!("n{i}"));
            let t = fresh_project(&dir, "pnpm-lock.yaml", PNPM_LOCK, &manifest);
            input_at(&dir, ".npmrc", text, t, true);
            marker_at(&dir, ".modules.yaml", t, 90);
            assert!(node_why(&dir).is_some(), "{text:?}");
            // Another input is not settled either while it is in force.
            input_at(&dir, "pnpm-workspace.yaml", "catalog: {}\n", t, true);
            assert!(node_why(&dir).is_some(), "{text:?} with workspace");
        }
        // A commented-out line is not a setting.
        let dir = root.join("commented");
        let t = fresh_project(&dir, "pnpm-lock.yaml", PNPM_LOCK, &manifest);
        input_at(
            &dir,
            ".npmrc",
            "# lockfile=false\nshamefully-hoist=true\n",
            t,
            true,
        );
        marker_at(&dir, ".modules.yaml", t, 90);
        assert!(node_why(&dir).is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_npmrc_with_only_credentials_and_registries_is_not_an_input() {
        let root = tmp("npmrcauth");
        let manifest = pkg("1.0.0", r#""left-pad": "^1.3.0""#);
        let ignorable = [
            "",
            "# just a note\n",
            "//registry.npmjs.org/:_authToken=${NPM_TOKEN}\n",
            "//host.example/:_auth=abc\n//host.example/:username=u\n//host.example/:_password=cA==\n",
            "_auth=abc\n_authToken=t\nemail=a@b.c\nregistry=https://r.example\n",
            "@scope:registry=https://r.example\n",
            "proxy=http://p\nhttps-proxy=http://p\nnoproxy=localhost\nstrict-ssl=false\n",
            "cafile=/etc/ca.pem\nca=x\ncert=y\nkey=z\n",
            "; comment\n  registry = https://r.example  \n\n",
        ];
        for (i, text) in ignorable.into_iter().enumerate() {
            let dir = root.join(format!("ok{i}"));
            let t = fresh_project(&dir, "pnpm-lock.yaml", PNPM_LOCK, &manifest);
            input_at(&dir, ".npmrc", text, t, true);
            assert!(node_why(&dir).is_none(), "{text:?}");
            let npm = root.join(format!("npm{i}"));
            let t = fresh_project(&npm, "package-lock.json", NPM_LOCK, &manifest);
            input_at(&npm, ".npmrc", text, t, true);
            assert!(node_why(&npm).is_none(), "npm {text:?}");
        }
        // One setting that is not on the list makes it an input again.
        for (i, text) in [
            "registry=x\nshamefully-hoist=true\n",
            "//h/:_authToken=t\nnode-linker=hoisted\n",
            "//h/:other=t\n",
            "@scope:other=t\n",
            "registry\n",
            "overrides.x=1\n",
        ]
        .into_iter()
        .enumerate()
        {
            let dir = root.join(format!("bad{i}"));
            let t = fresh_project(&dir, "pnpm-lock.yaml", PNPM_LOCK, &manifest);
            input_at(&dir, ".npmrc", text, t, true);
            assert!(node_why(&dir).is_some(), "{text:?}");
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn patches_and_the_root_manifest_are_not_settled_by_a_marker() {
        let root = tmp("settlepatch");
        let manifest = pkg("1.0.0", r#""left-pad": "^1.3.0""#);
        let dir = root.join("patch");
        let t = fresh_project(&dir, "pnpm-lock.yaml", PNPM_LOCK, &manifest);
        input_at(
            &dir,
            "pnpm-workspace.yaml",
            "patchedDependencies:\n  a: custom/x.patch\n",
            t,
            false,
        );
        input_at(&dir, "custom/x.patch", "x", t, true);
        marker_at(&dir, ".modules.yaml", t, 90);
        assert!(node_why(&dir).unwrap().contains("older than x.patch"));

        // A file in the default patches dir, with something patched.
        let dir = root.join("dir");
        let t = fresh_project(&dir, "pnpm-lock.yaml", PNPM_LOCK, &manifest);
        input_at(
            &dir,
            "pnpm-workspace.yaml",
            "patchedDependencies:\n  a: custom/x.patch\n",
            t,
            false,
        );
        input_at(&dir, "custom/x.patch", "x", t, false);
        input_at(&dir, "patches/b.patch", "x", t, true);
        marker_at(&dir, ".modules.yaml", t, 90);
        assert!(node_why(&dir).unwrap().contains("older than patches/,"));

        let hour = Duration::from_secs(3600);
        let (web, old) = vouching_workspace(&root.join("ws"));
        let rootdir = root.join("ws");
        fs::write(
            rootdir.join("package.json"),
            r#"{"name": "root", "pnpm": {"overrides": {"a": "2"}}}"#,
        )
        .unwrap();
        set_mtime(&rootdir.join("package.json"), old + hour);
        marker_at(&web, ".modules.yaml", old, 120);
        marker_at(&rootdir, ".modules.yaml", old, 120);
        assert!(node_why(&web).unwrap().contains("workspace root"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_manifest_with_a_byte_order_mark_still_names_its_patches() {
        let root = tmp("bompatch");
        let json = "\u{feff}{\"name\":\"app\",\"version\":\"1.0.0\",\"dependencies\":{\"left-pad\":\"^1.3.0\"},\"pnpm\":{\"patchedDependencies\":{\"left-pad@1.3.0\":\"custom/x.patch\"}}}";
        let t = fresh_project(&root, "pnpm-lock.yaml", PNPM_LOCK, json);
        input_at(&root, "custom/x.patch", "x", t, false);
        assert!(node_why(&root).is_none());
        input_at(&root, "custom/x.patch", "x", t, true);
        assert!(node_why(&root).unwrap().contains("older than x.patch"));
        fs::remove_dir_all(root).unwrap();
    }

    const PNPM_LOCK_RES: &str = "lockfileVersion: '9.0'

catalogs:
  default:
    left-pad:
      specifier: ^1.3.0
      version: 1.3.0

overrides:
  left-pad: ^1.3.0

importers:

  .:
    dependencies:
      left-pad:
        specifier: ^1.3.0
        version: 1.3.0
";
    const AGREEING_YAML: &str = "catalog:\n  left-pad: ^1.3.0\noverrides:\n  left-pad: ^1.3.0\n";

    /// A pnpm project locked by `lock`, whose `pnpm-workspace.yaml` was edited
    /// after the lockfile and then installed with: the project's own marker is
    /// newer than the edit.
    fn yaml_edit_why(lock: &str, yaml: &str) -> Option<String> {
        let dir = tmp("yamlagree");
        let manifest = pkg("1.0.0", r#""left-pad": "^1.3.0""#);
        let t = fresh_project(&dir, "pnpm-lock.yaml", lock, &manifest);
        input_at(&dir, "pnpm-workspace.yaml", yaml, t, true);
        marker_at(&dir, ".modules.yaml", t, 90);
        let why = node_why(&dir);
        fs::remove_dir_all(dir).unwrap();
        why
    }

    #[test]
    fn an_install_settles_a_workspace_edit_only_while_the_lockfile_agrees() {
        let locked = |why: Option<String>| why.unwrap().contains("older than pnpm-workspace.yaml");
        // The #26 case: overrides added, installed with `--lockfile=false`, so
        // the lockfile never learned of them.
        assert!(locked(yaml_edit_why(
            PNPM_LOCK,
            "overrides:\n  left-pad: 2.0.0\n"
        )));
        // A catalog bump the lockfile does not have.
        let bumped = "catalog:\n  left-pad: ^1.4.0\noverrides:\n  left-pad: ^1.3.0\n";
        assert!(locked(yaml_edit_why(PNPM_LOCK_RES, bumped)));
        // An override the lockfile recorded, then removed from the file.
        assert!(locked(yaml_edit_why(
            PNPM_LOCK_RES,
            "catalog:\n  left-pad: ^1.3.0\n"
        )));
        // The file as the lockfile recorded it, plus a setting the lockfile
        // does not store: a finished install settles it.
        let more = format!("onlyBuiltDependencies:\n  - left-pad\n{AGREEING_YAML}");
        assert!(yaml_edit_why(PNPM_LOCK_RES, &more).is_none());
        assert!(yaml_edit_why(PNPM_LOCK, "onlyBuiltDependencies:\n  - a\n").is_none());
        // An entry nothing depends on is not recorded, so it cannot matter.
        let unused =
            "catalog:\n  left-pad: ^1.3.0\n  unused: ^9.0.0\noverrides:\n  left-pad: ^1.3.0\n";
        assert!(yaml_edit_why(PNPM_LOCK_RES, unused).is_none());
        // A file this reader does not fully understand is never settled.
        for yaml in [
            "overrides: {left-pad: 2.0.0}\n",
            "packageExtensions:\n  a:\n    dependencies:\n      b: '1'\n",
            "peerDependencyRules:\n  ignoreMissing: [a]\n",
            "someFutureSetting: true\n",
            "overrides:\n\tleft-pad: 2.0.0\n",
        ] {
            assert!(locked(yaml_edit_why(PNPM_LOCK, yaml)), "{yaml:?}");
        }
        // A lockfile it cannot read is no proof either.
        let old = "lockfileVersion: '5.4'\n";
        assert!(locked(yaml_edit_why(
            old,
            "onlyBuiltDependencies:\n  - a\n"
        )));
    }

    #[test]
    fn an_ancestor_workspace_file_must_agree_with_the_members_lockfile() {
        let root = tmp("yamlancestor");
        let manifest = pkg("1.0.0", r#""left-pad": "^1.3.0""#);
        let member = root.join("mono/apps/m");
        let t = fresh_project(&member, "pnpm-lock.yaml", PNPM_LOCK_RES, &manifest);
        marker_at(&member, ".modules.yaml", t, 90);
        // The parent's overrides differ from what the member's lockfile has.
        let mono = root.join("mono");
        input_at(
            &mono,
            "pnpm-workspace.yaml",
            "overrides:\n  left-pad: 2.0.0\n",
            t,
            true,
        );
        assert!(
            node_why(&member)
                .unwrap()
                .contains("older than pnpm-workspace.yaml")
        );
        // A parent that agrees, plus a setting the lockfile does not store.
        let agree = format!("onlyBuiltDependencies:\n  - a\n{AGREEING_YAML}");
        input_at(&mono, "pnpm-workspace.yaml", &agree, t, true);
        assert!(node_why(&member).is_none());
        // Each file on its own: a second, disagreeing one keeps the lock.
        input_at(
            &member,
            "pnpm-workspace.yaml",
            "overrides:\n  left-pad: 3.0.0\n",
            t,
            true,
        );
        assert!(node_why(&member).is_some());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_symlinked_or_huge_lockfile_never_vouches() {
        let root = tmp("vouchlink");
        let bump = pkg("1.0.1", r#""left-pad": "^1.3.0""#);
        let old = SystemTime::now() - Duration::from_secs(48 * 3600);

        // The lockfile is a symlink to a matching file elsewhere.
        let app = root.join("link");
        stale_project(&app, "package-lock.json", NPM_LOCK, &bump);
        let real = root.join("real-lock.json");
        fs::rename(app.join("package-lock.json"), &real).unwrap();
        std::os::unix::fs::symlink(&real, app.join("package-lock.json")).unwrap();
        set_mtime(&real, old);
        assert!(node_why(&app).unwrap().contains("package-lock.json older"));

        // A lockfile over the size cap, valid JSON padded with spaces.
        let big = root.join("big");
        stale_project(&big, "package-lock.json", "", &bump);
        let mut text = NPM_LOCK.to_string();
        text.push_str(&" ".repeat(lockfile::MAX_LOCK_BYTES as usize));
        fs::write(big.join("package-lock.json"), text).unwrap();
        set_mtime(&big.join("package-lock.json"), old);
        assert!(node_why(&big).unwrap().contains("package-lock.json older"));
        // Without the padding the same file vouches.
        fs::write(big.join("package-lock.json"), NPM_LOCK).unwrap();
        set_mtime(&big.join("package-lock.json"), old);
        assert!(node_why(&big).is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn git_error_in_a_repo_locks() {
        let root = tmp("giterr");
        let proj = root.join("proj");
        fs::create_dir_all(proj.join("target/debug")).unwrap();
        fs::write(proj.join("Cargo.toml"), "").unwrap();
        fs::write(proj.join("target/debug/x"), "x").unwrap();
        // A worktree whose gitdir was pruned: `.git` is a file to nowhere.
        fs::write(proj.join(".git"), "gitdir: /nonexistent/kamikaze-test\n").unwrap();
        let why = safety(Category::Rust, "target", &proj, &proj.join("target"));
        assert!(why.unwrap().contains("git could not read"));

        let found = scan_all(std::slice::from_ref(&root), &all(), false);
        let t = found
            .iter()
            .find(|f| f.path.ends_with("proj/target"))
            .unwrap();
        assert!(t.blocked.is_some());
        assert!(!still_deletable(t));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn dangling_git_symlink_locks() {
        let root = tmp("gitlink");
        let proj = root.join("proj");
        fs::create_dir_all(proj.join("target/debug")).unwrap();
        fs::write(proj.join("Cargo.toml"), "").unwrap();
        // The gitdir lives on a volume that is not mounted.
        std::os::unix::fs::symlink(root.join("gone/proj.git"), proj.join(".git")).unwrap();
        let why = safety(Category::Rust, "target", &proj, &proj.join("target"));
        assert!(why.unwrap().contains("git could not read"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn one_cargo_marker_is_not_a_target() {
        let root = tmp("marker");
        let wr = |p: &str, s: &str| fs::write(root.join(p), s).unwrap();
        let mk = |p: &str| fs::create_dir_all(root.join(p)).unwrap();
        mk("proj/notes");
        wr("proj/Cargo.toml", "");
        wr("proj/notes/todo.md", "");
        wr("proj/notes/.rustc_info.json", "{}");
        mk("proj/docs");
        wr("proj/docs/a.md", "");
        wr("proj/docs/.rustc_info.json", "{}");
        wr(
            "proj/docs/CACHEDIR.TAG",
            "this mentions cargo but has no signature",
        );
        // A valid tag alone is not enough: pytest, mypy and ruff write it too.
        mk("proj/cache");
        wr("proj/cache/data.json", "");
        cargo_tag(&root.join("proj/cache"));
        mk("proj/build/debug");
        wr("proj/build/.rustc_info.json", "{}");
        cargo_tag(&root.join("proj/build"));

        let found = scan_all(std::slice::from_ref(&root), &all(), false);
        assert_eq!(rel(&found, &root), [("proj/build".into(), "Rust")]);
        assert!(!is_cargo_target(&root.join("proj/notes")));
        assert!(!is_cargo_target(&root.join("proj/docs")));
        assert!(!is_cargo_target(&root.join("proj/cache")));
        assert!(is_cargo_target(&root.join("proj/build")));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn finds_projects_inside_dirs_named_like_artifacts() {
        let root = tmp("names");
        // `dist` and `vendor` outside any project are ordinary folders.
        fs::create_dir_all(root.join("dist/app/node_modules")).unwrap();
        fs::write(root.join("dist/app/package.json"), "{}").unwrap();
        let found = scan_all(std::slice::from_ref(&root), &all(), false);
        assert_eq!(
            rel(&found, &root),
            [("dist/app/node_modules".into(), "Node.js")]
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn show_strips_control_chars() {
        assert_eq!(show(Path::new("a\u{1b}[2Jb\n")), "a?[2Jb?");
    }

    #[test]
    fn stale_threshold() {
        let now = SystemTime::now();
        let day = Duration::from_secs(86400);
        assert!(recommendation(Some(now - day), now).is_none());
        let r = recommendation(Some(now - STALE_AFTER - day), now);
        assert_eq!(r.as_deref(), Some("unused for 31 days"));
    }
}
