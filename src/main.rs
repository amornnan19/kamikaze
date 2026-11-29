//! rust-cleaner: find bloated Rust build outputs and caches under chosen paths.
//!
//! Usage: rust-cleaner [OPTIONS] [PATH...]
//!   -g, --global       also report global caches (~/.cargo/registry, ~/.cargo/git, ~/.rustup/toolchains, sccache)
//!   -m, --min <SIZE>   hide entries smaller than SIZE (e.g. 100M, 1G). Default: 0
//!   -n, --top <N>      show only the N biggest entries
//!   -h, --help         show help

use std::collections::HashSet;
use std::env;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Debug)]
struct Found {
    kind: &'static str,
    path: PathBuf,
    size: u64,
}

struct Opts {
    paths: Vec<PathBuf>,
    global: bool,
    min: u64,
    top: Option<usize>,
}

fn usage() -> &'static str {
    "rust-cleaner - find bloated Rust build outputs and caches

USAGE:
    rust-cleaner [OPTIONS] [PATH...]      (default PATH: current directory)

OPTIONS:
    -g, --global       also report global caches (~/.cargo/registry, ~/.cargo/git,
                       ~/.rustup/toolchains, sccache)
    -m, --min <SIZE>   hide entries smaller than SIZE, e.g. 500K, 100M, 2G
    -n, --top <N>      show only the N biggest entries
    -h, --help         show this help"
}

fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim().to_ascii_uppercase();
    let s = s.trim_end_matches('B');
    let (num, mult) = match s.chars().last()? {
        'K' => (&s[..s.len() - 1], 1u64 << 10),
        'M' => (&s[..s.len() - 1], 1 << 20),
        'G' => (&s[..s.len() - 1], 1 << 30),
        'T' => (&s[..s.len() - 1], 1 << 40),
        _ => (s, 1),
    };
    num.parse::<f64>().ok().map(|n| (n * mult as f64) as u64)
}

fn parse_args() -> Result<Opts, String> {
    let mut o = Opts { paths: vec![], global: false, min: 0, top: None };
    let mut args = env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "-h" | "--help" => {
                println!("{}", usage());
                std::process::exit(0);
            }
            "-g" | "--global" => o.global = true,
            "-m" | "--min" => {
                let v = args.next().ok_or("--min needs a value")?;
                o.min = parse_size(&v).ok_or(format!("bad size: {v}"))?;
            }
            "-n" | "--top" => {
                let v = args.next().ok_or("--top needs a value")?;
                o.top = Some(v.parse().map_err(|_| format!("bad number: {v}"))?);
            }
            s if s.starts_with('-') => return Err(format!("unknown option: {s}")),
            p => o.paths.push(PathBuf::from(p)),
        }
    }
    if o.paths.is_empty() {
        o.paths.push(PathBuf::from("."));
    }
    Ok(o)
}

/// Disk usage of a tree in bytes (allocated blocks, counts hard links once).
fn dir_size(root: &Path, seen: &mut HashSet<(u64, u64)>) -> u64 {
    let mut total = 0;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let Ok(md) = e.path().symlink_metadata() else { continue };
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
fn is_cargo_target(dir: &Path) -> bool {
    if dir.join(".rustc_info.json").is_file() {
        return true;
    }
    let tag = dir.join("CACHEDIR.TAG");
    if let Ok(t) = fs::read_to_string(&tag) {
        if t.contains("cargo") {
            return true;
        }
    }
    // Fallback: a "target" dir next to Cargo.toml with debug/release inside.
    dir.file_name().is_some_and(|n| n == "target")
        && dir.parent().is_some_and(|p| p.join("Cargo.toml").is_file())
        && (dir.join("debug").is_dir() || dir.join("release").is_dir())
}

fn scan(root: &Path, out: &mut Vec<Found>, seen: &mut HashSet<(u64, u64)>) {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            if !ft.is_dir() {
                continue;
            }
            let p = e.path();
            let name = e.file_name();
            let name = name.to_string_lossy();
            if is_cargo_target(&p) {
                let size = dir_size(&p, seen);
                out.push(Found { kind: "target", path: p, size });
                continue; // never descend into a target dir
            }
            // Skip noise that never contains Rust builds and is slow to walk.
            if matches!(name.as_ref(), "node_modules" | ".git" | ".Trash")
                || (name == "Library" && dir == home().unwrap_or_default())
            {
                continue;
            }
            stack.push(p);
        }
    }
}

fn home() -> Option<PathBuf> {
    env::var_os("HOME").map(PathBuf::from)
}

fn global_caches(out: &mut Vec<Found>, seen: &mut HashSet<(u64, u64)>) {
    let Some(h) = home() else { return };
    let cargo = env::var_os("CARGO_HOME").map(PathBuf::from).unwrap_or(h.join(".cargo"));
    let rustup = env::var_os("RUSTUP_HOME").map(PathBuf::from).unwrap_or(h.join(".rustup"));
    let candidates: [(&'static str, PathBuf); 6] = [
        ("registry", cargo.join("registry")),
        ("git-deps", cargo.join("git")),
        ("toolchain", rustup.join("toolchains")),
        ("rustup-dl", rustup.join("downloads")),
        ("sccache", h.join("Library/Caches/Mozilla.sccache")),
        ("sccache", h.join(".cache/sccache")),
    ];
    for (kind, p) in candidates {
        if p.is_dir() {
            let size = dir_size(&p, seen);
            out.push(Found { kind, path: p, size });
        }
    }
}

fn human(b: u64) -> String {
    const U: [&str; 5] = ["B", "K", "M", "G", "T"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{b} B") } else { format!("{v:.1} {}", U[i]) }
}

fn main() -> ExitCode {
    let o = match parse_args() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("error: {e}\n\n{}", usage());
            return ExitCode::from(2);
        }
    };
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    for p in &o.paths {
        if !p.is_dir() {
            eprintln!("warning: not a directory, skipped: {}", p.display());
            continue;
        }
        let p = p.canonicalize().unwrap_or(p.clone());
        eprintln!("scanning {} ...", p.display());
        scan(&p, &mut found, &mut seen);
    }
    if o.global {
        global_caches(&mut found, &mut seen);
    }

    found.sort_by(|a, b| b.size.cmp(&a.size));
    let total: u64 = found.iter().map(|f| f.size).sum();
    let shown: Vec<_> = found
        .iter()
        .filter(|f| f.size >= o.min)
        .take(o.top.unwrap_or(usize::MAX))
        .collect();

    if found.is_empty() {
        println!("No Rust build outputs or caches found.");
        return ExitCode::SUCCESS;
    }
    println!("{:>10}  {:<9}  PATH", "SIZE", "KIND");
    for f in &shown {
        println!("{:>10}  {:<9}  {}", human(f.size), f.kind, f.path.display());
    }
    println!("{}", "-".repeat(60));
    println!(
        "{:>10}  total in {} entries ({} shown)",
        human(total),
        found.len(),
        shown.len()
    );
    println!("\nTip: `cargo clean` in a project, or delete a target dir directly, to reclaim space.");
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(parse_size("1K"), Some(1024));
        assert_eq!(parse_size("1.5g"), Some(1610612736));
        assert_eq!(parse_size("100MB"), Some(100 << 20));
        assert_eq!(parse_size("42"), Some(42));
        assert_eq!(parse_size("x"), None);
    }
}
