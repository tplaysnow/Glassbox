//! A small JSON value with a parser and a writer: all the MCP server needs, without another crate.
//!
//! Objects keep their order (tool lists should look the same every time) and numbers keep integers exact.

use std::fmt::Write as _;

/// How deep arrays and objects may nest. Real messages use a handful of levels; this stops a hostile one from
/// overflowing the stack.
const MAX_DEPTH: u32 = 64;

#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Int(i64),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    /// In order. If a parsed object repeats a key, the last one counts.
    Obj(Vec<(String, Json)>),
}

/// `json!({"a": 1, "b": [x, (y + 1)], "c": null})`. A value is one token tree: a literal, a variable, `{..}`,
/// `[..]`, or any expression in parentheses.
macro_rules! json {
    (null) => { $crate::mcp::json::Json::Null };
    ([ $($v:tt),* $(,)? ]) => { $crate::mcp::json::Json::Arr(vec![ $( $crate::mcp::json::json!($v) ),* ]) };
    ({ $($k:literal : $v:tt),* $(,)? }) => {
        $crate::mcp::json::Json::Obj(vec![ $( ($k.to_string(), $crate::mcp::json::json!($v)) ),* ])
    };
    ($e:expr) => { $crate::mcp::json::Json::from($e) };
}
pub(crate) use json;

impl Json {
    pub fn obj() -> Json {
        Json::Obj(Vec::new())
    }

    /// The value of `key`; None if this isn't an object or has no such key.
    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(v) => v.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    /// `get` through several keys.
    pub fn at(&self, path: &[&str]) -> Option<&Json> {
        path.iter().try_fold(self, |j, k| j.get(k))
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match *self {
            Json::Int(i) => Some(i),
            // 5.0 is an integer too (JavaScript doesn't tell them apart).
            Json::Num(f) if f.fract() == 0.0 && f.abs() < 9.0e15 => Some(f as i64),
            _ => None,
        }
    }

    #[cfg(test)]
    pub fn as_f64(&self) -> Option<f64> {
        match *self {
            Json::Int(i) => Some(i as f64),
            Json::Num(f) => Some(f),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match *self {
            Json::Bool(b) => Some(b),
            _ => None,
        }
    }

    pub fn as_arr(&self) -> Option<&[Json]> {
        match self {
            Json::Arr(v) => Some(v),
            _ => None,
        }
    }

    pub fn as_obj(&self) -> Option<&[(String, Json)]> {
        match self {
            Json::Obj(v) => Some(v),
            _ => None,
        }
    }

    /// Sets `key` (replacing it if it is there). Does nothing if this isn't an object.
    pub fn set(&mut self, key: &str, value: impl Into<Json>) {
        if let Json::Obj(v) = self {
            let value = value.into();
            match v.iter_mut().find(|(k, _)| k == key) {
                Some(slot) => slot.1 = value,
                None => v.push((key.to_owned(), value)),
            }
        }
    }

    /// `set`, chainable.
    pub fn with(mut self, key: &str, value: impl Into<Json>) -> Json {
        self.set(key, value);
        self
    }

    /// `with`, only when there is a value: facts Windows or a device doesn't report are left out, not invented.
    pub fn with_some(self, key: &str, value: Option<impl Into<Json>>) -> Json {
        match value {
            Some(v) => self.with(key, v),
            None => self,
        }
    }

    /// Compact JSON text (no line breaks, so one message is one line on stdio).
    pub fn text(&self) -> String {
        let mut s = String::with_capacity(256);
        self.write(&mut s);
        s
    }

    fn write(&self, out: &mut String) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Json::Int(i) => {
                let _ = write!(out, "{i}");
            }
            // JSON has no NaN or infinity: "not measured" is null.
            Json::Num(f) if !f.is_finite() => out.push_str("null"),
            Json::Num(f) => {
                let _ = write!(out, "{f}");
            }
            Json::Str(s) => write_str(s, out),
            Json::Arr(v) => {
                out.push('[');
                for (i, x) in v.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    x.write(out);
                }
                out.push(']');
            }
            Json::Obj(v) => {
                out.push('{');
                for (i, (k, x)) in v.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_str(k, out);
                    out.push(':');
                    x.write(out);
                }
                out.push('}');
            }
        }
    }

    /// Parses one JSON value; anything after it but white space is an error.
    pub fn parse(text: &str) -> Result<Json, String> {
        let mut p = Parser { s: text, b: text.as_bytes(), i: 0 };
        p.space();
        let v = p.value(0)?;
        p.space();
        if p.i < p.b.len() {
            return Err(p.err("unexpected text after the value"));
        }
        Ok(v)
    }
}

/// A JSON string literal with its quotes.
pub fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    write_str(s, &mut out);
    out
}

fn write_str(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            // U+2028/2029 end a line for some readers, and a message must stay on one line.
            c if c < ' ' || c == '\u{7f}' || c == '\u{2028}' || c == '\u{2029}' => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

impl From<bool> for Json {
    fn from(v: bool) -> Json {
        Json::Bool(v)
    }
}
impl From<i64> for Json {
    fn from(v: i64) -> Json {
        Json::Int(v)
    }
}
impl From<i32> for Json {
    fn from(v: i32) -> Json {
        Json::Int(v as i64)
    }
}
impl From<u8> for Json {
    fn from(v: u8) -> Json {
        Json::Int(v as i64)
    }
}
impl From<u16> for Json {
    fn from(v: u16) -> Json {
        Json::Int(v as i64)
    }
}
impl From<u32> for Json {
    fn from(v: u32) -> Json {
        Json::Int(v as i64)
    }
}
impl From<u64> for Json {
    fn from(v: u64) -> Json {
        i64::try_from(v).map_or(Json::Num(v as f64), Json::Int)
    }
}
impl From<usize> for Json {
    fn from(v: usize) -> Json {
        Json::from(v as u64)
    }
}
impl From<f64> for Json {
    fn from(v: f64) -> Json {
        Json::Num(v)
    }
}
impl From<f32> for Json {
    /// Rounded to what an f32 can hold, so 0.1 reads "0.1" and not "0.10000000149011612".
    fn from(v: f32) -> Json {
        if v.is_finite() { Json::Num(v.to_string().parse().unwrap_or(v as f64)) } else { Json::Null }
    }
}
impl From<&str> for Json {
    fn from(v: &str) -> Json {
        Json::Str(v.to_owned())
    }
}
impl From<String> for Json {
    fn from(v: String) -> Json {
        Json::Str(v)
    }
}
impl From<&String> for Json {
    fn from(v: &String) -> Json {
        Json::Str(v.clone())
    }
}
impl From<char> for Json {
    fn from(v: char) -> Json {
        Json::Str(v.to_string())
    }
}
impl<T: Into<Json>> From<Vec<T>> for Json {
    fn from(v: Vec<T>) -> Json {
        Json::Arr(v.into_iter().map(Into::into).collect())
    }
}
impl<T: Into<Json>> From<Option<T>> for Json {
    fn from(v: Option<T>) -> Json {
        v.map_or(Json::Null, Into::into)
    }
}

/// `v` rounded to `digits` decimals, for readings nobody needs to six places. NaN becomes null.
pub fn round(v: f64, digits: i32) -> Json {
    if !v.is_finite() {
        return Json::Null;
    }
    let k = 10f64.powi(digits);
    let r = (v * k).round() / k;
    if r.fract() == 0.0 && r.abs() < 9.0e15 { Json::Int(r as i64) } else { Json::Num(r) }
}

struct Parser<'a> {
    s: &'a str,
    b: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn err(&self, what: &str) -> String {
        format!("{what} at byte {}", self.i)
    }

    fn space(&mut self) {
        while matches!(self.b.get(self.i), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.i += 1;
        }
    }

    fn eat(&mut self, c: u8) -> bool {
        let hit = self.b.get(self.i) == Some(&c);
        self.i += hit as usize;
        hit
    }

    fn word(&mut self, w: &str, v: Json) -> Result<Json, String> {
        if self.b[self.i..].starts_with(w.as_bytes()) {
            self.i += w.len();
            Ok(v)
        } else {
            Err(self.err("unexpected character"))
        }
    }

    fn value(&mut self, depth: u32) -> Result<Json, String> {
        if depth > MAX_DEPTH {
            return Err(self.err("nested too deeply"));
        }
        match self.b.get(self.i) {
            None => Err(self.err("unexpected end")),
            Some(b'n') => self.word("null", Json::Null),
            Some(b't') => self.word("true", Json::Bool(true)),
            Some(b'f') => self.word("false", Json::Bool(false)),
            Some(b'"') => self.string().map(Json::Str),
            Some(b'[') => {
                self.i += 1;
                let mut v = Vec::new();
                self.space();
                if self.eat(b']') {
                    return Ok(Json::Arr(v));
                }
                loop {
                    self.space();
                    v.push(self.value(depth + 1)?);
                    self.space();
                    if self.eat(b']') {
                        return Ok(Json::Arr(v));
                    }
                    if !self.eat(b',') {
                        return Err(self.err("expected , or ]"));
                    }
                }
            }
            Some(b'{') => {
                self.i += 1;
                let mut v = Vec::new();
                self.space();
                if self.eat(b'}') {
                    return Ok(Json::Obj(v));
                }
                loop {
                    self.space();
                    if self.b.get(self.i) != Some(&b'"') {
                        return Err(self.err("expected a key"));
                    }
                    let k = self.string()?;
                    self.space();
                    if !self.eat(b':') {
                        return Err(self.err("expected :"));
                    }
                    self.space();
                    v.push((k, self.value(depth + 1)?));
                    self.space();
                    if self.eat(b'}') {
                        return Ok(Json::Obj(v));
                    }
                    if !self.eat(b',') {
                        return Err(self.err("expected , or }"));
                    }
                }
            }
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(_) => Err(self.err("unexpected character")),
        }
    }

    fn digits(&mut self) -> usize {
        let from = self.i;
        while matches!(self.b.get(self.i), Some(b'0'..=b'9')) {
            self.i += 1;
        }
        self.i - from
    }

    fn number(&mut self) -> Result<Json, String> {
        let from = self.i;
        self.eat(b'-');
        let zero = self.b.get(self.i) == Some(&b'0');
        let n = self.digits();
        if n == 0 || (zero && n > 1) {
            return Err(self.err("bad number"));
        }
        let mut whole = true;
        if self.eat(b'.') {
            whole = false;
            if self.digits() == 0 {
                return Err(self.err("bad number"));
            }
        }
        if matches!(self.b.get(self.i), Some(b'e' | b'E')) {
            whole = false;
            self.i += 1;
            if !self.eat(b'+') {
                self.eat(b'-');
            }
            if self.digits() == 0 {
                return Err(self.err("bad number"));
            }
        }
        let t = &self.s[from..self.i];
        if whole {
            if let Ok(i) = t.parse::<i64>() {
                return Ok(Json::Int(i));
            }
        }
        t.parse::<f64>().map(Json::Num).map_err(|_| self.err("bad number"))
    }

    fn hex4(&mut self) -> Result<u32, String> {
        let h = self.b.get(self.i..self.i + 4).filter(|h| h.iter().all(u8::is_ascii_hexdigit)).ok_or_else(|| self.err("bad \\u escape"))?;
        let v = h.iter().fold(0u32, |v, c| v * 16 + (*c as char).to_digit(16).unwrap_or(0));
        self.i += 4;
        Ok(v)
    }

    fn string(&mut self) -> Result<String, String> {
        self.i += 1; // the opening quote
        let mut out = String::new();
        loop {
            // Copy everything up to the next quote, escape or control character at once.
            let from = self.i;
            while self.b.get(self.i).is_some_and(|c| *c != b'"' && *c != b'\\' && *c >= 0x20) {
                self.i += 1;
            }
            out.push_str(&self.s[from..self.i]);
            match self.b.get(self.i) {
                None => return Err(self.err("unterminated string")),
                Some(b'"') => {
                    self.i += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    self.i += 1;
                    let c = *self.b.get(self.i).ok_or_else(|| self.err("unterminated string"))?;
                    self.i += 1;
                    match c {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let mut u = self.hex4()?;
                            // A surrogate pair is one character; half of one is replaced, not an error (JavaScript
                            // happily sends them).
                            if (0xD800..0xDC00).contains(&u) && self.b[self.i..].starts_with(b"\\u") {
                                let back = self.i;
                                self.i += 2;
                                let lo = self.hex4()?;
                                if (0xDC00..0xE000).contains(&lo) {
                                    u = 0x10000 + ((u - 0xD800) << 10) + (lo - 0xDC00);
                                } else {
                                    self.i = back;
                                }
                            }
                            out.push(char::from_u32(u).unwrap_or('\u{FFFD}'));
                        }
                        _ => return Err(self.err("bad escape")),
                    }
                }
                Some(_) => return Err(self.err("control character in a string")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        for t in [
            "null",
            "true",
            "[]",
            "{}",
            "0",
            "-12",
            "9007199254740993",
            "1.5",
            r#""a\"b\\c\n\u0001""#,
            r#"{"a":[1,2,{"b":null}],"c":"d","e":false}"#,
        ] {
            assert_eq!(Json::parse(t).unwrap().text(), t);
        }
        // Order and unusual ids survive.
        let j = Json::parse(r#" { "z" : 1 , "a" : "é😀" } "#).unwrap();
        assert_eq!(j.text(), r#"{"z":1,"a":"é😀"}"#);
        assert_eq!(Json::parse("1e3").unwrap().as_i64(), Some(1000));
        assert_eq!(Json::parse("99999999999999999999").unwrap().as_f64(), Some(1e20));
    }

    #[test]
    fn strings() {
        assert_eq!(Json::parse(r#""\u00e9\ud83d\ude00\/""#).unwrap(), Json::Str("é😀/".into()));
        // Lone surrogates become U+FFFD; what follows them is kept.
        assert_eq!(Json::parse(r#""\ud83dx""#).unwrap(), Json::Str("\u{FFFD}x".into()));
        assert_eq!(Json::parse(r#""\ud83d\u0041""#).unwrap(), Json::Str("\u{FFFD}A".into()));
        assert_eq!(Json::parse(r#""\ude00""#).unwrap(), Json::Str("\u{FFFD}".into()));
        // One message is one line, whatever is in it.
        let nasty = Json::Str("a\r\nb\u{2028}\u{2029}\u{0}\u{7f}".into()).text();
        assert!(!nasty.contains(['\r', '\n', '\u{2028}', '\u{2029}', '\u{0}']));
        assert_eq!(Json::parse(&nasty).unwrap(), Json::Str("a\r\nb\u{2028}\u{2029}\u{0}\u{7f}".into()));
    }

    #[test]
    fn rejects_what_is_not_json() {
        for t in [
            "", " ", "nul", "tru", "{", "[1,", "[1,]", "{\"a\"}", "{\"a\":}", "{a:1}", "{\"a\":1,}", "'a'", "\"a", "\"\\x\"", "\"\\u12g4\"", "01", "1.", "-", "1e",
            "+1", ".5", "1 2", "\"a\nb\"", "NaN", "[1}", "\"\\u12",
        ] {
            assert!(Json::parse(t).is_err(), "{t:?} should not parse");
        }
    }

    #[test]
    fn depth_is_limited() {
        let ok = "[".repeat(60) + &"]".repeat(60);
        assert!(Json::parse(&ok).is_ok());
        let deep = "[".repeat(100_000);
        assert!(Json::parse(&deep).unwrap_err().contains("nested too deeply"));
        assert!(Json::parse(&"{\"a\":".repeat(100_000)).is_err());
    }

    /// Cutting or damaging a message anywhere gives an error or a value, never a panic.
    #[test]
    fn never_panics() {
        let t = r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"end_process","arguments":{"pid":4120,"name":"caf\u00e9 \ud83d\ude00.exe","x":[1.5e-3,true,null]}}}"#;
        for i in 0..=t.len() {
            if t.is_char_boundary(i) {
                let _ = Json::parse(&t[..i]);
                for junk in ["\"", "\\", "{", "]", "\\u", "é", "-", "\u{0}"] {
                    let _ = Json::parse(&format!("{}{junk}{}", &t[..i], &t[i..]));
                }
            }
        }
    }

    #[test]
    fn numbers_from_readings() {
        assert_eq!(Json::from(0.1f32).text(), "0.1");
        assert_eq!(Json::from(f32::NAN).text(), "null");
        assert_eq!(Json::Num(f64::INFINITY).text(), "null");
        assert_eq!(round(4.249, 1).text(), "4.2");
        assert_eq!(round(4.0, 1).text(), "4");
        assert_eq!(round(-0.04, 1).text(), "0");
        assert_eq!(round(f64::NAN, 1).text(), "null");
        assert_eq!(Json::from(u64::MAX).as_f64(), Some(u64::MAX as f64));
    }

    #[test]
    fn builders() {
        let name = String::from("x");
        let j = json!({"a": 1, "b": [1, "two", (1 + 2)], "c": {"d": null}, "e": name, "f": (Some(2.5))});
        assert_eq!(j.text(), r#"{"a":1,"b":[1,"two",3],"c":{"d":null},"e":"x","f":2.5}"#);
        let j = Json::obj().with("a", 1).with_some("b", None::<i64>).with_some("c", Some("d")).with("a", 2);
        assert_eq!(j.text(), r#"{"a":2,"c":"d"}"#);
        assert_eq!(j.at(&["c"]).and_then(Json::as_str), Some("d"));
        // A repeated key: the last one counts, everywhere.
        assert_eq!(Json::parse(r#"{"a":1,"a":2}"#).unwrap().get("a"), Some(&Json::Int(2)));
    }
}
