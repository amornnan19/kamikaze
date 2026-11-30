//! rust-cleaner: find bloated build outputs and dependency dirs of Rust,
//! Node.js, Next.js, NestJS and Laravel projects, and clean them up.

mod scan;
mod tui;

use std::collections::HashSet;
use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use scan::Category;

const DEFAULT_ROOT: &str = "Documents/project";

struct Opts {
    paths: Vec<PathBuf>,
    list: bool,
    global: bool,
    min: u64,
    top: Option<usize>,
    categories: Option<Vec<Category>>,
}

fn usage() -> String {
    format!(
        "rust-cleaner - find and delete bloated build outputs and dependency dirs

USAGE:
    rust-cleaner [OPTIONS] [PATH...]      (default PATH: ~/{DEFAULT_ROOT})

Opens a TUI: pick a category (All, Rust, Node.js, Next.js, NestJS, Laravel),
then mark dirs to delete. Dirs unused for 30+ days are marked (recommend).
Only dirs that the next build/install recreates exactly can be deleted.
Anything else (no lockfile, no Cargo.toml, no src/) is shown as (locked).

OPTIONS:
    -c, --category <LIST>  skip the picker: all, rust, node, next, nest, laravel
                           (comma separated)
    -l, --list             print a report instead of opening the TUI
    -g, --global           (list) also report global caches (~/.cargo, ~/.npm, ...)
    -m, --min <SIZE>       (list) hide entries smaller than SIZE, e.g. 100M, 2G
    -n, --top <N>          (list) show only the N biggest entries
    -h, --help             show this help"
    )
}

fn parse_categories(s: &str) -> Result<Vec<Category>, String> {
    let mut out = vec![];
    for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        if part.eq_ignore_ascii_case("all") {
            return Ok(Category::ALL.to_vec());
        }
        let c = Category::parse(part).ok_or(format!("unknown category: {part}"))?;
        if !out.contains(&c) {
            out.push(c);
        }
    }
    if out.is_empty() {
        return Err("--category needs a value".into());
    }
    Ok(out)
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
        categories: None,
    };
    let mut args = env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "-h" | "--help" => {
                println!("{}", usage());
                std::process::exit(0);
            }
            "-l" | "--list" => o.list = true,
            "-c" | "--category" => {
                let v = args.next().ok_or("--category needs a value")?;
                o.categories = Some(parse_categories(&v)?);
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
        let home = scan::home().ok_or("HOME is not set, pass a PATH")?;
        o.paths.push(home.join(DEFAULT_ROOT));
    }
    Ok(o)
}

fn list(o: &Opts, roots: &[PathBuf]) {
    for r in roots {
        eprintln!("scanning {} ...", r.display());
    }
    let want: HashSet<Category> = o
        .categories
        .clone()
        .unwrap_or_else(|| Category::ALL.to_vec())
        .into_iter()
        .collect();
    let found = scan::scan_all(roots, &want, o.global);
    if found.is_empty() {
        println!("No build outputs or caches found.");
        return;
    }
    let total: u64 = found.iter().map(|f| f.size).sum();
    let shown: Vec<_> = found
        .iter()
        .filter(|f| f.size >= o.min)
        .take(o.top.unwrap_or(usize::MAX))
        .collect();
    println!(
        "{:>10}  {:<8}  {:<12}  {:<9}  PATH",
        "SIZE", "TYPE", "DIR", "LAST USE"
    );
    for f in &shown {
        let rec = match (&f.blocked, &f.recommend) {
            (Some(b), _) if f.last_used.is_some() => format!("  (locked: {b})"),
            (_, Some(r)) => format!("  (recommend: {r})"),
            _ => String::new(),
        };
        println!(
            "{:>10}  {:<8}  {:<12}  {:<9}  {}{rec}",
            scan::human(f.size),
            f.category.label(),
            f.kind,
            scan::age(f.last_used),
            scan::show(&f.path)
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
    if let Err(e) = tui::run(roots, o.categories) {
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

    #[test]
    fn categories() {
        assert_eq!(parse_categories("all").unwrap().len(), 5);
        assert_eq!(
            parse_categories("next, laravel,next").unwrap(),
            [Category::Next, Category::Laravel]
        );
        assert!(parse_categories("go").is_err());
    }
}
