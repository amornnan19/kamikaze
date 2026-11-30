# Plan #18: clear a stale-lockfile lock when the lockfile still matches the manifest

**สรุปภาษาไทย:**
- **ปัญหา:** pnpm, uv, bun และ composer ไม่เขียน lockfile ใหม่ถ้า dependency ไม่เปลี่ยน พอแก้ `package.json` เรื่องอื่น เช่น bump version หรือแก้ script `node_modules` จะถูก lock ค้าง install ใหม่ก็ไม่หาย
- **วิธีแก้:** อ่านเนื้อหาจริง ถ้า lockfile บันทึกชื่อและ range ของ dependency ไว้ตรงกับ `package.json` ทุกตัว ก็ไม่ต้อง lock เพราะ install ใหม่จาก lockfile จะได้ version เดิม
  - ไม่ใช้เวลาแก้ไฟล์หรือ marker แบบที่ถอยกลับไปแล้ว
- **ขอบเขต:** npm (`package-lock.json` v2/v3) และ pnpm (`pnpm-lock.yaml` v6/v9) ตัวอื่นใช้กฎเดิม
  - composer ใช้ md5 ใน `content-hash` ซึ่ง std ไม่มี
  - bun เป็น JSONC
  - uv เป็น TOML
- **ต้องเขียนเองเพราะใช้ได้แค่ std:**
  - ตัวอ่าน JSON แบบเต็ม จำกัดความลึกและขนาดไฟล์
  - ตัวอ่าน pnpm-lock เฉพาะส่วน `importers:` ถ้าเจอรูปแบบที่ไม่รู้จักให้ถือว่าไม่ตรง แล้ว lock ไว้
- **กรณีที่ lock ไว้ตามเดิม:**
  - `package.json` มี `overrides`, `resolutions`, `pnpm`, `workspaces`, `bundleDependencies`/`bundledDependencies`
  - pnpm กับ `peerDependencies`
- 3 เคสที่ `reviewer` เคยเจอ (`--filter`, `--no-save`, `--lockfile=false`) lockfile ไม่มี dependency ใหม่ จึงยังถูก lock
- ไฟล์ใหม่ `src/lockfile.rs` แบ่งเป็น 3 commit บน branch `fix/18-lockfile-contents`

Save to `.claude/plans/18-lockfile-contents.md` in the repo before delegating.

## Context

The #8 rule (src/scan.rs `lock_is_stale`/`stale_reason`) locks `node_modules` when `package.json` is more than `LOCK_SLACK` (2 s) newer than its lockfile. Measured on 2026-11-30 (see the #18 comment):
- pnpm 12, uv, bun and composer do not rewrite an unchanged lockfile. npm 11 does rewrite `package-lock.json` on a version bump.
- So a non-dependency edit locks the dir forever, and reinstalling does not clear it.

A first attempt used per-tool install markers. It was dropped because three real cases unlocked while the lockfile lacked a dependency:
- `pnpm install --filter <other>`
- `npm install --no-save`
- `pnpm install --lockfile=false`

Timestamps cannot prove agreement, and contents can. Both npm and pnpm store, per project ("importer"), the dependency specs exactly as written in `package.json`. If every spec matches, a reinstall from the lockfile resolves what the lockfile records.

Contracts (AGENTS.md):
- **Safety rules, never weaken:** a parse failure, an unknown format, or anything not covered must keep the lock. This change may only unlock when the lockfile provably records the same dependency specs.
- The rule lives in `safety()` (through the existing node_modules arm), so scan and delete time both see it.
- **Changed safety rule:** README "Safe by default" plus a test that proves it locks.
- **std plus ratatui only.** No `unwrap`/`expect` outside tests. No recursion without a depth limit, because lockfiles come from cloned repos and must not be able to overflow the stack.
- **AGENTS.md file table:** add the new module.

## Step 0: measure before coding (report only)

Under the scratchpad, with offline `file:` deps as in earlier rounds (npm 11, pnpm 12), capture real lockfiles for:
1. a single project with `dependencies`, `devDependencies`, `optionalDependencies`, a scoped name (`@s/x` via a `file:` dir with that name) and a `^` range;
2. a pnpm workspace and an npm workspace, each with `apps/web` and `apps/api`.

Paste in the report the relevant parts:
- npm `packages[""]` and `packages["apps/web"]`
- the pnpm `lockfileVersion` and the `importers:` block

Use these real snippets, trimmed, as test fixtures. If what the tools write contradicts this plan (key names, quoting, where specs live), stop and report before coding.

## Commit 1: `feat: add a std-only JSON reader for lockfiles`

New file `src/lockfile.rs`. Add `mod lockfile;` in `src/main.rs`.

```rust
/// A parsed JSON value. Numbers stay as their source text; nothing here needs
/// arithmetic, and keeping the text avoids float rounding questions.
pub enum Json { Null, Bool(bool), Num(String), Str(String), Arr(Vec<Json>), Obj(Vec<(String, Json)>) }

/// Parse `text` as one JSON document. `None` on any syntax error, trailing
/// garbage, nesting deeper than `MAX_DEPTH`, or invalid escapes.
pub fn parse_json(text: &str) -> Option<Json>
impl Json { pub fn get(&self, key: &str) -> Option<&Json>; pub fn as_str(&self) -> Option<&str> }
```

- Write a recursive descent parser over bytes, with `const MAX_DEPTH: usize = 128`.
- Support the full string escapes, including `\uXXXX` and surrogate pairs. A lone surrogate is an error.
- Allow whitespace per RFC 8259.
- A duplicate object key is an error. A lockfile should never have one, and an ambiguous file must not unlock.
- Tests in `src/lockfile.rs`:
  - scalars, nesting, escapes, a surrogate pair
  - malformed inputs (unclosed, trailing comma, a bare word) give `None`
  - a document nested 200 deep gives `None` without stack overflow
  - a duplicate key gives `None`

## Commit 2: `feat: read dependency specs from npm and pnpm lockfiles`

In `src/lockfile.rs`:

```rust
/// Dependency sections compared between a manifest and a lockfile importer.
const SECTIONS: [&str; 4] = ["dependencies", "devDependencies", "optionalDependencies", "peerDependencies"];

/// name -> spec, per section, as written in the manifest.
pub type Specs = BTreeMap<&'static str, BTreeMap<String, String>>;

/// The specs a package.json asks for, or None when the manifest uses
/// something this check cannot vouch for: `overrides`, `resolutions`,
/// `pnpm`, `workspaces`, `bundleDependencies` / `bundledDependencies`,
/// or a section that is not an object of strings.
pub fn manifest_specs(package_json: &str) -> Option<Specs>

/// Specs an npm lockfile (lockfileVersion 2 or 3) records for `importer`
/// ("" for the lockfile's own dir, else a relative path like "apps/web").
pub fn npm_specs(lock: &str, importer: &str) -> Option<Specs>

/// Specs a pnpm lockfile (lockfileVersion '6.x' or '9.x') records for
/// `importer` ("." or "apps/web"): each `<section>: <name>: specifier: <spec>`.
pub fn pnpm_specs(lock: &str, importer: &str) -> Option<Specs>
```

- **Empty and absent:** an empty section equals an absent one. Normalise by dropping empty sections.
- **npm:** read `packages[importer]`. Any other `lockfileVersion` gives `None`.
- **pnpm:** a line-based reader, not YAML in general.
  - Find the top-level `lockfileVersion:` line. Its value, with quotes stripped, must start with `6.` or `9.`.
  - Find the top-level `importers:` line, then the importer key at indent 2. The key may be single- or double-quoted, or bare.
  - Inside the importer, read section keys at indent 4, names at indent 6 (quoted or bare), and the `specifier:` value at indent 8. Strip one layer of matching quotes.
  - The importer ends at the next indent-2 key or the next top-level key.
  - Any line in the importer block with an unexpected indent, a tab, a flow-style value (`{`, `[`), a multi-line scalar marker (`|`, `>`), or an anchor or alias (`&`, `*`) makes the result `None`.
  - pnpm does not list `peerDependencies` per importer. If the manifest has a non-empty `peerDependencies`, the pnpm comparison fails (stays locked).
- **Matching:** `pub fn lock_matches(lock_path: &Path, lock_text: &str, importer: &str, manifest_text: &str) -> bool`
  - Pick the reader by the lockfile name: `package-lock.json` or `npm-shrinkwrap.json` goes to npm, and `pnpm-lock.yaml` to pnpm. Any other name returns `false`.
  - It is `true` only when both sides parse and the `Specs` are equal.
- **Size cap:** the caller refuses lockfiles over `MAX_LOCK_BYTES = 64 MiB`, read as `false`.
- **Tests,** using the step-0 real snippets:
  - version bump only (specs equal) gives `true`
  - a dependency added, removed or range-changed gives `false`, once for each section
  - an `overrides` key in the manifest gives `false`
  - npm `lockfileVersion: 1` gives `false`
  - a workspace importer `apps/web` matches, and the wrong importer gives `false`
  - pnpm: a scoped quoted name, importer `.` and `apps/web`, v5-style `specifiers:` gives `false`, an unexpected indent gives `false`, and manifest `peerDependencies` gives `false`
  - a bun or yarn lockfile name gives `false`

## Commit 3: `fix: keep node_modules unlocked when its lockfile still matches` (Closes #18)

In `src/scan.rs`, change the node_modules arm in `safety()`:

```rust
Some(lock) if lock_is_stale(&manifest, &lock) && lockfile_vouches(project, &lock) => None,
Some(lock) => stale_reason(&manifest, &lock),
```

- `fn lockfile_vouches(project: &Path, lock: &Path) -> bool`:
  - Compute the importer key: the path of `project` relative to `lock.parent()`, with `/` separators. An empty path becomes `""` for npm and `"."` for pnpm. Any `..` component, or a failure to strip the prefix, returns `false`.
  - Read both files with `symlink_metadata` first. A symlink or a file over the cap returns `false`.
  - Read the contents with `fs::read_to_string`, then call `lockfile::lock_matches`.
- Only the content check is new. Missing-lockfile, the in-use window, git and every other rule are unchanged.
- **README "Safe by default":** the stale-lockfile bullet becomes `… or whose lockfile is older than the manifest and no longer records the same dependency ranges (npm and pnpm lockfiles are read to tell a version bump from a dependency change; others go by age)`.
- **AGENTS.md table:** add the row `| src/lockfile.rs | std-only JSON reader and npm/pnpm lockfile spec comparison used by the stale-lockfile rule |`.
- Tests in `src/scan.rs`, extending `stale_lockfile_locks` or a new `matching_lockfile_clears_a_stale_lock`:
  - stale by mtime with matching npm specs: no lock
  - stale with matching pnpm specs: no lock
  - stale with a new dep in the manifest: locked with the existing reason
  - a workspace `apps/web` against the root pnpm lockfile, matching: no lock. Mismatching: locked.
  - a symlinked lockfile: locked

## Out of scope

composer (`content-hash` needs md5), bun (JSONC `bun.lock`, binary `bun.lockb`), yarn, uv/Poetry/pdm (TOML), Go, Flutter, CocoaPods and SwiftPM: all keep the age rule. Each can be a later issue.

## Done when

- Three commits on `fix/18-lockfile-contents`, branched from `main`, not pushed. `make lint` passes. `cargo test` passes 3/3.
- **Mutations,** each failing a test and then restored:
  - `lock_matches` always returns `true`
  - the `overrides` bail is removed
  - an empty section is treated as different from an absent one in only one direction (check both directions)
  - the pnpm unexpected-indent bail is removed
  - `MAX_DEPTH` is removed
- **End to end with real tools** (pnpm 12, npm 11, offline `file:` deps, in the scratchpad):
  - version bump with no reinstall → `(recommend)`. This is new: it used to be locked.
  - add a dep with no reinstall → locked
  - each of the three earlier holes (`pnpm install --filter api` after editing `apps/web`, `npm install --no-save`, `pnpm install --lockfile=false`) → still locked
  - Paste the `--list` lines.
- **Perf:** time `--list` on a project whose stale `package-lock.json` is about 10 MB (generate one), and report it.
- The report lists deviations.
