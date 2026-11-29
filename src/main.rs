//! rust-cleaner: find bloated Rust build outputs and caches, and clean them up.

mod scan;
mod tui;

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

const DEFAULT_ROOT: &str = "Documents/project";

struct Opts {
    paths: Vec<PathBuf>,
    list: bool,
    global: bool,
    min: u64,
    top: Option<usize>,
}

fn usage() -> String {
    format!(
        "rust-cleaner - find and delete bloated Rust build outputs

USAGE:
    rust-cleaner [OPTIONS] [PATH...]      (default PATH: ~/{DEFAULT_ROOT})

Opens an interactive picker of Cargo target dirs, biggest first. Dirs not
built for 30+ days, or with no Cargo.toml next to them, are marked (recommend).

OPTIONS:
    -l, --list         print a report instead of opening the TUI
    -g, --global       (list) also report ~/.cargo, ~/.rustup and sccache caches
    -m, --min <SIZE>   (list) hide entries smaller than SIZE, e.g. 500K, 100M, 2G
    -n, --top <N>      (list) show only the N biggest entries
    -h, --help         show this help"
    )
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
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    num.parse::<f64>().ok().map(|n| (n * mult as f64) as u64)
}

fn parse_args() -> Result<Opts, String> {
    let mut o = Opts {
        paths: vec![],
        list: false,
        global: false,
        min: 0,
        top: None,
    };
    let mut args = env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "-h" | "--help" => {
                println!("{}", usage());
                std::process::exit(0);
            }
            "-l" | "--list" => o.list = true,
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
        let home = scan::home().ok_or("HOME is not set, pass a PATH")?;
        o.paths.push(home.join(DEFAULT_ROOT));
    }
    Ok(o)
}

fn list(o: &Opts, roots: &[PathBuf]) {
    for r in roots {
        eprintln!("scanning {} ...", r.display());
    }
    let found = scan::scan_all(roots, o.global);
    if found.is_empty() {
        println!("No Rust build outputs or caches found.");
        return;
    }
    let total: u64 = found.iter().map(|f| f.size).sum();
    let shown: Vec<_> = found
        .iter()
        .filter(|f| f.size >= o.min)
        .take(o.top.unwrap_or(usize::MAX))
        .collect();
    println!("{:>10}  {:<9}  {:<10}  PATH", "SIZE", "KIND", "LAST BUILD");
    for f in &shown {
        let rec = f
            .recommend
            .as_ref()
            .map_or(String::new(), |r| format!("  (recommend: {r})"));
        println!(
            "{:>10}  {:<9}  {:<10}  {}{rec}",
            scan::human(f.size),
            f.kind.label(),
            scan::age(f.last_used),
            f.path.display()
        );
    }
    println!("{}", "-".repeat(60));
    println!(
        "{:>10}  total in {} entries ({} shown)",
        scan::human(total),
        found.len(),
        shown.len()
    );
}

fn main() -> ExitCode {
    let o = match parse_args() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("error: {e}\n\n{}", usage());
            return ExitCode::from(2);
        }
    };
    let roots: Vec<PathBuf> = o
        .paths
        .iter()
        .filter_map(|p| match p.canonicalize() {
            Ok(c) if c.is_dir() => Some(c),
            _ => {
                eprintln!("warning: not a directory, skipped: {}", p.display());
                None
            }
        })
        .collect();
    if roots.is_empty() {
        return ExitCode::from(2);
    }

    if o.list {
        list(&o, &roots);
        return ExitCode::SUCCESS;
    }
    if let Err(e) = tui::run(roots) {
        eprintln!("error: {e}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(parse_size("1K"), Some(1024));
        assert_eq!(parse_size("1.5g"), Some(1_610_612_736));
        assert_eq!(parse_size("100MB"), Some(100 << 20));
        assert_eq!(parse_size("42"), Some(42));
        assert_eq!(parse_size("x"), None);
    }
}
