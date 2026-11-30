//! Reading lockfiles with std only: a strict JSON parser, and the dependency
//! specs npm and pnpm lockfiles record. Lockfiles come from cloned repos, so
//! every reader here is bounded and answers `None` on anything it does not
//! fully understand: the caller treats that as "cannot vouch", never as a match.

use std::collections::{BTreeMap, HashSet};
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
            if key.is_empty() || key.contains([' ', '#', '{', '[', '&', '*', '|', '>', '!']) {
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
        _ => (!v.contains(" #")).then(|| v.to_string()),
    }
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
        assert!(ok(&PNPM_SINGLE.replace("'9.0'", "9.0")));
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
}
