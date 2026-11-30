# Plan #17: clean Python `__pycache__` dirs as one row per project

**สรุปภาษาไทย:**
- เพิ่มแถว `__pycache__` หนึ่งแถวต่อ Python project ลบโฟลเดอร์ `__pycache__` ทุกอันใน project พร้อมกัน
- **โครงสร้างใหม่:** `Found` มี field `parts` เป็นรายการโฟลเดอร์ที่จะถูกลบจริง แถวปกติมีแค่ตัวเองตัวเดียว แถว `__pycache__` มีหลายตัว และจะไม่มีวันลบโฟลเดอร์ project
- **โค้ดลบ:** ย้ายจาก `tui.rs` มาอยู่ใน `scan.rs` เป็น `scan::delete()` จะได้เขียน test ได้
- **กฎ safety:** โฟลเดอร์ `__pycache__` ต้องมีแต่ไฟล์ `.pyc` หรือ `.pyo` ไม่ใช่ symlink ไม่อยู่ใน venv และผ่านเช็คเดิมทั้งหมด (in-use, git, repo ข้างใน) ทีละโฟลเดอร์ ถ้ามีโฟลเดอร์ไหนไม่ผ่าน lock ทั้งแถว
- ทำบน branch `feat/17-pycache` แยกเป็น 2 commit

Save to `.claude/plans/17-pycache.md` in the repo before delegating.

## Context

Issue #17 was deferred from #1. Python writes a `__pycache__/` into every package dir, so listing each one would flood the table. One row per project needs a row that deletes many dirs. Today `Found` holds one `path`, and the TUI's private `delete_artifact` (src/tui.rs:270-277) removes exactly that path.

Contracts (AGENTS.md):
- every deletable dir is restored exactly by the next run (Python regenerates `.pyc` on import); when unsure, lock
- checks live where scan time and delete time both see them (`still_deletable`)
- never follow symlinks
- a new rule gets a locking test and a README "Safe by default" line
- a new artifact updates `describe`, the README table and the screenshots demo tree, then `make screenshots`
- std plus ratatui only; no unwrap or expect outside tests

## Commit 1: `refactor: move delete into scan and let a row hold several dirs` (behaviour unchanged)

- `Found` gains `pub parts: Vec<PathBuf>`, the dirs a delete removes. Doc comment: `Dirs a delete removes. Equal to [path] for every row except a grouped one (__pycache__), whose path is only its project for display.`
- Both constructors (`push` and `global_caches`) set `parts: vec![path.clone()]`.
- Move `delete_artifact` from src/tui.rs into src/scan.rs as:

```rust
/// Delete an artifact after re-running every check. Removes only `f.parts`.
pub fn delete(f: &Found) -> io::Result<()>
```

  It returns `io::Error::other("no longer safe to delete, skipped")` when `!still_deletable(f)`. Otherwise it runs `fs::remove_dir_all` on each part in order and returns the first error.
- `tui.rs` `delete_marked` calls `scan::delete(&f)`. Remove the old function.
- Add test `delete_removes_only_the_artifact`. In a Node fixture, `delete()` removes `node_modules`, while `package.json` and `src/` stay. A locked row returns `Err` and removes nothing.
- All existing tests must pass unchanged.

## Commit 2: `feat: clean Python __pycache__ dirs as one row per project` (Closes #17)

### Scan (src/scan.rs)
- `always_skip` also skips `__pycache__`, so the general walk never descends into it.
- Add `fn pycache_dirs(project: &Path) -> Vec<PathBuf>`:
  - Use an iterative walk from `project` that never follows symlinks.
  - Collect every real dir named `__pycache__`. Do not descend into it.
  - Do not descend into:
    - `.git` and `node_modules`
    - any dir containing `pyvenv.cfg` (a venv, whatever its name)
    - the first component of every Python artifact (`.venv`, `venv`, `.tox`, `.nox` and the caches)
    - any subdir that is itself a Python project (`project_categories(sub)` contains Python), because that subdir gets its own row
  - Sort the result for stable output.
- In `scan()`, when a dir is a Python project and Python is wanted, call `pycache_dirs(&dir)`. If the list is non-empty, push one row:
  - `kind` is `"__pycache__"`, `path` is `dir`, `project` is `dir`, and `parts` is the list.
  - `size` is the sum of `reclaimable_size` over the parts.
  - `last_used` is the max `last_activity` over the parts.
  - `blocked` is `pycache_reason(&dir, &parts)`.
  - `recommend` follows the same rule as every other row.
- Generalize `push` with an optional `parts` argument, or add a sibling `push_group`. The implementer picks whichever keeps `push` simpler, and reports the choice.

### Safety
- Add `fn pycache_reason(project: &Path, parts: &[PathBuf]) -> Option<String>`. It returns the first reason found across parts:
  1. **Shape.** The part is a real dir (not a symlink) named `__pycache__`, inside `project`, and has no ancestor between `project` and itself that is a symlink, `.git`, `node_modules`, or holds `pyvenv.cfg`. Otherwise the reason is `not a plain __pycache__ dir`.
  2. **Contents.** The part holds only regular files ending in `.pyc` or `.pyo`. No subdirs, symlinks or other files. Otherwise the reason is `holds files other than .pyc, a run would not recreate them`.
  3. **General checks.** `safety(Category::Python, "__pycache__", project, part)` runs the in-use window, git tracking, a repo inside, and unreadable parts. The arm for this kind adds no manifest rule.
- `still_deletable`: for kind `"__pycache__"`, require `f.category == Python`, `project_categories(&f.project)` contains Python, `f.parts` non-empty, `f.blocked.is_none()` and `pycache_reason(&f.project, &f.parts).is_none()`. Do not run the single-path shape check on `f.path`, which is the project.
- `delete()` never removes `f.path` for this kind. This holds by construction, because only `parts` are removed. Add an assertion in the test that the project dir and its `.py` files still exist after a delete.

### Display
- `--list` (src/main.rs): for a row whose `parts` differ from `[path]`, print the path as `<project>/**/__pycache__ (N dirs)`.
- TUI: the DIR column shows the kind `__pycache__` and PROJECT the project, which is already the behaviour. A delete error message uses `f.path`, which is fine.
- `Category::Python.describe()` becomes `.venv/, venv/, tool caches, __pycache__`.

### Docs and screenshots
- README category table, Python row: add `__pycache__/ (one row per project)`.
- README "Safe by default", new bullet: `- a Python __pycache__ that holds anything besides .pyc files`.
- `scripts/screenshots.sh`: give the `notebook` demo project three small `__pycache__` dirs with `.pyc` files, backdated like the rest. Run `make screenshots`, check that `results.png` still fits (raise ROWS if needed), and commit the assets.

### Tests (src/scan.rs)
- `finds_pycache_as_one_row_per_project`:
  - A project with `pyproject.toml`, `pkg/a/__pycache__/x.pyc`, `pkg/b/__pycache__/y.pyc`, `tests/__pycache__/z.pyc`, `.venv/lib/__pycache__/v.pyc` (with `.venv/pyvenv.cfg`) and `sub/pyproject.toml` + `sub/__pycache__/s.pyc`.
  - Expect:
    - the root row has 3 parts (not `.venv`'s, not `sub`'s)
    - `sub` gets its own row with 1 part
    - the size is the sum of the parts
    - `still_deletable` holds
- `pycache_with_other_files_locks`: a `.py` inside one `__pycache__` locks the row with `holds files other than .pyc`.
- `pycache_symlink_is_not_collected`: `pkg/__pycache__` is a symlink to a dir of `.pyc` files outside the project. It is not in `parts`, and the outside dir survives a delete.
- `tracked_pyc_locks_the_row`: after `git_init` plus `git add -f` of one `.pyc`, the row locks with `tracked by git`.
- `delete_removes_only_pycache_parts`:
  - `delete()` removes all 3 parts and leaves the project, its `.py` files and `.venv` intact.
  - **Race case:** after scanning, add a `.py` to one part. `delete()` returns `Err` and removes nothing.

## Done when
- 2 commits on `feat/17-pycache` (branched from `main`), not pushed.
- `make lint` passes. `cargo test` passes 3/3 runs, with the new tests named in the report.
- Mutations, each shown failing a test and then restored:
  - `pycache_reason` returns `None`
  - the `.pyc`-only check is dropped
  - the venv skip in `pycache_dirs` is dropped
  - `delete` removes `f.path` instead of `parts`
- tmux run of the real binary on a fixture under the scratchpad. Mark the `__pycache__` row, delete, and confirm on disk that only the `__pycache__` dirs are gone. Save captures of the list, confirm and result screens. Report the paths.
- The final `assets/*.png` paths are reported, and the report lists any deviations.
