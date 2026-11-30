# Plan: open kamikaze work — safety #13 #8 #7, two small fixes, six new categories (#1–#6)

**สรุปภาษาไทย:**
- งานแบ่งเป็น 2 รอบ ใช้ `implementer` รอบละครั้ง ทำทีละ step และ commit แยกตาม step บน branch `feat/safety-and-categories`
  - **รอบ A (step 1–5):** safety #13, #8, #7, แก้ข้อความ lock ของ shared target, แก้คอลัมน์ PROJECT และ refactor การตรวจหา project ให้หนึ่งโฟลเดอร์มีได้หลาย category
  - **รอบ B (step 6–11):** category ใหม่ Python, Go, Flutter, JVM, Apple และ .NET
- เรื่องที่ตกลงกันแล้ว:
  - quick key ใช้ 1-9 กับ 0
  - `__pycache__` ไม่ทำรอบนี้ แยกเป็น issue ใหม่
  - DerivedData ดูได้อย่างเดียว
- Flutter ไม่ list `ios/Pods` กับ android build เอง เพราะ Apple และ JVM เจอให้อยู่แล้ว เลี่ยงการขึ้นซ้ำ
- จบด้วย PR เดียวที่มีหลาย commit ส่งให้ `reviewer` ตรวจแล้ว merge

Save to `.claude/plans/1-13-safety-and-categories.md` in the repo before delegating.

## Context

The open issues are #13, #8 and #7 (safety and accuracy) and #1–#6 (new ecosystems). Three were found earlier in this session: #13 by review, and the two small items while verifying #9 and #10. The user asked for all of it.

Project promise (AGENTS.md): everything kamikaze lets you delete is restored exactly by the next build or install, and anything else is `(locked)`.

AGENTS.md contracts touched:
- **Safety rules:** new checks go in `safety()`. Every new safety rule gets a locking test. Never follow symlinks. Never delete global caches from the TUI.
- **"When you change something" table:**
  - new category → `Category::ALL`, `label`, `describe`, `parse`, `artifacts()`, the README table, the `--help` list, picker quick keys and footer, the demo tree in `scripts/screenshots.sh`, `make screenshots`
  - new safety rule → the README "Safe by default" list
  - TUI visible change → `make screenshots`, and commit `assets/*.png` in the same commit
- **Conventions:** std plus `ratatui` only. Conventional Commits, one concern per commit. Drive TUI changes in tmux.

Rust style (user's `rust` skill, std-only): no `unwrap`/`expect` outside tests, iterator chains over manual loops where clearer, no needless clones.

## Branch and commits

`git switch -c feat/safety-and-categories` from up-to-date `main`. **Commit after each step** with the subject given; do not push. Before each commit run `make lint && make test`. Any step that changes what the TUI shows also runs `make screenshots` and commits `assets/*.png` with that step.

---

# Round A

## Step 1: `fix: lock artifacts that contain a git repo` (Closes #13)

In `src/scan.rs`, add:

```rust
/// Is there a `.git` (dir, file or symlink) anywhere under `dir`? A repo
/// inside an artifact (e.g. `composer install --prefer-source`) can hold
/// local commits that no reinstall brings back. Symlinks are not followed.
fn contains_git(dir: &Path) -> bool
```

- Use an iterative stack, `fs::read_dir`, and `symlink_metadata` per entry.
- Return `true` as soon as an entry is named `.git`.
- Push only real dirs, never symlinks.
- Unreadable dirs are skipped, the same as `dir_size`.

In `safety()`, after the `git_state` match and before `None`:

```rust
if contains_git(path) {
    return Some("contains a git repo, its local commits would be lost".into());
}
```

README "Safe by default": add the bullet `- a folder with a git repo inside it (for example a package installed from source), whose local commits a reinstall would not bring back`.

Test `git_repo_inside_an_artifact_locks`:
- Laravel fixture with `git_init(&root)`, `shop/{artisan,composer.json,composer.lock}` and `shop/vendor/acme/lib/.git/` (an empty dir is enough).
- Assert the reason contains `"contains a git repo"`.
- Second case: `shop/vendor/acme/lib/.git` as a **file**. Assert it still locks.
- Third case: no `.git`. Assert `safety` is `None`.

Perf check, reported only (no code for it): build a throwaway tree under the scratchpad with one `node_modules` of about 50k small files. Time `kamikaze --list` before and after this commit. Report both numbers.

## Step 2: `fix: lock dependency dirs whose lockfile is older than the manifest` (Closes #8)

- Change `find_up` to return `Option<PathBuf>`, the path of the lockfile it found. Keep the same search rules and update its callers and tests (`.is_some()` / `.is_none()`).
- Add:

```rust
/// Edits to a manifest more than this much after its lockfile was written mean
/// the lockfile no longer matches, so a reinstall may resolve other versions.
/// The slack absorbs a checkout writing both files a moment apart.
const LOCK_SLACK: Duration = Duration::from_secs(2);

/// Was `manifest` modified more than `LOCK_SLACK` after `lock`?
fn lock_is_stale(manifest: &Path, lock: &Path) -> bool
```

  Both mtimes come from `fs::metadata(..).modified()`. If either cannot be read, return `false`. The lockfile-missing rule already covers absence.
- In `safety()`:
  - for `node_modules`, compare the project's own `package.json` with the lockfile `find_up` returned.
  - for `vendor` (Laravel), compare `composer.json` with `composer.lock`.
  - Reason, verbatim: `format!("{lock} older than {manifest}, reinstall may change versions")` using the file names, e.g. `pnpm-lock.yaml older than package.json, reinstall may change versions`.
- `reason` becomes `Option<String>` instead of `Option<&str>`, so the arms return owned strings.
- README "Safe by default": extend the first bullet with: `, or whose lockfile is older than the manifest (edited without reinstalling)`.
- Tests: `stale_lockfile_locks`.
  - Use a helper `set_mtime(path, SystemTime)` built on `fs::File::options().write(true).open(path)?.set_modified(t)`. This is std, Rust ≥1.75. For a dir, use `fs::File::open`.
  - Node project: set the lockfile mtime 1 hour before `package.json`. Assert locked with the reason above.
  - Same project with the times 1 second apart: assert not locked by this rule (`safety` is `None`).
  - Laravel: composer.json newer by 1 hour, assert locked.
  - Monorepo: workspace `apps/web/package.json` newer than the root `pnpm-lock.yaml`, assert locked.

## Step 3: `fix: report the space a delete actually frees` (Closes #7)

In `src/scan.rs`:

```rust
/// Bytes deleting `root` would give back: a file counts only when every hard
/// link to it is inside `root` (pnpm's node_modules links into a shared store,
/// so those files free nothing).
pub fn reclaimable_size(root: &Path) -> u64
```

- Walk like `dir_size` (no symlink following).
- Keep a `HashMap<(u64, u64), (u64 /*nlink*/, u64 /*seen*/, u64 /*bytes*/)>` keyed on `(dev, ino)`.
- Sum `bytes` where `seen >= nlink`. `bytes` is `blocks * 512`, as in `dir_size`.
- `push()` uses `reclaimable_size(&path)` for `size`. `dir_size` and `Seen` stay for `global_caches` only. `scan`/`scan_all` keep their signatures; `push` simply stops passing `seen`.
- README: under the key table, add `SIZE is the space a delete gives back: files hard-linked from outside the folder (pnpm's store) count as 0.`
- Test `hard_links_outside_do_not_count`:
  - `a/node_modules/x` 8192 bytes, hard-linked (`fs::hard_link`) to `store/x` outside.
  - `a/node_modules/y` 8192 bytes, not linked.
  - Also `a/node_modules/z` hard-linked to `a/node_modules/z2`, both inside.
  - Assert `reclaimable_size(nm)` equals the blocks of y + z (≥ 16384) and is less than y + z + x.
  - Compute expectations from `symlink_metadata().blocks()*512` instead of hardcoding.

## Step 4: `fix: explain why a shared target dir is locked` and `fix(tui): name a project that is the scan root` (two commits)

- 4a, `src/scan.rs` `safety()`: in the Rust `target` arm with no `Cargo.toml`, use the reason `shared target dir, no Cargo.toml next to it` when `path.file_name()` is not `target`. Otherwise keep `no Cargo.toml, could not be rebuilt`.
  - Test: extend `finds_rust_targets_and_blocks_orphans` with a `shared-out/` that has both markers (`cargo_tag` + `.rustc_info.json`) and no Cargo.toml.
  - Assert its `blocked` contains `"shared target dir"`.
- 4b, `src/tui.rs` `App::relative`: when `p` equals one of the roots, return `p.file_name()` as a `Path`, falling back to `p` (root `/`).
  - Run `make screenshots`. The demo projects are below the root, so the images probably do not change. Commit them only if `git status` shows a change.
  - Drive in tmux: scan a dir that is itself a Cargo project. Confirm the PROJECT cell shows its folder name, and save a capture under the scratchpad.

## Step 5: `refactor: let a dir belong to several categories` (behaviour unchanged)

Groundwork so later categories plug in with data only:

- `project_category(dir) -> Option<Category>` becomes `project_categories(dir) -> Vec<Category>`.
  - The JS/PHP family stays one exclusive pick with the same precedence (Laravel > Next > Nest > Node).
  - Later steps append the independent ecosystems.
- `still_deletable`: `project_categories(&f.project).contains(&cat)`.
- `scan()`:
  - Every artifact in `artifacts(cat)` for every detected category is a candidate. Push it for wanted categories.
  - Do not descend into the first path component of **any** detected category's artifacts, wanted or not. This replaces `project_skip()`: `vendor`, `dist`, `storage` and `node_modules` come out of the artifact lists.
  - Keep `always_skip` (`node_modules`, `.next`, `.git`, `.Trash`) and the `~/Library` rule.
- Add `listed: HashSet<PathBuf>` inside `scan()`. `push` is skipped for a path already listed, so a dir claimed by two categories shows once, by the first in `Category::ALL` order or the first ancestor visited.
- `safety()` matches on `(cat, kind)` instead of `kind`, e.g. `(Category::Rust, "target")`. This lets Maven's `target` and Gradle's `build` have their own arms later.
- All existing tests must pass unchanged. That is the proof this step changed no behaviour. Add no new test.

**Round A done when:** 5–6 commits on the branch, `make lint` passes, `cargo test` is green 3 times (report 3/3), and the step 1 perf numbers are reported.

---

# Round B: one commit per category

Shared rules for every category step:
- Add the variant to `Category`. Order in `ALL`: Rust, Node, Next, Nest, Laravel, Python, Go, Flutter, JVM, Apple, Dotnet.
- Add `label`, `describe`, `parse`, `artifacts`, detection in `project_categories`, and safety arms in `safety()`.
- Update the README category table, `usage()` in `src/main.rs` (both category lists), the demo tree in `scripts/screenshots.sh` (one small project, about 20–60 MB, with one deletable row), then `make screenshots`.
- Add tests: detection, one deletable fixture with `still_deletable` true, and one locking test per lock reason.
- Detection by file name never reads file contents, except for the Python requirements pin check below.

## Step 6: Python, `feat: add Python category` (Closes #1, minus `__pycache__`)

- **label** `Python`. **describe** `.venv/, venv/, tool caches`. **parse** `python`, `py`.
- **Detect:** `pyproject.toml`, `requirements.txt`, `setup.py` or `Pipfile`.
- **Artifacts and kinds:**
  - `(".venv", "venv")` and `("venv", "venv")`. Only counted when `<dir>/pyvenv.cfg` is a file; enforce this in `scan` and `still_deletable` through a small helper `artifact_present(cat, kind, path)`.
  - Tool caches: `.pytest_cache`, `.mypy_cache`, `.ruff_cache`, `.tox` and `.nox`, each with kind `"py cache"`.
- **Safety:**
  - `(Python, "venv")` needs one of `uv.lock`, `poetry.lock`, `Pipfile.lock` or `pdm.lock` in the project, or a fully pinned `requirements.txt`. Otherwise the reason is `no lockfile, reinstall may change versions`.
    - **Fully pinned** means every line, after trimming and dropping `#` comments, is blank or contains `==`. A line starting with `-` (`-r`, `-e`, `--hash`…) counts as not pinned.
  - If a lockfile exists, apply `lock_is_stale` with `pyproject.toml` (or `Pipfile` for `Pipfile.lock`) as the manifest.
  - Caches: no extra rule.
- **Picker key:** 7.
- After the commit, open a GitHub issue (type Feature): `feat: clean Python __pycache__ dirs as one row per project`. Body: why it was deferred (one row would need to hold many paths in `Found`). This is the main session's job, not `implementer`'s.

## Step 7: Go, `feat: add Go category` (Closes #2)

- **label** `Go`. **describe** `vendor/`. **parse** `go`, `golang`.
- **Detect:** `go.mod`.
- **Artifact:** `("vendor", "go vendor")`, present only with `vendor/modules.txt`.
- **Safety:** `go.sum` is required (`no go.sum, go mod vendor may change versions`). `lock_is_stale(go.mod, go.sum)` also applies. A tracked vendor is already locked by the git check.
- **Global caches (view only):**
  - `GOCACHE` env var, or the default `~/Library/Caches/go-build` on macOS and `~/.cache/go-build` elsewhere (`cfg!(target_os = "macos")`).
  - `GOMODCACHE`, or `$GOPATH/pkg/mod`, or `~/go/pkg/mod`.
  - Do not spawn `go env`.
- **Picker key:** 8.

## Step 8: Flutter, `feat: add Flutter category` (Closes #3)

- **label** `Flutter`. **describe** `build/, .dart_tool/`. **parse** `flutter`, `dart`.
- **Detect:** `pubspec.yaml`.
- **Artifacts:** `("build", "build")`, `(".dart_tool", ".dart_tool")`.
- **Safety:** both need `pubspec.lock` (`no pubspec.lock, pub get may change versions`), plus `lock_is_stale(pubspec.yaml, pubspec.lock)`.
- **Decision:** `ios/Pods` and the Android build dirs are not Flutter artifacts. The Apple and JVM categories find them in `ios/` and `android/` on their own. README row note: `ios/Pods and Android build dirs show under Apple and JVM`.
- **Picker key:** 9.

## Step 9: JVM, `feat: add JVM category` (Closes #4)

- **label** `JVM`. **describe** `build/, .gradle/, target/ (Maven)`. **parse** `jvm`, `java`, `kotlin`, `gradle`, `maven`.
- **Detect:** any of `build.gradle`, `build.gradle.kts`, `settings.gradle`, `settings.gradle.kts`, `pom.xml`.
- **Artifacts:**
  - Gradle (only when a gradle file is present): `("build", "build")`, `(".gradle", ".gradle")`.
  - Maven (only with `pom.xml`): `("target", "maven target")`.
  - `artifacts()` stays static. Gate per file with `artifact_present`.
- **Safety:** `(JVM, "maven target")` needs `pom.xml`. `build`/`.gradle` need a gradle file (`no Gradle build file next to it`).
- **Rust and Maven `target/` stay apart:**
  - `is_cargo_target` runs first in `scan` and claims a dir only with Cargo.toml or both cargo markers. Add the test: `pom.xml` + `target/classes` gives one row, `JVM`, kind `maven target`. A dir with both `pom.xml` and `Cargo.toml` gives Rust (cargo claims it first).
  - Make sure the Rust target branch still records the path in `listed`.
- **Global caches (view only):** `~/.gradle/caches`, `~/.m2/repository`.
- **Picker key:** 0.

## Step 10: Apple, `feat: add Apple category` (Closes #5)

- **label** `Apple`. **describe** `Pods/, .build/ (SwiftPM)`. **parse** `apple`, `xcode`, `ios`, `swift`.
- **Detect:** `Podfile` or `Package.swift`.
- **Artifacts:** `("Pods", "Pods")` with Podfile, `(".build", "swiftpm")` with Package.swift.
- **Safety:**
  - Pods needs `Podfile.lock` (`no Podfile.lock, pod install may change versions`) and `lock_is_stale(Podfile, Podfile.lock)`.
  - swiftpm needs `Package.resolved` (`no Package.resolved, swift build may change versions`) and `lock_is_stale(Package.swift, Package.resolved)`.
- **Global caches (view only, the user's decision):** `~/Library/Developer/Xcode/DerivedData` as one row, `~/Library/Developer/CoreSimulator/Caches`.
- **Picker key:** none (↑↓ only).

## Step 11: .NET, `feat: add .NET category` (Closes #6)

- **Variant** `Dotnet`. **label** `.NET`. **describe** `bin/, obj/`. **parse** `dotnet`, `.net`, `net`, `csharp`, `fsharp`.
- **Detect:** a file in the dir ending in `.csproj`, `.fsproj` or `.vbproj`. One `read_dir`, no recursion. A `.sln`-only dir is not a project.
- **Artifacts:** `("bin", "bin")`, `("obj", "obj")`.
- **Safety:** `(Dotnet, "obj")` needs `packages.lock.json` in the project, or `Directory.Packages.props` found with the `find_up` rules (manifest = the props file itself) (`no packages.lock.json, restore may change versions`). `bin` has no extra rule, following the issue.
- **Global cache (view only):** `~/.nuget/packages`.
- **Picker key:** none.

## Picker changes (land in step 6, extended by each step)

In `src/tui.rs`:
- Quick keys: `'1'` = All, `'2'..='9'` = categories 1–8, `'0'` = category 9 (JVM). Generalize the `KeyCode::Char` arm to map the char to a picker index and ignore indexes past the list.
- `draw_picker` numbers rows `1..9, 0` and leaves the key column blank for rows past the 10th.
- Picker height becomes `Constraint::Length(Category::ALL.len() as u16 + 3)`, or the equivalent, so all rows fit.
- Footer, verbatim: ` ↑↓/jk move  enter scan  1-9,0 quick pick  p change folder  q quit`.

## Out of scope

- `__pycache__`: deferred to its own issue.
- Deleting DerivedData.
- New dependencies. Parsing manifests for dependency names (#8's optional idea).
- Changing the `--list` output format.

## Done (round B, and the whole job)

- One commit per step. `make lint` passes. `cargo test` is green 3 times (3/3).
- `make screenshots` has been run after the last TUI change, and the committed `assets/*.png` show all 11 categories in the picker.
- `kamikaze --help`, the README table and the picker all list the same 11 categories.
- tmux check of the picker: every quick key 1–9 and 0 starts the right category scan. Save captures under the scratchpad and report their paths.
- The report lists every departure from this plan, per step.

---

# Round C: review fixes before merge

**สรุปภาษาไทย:**
- แก้ตามที่ `reviewer` เจอ ก่อน merge
  - Python: ใช้ได้เฉพาะ lockfile จริง เลิกใช้ `requirements.txt`
  - .NET `bin/`: lock เมื่อมีไฟล์ที่ถูกเขียนหลัง build ล่าสุด หรือเมื่อไม่มี `obj/`
  - SwiftPM: ไม่นับ `.git` ใน `checkouts/`
  - แก้ไม่ให้ข้ามโฟลเดอร์ที่ไม่ใช่ artifact จริง
  - เพิ่ม test เรื่องการกันแถวซ้ำ
  - แก้ README ให้ครบตามกติกา
  - ชื่อในคอลัมน์ DIR แยกกันชัดขึ้น
  - ถ้าอ่านบางส่วนของโฟลเดอร์ไม่ได้ให้ lock
  - `GOPATH` ที่มีหลาย path ให้ใช้ path แรก
- เรื่องที่เปิดเป็น issue แทน:
  - lockfile ที่เครื่องมือไม่เขียนใหม่ทำให้ lock ค้าง
  - path ที่สอง category อ้างพร้อมกันควรเช็คทุกกฎ

The review of the finished branch found no blocker. It did find one false unlock under a stated rule (requirements pins), one real data-loss case (`.NET bin/` runtime data), a step-5 regression (descent skipped for absent artifacts), an untested dedupe, and README gaps against AGENTS.md. Round C fixes these on the same branch, one commit each, with `make lint && make test` before every commit.

## C1. `fix: require a real lockfile for a Python venv`
- Remove the `requirements.txt` path entirely. Delete `requirements_pinned` and its test cases.
- `(Python, "venv")` is deletable only with `uv.lock`, `poetry.lock`, `Pipfile.lock` or `pdm.lock`, plus the existing stale check.
- **Rejected:** a stricter pin parser. A hand-written `flask==3.0` still leaves transitive deps free, so no line check proves an exact restore.
- `requirements.txt` stays a detection file.
- Update the test to assert that a venv with only a fully pinned `requirements.txt` is locked with `no lockfile, reinstall may change versions`.

## C2. `fix: lock .NET bin when it holds files written after the build`
- `(Dotnet, "bin")` locks when:
  - `obj/` is missing (reason `no obj/, cannot tell build output from app data`)
  - or the newest mtime of any file under `bin/` is more than 60 s newer than the newest file under `obj/` (reason `has files written after the last build, may be app data`)
  - or the same rule as `obj` fails (`no packages.lock.json, restore may change versions`)
- Add a helper `newest_file_mtime(dir) -> Option<SystemTime>` (walk, no symlink follow).
- Also add `lock_is_stale(<the .csproj/.fsproj/.vbproj>, packages.lock.json)` to `obj` and `bin`, with the reason format from #8. Use the first project file found in the dir.
- Tests:
  - `bin/Debug/net8.0/app.db` set 1 hour newer than `obj/x` locks.
  - fresh `bin` and `obj` within 60 s with `packages.lock.json` is deletable.
  - missing `obj/` locks.
  - a stale csproj vs lock locks.

## C3. `fix: ignore SwiftPM checkouts when looking for git repos`
- `contains_git` gains a parameter `skip: &[&str]` of first-level subdir names not to search.
- `safety()` passes `&["checkouts", "repositories"]` for `(Apple, "swiftpm")` and `&[]` otherwise.
- **Reason:** SwiftPM re-clones these from `Package.resolved`, and `swift package edit` moves edited packages to `Packages/`, outside `.build`.
- Test: `.build/checkouts/dep/.git` with `Package.resolved` is deletable. `.build/other/.git` still locks.
- README "Safe by default" bullet for the git-repo rule: add `(SwiftPM's own checkouts in .build are re-cloned and do not count)`.

## C4. `fix: lock a folder kamikaze cannot fully read`
- `contains_git` returns a three-state enum: `Found`, `None`, `Unreadable`. Any `read_dir` error below the root counts as `Unreadable`.
- `safety()` locks on `Unreadable` with `part of it cannot be read, cannot check it`.
- Test with `fs::set_permissions(sub, 0o000)`, restoring `0o755` before cleanup. Skip the assertion when running as root (`libc` is unavailable, so check `fs::read_dir(sub).is_ok()` after chmod and return early if it is still readable).

## C5. `fix: only skip descent into artifacts that are present`
- In `scan()`, add an artifact's first component to the skip set only when `artifact_present(cat, kind, &p)` is true. Laravel `storage` keeps its unconditional skip.
- Test `descends_into_dirs_that_only_share_an_artifact_name`. Each of these must be found:
  - `mvn/pom.xml` + `mvn/build/tools/{package.json,package-lock.json,node_modules/}`
  - `gomod/go.mod` + `gomod/vendor/ui/...node project...` (no `modules.txt`)
  - `pyproj/pyproject.toml` + `pyproj/venv/web/...node project...` (no `pyvenv.cfg`)

## C6. `test: a dir claimed by two categories is listed once`
- Fixture: `app/pubspec.yaml` + `app/pubspec.lock` + `app/build.gradle` + `app/build/x`. Assert exactly one row for `app/build`, owned by `Flutter`.
- Remove both `listed.insert` guards as a mutation and show the test fail.

## C7. `style(tui): show the real folder name in the DIR column`
- Python kinds become `.venv`, `venv`, `.pytest_cache`, `.mypy_cache`, `.ruff_cache`, `.tox` and `.nox`. `safety()` arms match all venv kinds through a helper `is_venv_kind`.
- Run `make screenshots` and commit the assets if they change.

## C8. `docs: list every lock rule and cache in the README`
- `README.md:3` alt text: name all 11 ecosystems.
- Safe by default:
  - intro: `the next build, install or restore puts back exactly`.
  - one bullet each:
    - venv without a lockfile
    - Go vendor without `go.sum`
    - Flutter without `pubspec.lock`
    - Pods without `Podfile.lock`
    - SwiftPM without `Package.resolved`
    - .NET `obj`/`bin` without `packages.lock.json` or `Directory.Packages.props`
    - .NET `bin` with files written after the build
    - Gradle/Maven dirs without their build file
    - a folder that cannot be fully read
- `--list --global` comment: `text report, including global caches (cargo, npm, composer, Go, Gradle, Maven, NuGet, Xcode)`.
- SIZE line: `SIZE is the space a delete gives back: files hard-linked from outside the folder (such as pnpm's store on Linux) count as 0. On macOS pnpm clones files instead, so they count in full.`

## C9. `fix: use the first GOPATH entry for the Go module cache`
- Split `GOPATH` on `:` and take the first non-empty entry.
- No test; env-var tests race. Check it manually with `--list --global` under a fake `HOME`.

## Issues to open (main session, not implementer)
- Bug: the stale-lockfile rule locks after a non-dependency manifest edit, because uv and pnpm do not rewrite an unchanged lockfile. Idea: compare against per-tool install markers.
- Task: when a path is claimed by two categories, run every claimant's `safety()`.

## Done (round C)
- 9 commits added. `make lint` passes. `cargo test` is green 3/3.
- Report one mutation per new or changed rule (C1–C5).
- Report the final `assets/*.png` paths.
- List any departure per step.
