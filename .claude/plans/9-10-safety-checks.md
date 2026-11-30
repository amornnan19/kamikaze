# Plan: fix #9 and #10, two safety checks in `src/scan.rs`

**สรุปภาษาไทย:** แก้บั๊ก safety สองตัว แยก commit ละตัว แก้ใน `src/scan.rs` และ README เท่านั้น ไม่เพิ่ม dependency และไม่มี `unwrap` นอก test (ตามแนว skill `rust`)
- **#9:** ตอนนี้ถ้า git error จะถือว่าไม่มีไฟล์ถูก track แก้ให้คืนผลเป็น enum สามสถานะ ถ้า git ตอบไม่ได้ให้ lock
- **#10:** ตอนนี้โฟลเดอร์ชื่ออะไรก็ได้ที่มี marker ตัวเดียวจะนับเป็น Cargo target แก้ให้ต้องมี marker ครบสองตัว และ `CACHEDIR.TAG` ต้องเป็น signature จริงของ cargo
- Test เดิมที่ใช้ `.git` เป็นโฟลเดอร์ว่าง ต้องเปลี่ยนไปใช้ `git init` จริง ไม่อย่างนั้นจะโดน lock หลังแก้ #9
- ทำบน branch `fix/9-10-safety-checks` และไม่ commit จนกว่าผู้ใช้จะสั่ง

Save this plan to `.claude/plans/9-10-safety-checks.md` in the repo before delegating.

## Context

kamikaze promises that everything it lets you delete comes back exactly on the next build or install. When that cannot be proven, the dir is locked. A verification run on 2026-11-30 found two places where that promise does not hold:

- **#9 (https://github.com/amornnan19/kamikaze/issues/9):** `git_tracks()` returns `false` when `git` fails. Example: a worktree whose `.git` file points at a pruned gitdir. A `target/` holding a tracked file then becomes `(recommend)` and deletable. Reproduced 3/3.
- **#10 (https://github.com/amornnan19/kamikaze/issues/10):** `is_cargo_target()` accepts a dir of any name that has `.rustc_info.json` alone, or a `CACHEDIR.TAG` containing the substring "cargo". With `proj/Cargo.toml` next to it, `proj/notes/{todo.md,.rustc_info.json}` is listed as a deletable Rust target.

## Project contracts touched (AGENTS.md)

- Safety rules (never weaken): "when unsure, lock"; new checks go in `safety()` so that scan time and delete time (`still_deletable()`) both see them; every new safety rule gets a test in `src/scan.rs` that proves it locks.
- "New or changed safety rule" → update the README "Safe by default" list, plus a test.
- Conventions: std plus `ratatui` only (no `thiserror`, `anyhow` or other new crates); code and comments in English; one concern per commit.
- No TUI layout change, so `make screenshots` is not needed.

## Step 0: branch

`git switch -c fix/9-10-safety-checks` (the repo is on `main`, working tree clean). **Do not commit.** Leave both changes uncommitted; the main session commits them as two commits once the user asks.

## Step 1: #9, git errors lock instead of unlock

### `src/scan.rs`

Replace `fn git_tracks(project: &Path, path: &Path) -> bool` with a three-state result:

```rust
/// What git says about the files under an artifact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GitState {
    /// Not inside a git repository.
    NoRepo,
    /// Inside a repository and git confirms nothing under the path is tracked.
    Untracked,
    /// Git reports tracked files under the path.
    Tracked,
    /// Inside a repository, but git could not answer (failed to run, or
    /// exited non-zero, e.g. a worktree whose gitdir was pruned).
    Unknown,
}

fn git_state(project: &Path, path: &Path) -> GitState
```

- Detect the repo exactly as now: `project.ancestors().any(|d| d.join(".git").exists())`. If false, return `NoRepo`.
- Run the same command as now: `git -C <project> ls-files -z -- <path>`, stderr to null.
- `Err(_)` from `.output()` (git missing or failed to spawn) → `Unknown`.
- `!status.success()` → `Unknown`.
- success with non-empty stdout → `Tracked`; success with empty stdout → `Untracked`.
- Write it as a `match` on the output. No `unwrap` or `expect`.

In `safety()`, replace the `if git_tracks(...)` block with:

```rust
match git_state(project, path) {
    GitState::Tracked => return Some("contains files tracked by git".into()),
    GitState::Unknown => return Some("git could not read this repo, cannot prove nothing is tracked".into()),
    GitState::NoRepo | GitState::Untracked => {}
}
None
```

Keep the order of checks in `safety()` unchanged: the manifest/lockfile reasons first, then the in-use window, then git.

**Decisions already taken:**
- If `git` is not installed and the dir is inside a repo, everything there is locked. This is accepted under "when unsure, lock". Rejected: falling back to "untracked".
- Keep repo detection on `.git` `.exists()`, which covers both a dir and a worktree's `.git` file. Rejected: running `git rev-parse` for detection. It costs an extra process per artifact and gives no new safety.
- Reason string, verbatim: `git could not read this repo, cannot prove nothing is tracked`.

### Tests in `src/scan.rs`

1. **Fix the fixtures that use a fake `.git` dir.** `classifies_js_and_laravel_projects` and `blocks_what_cannot_be_restored_exactly` call `mk(".git")`, which makes an empty dir. `git` exits 128 on it, so with this change every artifact there would lock, and the first test asserts `all(still_deletable)`.
   - Add one test helper, `fn git_init(dir: &Path)`. It runs `git -C <dir> init -q` and asserts success, matching the closure style already in `git_tracked_artifacts_are_locked`.
   - Use the helper in place of `mk(".git")` in both tests.
   - Make `git_tracked_artifacts_are_locked` use the helper for its `init` too. Keep its local `git` closure for `add`.
   - `stray_lockfile_without_manifest_does_not_count` only calls `find_up`, so its `.git` dir stays as it is.
2. **New test `git_error_in_a_repo_locks`:**
   - Under `tmp("giterr")`, create `proj/Cargo.toml` (empty), `proj/target/debug/x` and `proj/.git` as a **file** containing `gitdir: /nonexistent/kamikaze-test\n`.
   - Assert that `safety(Category::Rust, "target", &proj, &proj.join("target"))` is `Some` and contains `"git could not read"`.
   - Also run `scan_all` on the root, find the entry ending in `proj/target`, and assert that `blocked` is `Some` and `still_deletable` is false.
   - Clean up with `fs::remove_dir_all(root)`.
3. Do not touch any real folder. Every fixture stays under `env::temp_dir()` through the existing `tmp()` helper.

### README "Safe by default" list

Add this bullet after "a folder containing files tracked by git":

```
- a folder inside a git repo that git cannot read (for example a worktree
  whose main checkout was moved or pruned), since kamikaze cannot prove
  nothing in it is tracked
```

## Step 2: #10, a dir must prove it is a Cargo target

### `src/scan.rs`

Rewrite `is_cargo_target`:

```rust
/// First line cargo writes to `CACHEDIR.TAG` (see https://bford.info/cachedir/).
const CACHEDIR_SIGNATURE: &str = "Signature: 8a477f597d28d172789f06886806bc55";

/// Is `dir` a Cargo target directory? A dir named `target` next to a
/// `Cargo.toml` with a `debug/` or `release/` build counts. A dir with any
/// other name (a custom or shared target-dir) must carry both of cargo's
/// markers: `.rustc_info.json` and a `CACHEDIR.TAG` with cargo's signature.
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
```

**Decisions already taken:**
- The rule for a dir named `target` stays exactly as it is now (name + `Cargo.toml` + `debug/` or `release/`).
- Both markers are required for any name. Rejected: still accepting one marker for a dir named `target`. The name-based branch already covers a real `target/`.
- The signature check is `starts_with`, because the CACHEDIR spec requires the signature at the start of the file. Rejected: `contains("cargo")`.
- `still_deletable()` calls the same function, so delete time follows automatically. Make no change there.
- The misleading `no Cargo.toml` reason for a shared target dir is out of scope.

### Tests in `src/scan.rs`

1. **`finds_rust_targets_and_blocks_orphans`:** fixture `b/target` currently has only `.rustc_info.json`, which no longer counts. Also write `b/target/CACHEDIR.TAG` with `"Signature: 8a477f597d28d172789f06886806bc55\n# This file is a cache directory tag created by cargo.\n"`. The existing assertions (found, locked, not `still_deletable`) stay unchanged.
2. **New test `one_cargo_marker_is_not_a_target`:** under `tmp("marker")`, with `proj/Cargo.toml` (empty):
   - `proj/notes/todo.md` plus `proj/notes/.rustc_info.json` (`{}`)
   - `proj/docs/a.md` plus `proj/docs/CACHEDIR.TAG` containing `this mentions cargo but has no signature`
   - `proj/build/` holding both real markers (the signature tag above plus `.rustc_info.json`) and `proj/build/debug/`

   Run `scan_all(&[root], &all(), false)` and assert that `rel(...)` equals exactly `[("proj/build".into(), "Rust")]`. Assert that `is_cargo_target` is false for `notes` and `docs` and true for `build`.
3. Add a helper `fn cargo_tag(dir: &Path)` that writes the signature tag, and use it in both tests.

### README

Add this sentence after the "Safe by default" list, before "Each check runs again…":

```
A folder only counts as a Rust build output when it is a `target/` next to a
`Cargo.toml`, or carries both of cargo's own markers (`CACHEDIR.TAG` and
`.rustc_info.json`).
```

## Out of scope

- The misleading lock reason for shared target dirs.
- The `(worktree)` label.
- Reading `build.target-dir`.
- `--help` text, the TUI, and screenshots.
- New dependencies, clippy config changes, and any refactor outside these two functions and the named tests.

## Done when

All of these hold, with the raw output reported:

1. `make lint` passes (clippy `-D warnings` and `rustfmt --check`).
2. `make test` passes with the new tests listed by name.
3. `cargo test` has been run 3 times, all green. The tests spawn `git`, so report 3/3.
4. A manual check with the built binary, in a throwaway dir under `$TMPDIR` only, deleted afterwards:
   - the #10 fixture (`proj/notes` with a lone `.rustc_info.json`): `kamikaze --list` no longer lists `notes`.
   - the #9 fixture (a `.git` file pointing at a missing gitdir, plus `Cargo.toml` and `target/debug`): `kamikaze --list` shows `(locked: git could not read this repo, ...)`.
5. `git diff --stat` touches only `src/scan.rs` and `README.md`, plus the plan file. Nothing is committed.
6. The report lists every place where the implementation departed from this plan.
