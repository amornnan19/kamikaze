//! Where to scan: saved default folders, `KAMIKAZE_PATH`, and first-run hints.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use crate::scan;

/// `$XDG_CONFIG_HOME/kamikaze/paths`, or `~/.config/kamikaze/paths`.
pub fn config_file() -> Option<PathBuf> {
    let base = env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| scan::home().map(|h| h.join(".config")))?;
    Some(base.join("kamikaze").join("paths"))
}

/// Expand a leading `~` so paths from env, config and the TUI work like
/// shell ones.
pub fn expand(p: &str) -> PathBuf {
    match (p.strip_prefix('~'), scan::home()) {
        (Some(rest), Some(h)) if rest.is_empty() || rest.starts_with('/') => {
            h.join(rest.trim_start_matches('/'))
        }
        _ => PathBuf::from(p),
    }
}

fn split(s: &str) -> Vec<PathBuf> {
    s.split([':', '\n'])
        .map(str::trim)
        .filter(|p| !p.is_empty() && !p.starts_with('#'))
        .map(expand)
        .collect()
}

/// First non-empty source wins: `KAMIKAZE_PATH`, then the saved config.
/// `None` means nothing is configured yet.
pub fn resolve(env_value: Option<&str>, config: Option<&str>) -> Option<Vec<PathBuf>> {
    [env_value, config]
        .into_iter()
        .flatten()
        .map(split)
        .find(|v| !v.is_empty())
}

/// Configured default roots, or `None` on a first run.
pub fn configured() -> Option<Vec<PathBuf>> {
    resolve(
        env::var("KAMIKAZE_PATH").ok().as_deref(),
        config_file()
            .and_then(|f| fs::read_to_string(f).ok())
            .as_deref(),
    )
}

pub fn save(roots: &[PathBuf]) -> Result<PathBuf, String> {
    let file = config_file().ok_or("HOME is not set")?;
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let body: String = roots.iter().map(|r| format!("{}\n", r.display())).collect();
    fs::write(&file, body).map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(file)
}

/// Forget the saved folders so the next run asks again.
pub fn reset() -> Result<Option<PathBuf>, String> {
    let file = config_file().ok_or("HOME is not set")?;
    match fs::remove_file(&file) {
        Ok(()) => Ok(Some(file)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", file.display())),
    }
}

/// Folders worth offering on first run: the current directory, then the
/// usual places people keep code, if they exist.
pub fn suggestions(cwd: &Path) -> Vec<PathBuf> {
    const COMMON: [&str; 12] = [
        "code",
        "Code",
        "projects",
        "Projects",
        "dev",
        "src",
        "repos",
        "workspace",
        "git",
        "Developer",
        "Documents/project",
        "Documents/projects",
    ];
    let mut out = vec![cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf())];
    if let Some(h) = scan::home() {
        for c in COMMON {
            let p = h.join(c);
            // Case-insensitive file systems would list `code` and `Code`
            // twice, so compare canonical paths.
            let Ok(canon) = p.canonicalize() else {
                continue;
            };
            if canon.is_dir()
                && !out
                    .iter()
                    .any(|o| o.canonicalize().ok() == Some(canon.clone()))
            {
                out.push(canon);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolution_order() {
        let h = scan::home().unwrap();
        let p = |s: &str| PathBuf::from(s);
        // Env wins over config.
        assert_eq!(
            resolve(Some("/a:~/b"), Some("/c\n")),
            Some(vec![p("/a"), h.join("b")])
        );
        // Empty env falls through to config, comments and blanks skipped.
        assert_eq!(
            resolve(Some(""), Some("# mine\n/c\n\n/d\n")),
            Some(vec![p("/c"), p("/d")])
        );
        // Nothing configured: first run.
        assert_eq!(resolve(None, None), None);
        assert_eq!(resolve(None, Some("\n")), None);
    }

    #[test]
    fn expands_tilde() {
        let h = scan::home().unwrap();
        assert_eq!(expand("~"), h);
        assert_eq!(expand("~/code"), h.join("code"));
        assert_eq!(expand("~other/x"), PathBuf::from("~other/x"));
        assert_eq!(expand("/abs"), PathBuf::from("/abs"));
    }

    #[test]
    fn suggestions_start_with_cwd_and_have_no_duplicates() {
        let cwd = env::temp_dir();
        let s = suggestions(&cwd);
        assert_eq!(s[0], cwd.canonicalize().unwrap());
        let mut canon: Vec<_> = s.iter().filter_map(|p| p.canonicalize().ok()).collect();
        let n = canon.len();
        canon.sort();
        canon.dedup();
        assert_eq!(canon.len(), n);
    }
}
