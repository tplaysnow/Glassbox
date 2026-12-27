//! Changing one entry in a JSON settings file, and nothing else in it.
//!
//! People write these files by hand, with comments, trailing commas and spacing of their own. So this works on
//! the text: it finds where the members of an object start and end, and adds, replaces or cuts exactly one.
//! What `put` adds, `cut` takes out again without a trace.
//!
//! Every change is proved before it is handed out: the old and the new text are parsed, and must say the same
//! but for that one member.

use std::ops::Range;

use super::text::{blank, newline, splice, SPACE};
use super::Fail;
use crate::mcp::json::{quote, Json};

/// As deep as the strict parser goes.
const MAX_DEPTH: u32 = 64;

struct Member {
    /// With its quotes.
    key: Range<usize>,
    value: Range<usize>,
    /// Where the comma after it is, if there is one.
    comma: Option<usize>,
}

struct Object {
    /// Where its braces are.
    open: usize,
    close: usize,
    members: Vec<Member>,
}

// ------------------------------------------------------------------ finding things

/// Steps through JSON text without taking it apart, so a file of many MB costs next to nothing. As strict as the
/// parser, but for comments and trailing commas.
struct Scan<'a> {
    b: &'a [u8],
    i: usize,
}

impl Scan<'_> {
    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }

    fn eat(&mut self, c: u8) -> bool {
        let hit = self.peek() == Some(c);
        self.i += hit as usize;
        hit
    }

    /// Skips white space and comments.
    fn gap(&mut self) -> Result<(), Fail> {
        loop {
            match self.peek() {
                Some(b' ' | b'\t' | b'\n' | b'\r') => self.i += 1,
                Some(b'/') => self.comment()?,
                _ => return Ok(()),
            }
        }
    }

    /// Skips a comment. The line break after a `//` comment isn't part of it.
    fn comment(&mut self) -> Result<(), Fail> {
        let rest = &self.b[self.i..];
        self.i += if rest.starts_with(b"//") {
            let n = rest.iter().position(|c| matches!(c, b'\n' | b'\r')).unwrap_or(rest.len());
            // Readers disagree on whether a CR alone ends it, so nobody can say what comes next.
            if rest.get(n) == Some(&b'\r') && rest.get(n + 1) != Some(&b'\n') {
                return Err(Fail::Broken);
            }
            n
        } else if rest.starts_with(b"/*") {
            rest[2..].windows(2).position(|w| w == b"*/").ok_or(Fail::Broken)? + 4
        } else {
            return Err(Fail::Broken);
        };
        Ok(())
    }

    /// Skips a string with its quotes.
    fn string(&mut self) -> Result<Range<usize>, Fail> {
        let from = self.i;
        self.i += 1;
        loop {
            match self.peek() {
                Some(b'"') => {
                    self.i += 1;
                    return Ok(from..self.i);
                }
                Some(b'\\') => {
                    let rest = &self.b[self.i + 1..];
                    self.i += match rest.first() {
                        Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => 2,
                        Some(b'u') if rest.get(1..5).is_some_and(|h| h.iter().all(u8::is_ascii_hexdigit)) => 6,
                        _ => return Err(Fail::Broken),
                    };
                }
                Some(c) if c >= b' ' => self.i += 1,
                _ => return Err(Fail::Broken),
            }
        }
    }

    fn value(&mut self, depth: u32) -> Result<Range<usize>, Fail> {
        if depth > MAX_DEPTH {
            return Err(Fail::Broken);
        }
        let from = self.i;
        match self.peek() {
            Some(b'"') => return self.string(),
            Some(b'{') => {
                self.object(depth, false)?;
            }
            Some(b'[') => self.array(depth)?,
            _ => {
                while self.peek().is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'-' | b'.')) {
                    self.i += 1;
                }
                let word = str::from_utf8(&self.b[from..self.i]).unwrap_or_default();
                Json::parse(word).map_err(|_| Fail::Broken)?;
            }
        }
        Ok(from..self.i)
    }

    fn array(&mut self, depth: u32) -> Result<(), Fail> {
        self.i += 1;
        loop {
            self.gap()?;
            if self.eat(b']') {
                return Ok(());
            }
            self.value(depth + 1)?;
            self.gap()?;
            if !self.eat(b',') && self.peek() != Some(b']') {
                return Err(Fail::Broken);
            }
        }
    }

    /// The object that starts here; its members only if `keep`.
    fn object(&mut self, depth: u32, keep: bool) -> Result<Object, Fail> {
        let open = self.i;
        let mut members = Vec::new();
        self.i += 1;
        loop {
            self.gap()?;
            if self.eat(b'}') {
                return Ok(Object { open, close: self.i - 1, members });
            }
            if self.peek() != Some(b'"') {
                return Err(Fail::Broken);
            }
            let key = self.string()?;
            self.gap()?;
            if !self.eat(b':') {
                return Err(Fail::Broken);
            }
            self.gap()?;
            let value = self.value(depth + 1)?;
            self.gap()?;
            let comma = (self.peek() == Some(b',')).then_some(self.i);
            if comma.is_none() && self.peek() != Some(b'}') {
                return Err(Fail::Broken);
            }
            self.i += comma.is_some() as usize;
            if keep {
                members.push(Member { key, value, comma });
            }
        }
    }
}

/// The outermost object.
fn root(text: &str) -> Result<Object, Fail> {
    let mut s = Scan { b: text.as_bytes(), i: if text.starts_with('\u{FEFF}') { 3 } else { 0 } };
    s.gap()?;
    if s.peek() != Some(b'{') {
        s.value(0)?;
        s.gap()?;
        return Err(if s.i == text.len() { Fail::Shape } else { Fail::Broken });
    }
    let o = s.object(0, true)?;
    s.gap()?;
    if s.i == text.len() { Ok(o) } else { Err(Fail::Broken) }
}

/// The member called `key`. If there are several, the last one is the one that counts.
fn find(text: &str, at: &Object, key: &str) -> Option<usize> {
    at.members.iter().rposition(|m| {
        let raw = &text[m.key.start + 1..m.key.end - 1];
        raw == key || (raw.contains('\\') && Json::parse(&text[m.key.clone()]).is_ok_and(|k| k.as_str() == Some(key)))
    })
}

/// The object at `path`, if there is one.
fn walk(text: &str, path: &[&str]) -> Result<Option<Object>, Fail> {
    let mut at = root(text)?;
    for key in path {
        let Some(k) = find(text, &at, key) else {
            return Ok(None);
        };
        let from = at.members[k].value.start;
        if !text[from..].starts_with('{') {
            return Ok(None);
        }
        at = Scan { b: text.as_bytes(), i: from }.object(0, true)?;
    }
    Ok(Some(at))
}

// ------------------------------------------------------------------ reading

/// Can an app read this, and are these settings?
pub fn check(text: &str) -> Result<(), Fail> {
    root(text).map(|_| ())
}

/// All of `text` parsed; comments and trailing commas are allowed.
pub fn tree(text: &str) -> Result<Json, Fail> {
    Json::parse(&bare(text)?).map_err(|_| Fail::Broken)
}

/// The text with spaces for comments and trailing commas, so that a strict parser takes it.
fn bare(text: &str) -> Result<String, Fail> {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let mut out = text.as_bytes().to_vec();
    let mut s = Scan { b: text.as_bytes(), i: 0 };
    // A comma with nothing but white space and comments after it so far.
    let mut open_comma: Option<usize> = None;
    let mut before = b',';
    while let Some(c) = s.peek() {
        let from = s.i;
        match c {
            b' ' | b'\t' | b'\n' | b'\r' => {
                s.i += 1;
                continue;
            }
            b'/' => {
                s.comment()?;
                out[from..s.i].fill(b' ');
                continue;
            }
            b'"' => {
                s.string()?;
            }
            _ => s.i += 1,
        }
        if let (b'}' | b']', Some(at)) = (c, open_comma) {
            out[at] = b' ';
        }
        // In `[,]` and `[1,,]` there is nothing before the comma: that stays the mistake it is.
        open_comma = (c == b',' && !matches!(before, b',' | b'[' | b'{' | b':')).then_some(from);
        before = c;
    }
    String::from_utf8(out).map_err(|_| Fail::Broken)
}

/// What is at `path`, if anything is.
pub fn get(text: &str, path: &[&str]) -> Result<Option<Json>, Fail> {
    let Some((key, way)) = path.split_last() else {
        return tree(text).map(Some);
    };
    if blank(text) {
        return Ok(None);
    }
    let Some(at) = walk(text, way)? else {
        return Ok(None);
    };
    find(text, &at, key).map(|k| tree(&text[at.members[k].value.clone()])).transpose()
}

// ------------------------------------------------------------------ changing

/// `text` with `value` at `path`: replaced if something is there, else added at the end of the object it
/// belongs in, laid out like the rest of the file.
pub fn put(text: &str, path: &[&str], value: &Json) -> Result<String, Fail> {
    let new = if blank(text) { format!("{}\n", pretty(&nest(path, value))) } else { write(text, path, value)? };
    prove(text, &new, path, Some(value))?;
    Ok(new)
}

/// `text` without what is at `path`.
pub fn cut(text: &str, path: &[&str]) -> Result<String, Fail> {
    let Some((key, way)) = path.split_last() else {
        return Err(Fail::Shape);
    };
    if blank(text) {
        return Ok(text.to_owned());
    }
    let mut new = text.to_owned();
    // If it is there more than once, taking out only the last would make another one count.
    for _ in 0..100 {
        let Some(at) = walk(&new, way)? else {
            break;
        };
        let Some(k) = find(&new, &at, key) else {
            break;
        };
        new = remove(&new, &at, k);
    }
    if new != text {
        prove(text, &new, path, None)?;
    }
    Ok(new)
}

/// The new text must say exactly what the old one says, but for what is at `path`.
fn prove(old: &str, new: &str, path: &[&str], value: Option<&Json>) -> Result<(), Fail> {
    let mut want = if blank(old) { Json::obj() } else { tree(old)? };
    if apply(&mut want, path, value) && tree(new)? == want { Ok(()) } else { Err(Fail::Shape) }
}

/// The change `put` (or `cut`, without a value) makes, on the parsed file.
fn apply(at: &mut Json, path: &[&str], value: Option<&Json>) -> bool {
    let (Json::Obj(members), Some((key, rest))) = (at, path.split_first()) else {
        return false;
    };
    let here = members.iter().rposition(|(k, _)| k == key);
    match (here, value) {
        (_, None) if rest.is_empty() => members.retain(|(k, _)| k != key),
        (None, None) => {}
        (None, Some(v)) => members.push((key.to_string(), nest(rest, v))),
        (Some(i), Some(v)) if rest.is_empty() || members[i].1 == Json::Null => members[i].1 = nest(rest, v),
        (Some(i), _) => return apply(&mut members[i].1, rest, value),
    }
    true
}

/// `value` inside an object for each step of `path`.
fn nest(path: &[&str], value: &Json) -> Json {
    path.iter().rev().fold(value.clone(), |v, key| Json::Obj(vec![(key.to_string(), v)]))
}

/// How a file is laid out.
struct Look<'a> {
    /// One step of indentation.
    unit: &'a str,
    /// Over several lines, not all on one.
    spread: bool,
}

fn write(text: &str, path: &[&str], value: &Json) -> Result<String, Fail> {
    let mut at = root(text)?;
    let first = at.members.first().and_then(|m| own_line(text, m.key.start));
    let look = Look {
        unit: first.map_or("  ", |l| l.strip_prefix(lead(text, at.open)).unwrap_or(l)),
        spread: at.members.is_empty() || text[at.open..at.close].contains('\n'),
    };
    for (n, key) in path.iter().enumerate() {
        let rest = &path[n + 1..];
        let Some(k) = find(text, &at, key) else {
            return Ok(insert(text, &look, &at, key, &nest(rest, value), rest.is_empty()));
        };
        let m = &at.members[k];
        let old = &text[m.value.clone()];
        if rest.is_empty() || old == "null" {
            // On one line if it was.
            let lines = own_line(text, m.key.start).filter(|_| !flat(old));
            let new = render(&nest(rest, value), lines.map(|within| (newline(text, m.value.start), within, look.unit)));
            return Ok(splice(text, &[(m.value.clone(), new)]));
        }
        if !old.starts_with('{') {
            return Err(Fail::Shape);
        }
        at = Scan { b: text.as_bytes(), i: m.value.start }.object(0, true)?;
    }
    Err(Fail::Shape)
}

/// An object with something in it, all on one line.
fn flat(value: &str) -> bool {
    value.starts_with('{') && value.contains('"') && !value.contains('\n')
}

/// The white space the line of `at` starts with.
fn lead(text: &str, at: usize) -> &str {
    let line = &text[text[..at].rfind('\n').map_or(0, |i| i + 1)..];
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

/// The same, if there is nothing else on the line before `at`.
fn own_line(text: &str, at: usize) -> Option<&str> {
    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    Some(&text[start..at]).filter(|l| l.trim_start_matches([' ', '\t']).is_empty())
}

/// `text` with `key` as a new last member of `at`. `last_step`: `value` is what goes in, not a list made for it.
fn insert(text: &str, look: &Look, at: &Object, key: &str, value: &Json, last_step: bool) -> String {
    // Goes after the last thing in there: a member, its comma or a comment. The white space after that stays.
    let end = text[..at.close].trim_end_matches(SPACE).len();
    let tail = &text[end..at.close];
    let nl = newline(text, at.close);
    let below = |at: usize| format!("{}{}", lead(text, at), look.unit);
    let line = || format!("{}: {}", quote(key), render(value, None));
    let lines = |within: &str| format!("{}: {}", quote(key), render(value, Some((nl, within, look.unit))));

    if end == at.open + 1 {
        // It is empty. `remove` can tell what was between the braces by how the entry is written.
        let new = if tail.contains('\n') && last_step {
            format!("{nl}{}{}{tail}", below(at.close), line())
        } else if tail.contains('\n') || look.spread {
            let within = below(at.open);
            let tail = tail.split(['\r', '\n']).next().unwrap_or_default();
            format!("{tail}{nl}{within}{}{nl}{}", lines(&within), lead(text, at.open))
        } else {
            format!("{tail}{}{tail}", line())
        };
        return splice(text, &[(end..at.close, new)]);
    }

    let mut edits = Vec::new();
    let last = at.members.last();
    let mut comma = "";
    if let Some(m) = last {
        match m.comma {
            // The last one has a comma after it: so does ours.
            Some(_) => comma = ",",
            None => edits.push((m.value.end..m.value.end, ",".to_owned())),
        }
    }
    let own = last.and_then(|m| own_line(text, m.key.start));
    let new = if own.is_some() || tail.contains('\n') {
        let within = own.map_or_else(|| below(at.close), str::to_owned);
        let like_last = last_step && last.is_some_and(|m| flat(&text[m.value.clone()]));
        format!("{nl}{within}{}{comma}", if like_last { line() } else { lines(&within) })
    } else {
        format!(" {}{comma}", line())
    };
    edits.push((end..end, new));
    splice(text, &edits)
}

/// `text` without member `k` of `at`: what `insert` did, undone.
fn remove(text: &str, at: &Object, k: usize) -> String {
    let m = &at.members[k];
    let from = text[..m.key.start].trim_end_matches(SPACE).len();
    let before = &text[from..m.key.start];
    let mut edits = Vec::new();

    // The comma after it goes too. If it was the last, the one before it.
    let mut gap = at.open + 1;
    if let Some(prev) = k.checked_sub(1).and_then(|p| at.members.get(p)) {
        gap = prev.comma.map_or(prev.value.end, |c| c + 1);
        if let (Some(c), None) = (prev.comma, m.comma) {
            edits.push((c..c + 1, String::new()));
        }
    }
    let close_comma = m.comma.filter(|c| text[m.value.end..*c].trim_matches(SPACE).is_empty());
    let to = close_comma.map_or(m.value.end, |c| c + 1);

    let rest = &text[to..at.close];
    if at.members.len() == 1 && from == at.open + 1 && rest.trim_matches(SPACE).is_empty() {
        // Nothing is left between the braces, so what was there before `insert` comes back.
        let was = if text[m.value.clone()].contains('\n') { before.split(['\r', '\n']).next().unwrap_or_default() } else { rest };
        return splice(text, &[(from..at.close, was.to_owned())]);
    }

    // The white space before it goes with it, unless that would pull what follows up into the line above:
    // after a `//` comment it would become part of the comment.
    let next = rest.trim_start_matches([' ', '\t']);
    let stays_below = next.starts_with(['\n', '\r']) || (next.is_empty() && !line_comment(&text[gap..m.key.start]));
    let gone = if before.is_empty() || (before.contains('\n') && !stays_below) { m.key.start..to + rest.len() - next.len() } else { from..to };
    edits.push((gone, String::new()));
    if let (Some(c), None) = (m.comma, close_comma) {
        edits.push((c..c + 1, String::new()));
    }
    splice(text, &edits)
}

/// Is the last thing in `gap` (white space and comments) a `//` comment?
fn line_comment(gap: &str) -> bool {
    let mut s = Scan { b: gap.as_bytes(), i: 0 };
    let mut last = false;
    while let Some(c) = s.peek() {
        if c == b'/' {
            last = s.b.get(s.i + 1) == Some(&b'/');
            if s.comment().is_err() {
                return true;
            }
        } else {
            s.i += 1;
        }
    }
    last
}

// ------------------------------------------------------------------ writing values

/// `v` over several lines, two spaces a step.
pub fn pretty(v: &Json) -> String {
    render(v, Some(("\n", "", "  ")))
}

/// `v` as text: on one line, or with the members of objects on lines of their own (the line ending, how far in
/// the line is that `v` starts on, and one step of indentation).
fn render(v: &Json, lines: Option<(&str, &str, &str)>) -> String {
    match v {
        Json::Obj(members) if !members.is_empty() => {
            let (before, deeper, end) = match lines {
                Some((nl, within, unit)) => (format!("{nl}{within}{unit}"), format!("{within}{unit}"), format!("{nl}{within}}}")),
                None => (String::new(), String::new(), "}".to_owned()),
            };
            let inner = lines.map(|(nl, _, unit)| (nl, deeper.as_str(), unit));
            let list: Vec<String> = members.iter().map(|(k, v)| format!("{before}{}: {}", quote(k), render(v, inner))).collect();
            format!("{{{}{end}", list.join(if lines.is_some() { "," } else { ", " }))
        }
        Json::Arr(items) => format!("[{}]", items.iter().map(|v| render(v, None)).collect::<Vec<_>>().join(", ")),
        _ => v.text(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::json::json;

    const PATH: [&str; 2] = ["mcpServers", "glassbox"];

    fn entry() -> Json {
        json!({"command": r"C:\Apps\Glassbox.exe", "args": ["--mcp"]})
    }

    /// Adds our entry and takes it out again; checks both, and that nothing is left of it.
    #[track_caller]
    fn there_and_back(text: &str) -> String {
        let new = put(text, &PATH, &entry()).unwrap_or_else(|e| panic!("{e:?} for {text:?}"));
        assert_eq!(get(&new, &PATH).unwrap(), Some(entry()), "in {new:?}");
        let back = cut(&new, &PATH).unwrap_or_else(|e| panic!("{e:?} for {new:?}"));
        assert_eq!(back, text, "by way of {new:?}");
        new
    }

    #[test]
    fn looks_like_the_rest_of_the_file() {
        // Two spaces, a neighbour over several lines.
        let new = there_and_back(
            r#"{
  "theme": "dark",
  "mcpServers": {
    "files": {
      "command": "npx"
    }
  },
  "other": 1
}
"#,
        );
        assert_eq!(
            new,
            r#"{
  "theme": "dark",
  "mcpServers": {
    "files": {
      "command": "npx"
    },
    "glassbox": {
      "command": "C:\\Apps\\Glassbox.exe",
      "args": ["--mcp"]
    }
  },
  "other": 1
}
"#
        );
        // An empty list, the way most apps create it.
        assert_eq!(
            there_and_back("{\n  \"mcpServers\": {}\n}"),
            "{\n  \"mcpServers\": {\n    \"glassbox\": {\n      \"command\": \"C:\\\\Apps\\\\Glassbox.exe\",\n      \"args\": [\"--mcp\"]\n    }\n  }\n}"
        );
        // Tabs and CRLF.
        assert_eq!(
            there_and_back("{\r\n\t\"mcpServers\": {\r\n\t\t\"a\": {\r\n\t\t\t\"command\": \"x\"\r\n\t\t}\r\n\t}\r\n}\r\n"),
            "{\r\n\t\"mcpServers\": {\r\n\t\t\"a\": {\r\n\t\t\t\"command\": \"x\"\r\n\t\t},\r\n\t\t\"glassbox\": {\r\n\t\t\t\"command\": \"C:\\\\Apps\\\\Glassbox.exe\",\r\n\t\t\t\"args\": [\"--mcp\"]\r\n\t\t}\r\n\t}\r\n}\r\n"
        );
        // A neighbour on one line, and trailing commas.
        assert_eq!(
            there_and_back("{\n    \"mcpServers\": {\n        \"a\": {\"command\": \"x\"}, // mine\n    },\n}"),
            "{\n    \"mcpServers\": {\n        \"a\": {\"command\": \"x\"}, // mine\n        \"glassbox\": {\"command\": \"C:\\\\Apps\\\\Glassbox.exe\", \"args\": [\"--mcp\"]},\n    },\n}"
        );
        // All on one line.
        assert_eq!(
            there_and_back(r#"{"mcpServers":{"a":{"command":"x"}},"b":1}"#),
            r#"{"mcpServers":{"a":{"command":"x"}, "glassbox": {"command": "C:\\Apps\\Glassbox.exe", "args": ["--mcp"]}},"b":1}"#
        );
        assert_eq!(there_and_back(r#"{ "mcpServers": { } }"#), r#"{ "mcpServers": { "glassbox": {"command": "C:\\Apps\\Glassbox.exe", "args": ["--mcp"]} } }"#);
    }

    /// Files with the list in them, as odd as people make them.
    const ODD: &[&str] = &[
        r#"{"mcpServers":{}}"#,
        r#"{"mcpServers":{ }}"#,
        "{\"mcpServers\":{\n}}",
        "{\n\"mcpServers\": {}\n}",
        "{\n\"mcpServers\": {\n}\n}\n",
        "{\n  \"mcpServers\": { }\n}",
        "{\n  \"mcpServers\": {\n  }\n}",
        "{\n  \"mcpServers\": {\n\n\n  }\n}",
        "{\n  \"mcpServers\": {   \n  }\n}",
        "{\r\n  \"mcpServers\": {\r\n  }\r\n}\r\n",
        "{\r\n  \"mcpServers\": {}\r\n}\r\n",
        "{\r\n  \"mcpServers\": {\t}\r\n}",
        "\u{FEFF}{\r\n  \"mcpServers\": {}\r\n}\r\n",
        // Comments, wherever they can be.
        "// top\n{ // open\n  /* a */ \"mcpServers\" /* b */ : /* c */ { // none yet\n  } // end\n}\n// bottom\n",
        "{\n  \"mcpServers\": {\n    // add servers here\n  }\n}",
        "{\n  \"mcpServers\": { /* none */ }\n}",
        "{\"mcpServers\": {/* none */}}",
        "{\n  \"mcpServers\": {\n    \"a\": {} // a\n    // \"b\": {}\n  }\n}",
        "{\n  \"mcpServers\": {\n    \"a\": {} /* a */ , // still a\n    /* \"glassbox\": {} */\n  }\n}",
        "{\n  \"mcpServers\": {\n    \"a\": {} // a, with spaces after   \n  }\n}",
        "{ \"mcpServers\": { \"a\": 1 /* x */ } }",
        "{ \"mcpServers\": { \"a\": 1 /* x */, } }",
        // Braces and commas in odd places.
        "{\n  \"mcpServers\": {\n    \"a\": 1,\n    \"b\": 2}}",
        "{\n  \"mcpServers\": { \"a\": {\n    \"command\": \"x\"\n  }, \"b\": {\n    \"command\": \"y\"\n  } }\n}",
        "{\n  \"mcpServers\":\n  {\n    \"a\": 1\n    ,\n    \"b\": 2\n  }\n}",
        "{\n  \"mcpServers\": {\n    \"a\": 1\n    ,\n  }\n}",
        "{\"mcpServers\"\n:\n{\"a\"\n:\n1}}",
        "{\r\"mcpServers\":\r{\r\"a\":1\r}\r}",
        // Strings that look like something else.
        r#"{"url": "https://example.com/*x*/", "mcpServers": {"glassbox-old": {"command": "// \"glassbox\": {}"}}}"#,
        r#"{"a": "\\", "b": "\"mcpServers\": {", "mcpServers": {"x\"y": 1}}"#,
        r#"{"mcpServers": {"glass\nbox": 1, "Glassbox": 2, "": 3}}"#,
        // Names that need a closer look: this is "mcpServers".
        r#"{"mcp\u0053ervers": {"a": 1}}"#,
        // Our name elsewhere.
        r#"{"glassbox": 1, "projects": {"C:/x": {"mcpServers": {"glassbox": {"command": "y"}}}}, "mcpServers": {"a": {"glassbox": 2}}}"#,
        // Not only ASCII.
        "{\n  \"größe\": \"日本 😀\",\n  \"mcpServers\": {\n    \"é\": \"ü\"\n  }\n}",
        // Numbers and words as they are written.
        r#"{"n": [1.50, -0, 1E+2, 99999999999999999999, true, null], "mcpServers": {"a": 1.0}}"#,
        // The last of two lists is the one that counts.
        r#"{"mcpServers": {"a": 1}, "mcpServers": {"b": 2}}"#,
    ];

    #[test]
    fn leaves_no_trace() {
        for text in ODD {
            there_and_back(text);
            // The same with Windows line endings.
            if !text.contains('\r') {
                there_and_back(&text.replace('\n', "\r\n"));
            }
        }
    }

    #[test]
    fn makes_the_list_if_it_is_missing() {
        let full = "{\n  \"mcpServers\": {\n    \"glassbox\": {\n      \"command\": \"C:\\\\Apps\\\\Glassbox.exe\",\n      \"args\": [\"--mcp\"]\n    }\n  }\n}";
        for text in ["", "  \r\n", "\u{FEFF}"] {
            assert_eq!(put(text, &PATH, &entry()).unwrap(), format!("{full}\n"));
        }
        assert_eq!(put("{}", &PATH, &entry()).unwrap(), full);
        assert_eq!(put("{\n}\n", &PATH, &entry()).unwrap(), format!("{full}\n"));
        assert_eq!(put("{\n  \"a\": 1\n}", &PATH, &entry()).unwrap(), full.replacen("{\n", "{\n  \"a\": 1,\n", 1));
        assert_eq!(put("{\n  \"mcpServers\": null\n}", &PATH, &entry()).unwrap(), full);
        assert_eq!(put(r#"{"a":1}"#, &PATH, &entry()).unwrap(), r#"{"a":1, "mcpServers": {"glassbox": {"command": "C:\\Apps\\Glassbox.exe", "args": ["--mcp"]}}}"#);
        // Taking it out leaves the empty list.
        assert_eq!(cut(full, &PATH).unwrap(), "{\n  \"mcpServers\": {}\n}");
        // Two steps at once.
        let deep = put("{\n  \"a\": 1\n}", &["mcp", "servers", "glassbox"], &json!(1)).unwrap();
        assert_eq!(deep, "{\n  \"a\": 1,\n  \"mcp\": {\n    \"servers\": {\n      \"glassbox\": 1\n    }\n  }\n}");
    }

    #[test]
    fn changes_one_value_in_place() {
        let text = "{\n  \"mcpServers\": {\n    \"glassbox\": {\n      // my own copy\n      \"command\": \"C:\\\\Old\\\\Glassbox.exe\", // moved\n      \"timeout\": 60\n    }, \"b\": 1\n  }\n}";
        let at = ["mcpServers", "glassbox", "command"];
        assert_eq!(put(text, &at, &json!(r"C:\New\Glassbox.exe")).unwrap(), text.replace(r"C:\\Old", r"C:\\New"));
        // Setting what is there already changes nothing.
        assert_eq!(put(text, &at, &json!(r"C:\Old\Glassbox.exe")).unwrap(), text);
        // The whole entry, on several lines and on one.
        let new = put(text, &PATH, &entry()).unwrap();
        assert_eq!(new, "{\n  \"mcpServers\": {\n    \"glassbox\": {\n      \"command\": \"C:\\\\Apps\\\\Glassbox.exe\",\n      \"args\": [\"--mcp\"]\n    }, \"b\": 1\n  }\n}");
        assert_eq!(put(r#"{"mcpServers": {"glassbox": {"url": "x"}}}"#, &PATH, &json!({"a": 1})).unwrap(), r#"{"mcpServers": {"glassbox": {"a": 1}}}"#);
        assert_eq!(put(r#"{"mcpServers": {"glassbox": null, "c": 2}}"#, &PATH, &json!({"a": 1})).unwrap(), r#"{"mcpServers": {"glassbox": {"a": 1}, "c": 2}}"#);
    }

    #[test]
    fn cuts_only_ours() {
        let at = |list: &str| cut(&format!("{{\"mcpServers\": {{{list}}}}}"), &PATH).unwrap()["{\"mcpServers\": {".len()..].strip_suffix("}}").unwrap().to_owned();
        assert_eq!(at(r#""glassbox": 1, "b": 2"#), r#""b": 2"#);
        assert_eq!(at(r#""a": 1, "glassbox": 1, "b": 2"#), r#""a": 1, "b": 2"#);
        assert_eq!(at(r#""a": 1, "glassbox": 1"#), r#""a": 1"#);
        assert_eq!(at(r#""a": 1, "glassbox": 1,"#), r#""a": 1,"#);
        assert_eq!(at("\n  \"glassbox\": {\n    \"x\": 1\n  },\n  \"b\": 2\n"), "\n  \"b\": 2\n");
        assert_eq!(at("\n  \"glassbox\": 1, \"b\": 2\n"), "\n  \"b\": 2\n");
        // Comments around it are the user's.
        assert_eq!(at("\n  // ours\n  \"glassbox\": 1, // a task manager\n  \"b\": 2\n"), "\n  // ours\n  // a task manager\n  \"b\": 2\n");
        assert_eq!(at("\n  \"a\": 1, // first\n  \"glassbox\": 1 // second\n"), "\n  \"a\": 1 // first\n  // second\n");
        assert_eq!(at("\"glassbox\": 1 /* x */, \"b\": 2"), "/* x */ \"b\": 2");
        // Pulled up into the line above, "b" would become part of the comment.
        assert_eq!(at("// ours\n\"glassbox\": 1, \"b\": 2"), "// ours\n\"b\": 2");
        assert_eq!(at("\"a\": 1, // ours\n\"glassbox\": 1"), "\"a\": 1 // ours\n");
        assert_eq!(at("// ours\n\"glassbox\": 1 }, \"x\": {"), "// ours\n}, \"x\": {");
        // There twice: both are ours, and either could be the one an app uses.
        assert_eq!(at(r#""glassbox": 1, "a": 2, "glassb\u006fx": 3"#), r#""a": 2"#);
        // Not there: nothing changes.
        assert_eq!(at(r#""a": 1"#), r#""a": 1"#);
        assert_eq!(cut("{ }", &PATH).unwrap(), "{ }");
        assert_eq!(cut("", &PATH).unwrap(), "");
        assert_eq!(cut(r#"{"mcpServers": []}"#, &PATH).unwrap(), r#"{"mcpServers": []}"#);
    }

    #[test]
    fn refuses_what_it_cannot_change_safely() {
        for text in ["[]", "1", "\"x\"", "null", r#"{"mcpServers": []}"#, r#"{"mcpServers": "x"}"#, r#"{"mcpServers": 1}"#, r#"{"mcpServers": false}"#] {
            assert_eq!(put(text, &PATH, &entry()), Err(Fail::Shape), "{text}");
        }
        for text in [
            "{", "}", "{\"a\"}", "{\"a\":}", "{a: 1}", "{'a': 1}", "{\"a\": 1 \"b\": 2}", "{\"a\": 1}}", "{} {}", "{,}", "{\"a\": 1,,}", "{\"a\": [,]}", "{\"a\": [1,,]}",
            "{\"a\": nul}", "{\"a\": 01}", "{\"a\": \"\n\"}", "{\"a\": \"x}", "{\"a\": \"\\x\"}", "{ /* }", "{ / }", "{} /", "// only a comment", "{\"a\": 1} x", "\u{0}\u{0}\u{0}\u{0}",
            // Whether "b" is in the comment depends on who reads it.
            "{\"a\": 1, // x\r\"b\": 2}",
        ] {
            assert_eq!(put(text, &PATH, &entry()), Err(Fail::Broken), "{text:?}");
            assert_eq!(put(&format!("{{\"mcpServers\": {{}}, \"x\": {text}}}"), &PATH, &entry()), Err(Fail::Broken), "{text:?} inside");
        }
        let deep = |n: usize| format!("{{\"mcpServers\": {{}}, \"d\": {}1{}}}", "[".repeat(n), "]".repeat(n));
        there_and_back(&deep(63));
        for n in [64, 65, 100, 100_000] {
            assert_eq!(put(&deep(n), &PATH, &entry()), Err(Fail::Broken));
            assert_eq!(check(&deep(n)), Err(Fail::Broken));
        }
        assert_eq!(put(&"{\"mcpServers\":".repeat(100_000), &PATH, &entry()), Err(Fail::Broken));
        assert_eq!(put("{}", &[], &entry()), Err(Fail::Shape));
    }

    #[test]
    fn reads() {
        let text = "{ // x\n \"mcpServers\": {\"a\": [1, 2,], /* */ \"glassbox\": {\"command\": \"x\", // y\n \"args\": [\"--mcp\",],}}}";
        assert_eq!(get(text, &PATH).unwrap(), Some(json!({"command": "x", "args": ["--mcp"]})));
        assert_eq!(get(text, &["mcpServers", "b"]).unwrap(), None);
        assert_eq!(get(text, &["mcpServers", "a", "glassbox"]).unwrap(), None);
        assert_eq!(get("", &PATH).unwrap(), None);
        // Ours only at the top, not in a project; and the last one of two.
        assert_eq!(get(r#"{"projects": {"x": {"mcpServers": {"glassbox": 1}}}}"#, &PATH).unwrap(), None);
        assert_eq!(get(r#"{"mcpServers": {"glassbox": 1, "glassbox": 2}}"#, &PATH).unwrap(), Some(json!(2)));
        assert_eq!(get(r#"{"mcpServers": {"glassbox": 1}, "mcpServers": {}}"#, &PATH).unwrap(), None);
        assert_eq!(get("{\"mcpServers\": {\"glassbox\": ", &PATH), Err(Fail::Broken));
    }

    /// Damaged files give an error or a change that is right, never a panic.
    #[test]
    fn never_panics() {
        let text = "\u{FEFF}{ // é\r\n  \"a\": [1, {\"b\": null,},], /* 😀 */\r\n  \"mcpServers\": {\r\n    \"é\": \"\\u00e9\\\\\", // x\r\n    \"glassbox\": {\"command\": \"C:\\\\x\"},\r\n  },\r\n}\r\n";
        there_and_back(&cut(text, &PATH).unwrap());
        for i in (0..=text.len()).filter(|i| text.is_char_boundary(*i)) {
            let _ = (put(&text[..i], &PATH, &entry()), cut(&text[..i], &PATH), get(&text[i..], &PATH));
            for junk in ["\"", "\\", "{", "}", "[", "]", ",", ":", "/", "//", "/*", "*/", "\r", "\n", "é", "1", "\u{0}"] {
                let t = format!("{}{junk}{}", &text[..i], &text[i..]);
                assert_eq!(matches!(check(&t), Ok(()) | Err(Fail::Shape)), tree(&t).is_ok(), "{t:?}");
                let _ = get(&t, &PATH);
                if let Ok(new) = put(&t, &PATH, &entry()) {
                    assert_eq!(get(&new, &PATH).unwrap(), Some(entry()));
                }
                if let Ok(new) = cut(&t, &PATH) {
                    assert_eq!(get(&new, &PATH).unwrap(), None);
                }
            }
        }
    }

    /// Files nobody would think of: random ones, with comments, commas and white space everywhere.
    #[test]
    fn random_files() {
        struct Dice(u64);
        impl Dice {
            fn roll(&mut self, n: u64) -> u64 {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 7;
                self.0 ^= self.0 << 17;
                self.0 % n
            }
            fn pick<'a>(&mut self, of: &[&'a str]) -> &'a str {
                of[self.roll(of.len() as u64) as usize]
            }
            fn gap(&mut self, nl: &str) -> String {
                let mut s = String::new();
                for _ in 0..self.roll(3) {
                    match self.roll(9) {
                        0 => s += &format!("//{}{nl}", self.pick(&["", " \"glassbox\": {", " }", " é, ", " /* ", "  "])),
                        1 => s += self.pick(&["/**/", "/* } */", "/* \"a\": 1, */", "/* // */", "/* é\n */", "/***/"]),
                        2..=4 => s += nl,
                        5 | 6 => s += self.pick(&["  ", "\t", "    "]),
                        _ => s += " ",
                    }
                }
                s
            }
            fn value(&mut self, nl: &str, depth: u64) -> String {
                match self.roll(if depth > 3 { 4 } else { 7 }) {
                    0 => self.pick(&["1", "-0.50", "true", "null", "1E3"]).into(),
                    1..=3 => self.pick(&["\"\"", "\"x\"", "\"// }\"", "\"\\\"\"", "\"é\\\\\"", "\"glassbox\""]).into(),
                    4 => {
                        let list: Vec<String> = (0..self.roll(4)).map(|_| format!("{}{}{}", self.gap(nl), self.value(nl, depth + 1), self.gap(nl))).collect();
                        self.close('[', &list, ']', nl)
                    }
                    _ => {
                        let keys = ["a", "b", "mcpServers", "é", "x y", "c\\\\"];
                        let list: Vec<String> = (0..self.roll(4)).map(|_| self.member(keys, nl, depth)).collect();
                        self.close('{', &list, '}', nl)
                    }
                }
            }
            fn member(&mut self, keys: [&str; 6], nl: &str, depth: u64) -> String {
                let key = self.pick(&keys);
                format!("{}\"{key}\"{}:{}{}{}", self.gap(nl), self.gap(nl), self.gap(nl), self.value(nl, depth + 1), self.gap(nl))
            }
            fn close(&mut self, open: char, list: &[String], close: char, nl: &str) -> String {
                let comma = if !list.is_empty() && self.roll(3) == 0 { "," } else { "" };
                let end = if list.is_empty() || !comma.is_empty() { self.gap(nl) } else { String::new() };
                format!("{open}{}{comma}{end}{close}", list.join(","))
            }
        }
        let mut dice = Dice(0x9E37_79B9_7F4A_7C15);
        let mut with_list = 0;
        for _ in 0..30_000 {
            let nl = dice.pick(&["\n", "\r\n"]);
            let mut list: Vec<String> = (0..dice.roll(3)).map(|_| dice.member(["a", "b", "c", "é", "x y", "d"], nl, 1)).collect();
            let servers: Vec<String> = (0..dice.roll(3)).map(|_| dice.member(["a", "b", "glassbox2", "é", "x y", "\\\\"], nl, 2)).collect();
            let has = dice.roll(4) > 0;
            if has {
                let servers = dice.close('{', &servers, '}', nl);
                let at = dice.roll(list.len() as u64 + 1) as usize;
                list.insert(at, format!("{}\"mcpServers\"{}:{}{servers}{}", dice.gap(nl), dice.gap(nl), dice.gap(nl), dice.gap(nl)));
                with_list += 1;
            }
            let text = format!("{}{}{}", dice.gap(nl), dice.close('{', &list, '}', nl), dice.gap(nl));
            assert!(tree(&text).is_ok(), "a bad test: {text:?}");
            if has {
                there_and_back(&text);
            } else {
                let new = put(&text, &PATH, &entry()).unwrap_or_else(|e| panic!("{e:?} for {text:?}"));
                let back = cut(&new, &PATH).unwrap_or_else(|e| panic!("{e:?} for {new:?}"));
                assert_eq!(get(&back, &["mcpServers"]).unwrap(), Some(Json::obj()), "{back:?}");
            }
        }
        assert!(with_list > 20_000);
    }

    /// Claude Code keeps years of history in the file its servers are in.
    #[test]
    fn many_megabytes() {
        let project = r#"{"history": ["a \"quoted\" thing // not a comment", "ünï"], "mcpServers": {"glassbox": {"command": "y"}}, "n": [1, 2.5, true]}"#;
        let projects: Vec<String> = (0..40_000).map(|i| format!("    \"C:/work/{i}\": {project}")).collect();
        let text = format!("{{\n  \"projects\": {{\n{}\n  }},\n  \"mcpServers\": {{}},\n  \"z\": 1\n}}\n", projects.join(",\n"));
        assert!(text.len() > 5_000_000);
        let start = std::time::Instant::now();
        assert_eq!(get(&text, &PATH).unwrap(), None);
        println!("read {} MB in {:?}", text.len() / 1_000_000, start.elapsed());
        let start = std::time::Instant::now();
        there_and_back(&text);
        println!("added and cut in {:?}", start.elapsed());
    }
}
