//! Interactive TUI: pick a category, browse build/dependency dirs, delete some.

use std::collections::HashSet;
use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Cell, Clear, List, ListItem, ListState, Paragraph, Row, Table, TableState,
};
use ratatui::{DefaultTerminal, Frame};

use crate::config;
use crate::scan::{self, Category, Found};

const SPINNER: [&str; 4] = ["|", "/", "-", "\\"];

/// Cursor row style. A solid colour pair rather than REVERSED, so dim and
/// coloured spans in the row do not turn into patchy backgrounds.
const HIGHLIGHT: Style = Style::new().fg(Color::Black).bg(Color::Blue);

/// How the TUI opens.
pub enum Start {
    /// Nothing configured yet: ask which folder to scan first.
    Setup,
    Ready(Vec<PathBuf>),
}

enum Mode {
    /// Choosing the default folder. `first` means there is no folder yet,
    /// so Esc quits instead of going back.
    Setup {
        first: bool,
    },
    Pick,
    Scanning(Receiver<Vec<Found>>),
    Browse,
    Confirm,
}

struct App {
    roots: Vec<PathBuf>,
    /// Categories passed with `-c`, applied once a folder is known.
    preset: Option<Vec<Category>>,
    /// Folder choices on the setup screen; a last row lets you type one.
    options: Vec<PathBuf>,
    setup: ListState,
    /// Text being typed on the setup screen, if the input is open.
    typing: Option<String>,
    /// Picker index: 0 = All, then `Category::ALL[i - 1]`.
    picker: ListState,
    /// Categories of the current scan.
    want: Vec<Category>,
    items: Vec<Found>,
    marked: Vec<bool>,
    table: TableState,
    mode: Mode,
    status: String,
    tick: usize,
}

impl App {
    fn new(start: Start, preset: Option<Vec<Category>>) -> Self {
        let mut app = Self {
            roots: vec![],
            preset,
            options: vec![],
            setup: ListState::default().with_selected(Some(0)),
            typing: None,
            picker: ListState::default().with_selected(Some(0)),
            want: vec![],
            items: vec![],
            marked: vec![],
            table: TableState::default(),
            mode: Mode::Pick,
            status: String::new(),
            tick: 0,
        };
        match start {
            Start::Setup => app.open_setup(true),
            Start::Ready(roots) => {
                app.roots = roots;
                app.after_roots();
            }
        }
        app
    }

    /// Once the folders are known: scan right away with `-c`, else pick.
    fn after_roots(&mut self) {
        match self.preset.clone() {
            Some(cats) => self.start_scan(cats),
            None => self.mode = Mode::Pick,
        }
    }

    fn open_setup(&mut self, first: bool) {
        let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        self.options = config::suggestions(&cwd);
        // Start on the folder already in use, if it is one of the choices.
        let current = self
            .roots
            .first()
            .and_then(|r| self.options.iter().position(|o| o == r));
        self.setup.select(Some(current.unwrap_or(0)));
        self.typing = None;
        self.mode = Mode::Setup { first };
    }

    /// Validate, save and switch to `path`.
    fn choose_folder(&mut self, path: &Path) {
        let Some(dir) = path.canonicalize().ok().filter(|p| p.is_dir()) else {
            self.status = format!("Not a folder: {}", scan::show(path));
            return;
        };
        self.status = match config::save(std::slice::from_ref(&dir)) {
            Ok(_) => format!("Default folder saved: {}", scan::show(&dir)),
            Err(e) => format!("Using {} for now, could not save: {e}", scan::show(&dir)),
        };
        self.roots = vec![dir];
        self.typing = None;
        self.items.clear();
        self.marked.clear();
        self.after_roots();
    }

    fn picked(&self) -> Vec<Category> {
        match self.picker.selected().unwrap_or(0) {
            0 => Category::ALL.to_vec(),
            i => vec![Category::ALL[i - 1]],
        }
    }

    fn want_label(&self) -> String {
        if self.want.len() == Category::ALL.len() {
            "All".into()
        } else {
            self.want
                .iter()
                .map(|c| c.label())
                .collect::<Vec<_>>()
                .join(", ")
        }
    }

    fn start_scan(&mut self, cats: Vec<Category>) {
        self.want = cats;
        self.status.clear();
        let (tx, rx) = mpsc::channel();
        let roots = self.roots.clone();
        let want: HashSet<Category> = self.want.iter().copied().collect();
        thread::spawn(move || {
            let _ = tx.send(scan::scan_all(&roots, &want, false));
        });
        self.table.select(None);
        self.mode = Mode::Scanning(rx);
    }

    fn set_items(&mut self, items: Vec<Found>) {
        self.marked = vec![false; items.len()];
        self.items = items;
        let sel = if self.items.is_empty() {
            None
        } else {
            // Row 0 is the "Select all" row, items start at row 1.
            Some(self.table.selected().unwrap_or(0).min(self.items.len()))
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
        let len = self.items.len().cast_signed() + 1;
        let cur = self.table.selected().unwrap_or(0).cast_signed();
        self.table
            .select(Some((cur + d).clamp(0, len - 1).cast_unsigned()));
    }

    fn toggle_current(&mut self) {
        if let Some(row) = self.table.selected() {
            let Some(i) = row.checked_sub(1) else {
                self.toggle_all();
                return;
            };
            if let Some(why) = &self.items[i].blocked {
                self.status = format!("Locked: {why}");
                return;
            }
            self.marked[i] = !self.marked[i];
            self.move_by(1);
        }
    }

    fn mark_recommended(&mut self) {
        for (m, f) in self.marked.iter_mut().zip(&self.items) {
            *m = f.recommend.is_some() && f.blocked.is_none();
        }
    }

    fn toggle_all(&mut self) {
        let unlocked = || self.items.iter().map(|f| f.blocked.is_none());
        let all = self.marked.iter().zip(unlocked()).all(|(m, u)| *m || !u);
        let next: Vec<bool> = unlocked().map(|u| u && !all).collect();
        self.marked = next;
    }

    fn delete_marked(&mut self) {
        let mut freed = 0;
        let mut errors = vec![];
        let mut keep = vec![];
        for (f, m) in self.items.drain(..).zip(self.marked.drain(..)) {
            if !m {
                keep.push(f);
                continue;
            }
            match delete_artifact(&f) {
                Ok(()) => freed += f.size,
                Err(e) => {
                    errors.push(format!("{}: {e}", scan::show(&f.path)));
                    keep.push(f);
                }
            }
        }
        self.set_items(keep);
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
            // A project that is the scan root itself shows its folder name.
            .map(|r| {
                if r.as_os_str().is_empty() {
                    p.file_name().map_or(p, Path::new)
                } else {
                    r
                }
            })
            .unwrap_or(p)
    }
}

/// Remove an artifact, refusing anything that no longer looks like one.
fn delete_artifact(f: &Found) -> io::Result<()> {
    if !scan::still_deletable(f) {
        return Err(io::Error::other("no longer safe to delete, skipped"));
    }
    fs::remove_dir_all(&f.path)
}

pub fn run(start: Start, preset: Option<Vec<Category>>) -> io::Result<()> {
    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, App::new(start, preset));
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
        // Raw mode swallows SIGINT, so handle Ctrl-C as a key everywhere.
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            return Ok(());
        }
        match app.mode {
            Mode::Setup { first } => {
                if let Some(text) = app.typing.as_mut() {
                    match key.code {
                        KeyCode::Enter => {
                            let path = config::expand(text.trim());
                            app.choose_folder(&path);
                        }
                        KeyCode::Esc => app.typing = None,
                        KeyCode::Backspace => {
                            text.pop();
                        }
                        KeyCode::Char(c) => text.push(c),
                        _ => {}
                    }
                    continue;
                }
                let typing_row = app.options.len();
                match key.code {
                    KeyCode::Char('q') => return Ok(()),
                    KeyCode::Esc if first => return Ok(()),
                    KeyCode::Esc => app.mode = Mode::Pick,
                    KeyCode::Down | KeyCode::Char('j') => {
                        let i = app.setup.selected().unwrap_or(0);
                        app.setup.select(Some((i + 1).min(typing_row)));
                    }
                    KeyCode::Up | KeyCode::Char('k') => app.setup.select_previous(),
                    KeyCode::Char('/' | '~') => {
                        app.setup.select(Some(typing_row));
                        app.typing = Some("~/".into());
                    }
                    KeyCode::Enter | KeyCode::Char(' ') => {
                        match app.setup.selected().unwrap_or(0) {
                            i if i < typing_row => {
                                let path = app.options[i].clone();
                                app.choose_folder(&path);
                            }
                            _ => app.typing = Some("~/".into()),
                        }
                    }
                    _ => {}
                }
            }
            Mode::Pick => match key.code {
                KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                KeyCode::Char('p') => app.open_setup(false),
                KeyCode::Down | KeyCode::Char('j') => app.picker.select_next(),
                KeyCode::Up | KeyCode::Char('k') => app.picker.select_previous(),
                KeyCode::Char(c) if quick_index(c).is_some() => {
                    app.picker.select(quick_index(c));
                    app.start_scan(app.picked());
                }
                KeyCode::Enter | KeyCode::Char(' ') => app.start_scan(app.picked()),
                _ => {}
            },
            Mode::Scanning(_) => {
                if matches!(key.code, KeyCode::Char('q') | KeyCode::Esc) {
                    return Ok(());
                }
            }
            Mode::Browse => match key.code {
                KeyCode::Char('q') => return Ok(()),
                KeyCode::Char('p') => app.open_setup(false),
                KeyCode::Esc | KeyCode::Char('c') => app.mode = Mode::Pick,
                KeyCode::Down | KeyCode::Char('j') => app.move_by(1),
                KeyCode::Up | KeyCode::Char('k') => app.move_by(-1),
                KeyCode::PageDown => app.move_by(10),
                KeyCode::PageUp => app.move_by(-10),
                KeyCode::Char(' ') => app.toggle_current(),
                KeyCode::Char('r') => app.mark_recommended(),
                KeyCode::Char('a') => app.toggle_all(),
                KeyCode::Char('s') => app.start_scan(app.want.clone()),
                KeyCode::Char('d') | KeyCode::Delete | KeyCode::Enter => {
                    if app.marked_size().0 > 0 {
                        app.mode = Mode::Confirm;
                    } else {
                        app.status = "Nothing marked. Press space to mark a row.".into();
                    }
                }
                _ => {}
            },
            Mode::Confirm => {
                if let KeyCode::Char('y' | 'Y') = key.code {
                    app.status = "Deleting...".into();
                    terminal.draw(|f| draw(f, &mut app))?;
                    app.delete_marked();
                } else {
                    app.status = "Cancelled".into();
                }
                app.mode = Mode::Browse;
            }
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

    let roots = app
        .roots
        .iter()
        .map(|r| scan::show(r))
        .collect::<Vec<_>>()
        .join(", ");
    let mut head = vec![Line::from(vec![
        " 神風 kamikaze ".bold().black().on_light_red(),
        format!("  {roots}").into(),
    ])];

    if let Mode::Setup { first } = app.mode {
        head.push(Line::from(if first {
            " Welcome! Which folder holds your projects? You can change it later with p."
        } else {
            " Change the default folder to scan"
        }));
        f.render_widget(Paragraph::new(head), header);
        draw_setup(f, app, body);
        let back = if first { "esc quit" } else { "esc back" };
        let keys = if app.typing.is_some() {
            " type a path  enter save  esc cancel".to_string()
        } else {
            format!(" ↑↓/jk move  enter choose  / type a path  {back}")
        };
        let foot = vec![
            Line::from(keys.dark_gray()),
            Line::from(Span::from(format!(" {}", app.status)).green()),
        ];
        f.render_widget(Paragraph::new(foot), footer);
        return;
    }

    if let Mode::Pick = app.mode {
        head.push(Line::from(" What do you want to scan?"));
        f.render_widget(Paragraph::new(head), header);
        draw_picker(f, app, body);
        let keys = " ↑↓/jk move  enter scan  1-9,0 quick pick  p change folder  q quit";
        let foot = vec![
            Line::from(keys.dark_gray()),
            Line::from(Span::from(format!(" {}", app.status)).green()),
        ];
        f.render_widget(Paragraph::new(foot), footer);
        return;
    }

    let total: u64 = app.items.iter().map(|x| x.size).sum();
    let rec: u64 = app
        .items
        .iter()
        .filter(|x| x.recommend.is_some())
        .map(|x| x.size)
        .sum();
    let (n, sel) = app.marked_size();
    head.push(Line::from(vec![
        format!(" [{}] ", app.want_label()).cyan().bold(),
        format!("{} dirs, {} total", app.items.len(), scan::human(total)).into(),
        format!("   recommended: {}", scan::human(rec)).yellow(),
        format!("   marked: {n} ({})", scan::human(sel))
            .light_red()
            .bold(),
    ]));
    f.render_widget(Paragraph::new(head), header);

    if let Mode::Scanning(_) = app.mode {
        let msg = format!(
            " {} scanning {} for {} ...",
            SPINNER[app.tick % SPINNER.len()],
            roots,
            app.want_label()
        );
        f.render_widget(Paragraph::new(msg).block(Block::bordered()), body);
    } else if app.items.is_empty() {
        f.render_widget(
            Paragraph::new(" Nothing found. Press c to pick another category.")
                .block(Block::bordered()),
            body,
        );
    } else {
        draw_table(f, app, body);
    }

    let keys = " ↑↓ move  space mark  r recommended  a all/none  d delete  s rescan  c category  p folder  q quit";
    let foot = vec![
        Line::from(keys.dark_gray()),
        Line::from(Span::from(format!(" {}", app.status)).green()),
    ];
    f.render_widget(Paragraph::new(foot), footer);

    if let Mode::Confirm = app.mode {
        let (n, size) = app.marked_size();
        let area = f
            .area()
            .centered(Constraint::Length(60), Constraint::Length(5));
        f.render_widget(Clear, area);
        let text = vec![
            Line::from(format!("Delete {n} dir(s), freeing {}?", scan::human(size))).bold(),
            Line::from("cargo build / npm install / composer install recreate them."),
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

fn draw_setup(f: &mut Frame, app: &mut App, area: ratatui::layout::Rect) {
    let home = scan::home();
    let tilde = |p: &Path| match home.as_deref().and_then(|h| p.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Some(rest) => format!("~/{}", scan::show(rest)),
        None => scan::show(p),
    };
    let mut items: Vec<ListItem> = app
        .options
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let hint = if i == 0 { "current folder" } else { "" };
            let used = if app.roots.first() == Some(p) {
                "in use"
            } else {
                ""
            };
            ListItem::new(Line::from(vec![
                format!(" {:<44}", tilde(p)).bold(),
                [hint, used].join(" ").trim().to_string().dark_gray(),
            ]))
        })
        .collect();
    let typed = match &app.typing {
        Some(t) => Line::from(vec![" ".into(), t.clone().into(), "█".into()]),
        None => Line::from(" Type a path...".italic()),
    };
    items.push(ListItem::new(typed));
    #[allow(clippy::cast_possible_truncation)]
    let height = (items.len() as u16 + 2).min(area.height);
    let list = List::new(items)
        .block(Block::bordered().title(" Folder to scan "))
        .highlight_style(HIGHLIGHT)
        .highlight_symbol("> ");
    let area = area.centered(Constraint::Length(76), Constraint::Length(height));
    f.render_stateful_widget(list, area, &mut app.setup);
}

/// Picker row for a quick key: `1` is All, `2`-`9` the next eight rows and
/// `0` the tenth. Rows past the tenth have no key.
fn quick_index(c: char) -> Option<usize> {
    let i = match c {
        '1'..='9' => c as usize - '1' as usize,
        '0' => 9,
        _ => return None,
    };
    (i <= Category::ALL.len()).then_some(i)
}

/// The key shown beside picker row `i`, blank past the tenth row.
fn quick_key(i: usize) -> String {
    match i {
        0..=8 => (i + 1).to_string(),
        9 => "0".into(),
        _ => " ".into(),
    }
}

fn draw_picker(f: &mut Frame, app: &mut App, area: ratatui::layout::Rect) {
    let mut items = vec![ListItem::new(Line::from(vec![
        format!(" {}  ", quick_key(0)).dark_gray(),
        format!("{:<10}", "All").bold(),
        "every category below".dark_gray(),
    ]))];
    items.extend(Category::ALL.iter().enumerate().map(|(i, c)| {
        ListItem::new(Line::from(vec![
            format!(" {}  ", quick_key(i + 1)).dark_gray(),
            format!("{:<10}", c.label()).bold(),
            c.describe().dark_gray(),
        ]))
    }));
    let list = List::new(items)
        .block(Block::bordered().title(" Category "))
        .highlight_style(HIGHLIGHT)
        .highlight_symbol("> ");
    let area = area.centered(
        Constraint::Length(76),
        Constraint::Length(Category::ALL.len() as u16 + 3),
    );
    f.render_stateful_widget(list, area, &mut app.picker);
}

fn draw_table(f: &mut Frame, app: &mut App, area: ratatui::layout::Rect) {
    let deletable = app.items.iter().filter(|f| f.blocked.is_none());
    let (all_n, all_size) = deletable.fold((0, 0), |(n, s), f| (n + 1, s + f.size));
    let all_marked = all_n > 0
        && app
            .items
            .iter()
            .zip(&app.marked)
            .all(|(f, m)| *m || f.blocked.is_some());
    let select_all = Row::new(vec![
        Cell::from(if all_marked { "[x]" } else { "[ ]" }),
        Cell::from(Line::from(scan::human(all_size)).right_aligned()),
        Cell::from(""),
        Cell::from("Select all"),
        Cell::from(""),
        Cell::from(format!("{all_n} dirs")),
        Cell::from(""),
    ])
    .style(Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD));
    let rows: Vec<Row> = std::iter::once(select_all)
        .chain(app.items.iter().zip(&app.marked).map(|(it, m)| {
            let locked = it.blocked.is_some();
            let mark = if locked {
                " - "
            } else if *m {
                "[x]"
            } else {
                "[ ]"
            };
            let note = if let Some(why) = &it.blocked {
                Line::from(vec!["(locked) ".red().bold(), why.clone().dark_gray()])
            } else if let Some(r) = &it.recommend {
                Line::from(vec!["(recommend) ".yellow().bold(), r.clone().dark_gray()])
            } else {
                Line::from("")
            };
            let row = Row::new(vec![
                Cell::from(mark),
                Cell::from(Line::from(scan::human(it.size)).right_aligned()),
                Cell::from(it.category.label()),
                Cell::from(it.kind),
                Cell::from(scan::age(it.last_used)),
                Cell::from(scan::show(app.relative(&it.project))),
                Cell::from(note),
            ]);
            if locked {
                row.style(Style::new().fg(Color::DarkGray))
            } else if *m {
                row.style(Style::new().fg(Color::LightRed))
            } else {
                row
            }
        }))
        .collect();
    let table = Table::new(
        rows,
        [
            Constraint::Length(3),
            Constraint::Length(9),
            Constraint::Length(8),
            Constraint::Length(12),
            Constraint::Length(9),
            Constraint::Fill(1),
            Constraint::Max(54),
        ],
    )
    .header(
        Row::new([
            "",
            "     SIZE",
            "TYPE",
            "DIR",
            "LAST USE",
            "PROJECT",
            "NOTE",
        ])
        .style(Style::new().add_modifier(Modifier::BOLD | Modifier::UNDERLINED)),
    )
    .row_highlight_style(HIGHLIGHT)
    .block(Block::bordered());
    f.render_stateful_widget(table, area, &mut app.table);
}
