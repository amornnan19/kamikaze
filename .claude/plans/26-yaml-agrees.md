# Plan #26: settle pnpm-workspace.yaml by marker only when the lockfile agrees with it

**สรุปภาษาไทย:**
- **ปัญหา:** ตอนนี้ถ้าแก้ catalog หรือ overrides ใน `pnpm-workspace.yaml` แล้วรัน `pnpm install --lockfile=false` เอง marker ของ project จะถูกเขียนใหม่ แต่ lockfile ไม่ถูกเขียน ผลคือ kamikaze ปลด lock ทั้งที่ lockfile ยังล็อก version เก่าไว้
- **วิธีแก้:** marker จะปลด lock ของ yaml ได้ต้องผ่านทั้งสามข้อนี้ ถ้าข้อไหนไม่ผ่าน ให้ lock ไว้จนกว่า lockfile จะถูกเขียนใหม่
  - catalog ใน yaml ตรงกับส่วน `catalogs:` ใน lockfile
  - overrides ใน yaml ตรงกับส่วน `overrides:` ใน lockfile
  - yaml มีแต่ key ที่รู้จัก (`packages`, `catalog`, `catalogs`, `overrides`, กลุ่ม `*BuiltDependencies`, `patchedDependencies`)
- **กรณีที่ยัง lock ตามเดิม:** yaml ที่มี `packageExtensions`, `peerDependencyRules` หรือ key อื่นที่ไม่รู้จัก รวมถึงค่าที่เขียนแบบ flow (`{...}`) จะไม่ได้ใช้ marker ปลด lock
- **ขั้นแรก:** วัดกับ pnpm 12 จริงก่อนว่า lockfile บันทึก catalog และ overrides ไว้หน้าตาแบบไหน
- แก้ใน `src/lockfile.rs` และ `src/scan.rs` บน branch `fix/26-yaml-agrees` เป็น commit เดียว

Save to `.claude/plans/26-yaml-agrees.md` in the repo before delegating.

## Context

With #24 (PR #27), a `node_modules` is locked when `pnpm-workspace.yaml` is newer than `pnpm-lock.yaml`. The project's own `node_modules/.modules.yaml` marker settles that lock, because settings such as `onlyBuiltDependencies` are not stored in the lockfile and pnpm does not rewrite it for them.

The review measured a hole with pnpm 12.16.1:
1. Add `overrides`, or bump a catalog, in the yaml.
2. Run `pnpm install --lockfile=false`.
3. The marker is rewritten and the lockfile is not, so the dir unlocks while the lockfile pins the old versions.

pnpm records catalogs (`catalogs:`) and overrides (`overrides:`) in the lockfile. So when the yaml's resolution-relevant parts equal what the lockfile recorded, the yaml edit cannot have changed resolution, and the marker settle is sound.

Contracts (AGENTS.md):
- only unlock when it is proven: unknown or unparsable means locked
- the check lives in `safety()`'s path, so it runs at scan time and at delete time
- every rule gets a locking test, and the README "Safe by default" list stays current
- std only, no `unwrap`/`expect` outside tests

## Step 0: measure (report only; stop if it contradicts this plan)

With pnpm 12 offline and `file:` deps in the scratchpad, write down exactly what the lockfile records for each of these:
1. a default `catalog:` with one used entry and one unused entry
2. a named catalog under `catalogs: {x: {...}}`
3. `overrides:` in the yaml, with a scoped key and a `pkg@1>dep` style key
4. the same overrides in `package.json` `pnpm.overrides`, to see whether they appear in the same lockfile section

Paste the yaml and the lockfile's `catalogs:`/`overrides:` blocks. Answer these questions:
- Does the lockfile list unused catalog entries?
- How are keys quoted?
- Is there a `settings:` or checksum line for these?

## Code

In `src/lockfile.rs`:

```rust
/// Catalog specs and overrides a pnpm lockfile recorded:
/// `catalogs: <catalog>: <name>: specifier: <spec>` and `overrides: <key>: <value>`.
/// None on any layout the line reader does not know.
pub fn pnpm_lock_resolution(lock: &str) -> Option<PnpmResolution>

/// The same, read from pnpm-workspace.yaml: top-level `catalog:` (as catalog
/// "default"), `catalogs:`, `overrides:`. None when the file uses flow style,
/// anchors, multi-line scalars, tabs, or any top-level key outside
/// `SETTLE_KEYS`.
pub fn pnpm_workspace_resolution(yaml: &str) -> Option<PnpmResolution>

pub struct PnpmResolution {
    catalogs: BTreeMap<String, BTreeMap<String, String>>,
    overrides: BTreeMap<String, String>,
}

/// Top-level pnpm-workspace.yaml keys whose effect is fully recorded in the
/// lockfile (catalogs, overrides) or that do not change what is resolved
/// (packages globs, build permissions, patches, which are watched as their own
/// inputs). Any other key keeps the yaml unsettled.
const SETTLE_KEYS: &[&str] = &["packages", "catalog", "catalogs", "overrides",
    "onlyBuiltDependencies", "neverBuiltDependencies", "ignoredBuiltDependencies",
    "patchedDependencies"];
```

- **Agreement:**
  - **Overrides:** they must be equal as maps.
  - **Catalogs:** every catalog entry recorded in the lockfile must have the same specifier in the yaml. Yaml entries the lockfile does not record count as unused and are allowed, if Step 0 confirms the lockfile omits unused entries. If Step 0 shows the lockfile lists every entry, require the catalogs to be equal as maps instead.
- **Reuse** `split_key`/`unquote` and the indentation rules of the existing importers reader. Use the same refusal rules: a tab, a flow value, `|`/`>`, `&`/`*`, or an unexpected indent makes the result `None`.

In `src/scan.rs`, in `settled_by_install` (or wherever the yaml input decides it is settled), a `pnpm-workspace.yaml` input is settled only when all of these hold:
1. the marker rule already holds
2. the yaml and the lockfile both parse
3. the two agree

Each ancestor yaml must agree with the lockfile on its own. Read both files under the existing `read_config` limits (regular file, at most 1 MiB, no symlink). The lockfile limit is the 64 MiB cap that is already in place.

README "Safe by default": in the install-marker sentence, add `; a pnpm-workspace.yaml edit is cleared by an install only while its catalogs and overrides match what the lockfile recorded`.

## Tests (src/lockfile.rs and src/scan.rs, using Step 0's real snippets)

- **The case from the issue:** a yaml with overrides added after the lock was written, and a newer own marker. It stays locked. This test fails on `main`.
- **A catalog bump** (the yaml spec differs from the lockfile's recorded spec) with a newer marker stays locked.
- **Agreement unlocks:** a yaml that agrees with the lockfile and only adds `onlyBuiltDependencies`, with a newer marker, unlocks. This is the #24 behaviour, kept.
- **Unused catalog entries:** an unused entry added to the yaml, with a newer marker, unlocks. If Step 0 says the lockfile lists unused entries, it stays locked instead.
- **Parse refusals:**
  - flow-style `overrides: {a: x}` stays locked
  - a `packageExtensions:` key stays locked
  - an unknown top-level key stays locked
- **An ancestor yaml** with overrides that disagree with the lockfile stays locked.
- **Lockfile reader edge cases:** `catalogs:` with named catalogs, quoted scoped keys, a `>` override key, and a missing `overrides:` section, which counts as an empty map.

## Done when

- **Commit:** one commit on `fix/26-yaml-agrees`, branched from `main` and not pushed, with subject `fix: settle pnpm-workspace.yaml only while the lockfile agrees with it` and `Closes #26` in the body.
- **Checks:** `make lint` passes, and `cargo test` passes in 3 of 3 runs.
- **Mutations** (each one shown failing a test, then restored):
  - the agreement check always returns true
  - overrides are not compared
  - catalogs are not compared
  - `SETTLE_KEYS` lets every key through
  - the flow-style refusal is removed
- **End to end with real pnpm 12.** Paste the `--list` line for each case:
  - add overrides, then `pnpm install --lockfile=false`: locked
  - bump a catalog, then `pnpm install --lockfile=false`: locked
  - bump a catalog, then a normal `pnpm install`: unlocked, because the lockfile is rewritten
  - add `onlyBuiltDependencies`, then `pnpm install`: unlocked
- **Report:** list any deviations.
