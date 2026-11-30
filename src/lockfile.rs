//! Reading lockfiles with std only: a strict JSON parser, and the dependency
//! specs npm and pnpm lockfiles record. Lockfiles come from cloned repos, so
//! every reader here is bounded and answers `None` on anything it does not
//! fully understand: the caller treats that as "cannot vouch", never as a match.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;

/// A parsed JSON value. Numbers stay as their source text; nothing here needs
/// arithmetic, and keeping the text avoids float rounding questions.
#[derive(Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Num(String),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

/// Nesting deeper than this is refused, so a hostile file cannot overflow the
/// stack of the recursive parser.
const MAX_DEPTH: usize = 128;

/// Parse `text` as one JSON document. `None` on any syntax error, trailing
/// garbage, nesting deeper than `MAX_DEPTH`, invalid escapes, or a duplicate
/// object key (an ambiguous file must not be trusted).
pub fn parse_json(text: &str) -> Option<Json> {
    let mut p = Parser {
        b: text.as_bytes(),
        i: 0,
    };
    p.ws();
    let v = p.value(0)?;
    p.ws();
    (p.i == p.b.len()).then_some(v)
}

impl Json {
    /// The value of `key` when this is an object that has it.
    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(members) => members.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }

    pub(crate) fn members(&self) -> Option<&[(String, Json)]> {
        match self {
            Json::Obj(m) => Some(m),
            _ => None,
        }
    }
}

struct Parser<'a> {
    b: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }

    /// Consume `c` when it is next.
    fn eat(&mut self, c: u8) -> bool {
        let hit = self.peek() == Some(c);
        if hit {
            self.i += 1;
        }
        hit
    }

    fn ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.i += 1;
        }
    }

    fn lit(&mut self, word: &str, v: Json) -> Option<Json> {
        let end = self.i.checked_add(word.len())?;
        if self.b.get(self.i..end)? == word.as_bytes() {
            self.i = end;
            Some(v)
        } else {
            None
        }
    }

    fn value(&mut self, depth: usize) -> Option<Json> {
        if depth > MAX_DEPTH {
            return None;
        }
        match self.peek()? {
            b'{' => self.object(depth),
            b'[' => self.array(depth),
            b'"' => self.string().map(Json::Str),
            b't' => self.lit("true", Json::Bool(true)),
            b'f' => self.lit("false", Json::Bool(false)),
            b'n' => self.lit("null", Json::Null),
            b'-' | b'0'..=b'9' => self.number(),
            _ => None,
        }
    }

    fn object(&mut self, depth: usize) -> Option<Json> {
        self.i += 1; // `{`
        let mut members: Vec<(String, Json)> = Vec::new();
        // Keys seen so far, so a duplicate costs a lookup, not a scan.
        let mut keys: HashSet<String> = HashSet::new();
        self.ws();
        if self.eat(b'}') {
            return Some(Json::Obj(members));
        }
        loop {
            self.ws();
            let key = self.string()?;
            if !keys.insert(key.clone()) {
                return None;
            }
            self.ws();
            if !self.eat(b':') {
                return None;
            }
            self.ws();
            let v = self.value(depth + 1)?;
            members.push((key, v));
            self.ws();
            if self.eat(b',') {
                continue;
            }
            return self.eat(b'}').then_some(Json::Obj(members));
        }
    }

    fn array(&mut self, depth: usize) -> Option<Json> {
        self.i += 1; // `[`
        let mut items = Vec::new();
        self.ws();
        if self.eat(b']') {
            return Some(Json::Arr(items));
        }
        loop {
            self.ws();
            items.push(self.value(depth + 1)?);
            self.ws();
            if self.eat(b',') {
                continue;
            }
            return self.eat(b']').then_some(Json::Arr(items));
        }
    }

    fn number(&mut self) -> Option<Json> {
        let start = self.i;
        self.eat(b'-');
        if self.eat(b'0') {
            // A leading zero stands alone.
        } else if matches!(self.peek(), Some(b'1'..=b'9')) {
            self.digits();
        } else {
            return None;
        }
        if self.eat(b'.') && !self.digits() {
            return None;
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.i += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.i += 1;
            }
            if !self.digits() {
                return None;
            }
        }
        let text = std::str::from_utf8(self.b.get(start..self.i)?).ok()?;
        Some(Json::Num(text.to_string()))
    }

    /// Consume digits, answering whether there was at least one.
    fn digits(&mut self) -> bool {
        let start = self.i;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.i += 1;
        }
        self.i > start
    }

    fn hex4(&mut self) -> Option<u32> {
        let end = self.i.checked_add(4)?;
        let digits = std::str::from_utf8(self.b.get(self.i..end)?).ok()?;
        // `from_str_radix` would also accept a sign.
        if !digits.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        self.i = end;
        u32::from_str_radix(digits, 16).ok()
    }

    fn string(&mut self) -> Option<String> {
        if !self.eat(b'"') {
            return None;
        }
        let mut out = String::new();
        loop {
            // Copy a run of plain bytes at once; the input is valid UTF-8 and
            // the run ends at an ASCII byte, so it is on a char boundary.
            let start = self.i;
            while !matches!(self.peek()?, b'"' | b'\\' | 0..=0x1f) {
                self.i += 1;
            }
            out.push_str(std::str::from_utf8(self.b.get(start..self.i)?).ok()?);
            match self.peek()? {
                b'"' => {
                    self.i += 1;
                    return Some(out);
                }
                b'\\' => {
                    self.i += 1;
                    out.push(self.escape()?);
                }
                _ => return None, // a raw control character
            }
        }
    }

    fn escape(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.i += 1;
        Some(match c {
            b'"' => '"',
            b'\\' => '\\',
            b'/' => '/',
            b'b' => '\u{8}',
            b'f' => '\u{c}',
            b'n' => '\n',
            b'r' => '\r',
            b't' => '\t',
            b'u' => {
                let hi = self.hex4()?;
                match hi {
                    0xD800..=0xDBFF => {
                        // A high surrogate needs its low half right after.
                        if !(self.eat(b'\\') && self.eat(b'u')) {
                            return None;
                        }
                        let lo = self.hex4()?;
                        if !(0xDC00..=0xDFFF).contains(&lo) {
                            return None;
                        }
                        char::from_u32(0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00))?
                    }
                    0xDC00..=0xDFFF => return None, // a lone low surrogate
                    _ => char::from_u32(hi)?,
                }
            }
            _ => return None,
        })
    }
}

/// Dependency sections compared between a manifest and a lockfile importer.
const SECTIONS: [&str; 4] = [
    "dependencies",
    "devDependencies",
    "optionalDependencies",
    "peerDependencies",
];

/// name -> spec, per section, as written in the manifest. Empty sections are
/// never stored: an empty section and an absent one mean the same.
pub type Specs = BTreeMap<&'static str, BTreeMap<String, String>>;

/// Lockfiles larger than this are not read.
pub const MAX_LOCK_BYTES: u64 = 64 * 1024 * 1024;

/// `package.json` keys that change what an install resolves beyond the plain
/// dependency specs, so a lockfile matching the specs proves nothing.
const MANIFEST_BAILS: [&str; 6] = [
    "overrides",
    "resolutions",
    "pnpm",
    "workspaces",
    "bundleDependencies",
    "bundledDependencies",
];

/// Parse a package.json. Editors on Windows save one with a byte order mark,
/// which node accepts and strict JSON does not, so a leading U+FEFF is dropped.
pub fn parse_manifest(text: &str) -> Option<Json> {
    parse_json(text.strip_prefix('\u{feff}').unwrap_or(text))
}

/// The specs a package.json asks for, or `None` when the manifest uses
/// something this check cannot vouch for (`MANIFEST_BAILS`), or a section is
/// not an object of strings.
pub fn manifest_specs(package_json: &str) -> Option<Specs> {
    let doc = parse_manifest(package_json)?;
    doc.members()?;
    if MANIFEST_BAILS.iter().any(|k| doc.get(k).is_some()) {
        return None;
    }
    sections_of(&doc)
}

/// The non-empty dependency sections of a JSON object, each an object whose
/// values are all strings.
fn sections_of(obj: &Json) -> Option<Specs> {
    let mut specs = Specs::new();
    for section in SECTIONS {
        let Some(v) = obj.get(section) else { continue };
        let mut deps = BTreeMap::new();
        for (name, spec) in v.members()? {
            deps.insert(name.clone(), spec.as_str()?.to_string());
        }
        if !deps.is_empty() {
            specs.insert(section, deps);
        }
    }
    Some(specs)
}

/// Specs an npm lockfile (lockfileVersion 2 or 3) records for `importer`
/// (`""` for the lockfile's own dir, else a relative path like `apps/web`).
pub fn npm_specs(lock: &str, importer: &str) -> Option<Specs> {
    let doc = parse_json(lock)?;
    match doc.get("lockfileVersion")? {
        Json::Num(v) if v == "2" || v == "3" => {}
        _ => return None,
    }
    sections_of(doc.get("packages")?.get(importer)?)
}

/// Specs a pnpm lockfile (lockfileVersion `6.x` or `9.x`) records for
/// `importer` (`.` or a relative path like `apps/web`): each
/// `<section>: <name>: specifier: <spec>`. This is a line reader for pnpm's
/// own layout, not YAML: anything else in the importer gives `None`.
pub fn pnpm_specs(lock: &str, importer: &str) -> Option<Specs> {
    let mut lines = lock.lines().map(|l| l.strip_suffix('\r').unwrap_or(l));
    // `lockfileVersion:` is a top-level line, checked before anything else.
    let version = lines
        .clone()
        .find_map(|l| l.strip_prefix("lockfileVersion:"))?;
    let version = unquote(version.trim())?;
    if !(version.starts_with("6.") || version.starts_with("9.")) {
        return None;
    }
    lines.find(|l| l.trim_end() == "importers:")?;

    let mut found = false;
    let mut specs = Specs::new();
    let mut section: Option<&'static str> = None;
    let mut name: Option<String> = None;
    let mut spec_seen = false;
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let indent = line.len() - line.trim_start_matches(' ').len();
        if indent == 0 {
            break; // the next top-level key ends `importers:`
        }
        if indent == 2 {
            if found {
                break; // the next importer ends ours
            }
            let (key, rest) = split_key(&line[2..])?;
            if key == importer {
                found = true;
                // An importer with nothing to record is written `key: {}`.
                if !(rest.is_empty() || rest == "{}") {
                    return None;
                }
            }
            continue;
        }
        if !found {
            continue;
        }
        // Inside our importer: every line must be one we understand.
        if line.contains('\t') || line.trim_start().starts_with('#') {
            return None;
        }
        let (key, rest) = split_key(&line[indent..])?;
        match indent {
            4 => {
                finish_name(&mut name, &mut spec_seen)?;
                let known = SECTIONS
                    .iter()
                    .find(|s| **s == key && **s != "peerDependencies");
                section = Some(known.copied()?);
                if !rest.is_empty() {
                    return None; // flow style or an inline value
                }
            }
            6 => {
                finish_name(&mut name, &mut spec_seen)?;
                section?;
                if !rest.is_empty() {
                    return None;
                }
                name = Some(key);
            }
            8 => {
                name.as_ref()?;
                match key.as_str() {
                    "specifier" => {
                        if spec_seen {
                            return None;
                        }
                        spec_seen = true;
                        let spec = unquote(rest)?;
                        let deps = specs.entry(section?).or_default();
                        if deps.insert(name.clone()?, spec).is_some() {
                            return None; // the same name twice
                        }
                    }
                    "version" => {
                        unquote(rest)?;
                    }
                    _ => return None,
                }
            }
            _ => return None,
        }
    }
    finish_name(&mut name, &mut spec_seen)?;
    found.then_some(specs)
}

/// The catalogs and overrides a pnpm lockfile or workspace file defines: the
/// part of its settings that decides which versions are resolved.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PnpmResolution {
    /// catalog name -> package name -> spec.
    catalogs: BTreeMap<String, BTreeMap<String, String>>,
    /// override key -> value.
    overrides: BTreeMap<String, String>,
    /// (catalog, package) pairs the lockfile's importers resolve through a
    /// `catalog:` specifier. Only read from a lockfile.
    catalog_refs: BTreeSet<(String, String)>,
}

/// Top-level `pnpm-workspace.yaml` keys whose effect is fully recorded in the
/// lockfile (`catalog`, `catalogs`, `overrides`), or that do not change what is
/// resolved: `packages` globs, build permissions, and `patchedDependencies`
/// (the patch files are watched as inputs of their own). Any other key
/// (`packageExtensions`, `peerDependencyRules`, ...) may change resolution
/// without the lockfile saying so, so a file using one is never settled.
const SETTLE_KEYS: &[&str] = &[
    "packages",
    "catalog",
    "catalogs",
    "overrides",
    "onlyBuiltDependencies",
    "neverBuiltDependencies",
    "ignoredBuiltDependencies",
    "patchedDependencies",
];

/// Read `catalogs:` and `overrides:` out of a pnpm lockfile (`lockfileVersion`
/// 6.x or 9.x): `catalogs: <catalog>: <name>: specifier: <spec>` (the version
/// lines are skipped) and `overrides: <key>: <value>`. A missing section is
/// empty. `None` on any layout this line reader does not know.
pub fn pnpm_lock_resolution(lock: &str) -> Option<PnpmResolution> {
    let lines = lock.lines().map(|l| l.strip_suffix('\r').unwrap_or(l));
    let version = lines
        .clone()
        .find_map(|l| l.strip_prefix("lockfileVersion:"))?;
    let version = unquote(version.trim())?;
    if !(version.starts_with("6.") || version.starts_with("9.")) {
        return None;
    }
    let mut out = PnpmResolution::default();
    let mut section = "";
    // The catalog and dependency being read inside `catalogs:`.
    let mut catalog: Option<String> = None;
    let mut dep: Option<String> = None;
    let mut spec_seen = false;
    // The dependency being read inside `importers:`.
    let mut imp_dep: Option<String> = None;
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let indent = line.len() - line.trim_start_matches(' ').len();
        if indent == 0 {
            if dep.take().is_some() && !spec_seen {
                return None;
            }
            let (key, rest) = split_key(line)?;
            match key.as_str() {
                "importers" => {
                    if !rest.is_empty() {
                        return None;
                    }
                    section = "importers";
                }
                "catalogs" | "overrides" => {
                    // `{}` is an empty map; anything else inline is unknown.
                    if !(rest.is_empty() || rest == "{}") {
                        return None;
                    }
                    section = if key == "catalogs" {
                        "catalogs"
                    } else {
                        "overrides"
                    };
                    if rest == "{}" {
                        section = "";
                    }
                }
                _ => section = "",
            }
            continue;
        }
        if section.is_empty() {
            continue;
        }
        if line.contains('\t') || line.trim_start().starts_with('#') {
            return None;
        }
        let (key, rest) = split_key(&line[indent..])?;
        match (section, indent) {
            // Importer keys and their section keys: only the specifiers matter.
            ("importers", 2 | 4) => imp_dep = None,
            ("importers", 6) => {
                if !rest.is_empty() {
                    return None;
                }
                imp_dep = Some(key);
            }
            ("importers", 8) => {
                if key == "specifier" {
                    let spec = unquote(rest)?;
                    if let Some(cat) = spec.strip_prefix("catalog:") {
                        let cat = if cat.is_empty() { "default" } else { cat };
                        out.catalog_refs.insert((cat.to_string(), imp_dep.clone()?));
                    }
                }
            }
            ("overrides", 2) => {
                let value = unquote(rest)?;
                if out.overrides.insert(key, value).is_some() {
                    return None;
                }
            }
            ("catalogs", 2) => {
                if dep.take().is_some() && !spec_seen {
                    return None;
                }
                if !rest.is_empty() {
                    return None;
                }
                catalog = Some(key);
            }
            ("catalogs", 4) => {
                if dep.take().is_some() && !spec_seen {
                    return None;
                }
                if !rest.is_empty() {
                    return None;
                }
                catalog.as_ref()?;
                dep = Some(key);
                spec_seen = false;
            }
            ("catalogs", 6) => {
                dep.as_ref()?;
                match key.as_str() {
                    "specifier" => {
                        if spec_seen {
                            return None;
                        }
                        spec_seen = true;
                        let spec = unquote(rest)?;
                        let entry = out.catalogs.entry(catalog.clone()?).or_default();
                        if entry.insert(dep.clone()?, spec).is_some() {
                            return None;
                        }
                    }
                    "version" => {
                        unquote(rest)?;
                    }
                    _ => return None,
                }
            }
            _ => return None,
        }
    }
    if dep.is_some() && !spec_seen {
        return None;
    }
    Some(out)
}

/// The same read from `pnpm-workspace.yaml`: top-level `catalog:` (catalog
/// `default`), `catalogs:` and `overrides:`. `None` when the file uses a tab,
/// flow style, anchors or aliases, block scalars or an unexpected indent in
/// those sections, repeats a key, or has any top-level key outside
/// `SETTLE_KEYS`. Full-line comments are ignored.
pub fn pnpm_workspace_resolution(yaml: &str) -> Option<PnpmResolution> {
    let mut out = PnpmResolution::default();
    let mut section = "";
    let mut catalog: Option<String> = None;
    let mut seen_top: Vec<String> = Vec::new();
    for line in yaml.lines().map(|l| l.strip_suffix('\r').unwrap_or(l)) {
        if line.contains('\t') {
            return None;
        }
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let indent = line.len() - line.trim_start_matches(' ').len();
        if indent == 0 {
            // A list item at the top level belongs to a key above it.
            if line.starts_with("- ") {
                continue;
            }
            let (key, rest) = split_key(line)?;
            if !SETTLE_KEYS.contains(&key.as_str()) || seen_top.contains(&key) {
                return None;
            }
            seen_top.push(key.clone());
            section = "";
            if matches!(key.as_str(), "catalog" | "catalogs" | "overrides") {
                // `{}` is an empty map; any other inline value is flow style.
                match rest {
                    "" => {
                        section = match key.as_str() {
                            "catalog" => "catalog",
                            "catalogs" => "catalogs",
                            _ => "overrides",
                        }
                    }
                    "{}" => {}
                    _ => return None,
                }
            }
            catalog = None;
            continue;
        }
        // Lines under keys that are not parsed (globs, build permissions,
        // patches) cannot change what is resolved.
        if section.is_empty() {
            continue;
        }
        let (key, rest) = split_key(&line[indent..])?;
        match (section, indent) {
            ("overrides", 2) => {
                if out.overrides.insert(key, unquote(rest)?).is_some() {
                    return None;
                }
            }
            ("catalog", 2) => {
                let entry = out.catalogs.entry("default".to_string()).or_default();
                if entry.insert(key, unquote(rest)?).is_some() {
                    return None;
                }
            }
            ("catalogs", 2) => {
                if !rest.is_empty() {
                    return None;
                }
                catalog = Some(key);
            }
            ("catalogs", 4) => {
                let entry = out.catalogs.entry(catalog.clone()?).or_default();
                if entry.insert(key, unquote(rest)?).is_some() {
                    return None;
                }
            }
            _ => return None,
        }
    }
    // `catalog:` and `catalogs: {default: ...}` would define one catalog twice.
    Some(out)
}

/// Does the workspace file leave resolution as the lockfile recorded it? The
/// overrides must be equal. Every catalog entry the lockfile recorded must
/// have the same spec in the file; entries the file adds that the lockfile
/// does not list are unused (pnpm records only catalog entries something
/// depends on). `false` when either side cannot be read.
pub fn pnpm_yaml_agrees(lock: &str, yaml: &str) -> bool {
    let (Some(lock), Some(yaml)) = (pnpm_lock_resolution(lock), pnpm_workspace_resolution(yaml))
    else {
        return false;
    };
    let recorded = |cat: &str, name: &str| lock.catalogs.get(cat).and_then(|c| c.get(name));
    lock.overrides == yaml.overrides
        // Every catalog entry an importer uses must be recorded, so a lockfile
        // with a missing `catalogs:` section cannot agree by having nothing.
        && lock.catalog_refs.iter().all(|(cat, name)| {
            recorded(cat, name).is_some_and(|spec| {
                yaml.catalogs.get(cat).and_then(|c| c.get(name)) == Some(spec)
            })
        })
        && lock.catalogs.iter().all(|(cat, entries)| {
            entries
                .iter()
                .all(|(name, spec)| yaml.catalogs.get(cat).and_then(|c| c.get(name)) == Some(spec))
        })
}

/// Close the dependency being read: it must have had a specifier.
fn finish_name(name: &mut Option<String>, spec_seen: &mut bool) -> Option<()> {
    if name.take().is_some() && !*spec_seen {
        return None;
    }
    *spec_seen = false;
    Some(())
}

/// Split `key: rest` where the key is bare, `'single'` or `"double"` quoted.
/// `None` when the line is not that shape or uses escapes this reader does not
/// handle. The rest is trimmed.
pub(crate) fn split_key(line: &str) -> Option<(String, &str)> {
    let (key, after) = match line.chars().next()? {
        q @ ('\'' | '"') => {
            let body = &line[1..];
            let end = body.find(q)?;
            let key = &body[..end];
            if key.contains('\\') || body[end + 1..].starts_with(q) {
                return None; // an escape sequence
            }
            (key.to_string(), &body[end + 1..])
        }
        _ => {
            let end = line.find(':')?;
            let key = &line[..end];
            // `>` only starts a block scalar; inside a key it is pnpm's override
            // path separator (`pkg@1>dep`).
            if key.is_empty()
                || key.starts_with('>')
                || key.contains([' ', '#', '{', '[', '&', '*', '|', '!'])
            {
                return None;
            }
            (key.to_string(), &line[end..])
        }
    };
    let rest = after.strip_prefix(':')?;
    // After the colon comes nothing, or a space and then the value.
    if !(rest.is_empty() || rest.starts_with(' ')) {
        return None;
    }
    Some((key, rest.trim()))
}

/// A YAML scalar as pnpm writes it: bare or in one layer of matching quotes.
/// `None` for flow collections, block scalars, anchors, aliases, tags,
/// comments and escapes.
pub(crate) fn unquote(v: &str) -> Option<String> {
    let v = v.trim();
    let first = v.chars().next()?;
    match first {
        '\'' | '"' => {
            let inner = v.strip_prefix(first)?.strip_suffix(first)?;
            // The quote char inside means an escape or a different string.
            if inner.contains(first) || inner.contains('\\') {
                return None;
            }
            Some(inner.to_string())
        }
        '{' | '[' | '|' | '>' | '&' | '*' | '!' | '#' | '%' | '@' | '`' => None,
        _ => (!v.contains(" #") && !yaml_coerces(v)).then(|| v.to_string()),
    }
}

/// Would YAML read this bare scalar as something other than the same string
/// (null, a boolean, a number)? `1.10` is the float 1.1 to YAML, so a bare
/// `1.10` and a quoted `'1.10'` must not compare equal. pnpm quotes such
/// values, so refusing them only affects hand-edited files, which then stay
/// locked. YAML 1.1 booleans (`yes`, `on`, ...) count too, to be safe.
fn yaml_coerces(v: &str) -> bool {
    let lower = v.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "~" | "null"
            | "true"
            | "false"
            | "yes"
            | "no"
            | "on"
            | "off"
            | "y"
            | "n"
            | ".inf"
            | "+.inf"
            | "-.inf"
            | ".nan"
    ) {
        return true;
    }
    let unsigned = lower.trim_start_matches(['+', '-']);
    if ["0x", "0o", "0b"].iter().any(|p| unsigned.starts_with(p)) {
        return true;
    }
    let digits: String = unsigned.chars().filter(|&c| c != '_').collect();
    digits
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_digit() || c == '.')
        && digits.parse::<f64>().is_ok()
}

/// Does the lockfile at `lock_path` record the same dependency specs as the
/// manifest, for the project at `importer` (its path relative to the
/// lockfile's dir, `""` or `"."` for the lockfile's own dir)? Only npm and
/// pnpm lockfiles are understood; anything else, and anything unparsable, is
/// `false`.
pub fn lock_matches(
    lock_path: &Path,
    lock_text: &str,
    importer: &str,
    manifest_text: &str,
) -> bool {
    let root = importer.is_empty() || importer == ".";
    let name = lock_path.file_name().and_then(|n| n.to_str());
    let (lock, is_pnpm) = match name {
        Some("package-lock.json" | "npm-shrinkwrap.json") => (
            npm_specs(lock_text, if root { "" } else { importer }),
            false,
        ),
        Some("pnpm-lock.yaml") => (
            pnpm_specs(lock_text, if root { "." } else { importer }),
            true,
        ),
        _ => return false,
    };
    let (Some(lock), Some(manifest)) = (lock, manifest_specs(manifest_text)) else {
        return false;
    };
    // pnpm does not list peer dependencies per importer, so it cannot vouch.
    if is_pnpm && manifest.contains_key("peerDependencies") {
        return false;
    }
    lock == manifest
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(members: Vec<(&str, Json)>) -> Json {
        Json::Obj(
            members
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect(),
        )
    }

    #[test]
    fn scalars_and_nesting() {
        assert_eq!(parse_json("null"), Some(Json::Null));
        assert_eq!(parse_json(" true "), Some(Json::Bool(true)));
        assert_eq!(parse_json("false"), Some(Json::Bool(false)));
        assert_eq!(parse_json("-12.5e+3"), Some(Json::Num("-12.5e+3".into())));
        assert_eq!(parse_json("0"), Some(Json::Num("0".into())));
        assert_eq!(parse_json("\"a\""), Some(Json::Str("a".into())));
        assert_eq!(parse_json("[]"), Some(Json::Arr(vec![])));
        assert_eq!(parse_json("{}"), Some(obj(vec![])));
        let doc = parse_json("{\"a\": [1, {\"b\": null}], \"c\": \"d\"}\n").unwrap();
        assert_eq!(doc.get("c").and_then(Json::as_str), Some("d"));
        assert_eq!(
            doc.get("a"),
            Some(&Json::Arr(vec![
                Json::Num("1".into()),
                obj(vec![("b", Json::Null)])
            ]))
        );
        assert_eq!(doc.get("missing"), None);
        assert_eq!(Json::Null.get("a"), None);
    }

    #[test]
    fn string_escapes() {
        let s = |t: &str| parse_json(t).and_then(|j| j.as_str().map(str::to_string));
        assert_eq!(
            s(r#""a\"b\\c\/d\b\f\n\r\t""#).unwrap(),
            "a\"b\\c/d\u{8}\u{c}\n\r\t"
        );
        assert_eq!(s(r#""Aé""#).unwrap(), "Aé");
        // A surrogate pair is one char outside the BMP.
        assert_eq!(s(r#""😀""#).unwrap(), "😀");
        // Raw UTF-8 passes through.
        assert_eq!(s("\"日本\"").unwrap(), "日本");
        // A lone surrogate, either half, is an error.
        assert_eq!(s(r#""\ud83d""#), None);
        assert_eq!(s(r#""\ud83dx""#), None);
        assert_eq!(s(r#""\ude00""#), None);
        assert_eq!(s(r#""\ud83dA""#), None);
        // Bad escapes and bad hex.
        assert_eq!(s(r#""\x""#), None);
        assert_eq!(s(r#""\u12""#), None);
        assert_eq!(s(r#""\u+123""#), None);
        // A raw control character is not allowed inside a string.
        assert_eq!(s("\"a\nb\""), None);
    }

    #[test]
    fn malformed_input_is_none() {
        for bad in [
            "",
            "{",
            "[1,]",
            "{\"a\":1,}",
            "{\"a\" 1}",
            "{a:1}",
            "[1 2]",
            "\"abc",
            "tru",
            "nul",
            "bare",
            "01",
            "1.",
            "-",
            "1e",
            ".5",
            "+1",
            "{} {}",
            "[] x",
            "'a'",
            "\u{feff}{}",
        ] {
            assert_eq!(parse_json(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn deep_nesting_is_refused_without_overflow() {
        let nest = |n: usize| format!("{}{}", "[".repeat(n), "]".repeat(n));
        assert!(parse_json(&nest(MAX_DEPTH)).is_some());
        assert_eq!(parse_json(&nest(200)), None);
        let objs = format!("{}1{}", "{\"a\":".repeat(200), "}".repeat(200));
        assert_eq!(parse_json(&objs), None);
        // Far deeper than any stack would take, and unclosed.
        assert_eq!(parse_json(&"[".repeat(100_000)), None);
    }

    #[test]
    fn duplicate_keys_are_refused() {
        assert_eq!(parse_json(r#"{"a":1,"a":2}"#), None);
        assert_eq!(parse_json(r#"{"a":{"b":1,"b":1}}"#), None);
        // The same key in different objects is fine.
        assert!(parse_json(r#"{"a":{"b":1},"c":{"b":2}}"#).is_some());
        // Keys that differ only by escape are the same key.
        assert_eq!(parse_json(r#"{"a":1,"a":2}"#), None);
    }

    // Trimmed copies of what npm 11.19 and pnpm 12.16 wrote (offline `file:`
    // and workspace deps), the shapes `lock_matches` must read.

    const NPM_SINGLE: &str = r#"{
  "name": "single",
  "version": "1.0.0",
  "lockfileVersion": 3,
  "requires": true,
  "packages": {
    "": {
      "name": "single",
      "version": "1.0.0",
      "dependencies": {
        "@s/x": "file:../libs/sx",
        "a": "file:../libs/a"
      },
      "devDependencies": {
        "b": "file:../libs/b"
      },
      "optionalDependencies": {
        "c": "file:../libs/c"
      }
    },
    "../libs/a": { "version": "1.0.0" },
    "node_modules/a": { "resolved": "../libs/a", "link": true }
  }
}
"#;

    const SINGLE_JSON: &str = r#"{
  "name": "single",
  "version": "1.0.1",
  "dependencies": { "a": "file:../libs/a", "@s/x": "file:../libs/sx" },
  "devDependencies": { "b": "file:../libs/b" },
  "optionalDependencies": { "c": "file:../libs/c" }
}"#;

    const NPM_WS: &str = r#"{
  "name": "root",
  "version": "1.0.0",
  "lockfileVersion": 3,
  "requires": true,
  "packages": {
    "": {
      "name": "root",
      "version": "1.0.0",
      "workspaces": ["apps/*", "packages/*"]
    },
    "apps/api": {
      "version": "1.0.0",
      "dependencies": { "a": "file:../../libs/a" }
    },
    "apps/web": {
      "version": "1.0.0",
      "dependencies": { "@s/x": "^1.0.0" },
      "devDependencies": { "b": "file:../../libs/b" }
    },
    "packages/sx": { "name": "@s/x", "version": "1.2.0" }
  }
}"#;

    const WEB_JSON: &str = r#"{
  "name": "web",
  "version": "1.0.1",
  "dependencies": { "@s/x": "^1.0.0" },
  "devDependencies": { "b": "file:../../libs/b" }
}"#;

    const PNPM_SINGLE: &str = "lockfileVersion: '9.0'

settings:
  autoInstallPeers: true
  excludeLinksFromLockfile: false

importers:

  .:
    dependencies:
      '@s/x':
        specifier: file:../libs/sx
        version: file:../libs/sx
      a:
        specifier: file:../libs/a
        version: file:../libs/a
    devDependencies:
      b:
        specifier: file:../libs/b
        version: file:../libs/b
    optionalDependencies:
      c:
        specifier: file:../libs/c
        version: file:../libs/c

packages:

  '@s/x@file:../libs/sx':
    resolution: {directory: ../libs/sx, type: directory}
";

    const PNPM_WS: &str = "lockfileVersion: '9.0'

settings:
  autoInstallPeers: true
  excludeLinksFromLockfile: false

importers:

  .: {}

  apps/api:
    dependencies:
      a:
        specifier: file:../../libs/a
        version: file:libs/a

  apps/web:
    dependencies:
      '@s/x':
        specifier: ^1.0.0
        version: link:../../packages/sx
    devDependencies:
      b:
        specifier: file:../../libs/b
        version: file:libs/b

  packages/sx: {}

packages:

  a@file:libs/a:
    resolution: {directory: libs/a, type: directory}
";

    fn npm(lock: &str, importer: &str, manifest: &str) -> bool {
        lock_matches(Path::new("/p/package-lock.json"), lock, importer, manifest)
    }

    fn pnpm(lock: &str, importer: &str, manifest: &str) -> bool {
        lock_matches(Path::new("/p/pnpm-lock.yaml"), lock, importer, manifest)
    }

    fn specs(pairs: &[(&'static str, &[(&str, &str)])]) -> Specs {
        pairs
            .iter()
            .map(|(s, deps)| {
                let deps = deps.iter().map(|(n, v)| (n.to_string(), v.to_string()));
                (*s, deps.collect())
            })
            .collect()
    }

    #[test]
    fn reads_what_the_tools_wrote() {
        let single = specs(&[
            (
                "dependencies",
                &[("@s/x", "file:../libs/sx"), ("a", "file:../libs/a")],
            ),
            ("devDependencies", &[("b", "file:../libs/b")]),
            ("optionalDependencies", &[("c", "file:../libs/c")]),
        ]);
        assert_eq!(manifest_specs(SINGLE_JSON), Some(single.clone()));
        assert_eq!(npm_specs(NPM_SINGLE, ""), Some(single.clone()));
        assert_eq!(pnpm_specs(PNPM_SINGLE, "."), Some(single));
        let web = specs(&[
            ("dependencies", &[("@s/x", "^1.0.0")]),
            ("devDependencies", &[("b", "file:../../libs/b")]),
        ]);
        assert_eq!(npm_specs(NPM_WS, "apps/web"), Some(web.clone()));
        assert_eq!(pnpm_specs(PNPM_WS, "apps/web"), Some(web));
        let api = specs(&[("dependencies", &[("a", "file:../../libs/a")])]);
        assert_eq!(npm_specs(NPM_WS, "apps/api"), Some(api.clone()));
        assert_eq!(pnpm_specs(PNPM_WS, "apps/api"), Some(api));
        // An importer with nothing to record: `.: {}` in pnpm.
        assert_eq!(pnpm_specs(PNPM_WS, "."), Some(Specs::new()));
        assert_eq!(pnpm_specs(PNPM_WS, "packages/sx"), Some(Specs::new()));
    }

    #[test]
    fn a_manifest_with_a_byte_order_mark_is_read() {
        let bom = format!("\u{feff}{SINGLE_JSON}");
        assert_eq!(manifest_specs(&bom), manifest_specs(SINGLE_JSON));
        assert!(manifest_specs(&bom).is_some());
        assert!(npm(NPM_SINGLE, "", &bom));
        assert!(pnpm(PNPM_SINGLE, ".", &bom));
        // Only a leading one, and only on a manifest: the JSON reader is strict.
        assert_eq!(manifest_specs(&format!("{SINGLE_JSON}\u{feff}")), None);
        assert_eq!(
            manifest_specs(&format!("\u{feff}\u{feff}{SINGLE_JSON}")),
            None
        );
        assert_eq!(parse_json(&bom), None);
        assert!(parse_manifest(&bom).is_some());
    }

    #[test]
    fn a_version_bump_alone_matches() {
        assert!(npm(NPM_SINGLE, "", SINGLE_JSON));
        assert!(pnpm(PNPM_SINGLE, ".", SINGLE_JSON));
        assert!(pnpm(PNPM_SINGLE, "", SINGLE_JSON));
        // A workspace member against the shared lockfile.
        assert!(npm(NPM_WS, "apps/web", WEB_JSON));
        assert!(pnpm(PNPM_WS, "apps/web", WEB_JSON));
        // The pnpm workspace root has no dependencies of its own.
        assert!(pnpm(PNPM_WS, ".", r#"{"name":"root","version":"2.0.0"}"#));
    }

    fn change(from: &str, to: &str) -> String {
        assert!(SINGLE_JSON.contains(from), "{from}");
        SINGLE_JSON.replace(from, to)
    }

    #[test]
    fn a_dependency_change_does_not_match() {
        let cases = [
            // range changed, in each section
            change(r#""a": "file:../libs/a""#, r#""a": "file:../libs/a2""#),
            change(r#""b": "file:../libs/b""#, r#""b": "^1.0.0""#),
            change(r#""c": "file:../libs/c""#, r#""c": "file:../libs/c2""#),
            // added, in each section
            change(
                r#""a": "file:../libs/a""#,
                r#""a": "file:../libs/a", "z": "^1""#,
            ),
            change(
                r#""b": "file:../libs/b""#,
                r#""b": "file:../libs/b", "z": "^1""#,
            ),
            change(
                r#""c": "file:../libs/c""#,
                r#""c": "file:../libs/c", "z": "^1""#,
            ),
            // removed, in each section
            change(r#""a": "file:../libs/a", "#, ""),
            change(r#""devDependencies": { "b": "file:../libs/b" },"#, ""),
            change(
                ",\n  \"optionalDependencies\": { \"c\": \"file:../libs/c\" }",
                "",
            ),
            // renamed
            change(r#""a": "file:../libs/a""#, r#""a2": "file:../libs/a""#),
        ];
        for m in &cases {
            assert!(!npm(NPM_SINGLE, "", m), "npm: {m}");
            assert!(!pnpm(PNPM_SINGLE, ".", m), "pnpm: {m}");
        }
        // A whole new section.
        let m = change(
            r#""devDependencies""#,
            r#""peerDependencies": {"p":"1"}, "devDependencies""#,
        );
        assert!(!npm(NPM_SINGLE, "", &m));
        // The lockfile of another project does not vouch.
        assert!(!npm(NPM_WS, "apps/api", WEB_JSON));
        assert!(!pnpm(PNPM_WS, "apps/api", WEB_JSON));
        assert!(!npm(NPM_WS, "apps/nope", WEB_JSON));
        assert!(!pnpm(PNPM_WS, "apps/nope", WEB_JSON));
    }

    #[test]
    fn an_empty_section_equals_an_absent_one() {
        // Manifest side: an empty section, none in the lockfile.
        let m = change(
            r#""devDependencies": { "b": "file:../libs/b" },"#,
            r#""devDependencies": { "b": "file:../libs/b" }, "peerDependencies": {},"#,
        );
        assert!(npm(NPM_SINGLE, "", &m));
        assert!(pnpm(PNPM_SINGLE, ".", &m));
        // Lockfile side: an empty section, none in the manifest.
        let lock = NPM_SINGLE.replace(
            r#""optionalDependencies": {"#,
            r#""peerDependencies": {}, "optionalDependencies": {"#,
        );
        assert_ne!(lock, NPM_SINGLE);
        assert!(npm(&lock, "", SINGLE_JSON));
        // pnpm can write a section with no names.
        let lock = PNPM_WS.replace(
            "  apps/api:\n    dependencies:",
            "  apps/api:\n    optionalDependencies:\n    dependencies:",
        );
        assert!(pnpm(
            &lock,
            "apps/api",
            r#"{"dependencies":{"a":"file:../../libs/a"}}"#
        ));
        // A manifest whose only sections are empty matches an empty importer.
        assert!(pnpm(
            PNPM_WS,
            ".",
            r#"{"dependencies":{},"devDependencies":{}}"#
        ));
    }

    #[test]
    fn manifests_this_check_cannot_vouch_for_do_not_match() {
        for key in [
            r#""overrides": {"x": "1"}"#,
            r#""resolutions": {"x": "1"}"#,
            r#""pnpm": {"overrides": {}}"#,
            r#""workspaces": ["apps/*"]"#,
            r#""bundleDependencies": ["a"]"#,
            r#""bundledDependencies": ["a"]"#,
        ] {
            let m = change(
                r#""name": "single","#,
                &format!(r#""name": "single", {key},"#),
            );
            assert_eq!(manifest_specs(&m), None, "{key}");
            assert!(!npm(NPM_SINGLE, "", &m), "{key}");
            assert!(!pnpm(PNPM_SINGLE, ".", &m), "{key}");
        }
        // A section that is not an object of strings.
        for bad in [
            r#"{"dependencies": []}"#,
            r#"{"dependencies": {"a": 1}}"#,
            r#"{"dependencies": "a"}"#,
            "[]",
            "not json",
            r#"{"dependencies": {"a": "1", "a": "2"}}"#,
        ] {
            assert_eq!(manifest_specs(bad), None, "{bad}");
        }
    }

    #[test]
    fn npm_lockfile_versions_and_shapes() {
        let v1 = NPM_SINGLE.replace(r#""lockfileVersion": 3"#, r#""lockfileVersion": 1"#);
        assert!(!npm(&v1, "", SINGLE_JSON));
        let v2 = NPM_SINGLE.replace(r#""lockfileVersion": 3"#, r#""lockfileVersion": 2"#);
        assert!(npm(&v2, "", SINGLE_JSON));
        let none = NPM_SINGLE.replace(r#""lockfileVersion": 3,"#, "");
        assert!(!npm(&none, "", SINGLE_JSON));
        let v4 = NPM_SINGLE.replace(r#""lockfileVersion": 3"#, r#""lockfileVersion": 4"#);
        assert!(!npm(&v4, "", SINGLE_JSON));
        // No `packages` map (a v1 shape), a broken file, a duplicate key.
        assert!(!npm(r#"{"lockfileVersion": 3}"#, "", SINGLE_JSON));
        assert!(!npm(&NPM_SINGLE[..200], "", SINGLE_JSON));
        let dup = NPM_SINGLE.replace(r#""requires": true,"#, r#""requires": true, "name": "x","#);
        assert!(!npm(&dup, "", SINGLE_JSON));
        // npm-shrinkwrap.json is the same format.
        let shrink = Path::new("/p/npm-shrinkwrap.json");
        assert!(lock_matches(shrink, NPM_SINGLE, "", SINGLE_JSON));
    }

    #[test]
    fn pnpm_layouts_it_does_not_know_do_not_match() {
        let ok = |lock: &str| pnpm(lock, ".", SINGLE_JSON);
        assert!(ok(PNPM_SINGLE));
        // Versions.
        let v6 = PNPM_SINGLE.replace("'9.0'", "'6.0'");
        assert!(ok(&v6));
        // A bare 9.0 is the number 9 to YAML; pnpm always quotes it.
        assert!(!ok(&PNPM_SINGLE.replace("'9.0'", "9.0")));
        assert!(ok(&PNPM_SINGLE.replace("'9.0'", "\"9.0\"")));
        for v in ["'5.4'", "'7.0'", "'10.0'", "9", "''"] {
            assert!(!ok(&PNPM_SINGLE.replace("'9.0'", v)), "{v}");
        }
        assert!(!ok(&PNPM_SINGLE.replace("lockfileVersion: '9.0'\n", "")));
        // v5 wrote a `specifiers:` map next to `dependencies:`.
        let v5 = PNPM_SINGLE.replace(
            "    dependencies:",
            "    specifiers:\n      a: file:../libs/a\n    dependencies:",
        );
        assert!(!ok(&v5));
        // An unexpected indent anywhere in the importer.
        assert!(!ok(&PNPM_SINGLE.replace(
            "        specifier: file:../libs/a",
            "         specifier: file:../libs/a"
        )));
        assert!(!ok(&PNPM_SINGLE.replace("      a:\n", "     a:\n")));
        assert!(!ok(
            &PNPM_SINGLE.replace("    devDependencies:", "   devDependencies:")
        ));
        assert!(!ok(&PNPM_SINGLE.replace(
            "        version: file:../libs/b",
            "          version: file:../libs/b"
        )));
        // Tabs, flow style, block scalars, anchors and aliases, comments.
        assert!(!ok(&PNPM_SINGLE.replace(
            "        version: file:../libs/b",
            "        version:\tfile:../libs/b"
        )));
        assert!(!ok(
            &PNPM_SINGLE.replace("specifier: file:../libs/b", "specifier: {x: 1}")
        ));
        assert!(!ok(&PNPM_SINGLE.replace(
            "specifier: file:../libs/b",
            "specifier: [file:../libs/b]"
        )));
        assert!(!ok(&PNPM_SINGLE.replace(
            "specifier: file:../libs/b",
            "specifier: |\n          file:../libs/b"
        )));
        assert!(!ok(
            &PNPM_SINGLE.replace("specifier: file:../libs/b", "specifier: >")
        ));
        assert!(!ok(&PNPM_SINGLE.replace(
            "specifier: file:../libs/b",
            "specifier: &x file:../libs/b"
        )));
        assert!(!ok(
            &PNPM_SINGLE.replace("specifier: file:../libs/b", "specifier: *x")
        ));
        assert!(!ok(&PNPM_SINGLE.replace(
            "specifier: file:../libs/b",
            "specifier: file:../libs/b # note"
        )));
        assert!(!ok(&PNPM_SINGLE.replace(
            "    devDependencies:",
            "    # note\n    devDependencies:"
        )));
        assert!(!ok(
            &PNPM_SINGLE.replace("    devDependencies:", "    devDependencies: {}")
        ));
        // Keys this reader does not know inside the importer.
        assert!(!ok(&PNPM_SINGLE.replace(
            "    devDependencies:",
            "    dependenciesMeta:\n      b:\n        injected: true\n    devDependencies:"
        )));
        assert!(!ok(&PNPM_SINGLE.replace(
            "        version: file:../libs/b",
            "        version: file:../libs/b\n        extra: 1"
        )));
        // A dependency with no specifier, or two.
        assert!(!ok(
            &PNPM_SINGLE.replace("        specifier: file:../libs/b\n", "")
        ));
        let twice = PNPM_SINGLE.replace(
            "        specifier: file:../libs/b\n",
            "        specifier: file:../libs/b\n        specifier: file:../libs/b\n",
        );
        assert!(!ok(&twice));
        // The same name twice in one section.
        let dup = PNPM_SINGLE.replace("      a:\n        specifier: file:../libs/a\n        version: file:../libs/a\n", "      a:\n        specifier: file:../libs/a\n        version: file:../libs/a\n      a:\n        specifier: file:../libs/a\n        version: file:../libs/a\n");
        assert!(!ok(&dup));
        // Windows line endings are the same layout.
        assert!(ok(&PNPM_SINGLE.replace('\n', "\r\n")));
        // Quote styles.
        assert!(ok(&PNPM_SINGLE.replace(
            "specifier: file:../libs/b",
            "specifier: 'file:../libs/b'"
        )));
        assert!(ok(&PNPM_SINGLE.replace(
            "specifier: file:../libs/b",
            "specifier: \"file:../libs/b\""
        )));
        assert!(ok(&PNPM_SINGLE.replace("'@s/x':", "\"@s/x\":")));
        assert!(!ok(&PNPM_SINGLE.replace(
            "specifier: file:../libs/b",
            "specifier: 'file:../libs/b\""
        )));
        assert!(!ok(&PNPM_SINGLE.replace(
            "specifier: file:../libs/b",
            "specifier: 'file:''../libs/b'"
        )));
        assert!(!ok(&PNPM_SINGLE.replace("'@s/x':", "'@s/x'x:")));
        // The importer is looked up by its exact key.
        assert_eq!(pnpm_specs(PNPM_SINGLE, "nope"), None);
        assert_eq!(pnpm_specs("lockfileVersion: '9.0'\n", "."), None);
        let quoted = PNPM_WS.replace("  apps/web:", "  'apps/web':");
        assert!(pnpm(&quoted, "apps/web", WEB_JSON));
        let quoted = PNPM_WS.replace("  apps/web:", "  \"apps/web\":");
        assert!(pnpm(&quoted, "apps/web", WEB_JSON));
        // The importer ends at the next top-level key.
        assert_eq!(pnpm_specs(PNPM_WS, "packages/sx"), Some(Specs::new()));
    }

    #[test]
    fn pnpm_peer_dependencies_are_never_vouched_for() {
        let m = SINGLE_JSON.replace(
            r#""name": "single","#,
            r#""name": "single", "peerDependencies": {"react": "^18"},"#,
        );
        assert!(!pnpm(PNPM_SINGLE, ".", &m));
        // With peers listed in the lockfile's own section it still fails.
        let lock = PNPM_SINGLE.replace(
            "    optionalDependencies:",
            "    peerDependencies:\n      react:\n        specifier: ^18\n        version: 18.0.0\n    optionalDependencies:",
        );
        assert!(!pnpm(&lock, ".", &m));
        // npm records them, so npm can compare.
        let lock = NPM_SINGLE.replace(
            r#""optionalDependencies": {"#,
            r#""peerDependencies": {"react": "^18"}, "optionalDependencies": {"#,
        );
        assert!(npm(&lock, "", &m));
    }

    #[test]
    fn other_lockfile_names_never_match() {
        for name in [
            "bun.lock",
            "bun.lockb",
            "yarn.lock",
            "composer.lock",
            "uv.lock",
            "",
        ] {
            let p = Path::new("/p").join(name);
            assert!(!lock_matches(&p, NPM_SINGLE, "", SINGLE_JSON), "{name}");
            assert!(!lock_matches(&p, PNPM_SINGLE, ".", SINGLE_JSON), "{name}");
        }
        // A lockfile's format is told by its name: npm text under a pnpm name.
        assert!(!pnpm(NPM_SINGLE, ".", SINGLE_JSON));
        assert!(!npm(PNPM_SINGLE, "", SINGLE_JSON));
    }

    // What pnpm 12.16 wrote for this workspace file (offline `file:` deps; the
    // `unused` catalog entry is not in the lockfile).
    const WS_YAML: &str = "catalog:
  a: file:../pkgs/a1
  unused: file:../pkgs/u1
catalogs:
  x:
    b: file:../pkgs/b1
overrides:
  '@s/y': file:../pkgs/s2
  z>x: file:../pkgs/x1
";

    const WS_LOCK: &str = "lockfileVersion: '9.0'

settings:
  autoInstallPeers: true
  excludeLinksFromLockfile: false

catalogs:
  default:
    a:
      specifier: file:../pkgs/a1
      version: file:../pkgs/a1
  x:
    b:
      specifier: file:../pkgs/b1
      version: file:../pkgs/b1

overrides:
  '@s/y': file:../pkgs/s2
  z>x: file:../pkgs/x1

importers:

  .:
    dependencies:
      a:
        specifier: 'catalog:'
        version: file:../pkgs/a1

packages:

  a@file:../pkgs/a1:
    resolution: {directory: ../pkgs/a1, type: directory}
";

    fn res(catalogs: &[(&str, &[(&str, &str)])], overrides: &[(&str, &str)]) -> PnpmResolution {
        PnpmResolution {
            catalogs: catalogs
                .iter()
                .map(|(c, e)| {
                    let e = e.iter().map(|(n, v)| (n.to_string(), v.to_string()));
                    (c.to_string(), e.collect())
                })
                .collect(),
            overrides: overrides
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            catalog_refs: BTreeSet::new(),
        }
    }

    /// The (catalog, package) pairs, for asserting `catalog_refs`.
    fn refs(pairs: &[(&str, &str)]) -> BTreeSet<(String, String)> {
        pairs
            .iter()
            .map(|(c, n)| (c.to_string(), n.to_string()))
            .collect()
    }

    #[test]
    fn reads_catalogs_and_overrides_from_a_lockfile() {
        let want = res(
            &[
                ("default", &[("a", "file:../pkgs/a1")]),
                ("x", &[("b", "file:../pkgs/b1")]),
            ],
            &[("@s/y", "file:../pkgs/s2"), ("z>x", "file:../pkgs/x1")],
        );
        let mut want = want;
        want.catalog_refs = pnpm_lock_resolution(WS_LOCK).unwrap().catalog_refs;
        assert_eq!(pnpm_lock_resolution(WS_LOCK), Some(want));
        // No sections at all: both empty.
        assert_eq!(pnpm_lock_resolution(PNPM_SINGLE), Some(res(&[], &[])));
        // A missing `overrides:` is an empty map, and so is `{}`.
        let no_over = WS_LOCK.replace(
            "overrides:\n  '@s/y': file:../pkgs/s2\n  z>x: file:../pkgs/x1\n\n",
            "",
        );
        assert_eq!(pnpm_lock_resolution(&no_over).unwrap().overrides.len(), 0);
        let empty = WS_LOCK.replace("overrides:\n  '@s/y'", "overrides: {}\nzz:\n  '@s/y'");
        assert!(pnpm_lock_resolution(&empty).unwrap().overrides.is_empty());
        assert_eq!(
            pnpm_lock_resolution("lockfileVersion: '9.0'\ncatalogs: {}\n"),
            Some(res(&[], &[]))
        );
        // Quote styles on keys and values.
        let quoted = WS_LOCK.replace("'@s/y': file:../pkgs/s2", "\"@s/y\": 'file:../pkgs/s2'");
        assert_eq!(pnpm_lock_resolution(&quoted), pnpm_lock_resolution(WS_LOCK));
        // v6 is read the same way; other versions are not.
        assert!(pnpm_lock_resolution(&WS_LOCK.replace("'9.0'", "'6.0'")).is_some());
        assert_eq!(
            pnpm_lock_resolution(&WS_LOCK.replace("'9.0'", "'5.4'")),
            None
        );
        assert_eq!(
            pnpm_lock_resolution(&WS_LOCK.replace("lockfileVersion: '9.0'\n", "")),
            None
        );
        assert!(pnpm_lock_resolution(&WS_LOCK.replace('\n', "\r\n")).is_some());
    }

    #[test]
    fn a_lockfile_layout_it_does_not_know_is_none() {
        for (from, to) in [
            // an unexpected indent, a tab, flow style, a comment
            (
                "      specifier: file:../pkgs/a1",
                "       specifier: file:../pkgs/a1",
            ),
            (
                "      specifier: file:../pkgs/a1",
                "      specifier:\tfile:../pkgs/a1",
            ),
            (
                "      specifier: file:../pkgs/a1",
                "      specifier: {x: 1}",
            ),
            ("  x:\n    b:", "  x: {b: 1}\n    b:"),
            (
                "  '@s/y': file:../pkgs/s2",
                "  # note\n  '@s/y': file:../pkgs/s2",
            ),
            ("  '@s/y': file:../pkgs/s2", "  '@s/y': *alias"),
            ("  '@s/y': file:../pkgs/s2", "  '@s/y': >\n    x"),
            ("catalogs:\n", "catalogs: {a: 1}\n"),
            // a key this reader does not know inside a catalog entry
            ("      version: file:../pkgs/a1", "      extra: 1"),
            // a catalog entry with no specifier
            ("      specifier: file:../pkgs/b1\n", ""),
            // the same key twice
            (
                "  z>x: file:../pkgs/x1",
                "  z>x: file:../pkgs/x1\n  z>x: file:../pkgs/x1",
            ),
        ] {
            assert!(WS_LOCK.contains(from), "{from:?}");
            assert_eq!(
                pnpm_lock_resolution(&WS_LOCK.replacen(from, to, 1)),
                None,
                "{to:?}"
            );
        }
    }

    #[test]
    fn reads_catalogs_and_overrides_from_a_workspace_file() {
        let want = res(
            &[
                (
                    "default",
                    &[("a", "file:../pkgs/a1"), ("unused", "file:../pkgs/u1")],
                ),
                ("x", &[("b", "file:../pkgs/b1")]),
            ],
            &[("@s/y", "file:../pkgs/s2"), ("z>x", "file:../pkgs/x1")],
        );
        assert_eq!(pnpm_workspace_resolution(WS_YAML), Some(want));
        assert_eq!(pnpm_workspace_resolution(""), Some(res(&[], &[])));
        // Keys that do not change resolution, and their nested lines, are skipped.
        let more = format!(
            "# workspace\npackages:\n  - apps/*\n  - '!**/test/**'\nonlyBuiltDependencies:\n  - a\nneverBuiltDependencies: [b]\nignoredBuiltDependencies:\n  - c\npatchedDependencies:\n  a@1: patches/a.patch\n\n{WS_YAML}"
        );
        assert_eq!(
            pnpm_workspace_resolution(&more),
            pnpm_workspace_resolution(WS_YAML)
        );
        assert_eq!(
            pnpm_workspace_resolution("catalog: {}\noverrides: {}\ncatalogs: {}\n"),
            Some(res(&[], &[]))
        );
        assert!(pnpm_workspace_resolution(&WS_YAML.replace('\n', "\r\n")).is_some());
    }

    #[test]
    fn a_workspace_file_it_does_not_know_is_none() {
        for yaml in [
            // a key outside `SETTLE_KEYS`
            "packageExtensions:\n  a:\n    dependencies:\n      b: '1'\n",
            "peerDependencyRules:\n  ignoreMissing: [a]\n",
            "someNewSetting: true\n",
            "packages: [a]\nlinkWorkspacePackages: true\n",
            // flow style, anchors, block scalars, tabs, odd indents
            "overrides: {a: x}\n",
            "overrides: [a]\n",
            "overrides:\n  a: {x: 1}\n",
            "overrides:\n  a: *x\n",
            "overrides:\n  a: &x 1\n",
            "overrides:\n  a: |\n    x\n",
            "overrides:\n  a: >\n    x\n",
            "overrides:\n\ta: x\n",
            "overrides:\n   a: x\n",
            "overrides:\n  a: x\n    b: y\n",
            "overrides:\n  a: x # note\n",
            "catalog:\n  a: {x: 1}\n",
            "catalogs:\n  x: {b: 1}\n",
            "catalogs:\n  x:\n    b: 1\n      c: 2\n",
            "catalogs:\n    x:\n      b: 1\n",
            "catalogs: *c\n",
            // the same key twice
            "overrides:\n  a: x\n  a: y\n",
            "catalog:\n  a: x\n  a: y\n",
            "overrides:\n  a: x\noverrides:\n  b: y\n",
            "catalog: {}\ncatalog:\n  a: x\n",
        ] {
            assert_eq!(pnpm_workspace_resolution(yaml), None, "{yaml:?}");
        }
    }

    #[test]
    fn yaml_scalars_that_are_not_strings_never_agree() {
        for v in [
            "1.10", "1", "0x1f", "+1.5", "1e3", "1_0", "true", "False", "yes", "on", "~", "null",
            ".inf", ".NaN",
        ] {
            assert!(yaml_coerces(v), "{v}");
            assert_eq!(unquote(v), None, "{v}");
            assert_eq!(unquote(&format!("'{v}'")).as_deref(), Some(v), "{v}");
        }
        for v in [
            "1.0.0",
            "^1.10",
            "file:../a",
            "catalog:",
            "9.x",
            "v1.2",
            "latest",
            "infinity",
        ] {
            assert!(!yaml_coerces(v), "{v}");
        }
        // The lockfile records '1.10'; a bare 1.10 in the yaml is 1.1 to pnpm.
        let lock = WS_LOCK.replace(
            "      specifier: file:../pkgs/a1\n",
            "      specifier: '1.10'\n",
        );
        assert_ne!(lock, WS_LOCK);
        let quoted = WS_YAML.replace("a: file:../pkgs/a1", "a: '1.10'");
        assert_ne!(quoted, WS_YAML);
        assert!(pnpm_yaml_agrees(&lock, &quoted));
        assert!(!pnpm_yaml_agrees(&lock, &quoted.replace("'1.10'", "1.10")));
    }

    #[test]
    fn a_catalog_an_importer_uses_must_be_recorded() {
        assert_eq!(
            pnpm_lock_resolution(WS_LOCK).unwrap().catalog_refs,
            refs(&[("default", "a")])
        );
        // The importer uses `catalog:` but the lockfile has no `catalogs:`.
        let no_catalogs = WS_LOCK.replace(
            "catalogs:\n  default:\n    a:\n      specifier: file:../pkgs/a1\n      \
             version: file:../pkgs/a1\n  x:\n    b:\n      specifier: file:../pkgs/b1\n      \
             version: file:../pkgs/b1\n\n",
            "",
        );
        assert_ne!(no_catalogs, WS_LOCK);
        assert!(!pnpm_yaml_agrees(&no_catalogs, WS_YAML));
        // It uses catalog x, which records b but not a.
        let named = WS_LOCK.replace("specifier: 'catalog:'", "specifier: 'catalog:x'");
        assert_eq!(
            pnpm_lock_resolution(&named).unwrap().catalog_refs,
            refs(&[("x", "a")])
        );
        assert!(!pnpm_yaml_agrees(&named, WS_YAML));
    }

    #[test]
    fn the_workspace_file_agrees_only_with_what_the_lockfile_recorded() {
        let agrees = |yaml: &str| pnpm_yaml_agrees(WS_LOCK, yaml);
        assert!(agrees(WS_YAML));
        // A setting that is not stored in the lockfile.
        assert!(agrees(&format!("onlyBuiltDependencies:\n  - a\n{WS_YAML}")));
        // An entry nothing depends on is not in the lockfile: allowed.
        assert!(agrees(&WS_YAML.replace(
            "  unused: file:../pkgs/u1\n",
            "  unused: file:../pkgs/other\n"
        )));
        assert!(agrees(&WS_YAML.replace("  unused: file:../pkgs/u1\n", "")));
        assert!(agrees(&WS_YAML.replace(
            "  b: file:../pkgs/b1\n",
            "  b: file:../pkgs/b1\n    c: file:../pkgs/c\n"
        )));
        // Overrides must be equal: added, removed, changed.
        assert!(!agrees(
            &WS_YAML.replace("overrides:\n", "overrides:\n  extra: '1'\n")
        ));
        assert!(!agrees(&WS_YAML.replace("  z>x: file:../pkgs/x1\n", "")));
        assert!(!agrees(
            &WS_YAML.replace("z>x: file:../pkgs/x1", "z>x: file:../pkgs/x2")
        ));
        assert!(!agrees(&WS_YAML.replace(
            "overrides:\n  '@s/y': file:../pkgs/s2\n  z>x: file:../pkgs/x1\n",
            ""
        )));
        // A catalog entry the lockfile recorded: bumped, removed, or moved.
        assert!(!agrees(
            &WS_YAML.replace("a: file:../pkgs/a1", "a: file:../pkgs/a2")
        ));
        assert!(!agrees(&WS_YAML.replace("  a: file:../pkgs/a1\n", "")));
        assert!(!agrees(
            &WS_YAML.replace("b: file:../pkgs/b1", "b: file:../pkgs/b2")
        ));
        assert!(!agrees(
            &WS_YAML.replace("catalogs:\n  x:", "catalogs:\n  y:")
        ));
        // Unreadable on either side.
        assert!(!pnpm_yaml_agrees(WS_LOCK, "packageExtensions: {}\n"));
        assert!(!pnpm_yaml_agrees("not a lockfile", WS_YAML));
        // A workspace file with nothing against a lockfile with nothing.
        assert!(pnpm_yaml_agrees(
            PNPM_SINGLE,
            "onlyBuiltDependencies:\n  - a\n"
        ));
        // A lockfile that recorded overrides the file no longer has.
        assert!(!pnpm_yaml_agrees(
            WS_LOCK,
            "onlyBuiltDependencies:\n  - a\n"
        ));
    }
}
