//! The same for the one TOML file among them, Codex's `config.toml`, where a server is a table of its own:
//!
//! ```toml
//! [mcp_servers.glassbox]
//! command = 'C:\Apps\Glassbox.exe'
//! args = ["--mcp"]
//! ```
//!
//! Ours goes to the end of the file, and is cut out again with the tables in it. The rest is only read: to tell
//! headers from text that looks like one, and to prove that nothing else changed.

use std::ops::Range;

use super::text::{blank, newline, splice};
use super::Fail;
use crate::mcp::json::{quote, Json};

const LIST: &str = "mcp_servers";
const NAME: &str = "glassbox";
const MAX_DEPTH: u32 = 64;

enum What {
    /// `[a.b]`, or `[[a.b]]` if `list`.
    Head { path: Vec<String>, list: bool },
    /// `a.b = value`
    Pair { key: Vec<String>, value: Json, at: Range<usize> },
}

/// A header or a pair, and the lines it takes up, line break included.
struct Stmt {
    lines: Range<usize>,
    what: What,
}

// ------------------------------------------------------------------ reading

struct Scan<'a> {
    t: &'a str,
    i: usize,
}

impl<'a> Scan<'a> {
    fn rest(&self) -> &'a str {
        self.t.get(self.i..).unwrap_or_default()
    }

    fn peek(&self) -> Option<u8> {
        self.t.as_bytes().get(self.i).copied()
    }

    fn eat(&mut self, c: u8) -> bool {
        let hit = self.peek() == Some(c);
        self.i += hit as usize;
        hit
    }

    fn need(&mut self, c: u8) -> Result<(), Fail> {
        if self.eat(c) { Ok(()) } else { Err(Fail::Broken) }
    }

    fn spaces(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.i += 1;
        }
    }

    /// Takes a line break, if there is one here.
    fn line_break(&mut self) -> bool {
        let n = if self.rest().starts_with("\r\n") { 2 } else { self.rest().starts_with('\n') as usize };
        self.i += n;
        n > 0
    }

    /// Takes a comment, if there is one here, but not the line break after it.
    fn comment(&mut self) -> Result<(), Fail> {
        if self.peek() == Some(b'#') {
            let line = self.rest().split('\n').next().unwrap_or_default();
            let line = line.strip_suffix('\r').unwrap_or(line);
            if line.chars().any(|c| c.is_ascii_control() && c != '\t') {
                return Err(Fail::Broken);
            }
            self.i += line.len();
        }
        Ok(())
    }

    /// Nothing but a comment may follow on the line.
    fn line_end(&mut self) -> Result<(), Fail> {
        self.spaces();
        self.comment()?;
        if self.line_break() || self.i >= self.t.len() { Ok(()) } else { Err(Fail::Broken) }
    }

    /// White space, line breaks and comments, as they may be inside an array.
    fn gap(&mut self) -> Result<(), Fail> {
        loop {
            self.spaces();
            self.comment()?;
            if !self.line_break() {
                return Ok(());
            }
        }
    }

    fn word(&mut self, of: impl Fn(char) -> bool) -> &'a str {
        let rest = self.rest();
        let w = &rest[..rest.find(|c| !of(c)).unwrap_or(rest.len())];
        self.i += w.len();
        w
    }

    /// `a."b c".d`, and the spaces around it.
    fn key(&mut self) -> Result<Vec<String>, Fail> {
        let mut path = Vec::new();
        loop {
            self.spaces();
            path.push(if matches!(self.peek(), Some(b'"' | b'\'')) {
                self.string(false)?
            } else {
                let w = self.word(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
                if w.is_empty() {
                    return Err(Fail::Broken);
                }
                w.to_owned()
            });
            self.spaces();
            if !self.eat(b'.') {
                return Ok(path);
            }
        }
    }

    /// What a string says. There are four kinds: 'as it is' and "with escapes", and both `long`, over several
    /// lines between triple quotes.
    fn string(&mut self, long: bool) -> Result<String, Fail> {
        let raw = self.peek() == Some(b'\'');
        let (q, triple) = if raw { ('\'', "'''") } else { ('"', "\"\"\"") };
        let long = long && self.rest().starts_with(triple);
        self.i += if long { 3 } else { 1 };
        if long {
            self.line_break(); // right after the opening quotes it doesn't count
        }
        let mut out = String::new();
        loop {
            out += self.word(|c| c != q && (raw || c != '\\') && (!c.is_ascii_control() || c == '\t'));
            match self.peek() {
                Some(b'"' | b'\'') if !long => {
                    self.i += 1;
                    return Ok(out);
                }
                // Up to two quotes may stand right before the closing ones.
                Some(b'"' | b'\'') => {
                    let run = self.word(|c| c == q);
                    let end = run.len() >= 3;
                    out += &run[..run.len() - if end { 3 } else { 0 }];
                    if end {
                        return if run.len() <= 5 { Ok(out) } else { Err(Fail::Broken) };
                    }
                }
                Some(b'\\') => self.escape(long, &mut out)?,
                Some(b'\n' | b'\r') if long && self.line_break() => out.push('\n'),
                _ => return Err(Fail::Broken),
            }
        }
    }

    fn escape(&mut self, long: bool, out: &mut String) -> Result<(), Fail> {
        self.i += 1;
        let c = self.peek().ok_or(Fail::Broken)?;
        if long && matches!(c, b' ' | b'\t' | b'\r' | b'\n') {
            // At the end of a line: the text goes on with the next word.
            self.spaces();
            if !self.line_break() {
                return Err(Fail::Broken);
            }
            self.word(|c| matches!(c, ' ' | '\t' | '\r' | '\n'));
            return Ok(());
        }
        self.i += 1;
        let digits = match c {
            b'x' => 2,
            b'u' => 4,
            b'U' => 8,
            _ => {
                out.push(match c {
                    b'"' | b'\\' => c as char,
                    b'b' => '\u{8}',
                    b't' => '\t',
                    b'n' => '\n',
                    b'f' => '\u{c}',
                    b'r' => '\r',
                    b'e' => '\u{1b}',
                    _ => return Err(Fail::Broken),
                });
                return Ok(());
            }
        };
        let hex = self.rest().get(..digits).filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit())).ok_or(Fail::Broken)?;
        out.push(u32::from_str_radix(hex, 16).ok().and_then(char::from_u32).ok_or(Fail::Broken)?);
        self.i += digits;
        Ok(())
    }

    fn value(&mut self, depth: u32) -> Result<Json, Fail> {
        if depth > MAX_DEPTH {
            return Err(Fail::Broken);
        }
        match self.peek() {
            Some(b'"' | b'\'') => self.string(true).map(Json::Str),
            Some(b'[') => {
                self.i += 1;
                let mut items = Vec::new();
                loop {
                    self.gap()?;
                    if self.eat(b']') {
                        return Ok(Json::Arr(items));
                    }
                    items.push(self.value(depth + 1)?);
                    self.gap()?;
                    if !self.eat(b',') && self.peek() != Some(b']') {
                        return Err(Fail::Broken);
                    }
                }
            }
            Some(b'{') => {
                self.i += 1;
                let mut t = Table::default();
                loop {
                    self.gap()?;
                    if self.eat(b'}') {
                        return Ok(t.json());
                    }
                    let key = self.key()?;
                    self.need(b'=')?;
                    self.spaces();
                    t.put(&key, self.value(depth + 1)?)?;
                    self.gap()?;
                    if !self.eat(b',') && self.peek() != Some(b'}') {
                        return Err(Fail::Broken);
                    }
                }
            }
            _ => self.scalar(),
        }
    }

    /// true, false, a number or a date. Only what a plain number says is worked out; the rest stays as written.
    fn scalar(&mut self) -> Result<Json, Fail> {
        let from = self.i;
        let part = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.' | '_' | ':');
        let first = self.word(part);
        // "2026-12-24 18:00:00" is one date.
        let more = self.rest().as_bytes();
        if first.len() == 10 && first.as_bytes()[4] == b'-' && more.first() == Some(&b' ') && more.get(1).is_some_and(u8::is_ascii_digit) {
            self.i += 1;
            self.word(part);
        }
        let w = &self.t[from..self.i];
        match w {
            "true" => return Ok(Json::Bool(true)),
            "false" => return Ok(Json::Bool(false)),
            _ => {}
        }
        let digits = w.trim_start_matches(['+', '-']);
        if !digits.starts_with(|c: char| c.is_ascii_digit()) && !matches!(digits, "inf" | "nan") {
            return Err(Fail::Broken);
        }
        let plain = w.replace('_', "");
        let num = plain.parse::<f64>().ok().filter(|f| f.is_finite()).map(Json::Num);
        Ok(plain.parse::<i64>().map(Json::Int).ok().or(num).unwrap_or_else(|| Json::Str(w.to_owned())))
    }
}

/// The headers and pairs of a document, in order.
fn scan(text: &str) -> Result<Vec<Stmt>, Fail> {
    let mut s = Scan { t: text, i: if text.starts_with('\u{FEFF}') { 3 } else { 0 } };
    let mut out = Vec::new();
    loop {
        let from = s.i;
        s.spaces();
        let what = match s.peek() {
            None => return Ok(out),
            Some(b'#' | b'\n' | b'\r') => {
                s.line_end()?;
                continue;
            }
            Some(b'[') => {
                s.i += 1;
                let list = s.eat(b'[');
                let path = s.key()?;
                s.need(b']')?;
                if list {
                    s.need(b']')?;
                }
                What::Head { path, list }
            }
            Some(_) => {
                let key = s.key()?;
                s.need(b'=')?;
                s.spaces();
                let from = s.i;
                let value = s.value(0)?;
                What::Pair { key, value, at: from..s.i }
            }
        };
        s.line_end()?;
        out.push(Stmt { lines: from..s.i, what });
    }
}

// ------------------------------------------------------------------ what a document says

/// What brought a table about. That decides who may add to it.
#[derive(Default, PartialEq, Clone, Copy)]
enum Made {
    /// A header of a table inside it.
    #[default]
    Passing,
    Header,
    Dots,
}

#[derive(Default)]
struct Table {
    made: Made,
    items: Vec<(String, Node)>,
}

enum Node {
    /// An inline table is one too: nothing can be added to it.
    Value(Json),
    Table(Table),
    List(Vec<Table>),
}

impl Table {
    fn find(&self, key: &str) -> Option<usize> {
        self.items.iter().position(|(k, _)| k == key)
    }

    /// The table called `key`, made if it isn't there. Of a list of tables, the last one.
    fn enter(&mut self, key: &str, made: Made) -> Result<&mut Table, Fail> {
        let i = self.find(key).unwrap_or_else(|| {
            self.items.push((key.to_owned(), Node::Table(Table { made, items: Vec::new() })));
            self.items.len() - 1
        });
        match &mut self.items[i].1 {
            // Dots don't reach into what a header has made.
            Node::Table(t) if made == Made::Dots && t.made == Made::Header => Err(Fail::Broken),
            Node::List(_) if made == Made::Dots => Err(Fail::Broken),
            Node::Table(t) => Ok(t),
            Node::List(v) => v.last_mut().ok_or(Fail::Broken),
            Node::Value(_) => Err(Fail::Broken),
        }
    }

    fn put(&mut self, key: &[String], value: Json) -> Result<(), Fail> {
        let (key, way) = key.split_last().ok_or(Fail::Broken)?;
        let t = way.iter().try_fold(self, |t, k| t.enter(k, Made::Dots))?;
        if t.find(key).is_some() {
            return Err(Fail::Broken);
        }
        t.items.push((key.clone(), Node::Value(value)));
        Ok(())
    }

    fn head(&mut self, path: &[String], list: bool) -> Result<(), Fail> {
        let (key, way) = path.split_last().ok_or(Fail::Broken)?;
        let t = way.iter().try_fold(self, |t, k| t.enter(k, Made::Passing))?;
        let new = Table { made: Made::Header, items: Vec::new() };
        let Some(i) = t.find(key) else {
            t.items.push((key.clone(), if list { Node::List(vec![new]) } else { Node::Table(new) }));
            return Ok(());
        };
        match &mut t.items[i].1 {
            Node::List(v) if list => v.push(new),
            Node::Table(t) if !list && t.made == Made::Passing => t.made = Made::Header,
            _ => return Err(Fail::Broken),
        }
        Ok(())
    }

    fn json(&self) -> Json {
        Json::Obj(self.items.iter().map(|(k, n)| (k.clone(), n.json())).collect())
    }

    /// Takes our entry out, and the list of servers too if it was only there for our sake.
    fn take(&mut self) {
        if let Some(i) = self.find(LIST)
            && let Node::Table(list) = &mut self.items[i].1
            && let Some(k) = list.find(NAME)
        {
            list.items.remove(k);
            if list.items.is_empty() && list.made == Made::Passing {
                self.items.remove(i);
            }
        }
    }
}

impl Node {
    fn json(&self) -> Json {
        match self {
            Node::Value(v) => v.clone(),
            Node::Table(t) => t.json(),
            Node::List(v) => Json::Arr(v.iter().map(Table::json).collect()),
        }
    }
}

fn read(text: &str) -> Result<Table, Fail> {
    let mut root = Table::default();
    let mut here: &[String] = &[];
    let stmts = scan(text)?;
    for s in &stmts {
        match &s.what {
            What::Head { path, list } => {
                root.head(path, *list)?;
                here = path;
            }
            What::Pair { key, value, .. } => here.iter().try_fold(&mut root, |t, k| t.enter(k, Made::Passing))?.put(key, value.clone())?,
        }
    }
    Ok(root)
}

/// Our entry, however it is written.
pub fn get(text: &str) -> Result<Option<Json>, Fail> {
    Ok(read(text)?.json().at(&[LIST, NAME]).cloned())
}

// ------------------------------------------------------------------ changing

/// `text` with our table at the end. There must be none yet.
pub fn add(text: &str, entry: &Json) -> Result<String, Fail> {
    let old = read(text)?;
    if let Some(i) = old.find(LIST) {
        // Nothing can be added to `mcp_servers = { … }`, and `[[mcp_servers]]` would be something else.
        let Node::Table(list) = &old.items[i].1 else {
            return Err(Fail::Shape);
        };
        if list.find(NAME).is_some() {
            return Err(Fail::Shape);
        }
    }
    let nl = newline(text, text.len());
    let ends = blank(text) || text.ends_with('\n');
    let mut new = if blank(text) { String::new() } else { format!("{text}{nl}{}", if ends { "" } else { nl }) };
    new += &format!("[{LIST}.{NAME}]");
    for (k, v) in entry.as_obj().unwrap_or_default() {
        new += &format!("{nl}{k} = {}", render(v));
    }
    // A file without a line break at its end stays one. That also tells `cut` what was there.
    if ends {
        new += nl;
    }
    prove(text, &new, Some(entry))?;
    Ok(new)
}

/// `text` with another value for `key` in our table, which must have a header of its own.
pub fn set(text: &str, key: &str, value: &Json) -> Result<String, Fail> {
    let stmts = scan(text)?;
    let head = stmts.iter().position(|s| matches!(&s.what, What::Head { path, list: false } if ours(path) && path.len() == 2)).ok_or(Fail::Shape)?;
    let pairs = stmts[head + 1..].iter().take_while(|s| matches!(s.what, What::Pair { .. }));
    let mut end = stmts[head].lines.end;
    let mut edit = None;
    for s in pairs {
        end = s.lines.end;
        if let What::Pair { key: k, at, .. } = &s.what
            && *k == [key]
        {
            edit = Some((at.clone(), render(value)));
        }
    }
    let edit = edit.unwrap_or_else(|| {
        let (nl, line) = (newline(text, end), format!("{key} = {}", render(value)));
        (end..end, if text[..end].ends_with('\n') { format!("{line}{nl}") } else { format!("{nl}{line}") })
    });
    let new = splice(text, &[edit]);
    let mut want = get(text)?.ok_or(Fail::Shape)?;
    want.set(key, value.clone());
    prove(text, &new, Some(&want))?;
    Ok(new)
}

/// `text` without our table and the tables in it.
pub fn cut(text: &str) -> Result<String, Fail> {
    let stmts = scan(text)?;
    let mut edits: Vec<(Range<usize>, String)> = Vec::new();
    let mut i = 0;
    while i < stmts.len() {
        let from = stmts[i].lines.start;
        let hit = matches!(&stmts[i].what, What::Head { path, .. } if ours(path));
        i += 1;
        if hit {
            while stmts.get(i).is_some_and(|s| matches!(s.what, What::Pair { .. })) {
                i += 1;
            }
            // Up to the last pair: comments after that are about what comes next.
            let r = and_space(text, from..stmts[i - 1].lines.end);
            let done = edits.last().map_or(0, |(r, _)| r.end);
            edits.push((r.start.max(done)..r.end, String::new()));
        }
    }
    let new = splice(text, &edits);
    prove(text, &new, None)?;
    Ok(new)
}

fn ours(path: &[String]) -> bool {
    path.len() >= 2 && path[0] == LIST && path[1] == NAME
}

/// The lines of a table together with the empty line that set it apart.
fn and_space(text: &str, lines: Range<usize>) -> Range<usize> {
    // Where the line break right before `at` starts.
    let back = |at: usize| text[..at].strip_suffix('\n').map(|t| t.strip_suffix('\r').unwrap_or(t).len());
    let Some(line) = back(lines.start) else {
        return lines;
    };
    let last = lines.end == text.len();
    if last && !text.ends_with('\n') {
        // `add` put two line breaks after a last line that had none.
        return back(line).unwrap_or(line)..lines.end;
    }
    let above = back(line).is_some();
    let below = last || text[lines.end..].starts_with(['\n', '\r']);
    if above && below { line..lines.end } else { lines }
}

/// Apart from our entry the two must say the same, and in the new one ours must say `want`.
fn prove(old: &str, new: &str, want: Option<&Json>) -> Result<(), Fail> {
    let right = match (&get(new)?, want) {
        (Some(ours), Some(want)) => alike(ours, want),
        (None, None) => true,
        _ => false,
    };
    let (mut old, mut new) = (read(old)?, read(new)?);
    old.take();
    new.take();
    if right && alike(&old.json(), &new.json()) { Ok(()) } else { Err(Fail::Shape) }
}

/// The same, whatever order it is in: tables have none.
fn alike(a: &Json, b: &Json) -> bool {
    match (a, b) {
        (Json::Obj(x), Json::Obj(y)) => x.len() == y.len() && x.iter().all(|(k, v)| b.get(k).is_some_and(|w| alike(v, w))),
        (Json::Arr(x), Json::Arr(y)) => x.len() == y.len() && x.iter().zip(y).all(|(v, w)| alike(v, w)),
        _ => a == b,
    }
}

fn render(v: &Json) -> String {
    match v {
        // 'C:\Apps' reads better than "C:\\Apps", but there is no way to write an apostrophe in it.
        Json::Str(s) if s.contains('\\') && !s.contains(|c: char| c == '\'' || c.is_control()) => format!("'{s}'"),
        Json::Str(s) => quote(s),
        Json::Arr(items) => format!("[{}]", items.iter().map(render).collect::<Vec<_>>().join(", ")),
        _ => v.text(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::json::json;

    fn entry() -> Json {
        json!({"command": r"C:\Apps\Glassbox.exe", "args": ["--mcp"]})
    }

    #[track_caller]
    fn there_and_back(text: &str) -> String {
        let new = add(text, &entry()).unwrap_or_else(|e| panic!("{e:?} for {text:?}"));
        assert_eq!(get(&new).unwrap(), Some(entry()), "in {new:?}");
        let back = cut(&new).unwrap_or_else(|e| panic!("{e:?} for {new:?}"));
        assert_eq!(back, text, "by way of {new:?}");
        new
    }

    #[test]
    fn goes_to_the_end() {
        let block = "[mcp_servers.glassbox]\ncommand = 'C:\\Apps\\Glassbox.exe'\nargs = [\"--mcp\"]";
        assert_eq!(there_and_back("model = \"x\"\n"), format!("model = \"x\"\n\n{block}\n"));
        assert_eq!(there_and_back("model = \"x\""), format!("model = \"x\"\n\n{block}"));
        assert_eq!(there_and_back(""), format!("{block}\n"));
        assert_eq!(add(" \n", &entry()).unwrap(), format!("{block}\n"));
        assert_eq!(add("\u{FEFF}\r\n", &entry()).unwrap(), format!("{block}\n").replace('\n', "\r\n"));
        assert_eq!(there_and_back("a = 1\r\n[b]\r\nc = 2\r\n"), format!("a = 1\r\n[b]\r\nc = 2\r\n\r\n{}\r\n", block.replace('\n', "\r\n")));
        // An apostrophe needs the other kind of string.
        let new = add("", &json!({"command": r"C:\Alex's PC\Glassbox.exe"})).unwrap();
        assert_eq!(new, "[mcp_servers.glassbox]\ncommand = \"C:\\\\Alex's PC\\\\Glassbox.exe\"\n");
    }

    #[test]
    fn leaves_no_trace() {
        for text in [
            "\n", "a = 1\n\n", "a = 1\n\n\n", "a = 1\n# the end", "a = 1\n# the end\n", "\u{FEFF}a = 1\r\n", "[a]", "[mcp_servers]\n", "[mcp_servers]\nother = 1\n",
            "mcp_servers.other.command = \"x\"\n",
            "[mcp_servers.other]\ncommand = \"x\"\n\n[mcp_servers.other.env]\nKEY = \"secret\"\n",
            "[mcp_servers.glassbox2]\ncommand = \"x\"\n",
            "[[mcp_servers2]]\na = 1\n[[mcp_servers2]]\na = 2",
            "[x.mcp_servers.glassbox]\ncommand = \"not ours\"\n",
            // Not headers, only strings that look like some.
            "a = \"\"\"\n[mcp_servers.glassbox]\ncommand = 'x'\n\"\"\"\n",
            "a = '''\n[mcp_servers.glassbox]\n'''\nb = [\n  \"x\", # [y]\n  [\"z\"],\n]\n",
            "a = \"\"\"x\\\n   y\"\"\"\"\"\nb = ''''a''''\n",
            "d = 1979-05-27 07:32:00 # a date\nn = [1_000, 0xFF, +1.5, -inf, nan, 1e3]\nt = { a.b = 1, 'c d' = { e = [] } }\n",
            "\"quoted key\".'x' = \"\\u00e9\\t\\\"\" # \"é\"\n",
        ] {
            if blank(text) {
                continue;
            }
            there_and_back(text);
            if !text.contains('\r') {
                there_and_back(&text.replace('\n', "\r\n"));
            }
        }
    }

    #[test]
    fn cuts_only_ours() {
        // In the middle, with tables of its own here and there; the comments are about what comes next.
        let text = "# mine\n[a]\nx = 1\n\n[mcp_servers.glassbox] # gb\ncommand = 'x' # y\n\n# still ours, but only a comment\nargs = [\n  \"--mcp\",\n]\n\n# the other one\n[mcp_servers.other]\ncommand = 'y'\n\n[mcp_servers.glassbox.env]\nA = 'b'\n[[mcp_servers.glassbox.tools]]\nn = 1\n[z]\n";
        assert_eq!(cut(text).unwrap(), "# mine\n[a]\nx = 1\n\n# the other one\n[mcp_servers.other]\ncommand = 'y'\n\n[z]\n");
        assert_eq!(cut("[mcp_servers.glassbox]\ncommand = 'x'\n\n[b]\n").unwrap(), "\n[b]\n");
        assert_eq!(cut("[mcp_servers . \"glassbox\"]\ncommand = 'x'\n[mcp_servers.glassbox.env]\nA = 'b'").unwrap(), "");
        assert_eq!(cut("a = 1\n[mcp_servers.glassbox]\ncommand = 'x'\n[mcp_servers.glassbox.env]\nA = 'b'").unwrap(), "a = 1\n");
        assert_eq!(cut("a = 1\n").unwrap(), "a = 1\n");
        // The order servers are first named in may change with ours gone. That is fine.
        assert_eq!(cut("[mcp_servers.glassbox]\nx = 1\n[a]\n[mcp_servers.b]\n").unwrap(), "[a]\n[mcp_servers.b]\n");
    }

    #[test]
    fn changes_one_value_in_place() {
        let text = "[mcp_servers.glassbox]\ncommand = \"C:\\\\Old\\\\Glassbox.exe\" # moved\nstartup_timeout_sec = 20\n\n[mcp_servers.glassbox.tools.end_process]\napproval_mode = \"approve\"\n";
        let new = set(text, "command", &json!(r"C:\New\Glassbox.exe")).unwrap();
        assert_eq!(new, text.replace("\"C:\\\\Old\\\\Glassbox.exe\"", r"'C:\New\Glassbox.exe'"));
        let new = set(text, "args", &json!(["--mcp"])).unwrap();
        assert_eq!(new, text.replace("sec = 20\n", "sec = 20\nargs = [\"--mcp\"]\n"));
        assert_eq!(set("[mcp_servers.glassbox]", "a", &json!(1)).unwrap(), "[mcp_servers.glassbox]\na = 1");
        for text in ["", "[mcp_servers]\nglassbox = { command = 'x' }\n", "[mcp_servers.glassbox.env]\nA = 'b'\n", "[mcp_servers]\nglassbox.command = 'x'\n"] {
            assert_eq!(set(text, "command", &json!("y")), Err(Fail::Shape), "{text}");
        }
    }

    #[test]
    fn refuses_what_it_cannot_change_safely() {
        for text in [
            "mcp_servers = {}\n",
            "mcp_servers = { other = { command = 'x' } }\n",
            "[[mcp_servers]]\nname = 'x'\n",
            "mcp_servers = 1\n",
            // Ours, but not as a table of its own.
            "mcp_servers.glassbox.command = 'x'\n",
            "[mcp_servers]\nglassbox = { command = 'x' }\n",
            "[mcp_servers]\nglassbox.command = 'x'\n",
        ] {
            assert_eq!(add(text, &entry()), Err(Fail::Shape), "{text}");
        }
        // It can still see that it is there …
        assert_eq!(get("[mcp_servers]\nglassbox.command = 'x'\n").unwrap(), Some(json!({"command": "x"})));
        assert_eq!(get("mcp_servers = { glassbox = { command = 'x' } }").unwrap(), Some(json!({"command": "x"})));
        // … but not take it out.
        assert_eq!(cut("mcp_servers.glassbox.command = 'x'\n"), Err(Fail::Shape));
        assert_eq!(cut("mcp_servers = { glassbox = { command = 'x' } }"), Err(Fail::Shape));
        for text in [
            "a", "a =", "a = \n", "= 1", "a = 1 b = 2", "a = 'x", "a = \"x\ny\"", "a = \"\\q\"", "a = \"\\u12\"", "a = \"\\ud800\"", "a = \"\"\"x", "a = '''x''", "[a", "[a]]", "[[a]", "[]", "[a.]", "a. = 1",
            "a = [1, 2", "a = [1 2]", "a = [,]", "a = { b = 1", "a = { b }", "a = {,}", "a = tru", "a = x", "a = 1 # \u{7}", "a = 1\rb = 2", "{\"a\": 1}", "\u{0}\u{0}",
            // The same thing twice.
            "a = 1\na = 2", "[a]\n[a]", "a = 1\n[a]", "[a]\nb = 1\n[a.b]", "a.b = 1\n[a]", "a = {}\n[a.b]", "[[a]]\n[a]", "[a]\n[[a]]", "a = { b = 1, b = 2 }", "[a.b]\n[a]\nb.c = 1", "[[a.b]]\n[a]\nb.c = 1",
        ] {
            assert_eq!(add(text, &entry()), Err(Fail::Broken), "{text:?}");
            assert_eq!(cut(text), Err(Fail::Broken), "{text:?}");
        }
        assert_eq!(add(&format!("a = {}", "[".repeat(100_000)), &entry()), Err(Fail::Broken));
        assert_eq!(add(&format!("a = {}", "{ b = ".repeat(100_000)), &entry()), Err(Fail::Broken));
    }

    #[test]
    fn reads_like_everyone_else() {
        let t = |text: &str| read(text).unwrap().json();
        assert_eq!(
            t("a = 1\nb.c = \"x\"\n[d.e]\nf = [1, 'two', [true]]\n[d]\ng = 1.5\n[[h]]\ni = 1\n[[h]]\n[h.j]\nk = 2\n"),
            json!({"a": 1, "b": {"c": "x"}, "d": {"e": {"f": [1, "two", [true]]}, "g": 1.5}, "h": [{"i": 1}, {"j": {"k": 2}}]})
        );
        assert_eq!(t("a = \"\"\"\nx\r\n  \\\"y\\\\\\\n\n   z\"\"\"\"\n"), json!({"a": "x\n  \"y\\z\""}));
        assert_eq!(t("a = '''\n\\x''y''''\nb = \"\"\nc = ''\nd = \"\"\"\"\"\"\n"), json!({"a": "\\x''y'", "b": "", "c": "", "d": ""}));
        assert_eq!(t(r#"a = "\u00e9\U0001F600\x41\e\t""#), json!({"a": "é😀A\u{1b}\t"}));
        assert_eq!(t("a = { b.c = 1, b.d = 2, \"e f\" = {}, }\n"), json!({"a": {"b": {"c": 1, "d": 2}, "e f": {}}}));
        assert_eq!(t("a = 1979-05-27 07:32:00Z\nb = 07:32:00\nc = 1_000\nd = 0xff\n"), json!({"a": "1979-05-27 07:32:00Z", "b": "07:32:00", "c": 1000, "d": "0xff"}));
        assert_eq!(t("a = [ # x\n  1, # y\n\n  2\n  # z\n]\n"), json!({"a": [1, 2]}));
    }

    #[test]
    fn never_panics() {
        let text = "\u{FEFF}# é\r\na.\"b\" = [1, { c = 'x' }, \"\"\"\r\n[y]\\\r\n é\"\"\"]\r\n\r\n[mcp_servers.glassbox]\r\ncommand = 'C:\\x' # 😀\r\nd = 1979-05-27 07:32:00\r\n[[e.f]]\r\n";
        there_and_back(&cut(text).unwrap());
        for i in (0..=text.len()).filter(|i| text.is_char_boundary(*i)) {
            let _ = (add(&text[..i], &entry()), cut(&text[..i]), set(&text[..i], "command", &json!("z")), get(&text[i..]));
            for junk in ["\"", "'", "'''", "\"\"\"", "\\", "{", "}", "[", "]", "[[", ",", "=", ".", "#", "\r", "\n", "é", "1", "\u{0}"] {
                let t = format!("{}{junk}{}", &text[..i], &text[i..]);
                if let Ok(new) = cut(&t) {
                    assert_eq!(get(&new).unwrap(), None);
                    if !blank(&new) && let Ok(more) = add(&new, &entry()) {
                        assert_eq!(cut(&more).unwrap(), new);
                    }
                }
                if let Ok(new) = set(&t, "command", &json!("z")) {
                    assert_eq!(get(&new).unwrap().unwrap().get("command"), Some(&json!("z")));
                }
            }
        }
    }
}
