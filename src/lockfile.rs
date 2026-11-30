//! Reading lockfiles with std only: a strict JSON parser, and (below it) the
//! dependency specs npm and pnpm lockfiles record. Lockfiles come from cloned
//! repos, so every reader here is bounded and answers `None` on anything it
//! does not fully understand.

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
        self.ws();
        if self.eat(b'}') {
            return Some(Json::Obj(members));
        }
        loop {
            self.ws();
            let key = self.string()?;
            if members.iter().any(|(k, _)| *k == key) {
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
}
