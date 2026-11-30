# Plan #24: lock node_modules when a resolution input changed after the lockfile

**สรุปภาษาไทย:**
- **ปัญหา:** ตอนนี้กฎ stale-lockfile ดูแค่ `package.json` แต่ pnpm และ npm ยังอ่านไฟล์อื่นตอน resolve อีก ถ้าแก้ไฟล์เหล่านั้นโดยไม่ install ใหม่ `node_modules` จะยังขึ้น `(recommend)` ทั้งที่ install รอบหน้าจะได้ version อื่น
  - ไฟล์ที่ว่า: catalog และ overrides ใน `pnpm-workspace.yaml`, hook ใน `.pnpmfile.cjs`, `.npmrc`, ไฟล์ patch และ pnpmfile ที่ตั้ง path เอง
- **วิธีแก้:** รวบรวม "ไฟล์ที่มีผลต่อการ resolve" เป็นรายการเดียว ใช้ทั้งในกฎอายุ lockfile และในตัวเช็คเนื้อหาของ #18 ถ้าไฟล์ไหนใหม่กว่า lockfile ให้ lock
  - ข้อความ: `pnpm-lock.yaml older than pnpm-workspace.yaml, reinstall may change versions`
- **`package.json` ที่ root ของ workspace:** ถ้าใหม่กว่า lockfile ให้เช็คเนื้อหา importer ของ root ด้วยตัวอ่านของ #18 bump version ที่ root จะได้ไม่ทำให้ทุก project ใน workspace ถูก lock
- ไฟล์ของ pnpm นับเฉพาะเมื่อ lockfile เป็น `pnpm-lock.yaml` ส่วน `.npmrc` นับกับ JS lockfile ทุกแบบ
- branch `fix/24-resolution-inputs` แบ่งเป็น 2 commit

Save to `.claude/plans/24-resolution-inputs.md` in the repo before delegating.

## Context

The stale-lockfile rule (src/scan.rs, node_modules arm of `safety()`) only compares `package.json` with the lockfile. The #18 review found that pnpm also resolves from other files, and #24 records them (see its issue comment). An edit to any of them, without reinstalling, leaves `package.json` older than the lockfile, so `main` offers the dir as `(recommend)`. The next install then resolves something else. Example: a catalog range bump in `pnpm-workspace.yaml`.

`lockfile_vouches` already refuses to vouch when `pnpm-workspace.yaml`, `.pnpmfile.cjs` or `.npmrc` (in the lock dir) is newer, plus the root `package.json` and the member's `.npmrc` for a workspace member. That check runs only on the unlock path. This plan moves those inputs into the main rule and adds the missing ones.

Contracts (AGENTS.md):
- **Safety rules, never weaken:** this change only adds locks. The only relaxation is the root-package.json content check, and that applies only to a case this plan newly locks.
- **Checks live in `safety()`**, so scan and delete time both see them. A new rule gets a locking test.
- **README "Safe by default".**
- **std only.** No `unwrap` outside tests. Never follow symlinks.

## Commit 1: `fix: lock node_modules when a resolution input is newer than its lockfile` (Closes #24)

In `src/scan.rs`:

```rust
/// Files besides the project's own package.json that decide what an install
/// resolves, for the lockfile `lock` serving `project`. Each must be no newer
/// than the lockfile, or the lockfile may no longer describe the next install.
fn resolution_inputs(project: &Path, lock: &Path) -> Vec<PathBuf>
```

It returns these paths, which may not exist; a missing file is not an input:
1. **Any JS lockfile:**
   - `<lock dir>/.npmrc`
   - `<project>/.npmrc` when the project is not the lock dir
2. **Only when the lockfile is `pnpm-lock.yaml`:**
   - `<lock dir>/pnpm-workspace.yaml` and `<lock dir>/.pnpmfile.cjs`.
   - **Ancestor workspaces:** `pnpm-workspace.yaml` in every ancestor of the lock dir, using the same stop rules as `find_up` (stop after a dir with `.git`, never at or above `$HOME`). This covers `shared-workspace-lockfile=false`.
   - **Custom pnpmfile:** a path from a `pnpmfile=<path>` line in either `.npmrc`, or from a top-level `pnpmfile: <path>` line in any listed `pnpm-workspace.yaml`. Resolve it relative to the file that names it. Strip quotes from the value.
   - **Patch files:**
     - every regular file under `<lock dir>/patches/` (pnpm's default patches dir), walked without following symlinks
     - the paths listed under a top-level `patchedDependencies:` key in `pnpm-workspace.yaml` (indent-2 `name: path` lines), and in `pnpm.patchedDependencies` of the lock dir's package.json (read with `lockfile::parse_json`), each resolved relative to the lock dir

**Parse failures count as unsure.** If a `pnpmfile`/`patchedDependencies` entry cannot be read (a line that does not have the expected shape, a non-string JSON value), add a sentinel. `input_is_newer` treats the sentinel as newer, so the dir locks. Implement this by returning `Result<Vec<PathBuf>, ()>`, or with an explicit `Unsure` marker. The implementer chooses and reports which.

**The rule,** in the node_modules arm. After the missing-lockfile check:
- If any input exists and is newer than the lockfile (`lock_is_stale(input, lock)` or `input_is_newer`, which counts a symlink or unreadable file as newer), lock with `format!("{lock} older than {input}, reinstall may change versions")`, using file names. For files under `patches/`, use `patches/` as the name.
- Otherwise apply the existing package.json staleness plus the #18 content vouch, unchanged.

**Workspace root `package.json`** (non-root importer only): if it is newer than the lockfile, lock with `<lock> older than package.json (workspace root)…`, unless `lockfile::lock_matches` says the root importer (`""` or `.`) still matches. A version bump at the root does not lock every member, while `overrides`/`pnpm` bail keys at the root keep it locked.

**Refactor** `lockfile_vouches` to use `resolution_inputs`, so there is a single list of inputs.

**README "Safe by default":** reword the stale-lockfile bullet into two:
- `- node_modules/ whose lockfile is older than package.json and no longer records the same dependency ranges (npm and pnpm lockfiles are read; others go by age)`
- `- node_modules/ whose lockfile is older than another file that decides the install: .npmrc, and for pnpm pnpm-workspace.yaml (here or in a parent workspace), .pnpmfile.cjs or a custom pnpmfile, patch files, and the workspace root package.json when its dependency ranges changed`

**Tests** (src/scan.rs), each failing on `main`:
- a pnpm project with `pnpm-workspace.yaml` (a catalog line) 1 hour newer than the lockfile locks with `older than pnpm-workspace.yaml`. Older, it does not lock.
- `.pnpmfile.cjs` newer locks.
- `.npmrc` newer locks, for both an npm and a pnpm lockfile.
- an npm project with a stray `pnpm-workspace.yaml` newer than `package-lock.json` does not lock because of it.
- a parent `pnpm-workspace.yaml` above a member with its own `pnpm-lock.yaml` locks. Above the repo root (`.git` between), it does not.
- custom pnpmfile:
  - `.npmrc` has `pnpmfile=hooks/p.cjs`, and `hooks/p.cjs` newer locks
  - the same path given via `pnpmfile:` in `pnpm-workspace.yaml` locks
  - an unreadable value (`pnpmfile=` with an empty value) locks
- patches:
  - `patches/a.patch` newer locks
  - `patchedDependencies` pointing at `custom/x.patch` newer locks, for both the yaml and the package.json forms
  - a malformed `patchedDependencies` entry locks
- workspace root `package.json`:
  - newer with only a version bump: a member does not lock
  - newer with a new root dependency: locks
  - newer with `pnpm.overrides`: locks
- a symlinked input locks.

## Commit 2: `test: lock real pnpm catalog and override edits end to end` (tests only if a fixture helps; otherwise skip this commit and report the e2e in the PR)

This commit only exists if the e2e below finds a case the unit tests did not cover.

## Done when

- **Commits and checks:**
  - commits on `fix/24-resolution-inputs` from `main`, not pushed
  - `make lint` passes, and `cargo test` passes 3/3
- **Mutations,** each shown failing and then restored:
  - `resolution_inputs` returns an empty list
  - the ancestor walk is removed
  - the custom-pnpmfile parse is removed
  - the parse-failure sentinel becomes "not newer"
  - the patches dir walk is removed
  - the npm-vs-pnpm gate is removed: it must fail the stray `pnpm-workspace.yaml` test
  - the root-importer content check is replaced by "always lock": it must fail the version-bump test
- **End to end with real pnpm 12** (offline `file:` deps, scratchpad), pasting the `--list` lines:
  - a catalog dep (`"a": "catalog:"`) with the catalog range bumped in `pnpm-workspace.yaml` and no reinstall: locked
  - after `pnpm install`: does it unlock? Report whether pnpm rewrote the lockfile. If it did not, the dir stays locked, which is safe, and note it in the report.
  - `overrides` added to `pnpm-workspace.yaml`: locked
  - a `pnpm patch`/`patch-commit` patch edited afterwards: locked
- The report lists deviations.
