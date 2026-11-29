//! Interactive TUI: browse Cargo target dirs, pick some, delete them.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Cell, Clear, Paragraph, Row, Table, TableState};
use ratatui::{DefaultTerminal, Frame};

use crate::scan::{self, Found, Kind};

const SPINNER: [&str; 4] = ["|", "/", "-", "\\"];

enum Mode {
    Scanning(Receiver<Vec<Found>>),
    Browse,
    Confirm,
}

struct App {
    roots: Vec<PathBuf>,
    items: Vec<Found>,
    marked: Vec<bool>,
    table: TableState,
    mode: Mode,
    status: String,
    tick: usize,
}

impl App {
    fn new(roots: Vec<PathBuf>) -> Self {
        let mut app = Self {
            roots,
            items: vec![],
            marked: vec![],
            table: TableState::default(),
            mode: Mode::Browse,
            status: String::new(),
            tick: 0,
        };
        app.rescan();
        app
    }

    fn rescan(&mut self) {
        let (tx, rx) = mpsc::channel();
        let roots = self.roots.clone();
        thread::spawn(move || {
            let found: Vec<Found> = scan::scan_all(&roots, false)
                .into_iter()
                .filter(|f| f.kind == Kind::Target)
                .collect();
            let _ = tx.send(found);
        });
        self.mode = Mode::Scanning(rx);
    }

    fn set_items(&mut self, items: Vec<Found>) {
        self.marked = vec![false; items.len()];
        self.items = items;
        let sel = if self.items.is_empty() {
            None
        } else {
            Some(self.table.selected().unwrap_or(0).min(self.items.len() - 1))
        };
        self.table.select(sel);
    }

    fn marked_size(&self) -> (usize, u64) {
        self.items
            .iter()
            .zip(&self.marked)
            .filter(|(_, m)| **m)
            .fold((0, 0), |(n, s), (f, _)| (n + 1, s + f.size))
    }

    fn move_by(&mut self, d: isize) {
        if self.items.is_empty() {
            return;
        }
        let len = self.items.len().cast_signed();
        let cur = self.table.selected().unwrap_or(0).cast_signed();
        self.table
            .select(Some((cur + d).clamp(0, len - 1).cast_unsigned()));
    }

    fn toggle_current(&mut self) {
        if let Some(i) = self.table.selected() {
            self.marked[i] = !self.marked[i];
            self.move_by(1);
        }
    }

    fn mark_recommended(&mut self) {
        for (m, f) in self.marked.iter_mut().zip(&self.items) {
            *m = f.recommend.is_some();
        }
    }

    fn toggle_all(&mut self) {
        let all = self.marked.iter().all(|m| *m);
        self.marked.iter_mut().for_each(|m| *m = !all);
    }

    fn delete_marked(&mut self) {
        let mut freed = 0;
        let mut errors = vec![];
        let mut keep_items = vec![];
        for (f, m) in self.items.drain(..).zip(self.marked.drain(..)) {
            if !m {
                keep_items.push(f);
                continue;
            }
            match delete_target(&f.path) {
                Ok(()) => freed += f.size,
                Err(e) => {
                    errors.push(format!("{}: {e}", f.path.display()));
                    keep_items.push(f);
                }
            }
        }
        self.set_items(keep_items);
        self.status = if errors.is_empty() {
            format!("Freed {}", scan::human(freed))
        } else {
            format!(
                "Freed {}, {} failed: {}",
                scan::human(freed),
                errors.len(),
                errors.join("; ")
            )
        };
    }

    fn relative<'a>(&self, p: &'a Path) -> &'a Path {
        self.roots
            .iter()
            .find_map(|r| p.strip_prefix(r).ok())
            .unwrap_or(p)
    }
}

/// Remove a target dir, refusing anything that no longer looks like one.
fn delete_target(path: &Path) -> io::Result<()> {
    if !scan::is_cargo_target(path) {
        return Err(io::Error::other("not a Cargo target dir any more, skipped"));
    }
    fs::remove_dir_all(path)
}

pub fn run(roots: Vec<PathBuf>) -> io::Result<()> {
    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, App::new(roots));
    ratatui::restore();
    result
}

fn event_loop(terminal: &mut DefaultTerminal, mut app: App) -> io::Result<()> {
    loop {
        if let Mode::Scanning(rx) = &app.mode
            && let Ok(items) = rx.try_recv()
        {
            app.set_items(items);
            app.mode = Mode::Browse;
        }
        app.tick = app.tick.wrapping_add(1);
        terminal.draw(|f| draw(f, &mut app))?;

        if !event::poll(Duration::from_millis(120))? {
            continue;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        match app.mode {
            Mode::Scanning(_) => {
                if matches!(key.code, KeyCode::Char('q') | KeyCode::Esc) {
                    return Ok(());
                }
            }
            Mode::Browse => match key.code {
                KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                KeyCode::Down | KeyCode::Char('j') => app.move_by(1),
                KeyCode::Up | KeyCode::Char('k') => app.move_by(-1),
                KeyCode::PageDown => app.move_by(10),
                KeyCode::PageUp => app.move_by(-10),
                KeyCode::Char(' ') => app.toggle_current(),
                KeyCode::Char('r') => app.mark_recommended(),
                KeyCode::Char('a') => app.toggle_all(),
                KeyCode::Char('s') => {
                    app.status.clear();
                    app.rescan();
                }
                KeyCode::Char('d') | KeyCode::Delete | KeyCode::Enter => {
                    if app.marked_size().0 > 0 {
                        app.mode = Mode::Confirm;
                    } else {
                        app.status = "Nothing marked. Press space to mark a row.".into();
                    }
                }
                _ => {}
            },
            Mode::Confirm => match key.code {
                KeyCode::Char('y' | 'Y') => {
                    app.status = "Deleting...".into();
                    terminal.draw(|f| draw(f, &mut app))?;
                    app.delete_marked();
                    app.mode = Mode::Browse;
                }
                _ => {
                    app.status = "Cancelled".into();
                    app.mode = Mode::Browse;
                }
            },
        }
    }
}

fn draw(f: &mut Frame, app: &mut App) {
    let [header, body, footer] = Layout::vertical([
        Constraint::Length(3),
        Constraint::Min(3),
        Constraint::Length(2),
    ])
    .areas(f.area());

    let total: u64 = app.items.iter().map(|x| x.size).sum();
    let rec: u64 = app
        .items
        .iter()
        .filter(|x| x.recommend.is_some())
        .map(|x| x.size)
        .sum();
    let (n, sel) = app.marked_size();
    let roots = app
        .roots
        .iter()
        .map(|r| r.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let head = vec![
        Line::from(vec![
            " rust-cleaner ".bold().black().on_light_red(),
            format!("  {roots}").into(),
        ]),
        Line::from(vec![
            format!(" {} targets, {} total", app.items.len(), scan::human(total)).into(),
            format!("   recommended: {}", scan::human(rec)).yellow(),
            format!("   marked: {n} ({})", scan::human(sel))
                .light_red()
                .bold(),
        ]),
    ];
    f.render_widget(Paragraph::new(head), header);

    if let Mode::Scanning(_) = app.mode {
        let msg = format!(
            " {} scanning {roots} ...",
            SPINNER[app.tick % SPINNER.len()]
        );
        f.render_widget(Paragraph::new(msg).block(Block::bordered()), body);
    } else if app.items.is_empty() {
        f.render_widget(
            Paragraph::new(" No Rust target dirs found.").block(Block::bordered()),
            body,
        );
    } else {
        let rows: Vec<Row> = app
            .items
            .iter()
            .zip(&app.marked)
            .map(|(it, m)| {
                let mark = if *m { "[x]" } else { "[ ]" };
                let note = it.recommend.as_ref().map_or_else(
                    || Line::from(""),
                    |r| Line::from(vec!["(recommend) ".yellow().bold(), r.clone().dark_gray()]),
                );
                let row = Row::new(vec![
                    Cell::from(mark),
                    Cell::from(Line::from(scan::human(it.size)).right_aligned()),
                    Cell::from(scan::age(it.last_used)),
                    Cell::from(app.relative(it.project()).display().to_string()),
                    Cell::from(note),
                ]);
                if *m {
                    row.style(Style::new().fg(Color::LightRed))
                } else {
                    row
                }
            })
            .collect();
        let table = Table::new(
            rows,
            [
                Constraint::Length(3),
                Constraint::Length(9),
                Constraint::Length(10),
                Constraint::Fill(1),
                Constraint::Length(40),
            ],
        )
        .header(
            Row::new(["", "     SIZE", "LAST BUILD", "PROJECT", "NOTE"])
                .style(Style::new().add_modifier(Modifier::BOLD | Modifier::UNDERLINED)),
        )
        .row_highlight_style(Style::new().add_modifier(Modifier::REVERSED))
        .block(Block::bordered());
        f.render_stateful_widget(table, body, &mut app.table);
    }

    let keys =
        " ↑↓/jk move  space mark  r mark recommended  a all/none  d delete  s rescan  q quit";
    let foot = vec![
        Line::from(keys.dark_gray()),
        Line::from(Span::from(format!(" {}", app.status)).green()),
    ];
    f.render_widget(Paragraph::new(foot), footer);

    if let Mode::Confirm = app.mode {
        let (n, size) = app.marked_size();
        let area = f
            .area()
            .centered(Constraint::Length(58), Constraint::Length(5));
        f.render_widget(Clear, area);
        let text = vec![
            Line::from(format!(
                "Delete {n} target dir(s), freeing {}?",
                scan::human(size)
            ))
            .bold(),
            Line::from("They are build caches: `cargo build` recreates them."),
            Line::from(vec![
                "y".light_red().bold(),
                " delete    any other key cancels".into(),
            ]),
        ];
        f.render_widget(
            Paragraph::new(text).block(Block::bordered().title(" Confirm ").red()),
            area,
        );
    }
}
