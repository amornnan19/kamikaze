//! kamikaze: find bloated build outputs and dependency dirs of Rust,
//! Node.js, Next.js, NestJS and Laravel projects, and clean them up.

mod config;
#[allow(dead_code)] // used from `scan` in a later commit
mod lockfile;
mod scan;
mod tui;
mod update;

use std::collections::HashSet;
use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use scan::Category;

#[derive(Default)]
struct Opts {
    paths: Vec<PathBuf>,
    list: bool,
    global: bool,
    min: u64,
    top: Option<usize>,
    categories: Option<Vec<Category>>,
    save: bool,
    reset: bool,
    show_where: bool,
    update: bool,
}

fn usage() -> String {
    "kamikaze - find and delete bloated build outputs and dependency dirs

USAGE:
    kamikaze [OPTIONS] [PATH...]

Where to scan, first match wins:
    1. PATH arguments
    2. KAMIKAZE_PATH, colon separated (e.g. ~/code:~/work)
    3. folders saved with --save or picked on first run
       (kept in ~/.config/kamikaze/paths)
    4. nothing saved yet: the TUI asks which folder to use

Opens a TUI: pick a category (All, Rust, Node.js, Next.js, NestJS, Laravel,
Python, Go, Flutter, JVM, Apple, .NET),
then mark dirs to delete. Dirs unused for 30+ days are marked (recommend).
Only dirs that the next build/install recreates exactly can be deleted.
Anything else (no lockfile, no Cargo.toml, no src/) is shown as (locked).

OPTIONS:
    -c, --category <LIST>  skip the picker: all, rust, node, next, nest, laravel,
                           python, go, flutter, jvm, apple, dotnet
                           (comma separated)
    -s, --save PATH...     make PATHs the default folders and exit
        --where            print the default folders and where they come from
        --reset            forget the saved folders, the next run asks again
        --update           install the latest version from GitHub
    -V, --version          print the version
    -l, --list             print a report instead of opening the TUI
    -g, --global           (list) also report global caches (~/.cargo, ~/.npm, ...)
    -m, --min <SIZE>       (list) hide entries smaller than SIZE, e.g. 100M, 2G
    -n, --top <N>          (list) show only the N biggest entries
    -h, --help             show this help

In the TUI, press p to change the default folders."
        .into()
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
    let mut o = Opts::default();
    let mut args = env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "-h" | "--help" => {
                println!("{}", usage());
                std::process::exit(0);
            }
            "-l" | "--list" => o.list = true,
            "-s" | "--save" => o.save = true,
            "--reset" => o.reset = true,
            "--where" => o.show_where = true,
            "--update" => o.update = true,
            "-V" | "--version" => {
                println!("{}", update::version());
                std::process::exit(0);
            }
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
    if o.save && o.paths.is_empty() {
        return Err("--save needs at least one PATH".into());
    }
    Ok(o)
}

fn list(o: &Opts, roots: &[PathBuf]) {
    for r in roots {
        eprintln!("scanning {} ...", scan::show(r));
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
            list_path(f)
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

/// The path column: a grouped row (`__pycache__`) shows its pattern and count.
fn list_path(f: &scan::Found) -> String {
    if f.parts.as_slice() == std::slice::from_ref(&f.path) {
        scan::show(&f.path)
    } else {
        format!(
            "{}/**/{} ({} dirs)",
            scan::show(&f.path),
            f.kind,
            f.parts.len()
        )
    }
}

/// Keep the directories among `paths`, canonicalized, warning about the rest.
fn existing_dirs(paths: &[PathBuf]) -> Vec<PathBuf> {
    paths
        .iter()
        .filter_map(|p| match p.canonicalize() {
            Ok(c) if c.is_dir() => Some(c),
            _ => {
                eprintln!("warning: not a directory, skipped: {}", scan::show(p));
                None
            }
        })
        .collect()
}

fn print_where() {
    let file = config::config_file();
    let env_set = env::var("KAMIKAZE_PATH").is_ok_and(|v| !v.trim().is_empty());
    match config::configured() {
        Some(roots) => {
            let from = if env_set {
                "KAMIKAZE_PATH".to_string()
            } else {
                file.map_or_else(|| "config".into(), |f| scan::show(&f))
            };
            println!("default folders (from {from}):");
            roots.iter().for_each(|r| println!("  {}", scan::show(r)));
        }
        None => println!("no default folders yet, the next run will ask"),
    }
}

fn main() -> ExitCode {
    let o = match parse_args() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("error: {e}\n\n{}", usage());
            return ExitCode::from(2);
        }
    };

    if o.update {
        return match update::run() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::FAILURE
            }
        };
    }
    if o.reset {
        return match config::reset() {
            Ok(Some(f)) => {
                println!(
                    "removed {}, the next run will ask for folders",
                    scan::show(&f)
                );
                ExitCode::SUCCESS
            }
            Ok(None) => {
                println!("nothing saved, the next run will ask for folders");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::FAILURE
            }
        };
    }
    if o.show_where {
        print_where();
        return ExitCode::SUCCESS;
    }

    // Explicit PATHs, else configured defaults, else first run.
    let first_run = o.paths.is_empty() && config::configured().is_none();
    let paths = if o.paths.is_empty() {
        config::configured().unwrap_or_else(|| vec![PathBuf::from(".")])
    } else {
        o.paths.clone()
    };
    let roots = existing_dirs(&paths);

    if o.save {
        if roots.is_empty() {
            return ExitCode::from(2);
        }
        return match config::save(&roots) {
            Ok(file) => {
                println!("saved to {}:", scan::show(&file));
                roots.iter().for_each(|r| println!("  {}", scan::show(r)));
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::FAILURE
            }
        };
    }

    if o.list {
        // Scripts never get a prompt: with nothing saved, list the cwd.
        if roots.is_empty() {
            return ExitCode::from(2);
        }
        list(&o, &roots);
        return ExitCode::SUCCESS;
    }

    if roots.is_empty() && !first_run {
        eprintln!("error: none of the folders exist, change them with --save or --reset");
        return ExitCode::from(2);
    }
    let start = if first_run {
        tui::Start::Setup
    } else {
        tui::Start::Ready(roots)
    };
    if let Err(e) = tui::run(start, o.categories) {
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
        assert_eq!(parse_categories("all").unwrap().len(), Category::ALL.len());
        assert_eq!(
            parse_categories("next, laravel,next").unwrap(),
            [Category::Next, Category::Laravel]
        );
        assert!(parse_categories("cobol").is_err());
    }
}
