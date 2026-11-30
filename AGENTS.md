# AGENTS.md

Rules for anyone, human or agent, changing kamikaze. Read before editing.

## What this is

kamikaze is a Rust TUI (ratatui) that finds build outputs and dependency
folders (Rust, Node.js, Next.js, NestJS, Laravel) and deletes the ones the user
picks. Its promise: **everything it lets you delete is restored exactly by the
next build or install.** Anything else is shown as `(locked)`.

| File | Owns |
|---|---|
| `src/scan.rs` | categories, project detection, artifact list, size, safety checks (`safety`, `still_deletable`) |
| `src/lockfile.rs` | std-only JSON reader and npm/pnpm lockfile spec comparison used by the stale-lockfile rule |
| `src/tui.rs` | screens: folder setup, category picker, results table, confirm |
| `src/config.rs` | default folders: `KAMIKAZE_PATH`, `~/.config/kamikaze/paths`, first-run suggestions |
| `src/update.rs` | `--update`, `--version` (commit embedded by `build.rs`) |
| `src/main.rs` | CLI flags, `--help` text, `--list` report |
| `scripts/screenshots.sh` | regenerates the README images (`make screenshots`) |
| `site/` | landing page (static HTML/CSS/JS, nginx image for Coolify) |

## Safety rules (never weaken)

- A folder may only be deletable if the next build/install recreates it
  exactly. If that cannot be proven, return a reason from `safety()` so it is
  locked. When unsure, lock.
- `still_deletable()` re-runs every check right before deleting. New checks go
  in `safety()` so both scan time and delete time see them.
- Never follow symlinks. Never delete global caches from the TUI (they are
  view only in `--list --global`).
- Every new safety rule gets a test in `src/scan.rs` that proves it locks.
- Any walk below a project (a grouped row such as `__pycache__`) must honour
  the same boundaries as `scan()`: `always_skip`, `~/Library` under home, cargo
  targets, nested repos and other categories' artifacts. It asks git about each
  part from the part's own dir, not from the project.

## When you change something, update these too

| Change | Also update |
|---|---|
| New category or artifact | `Category::ALL`, `label`, `describe`, `parse` and `artifacts()` in `src/scan.rs`; README category table; `--help` category list in `src/main.rs`; picker quick keys (`1-6`) in `src/tui.rs` and its footer; the demo tree in `scripts/screenshots.sh`; then `make screenshots` |
| New or changed safety rule | README "Safe by default" list; a test in `src/scan.rs` |
| New key in the TUI | the footer hint in `draw()`; README key table; `make screenshots` if a footer is visible in the images |
| New or changed CLI flag | `usage()` in `src/main.rs`; README "Use" section |
| Anything visible in the TUI (layout, colours, text, columns) | `make screenshots` and commit both `assets/*.png` |
| Default folder / config behaviour | `src/config.rs` tests; README "Use" section; `--help` "Where to scan" |
| Install or update flow | README "Install" section; `src/update.rs` |
| New or changed category, safety rule, key or CLI flag | the matching text in `site/index.html` |
| Rename | `Cargo.toml`, `Makefile`, `update::REPO`, TUI title, README, this file |

The README images must always show the current UI. If a screenshot would look
different after your change, regenerate it in the same commit.

## Check before committing

```bash
make lint     # clippy -D warnings and rustfmt --check
make test
```

For a TUI change, also drive the real binary in tmux and look at the screen
(see `scripts/screenshots.sh` for how): unit tests do not cover rendering.
Run anything timing-dependent three times. Test deletes only on fake projects
under a temp folder, never on real ones.

## Conventions

- Rust 2024, std plus `ratatui` only. Ask before adding a dependency.
- Commits follow Conventional Commits (`feat:`, `fix:`, `docs:`, ...), one
  concern per commit.
- Code, comments, commits and docs in English.
- Open ideas live in GitHub issues; check them before starting new work.
