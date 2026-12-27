//! Just enough HTTP/1.1 for one local endpoint: requests in, JSON or an event stream out. The same code reads
//! the replies in the stdio bridge.
//!
//! Strict where it matters for safety (sizes, duplicate or odd framing headers, time limits) and nothing more.

use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

const MAX_HEAD: usize = 32 * 1024;
pub const MAX_BODY: usize = 4 * 1024 * 1024;
/// A request that has started must arrive within this.
const REQUEST_TIME: Duration = Duration::from_secs(20);
/// A reader that takes nothing for this long is gone.
const WRITE_TIME: Duration = Duration::from_secs(20);

/// Headers that decide who is asking or how the message is framed. Two of one would let different readers see
/// different requests, so that is refused.
const ONCE: [&str; 9] =
    ["host", "origin", "authorization", "content-length", "transfer-encoding", "mcp-protocol-version", "mcp-method", "mcp-name", "mcp-session-id"];

#[derive(Debug)]
pub enum Fail {
    /// The other side closed the connection, or nothing arrived in time.
    Gone,
    /// The message is malformed or too big: the status to answer with, and why.
    Bad(u16, &'static str),
}

#[derive(Debug, Default)]
pub struct Headers(Vec<(String, String)>);

impl Headers {
    /// By lower-case name.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.0.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    fn parse(lines: std::str::Lines<'_>) -> Result<Headers, &'static str> {
        let mut out: Vec<(String, String)> = Vec::new();
        for line in lines {
            // A line that starts with white space would continue the previous one; nobody sends those any more.
            let (k, v) = line.split_once(':').ok_or("malformed header")?;
            if k.is_empty() || !k.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)) {
                return Err("malformed header name");
            }
            let v = v.trim_matches([' ', '\t']);
            if v.bytes().any(|b| (b < 0x20 && b != b'\t') || b == 0x7f) {
                return Err("malformed header value");
            }
            let k = k.to_ascii_lowercase();
            if ONCE.contains(&k.as_str()) && out.iter().any(|(o, _)| *o == k) {
                return Err("repeated header");
            }
            out.push((k, v.to_owned()));
        }
        Ok(Headers(out))
    }

    #[cfg(test)]
    pub fn of(list: &[(&str, &str)]) -> Headers {
        Headers(list.iter().map(|(k, v)| (k.to_ascii_lowercase(), v.to_string())).collect())
    }
}

#[derive(Debug)]
pub struct Request {
    pub method: String,
    /// Without the query.
    pub path: String,
    pub headers: Headers,
    pub body: Vec<u8>,
    /// The client can send another request on this connection.
    pub keep_alive: bool,
}

/// How the end of a body is found.
#[derive(Debug, PartialEq)]
enum Framing {
    Len(usize),
    /// Bytes left in the current chunk.
    Chunked(usize),
    /// Until the connection closes (replies only).
    Eof,
    Done,
}

pub struct Conn {
    s: TcpStream,
    buf: Vec<u8>,
    /// How much of `buf` has been used.
    used: usize,
    streaming: bool,
}

impl Conn {
    pub fn new(s: TcpStream) -> Conn {
        // Replies are written in one go; waiting to batch them would only add delay.
        let _ = s.set_nodelay(true);
        let _ = s.set_write_timeout(Some(WRITE_TIME));
        Conn { s, buf: Vec::new(), used: 0, streaming: false }
    }

    fn rest(&self) -> &[u8] {
        &self.buf[self.used..]
    }

    fn take(&mut self, n: usize) -> Vec<u8> {
        let v = self.buf[self.used..self.used + n].to_vec();
        self.used += n;
        if self.used == self.buf.len() {
            self.buf.clear();
            self.used = 0;
        }
        v
    }

    /// Reads what has arrived into the buffer, waiting until `deadline` for it. False at the end of the stream.
    fn fill(&mut self, deadline: Instant) -> Result<bool, Fail> {
        if self.used > 0 {
            self.buf.drain(..self.used);
            self.used = 0;
        }
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Fail::Gone);
            }
            let _ = self.s.set_read_timeout(Some(left.max(Duration::from_millis(1))));
            let mut part = [0u8; 16 * 1024];
            match self.s.read(&mut part) {
                Ok(0) => return Ok(false),
                Ok(n) => {
                    self.buf.extend_from_slice(&part[..n]);
                    return Ok(true);
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => return Err(Fail::Gone), // timed out or reset
            }
        }
    }

    /// The text up to the blank line. Waits `idle` for the first byte, then REQUEST_TIME for the rest.
    fn head(&mut self, idle: Duration) -> Result<String, Fail> {
        let mut deadline = Instant::now() + if self.rest().is_empty() { idle } else { REQUEST_TIME };
        loop {
            // Tolerate a stray line break between requests.
            while self.rest().starts_with(b"\r\n") {
                self.take(2);
            }
            if let Some(end) = self.rest().windows(4).position(|w| w == b"\r\n\r\n") {
                if end > MAX_HEAD {
                    return Err(Fail::Bad(431, "headers too large"));
                }
                let head = self.take(end + 4);
                return Ok(String::from_utf8_lossy(&head[..end]).into_owned());
            }
            if self.rest().len() > MAX_HEAD {
                return Err(Fail::Bad(431, "headers too large"));
            }
            let first = self.rest().is_empty();
            if !self.fill(deadline)? {
                return Err(Fail::Gone);
            }
            if first {
                deadline = Instant::now() + REQUEST_TIME;
            }
        }
    }

    /// The next piece of a body, None at its end.
    fn part(&mut self, f: &mut Framing, deadline: Instant) -> Result<Option<Vec<u8>>, Fail> {
        loop {
            match f {
                Framing::Done | Framing::Len(0) => return Ok(None),
                Framing::Len(left) => {
                    if !self.rest().is_empty() {
                        let n = self.rest().len().min(*left);
                        *left -= n;
                        return Ok(Some(self.take(n)));
                    }
                }
                Framing::Eof => {
                    if !self.rest().is_empty() {
                        let n = self.rest().len();
                        return Ok(Some(self.take(n)));
                    }
                }
                Framing::Chunked(0) => {
                    if let Some(end) = self.rest().windows(2).position(|w| w == b"\r\n") {
                        let line = self.take(end + 2);
                        let size = std::str::from_utf8(&line[..end]).ok().map(|l| l.split(';').next().unwrap_or("").trim().to_owned());
                        let size = size
                            .filter(|s| !s.is_empty() && s.len() <= 8 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                            .and_then(|s| usize::from_str_radix(&s, 16).ok())
                            .ok_or(Fail::Bad(400, "malformed chunk"))?;
                        if size == 0 {
                            // The end: skip trailers up to the blank line.
                            loop {
                                if let Some(end) = self.rest().windows(2).position(|w| w == b"\r\n") {
                                    self.take(end + 2);
                                    if end == 0 {
                                        *f = Framing::Done;
                                        return Ok(None);
                                    }
                                } else if self.rest().len() > MAX_HEAD {
                                    return Err(Fail::Bad(400, "malformed chunk"));
                                } else if !self.fill(deadline)? {
                                    return Err(Fail::Gone);
                                }
                            }
                        }
                        // The chunk and the line break after it.
                        *f = Framing::Chunked(size + 2);
                        continue;
                    }
                    if self.rest().len() > 1024 {
                        return Err(Fail::Bad(400, "malformed chunk"));
                    }
                }
                Framing::Chunked(left) => {
                    // The last two bytes are the line break: checked once both are here, never passed on.
                    let here = self.rest().len();
                    if *left > 2 && here > 0 {
                        let n = here.min(*left - 2);
                        *left -= n;
                        return Ok(Some(self.take(n)));
                    }
                    if *left == 2 && here >= 2 {
                        if self.take(2) != b"\r\n" {
                            return Err(Fail::Bad(400, "malformed chunk"));
                        }
                        *left = 0;
                        continue;
                    }
                }
            }
            if !self.fill(deadline)? {
                return if *f == Framing::Eof { Ok(None) } else { Err(Fail::Gone) };
            }
        }
    }

    // ------------------------------------------------------------ server side

    /// The next request. Waits up to `idle` for one to start.
    pub fn read_request(&mut self, idle: Duration) -> Result<Request, Fail> {
        let head = self.head(idle)?;
        let deadline = Instant::now() + REQUEST_TIME;
        let mut lines = head.lines();
        let mut first = lines.next().unwrap_or("").split(' ');
        let (method, target, version) = match (first.next(), first.next(), first.next(), first.next()) {
            (Some(m), Some(t), Some(v), None) if !m.is_empty() && m.bytes().all(|b| b.is_ascii_uppercase()) => (m.to_owned(), t, v),
            _ => return Err(Fail::Bad(400, "malformed request line")),
        };
        let http11 = match version {
            "HTTP/1.1" => true,
            "HTTP/1.0" => false,
            _ => return Err(Fail::Bad(505, "HTTP version not supported")),
        };
        // "/mcp?x" or, through a proxy, "http://127.0.0.1:4527/mcp?x".
        let target = match target.strip_prefix("http://") {
            Some(t) => t.find('/').map_or("/", |i| &t[i..]),
            None => target,
        };
        let path = target.split(['?', '#']).next().unwrap_or("").to_owned();
        let headers = Headers::parse(lines).map_err(|e| Fail::Bad(400, e))?;
        let conn = headers.get("connection").unwrap_or("").to_ascii_lowercase();
        let keep_alive = if http11 { !conn.contains("close") } else { conn.contains("keep-alive") };

        let mut framing = framing(&headers, Framing::Len(0)).map_err(|e| Fail::Bad(400, e))?;
        if matches!(framing, Framing::Len(n) if n > MAX_BODY) {
            return Err(Fail::Bad(413, "request too large"));
        }
        if headers.get("expect").is_some_and(|e| e.eq_ignore_ascii_case("100-continue")) && framing != Framing::Len(0) {
            self.raw(b"HTTP/1.1 100 Continue\r\n\r\n")?;
        }
        let mut body = Vec::new();
        while let Some(p) = self.part(&mut framing, deadline)? {
            body.extend_from_slice(&p);
            if body.len() > MAX_BODY {
                return Err(Fail::Bad(413, "request too large"));
            }
        }
        Ok(Request { method, path, headers, body, keep_alive })
    }

    fn raw(&mut self, b: &[u8]) -> Result<(), Fail> {
        self.s.write_all(b).map_err(|_| Fail::Gone)
    }

    /// A whole reply. `extra` is header lines, each ending in a line break.
    pub fn reply(&mut self, status: u16, kind: &str, extra: &str, body: &str, keep_alive: bool) -> Result<(), Fail> {
        let kind = if body.is_empty() { String::new() } else { format!("Content-Type: {kind}\r\n") };
        let mut out = format!(
            "HTTP/1.1 {status} {}\r\n{kind}Content-Length: {}\r\n{COMMON}{extra}Connection: {}\r\n\r\n",
            reason(status),
            body.len(),
            if keep_alive { "keep-alive" } else { "close" },
        );
        out.push_str(body);
        self.raw(out.as_bytes())
    }

    /// Starts an event stream; `event` and `end_events` go on with it.
    pub fn start_events(&mut self, extra: &str) -> Result<(), Fail> {
        self.streaming = true;
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nX-Accel-Buffering: no\r\nTransfer-Encoding: chunked\r\n{COMMON}{extra}Connection: keep-alive\r\n\r\n"
        );
        self.raw(head.as_bytes())
    }

    pub fn streaming(&self) -> bool {
        self.streaming
    }

    fn chunk(&mut self, text: &str) -> Result<(), Fail> {
        self.raw(format!("{:x}\r\n{text}\r\n", text.len()).as_bytes())
    }

    /// One message (a single line of JSON) on the event stream.
    pub fn event(&mut self, message: &str) -> Result<(), Fail> {
        self.chunk(&format!("event: message\ndata: {message}\n\n"))
    }

    /// Keeps a quiet event stream from looking dead.
    pub fn keep_alive(&mut self) -> Result<(), Fail> {
        self.chunk(": still here\n\n")
    }

    pub fn end_events(&mut self) -> Result<(), Fail> {
        self.streaming = false;
        self.raw(b"0\r\n\r\n")
    }

    /// The other side has hung up. Cheap: looks at the socket without reading from it.
    pub fn gone(&self) -> bool {
        if !self.rest().is_empty() {
            return false;
        }
        let _ = self.s.set_nonblocking(true);
        let r = self.s.peek(&mut [0u8; 1]);
        let _ = self.s.set_nonblocking(false);
        match r {
            Ok(n) => n == 0,
            Err(e) => e.kind() != ErrorKind::WouldBlock,
        }
    }

    // ------------------------------------------------------------ client side (the bridge)

    /// Sends one message and hands every message of the reply to `got`. Returns the status and session header.
    pub fn post(&mut self, host: &str, extra: &str, body: &str, wait: Duration, got: &mut dyn FnMut(&str)) -> Result<(u16, Option<String>), Fail> {
        let req = format!(
            "POST /mcp HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        self.raw(req.as_bytes())?;
        let head = self.head(wait)?;
        let mut lines = head.lines();
        let status = lines.next().and_then(|l| l.split(' ').nth(1)?.parse::<u16>().ok()).ok_or(Fail::Bad(502, "malformed reply"))?;
        let headers = Headers::parse(lines).map_err(|e| Fail::Bad(502, e))?;
        let session = headers.get("mcp-session-id").map(str::to_owned);
        let mut framing = framing(&headers, Framing::Eof).map_err(|e| Fail::Bad(502, e))?;
        let events = headers.get("content-type").is_some_and(|c| c.starts_with("text/event-stream"));
        let mut all = Vec::new();
        // An event stream sends something at least every few seconds (see `keep_alive`).
        while let Some(p) = self.part(&mut framing, Instant::now() + wait)? {
            all.extend_from_slice(&p);
            if events {
                while let Some(end) = all.windows(2).position(|w| w == b"\n\n") {
                    let event: Vec<u8> = all.drain(..end + 2).collect();
                    let text = String::from_utf8_lossy(&event[..end]).into_owned();
                    let data: Vec<&str> = text.lines().filter_map(|l| l.strip_prefix("data:")).map(|d| d.strip_prefix(' ').unwrap_or(d)).collect();
                    if !data.is_empty() {
                        got(&data.join("\n"));
                    }
                }
            }
        }
        if !events && !all.is_empty() {
            got(&String::from_utf8_lossy(&all));
        }
        Ok((status, session))
    }
}

/// The body's framing; `none` when the headers don't say.
fn framing(h: &Headers, none: Framing) -> Result<Framing, &'static str> {
    match (h.get("transfer-encoding"), h.get("content-length")) {
        (Some(_), Some(_)) => Err("both Content-Length and Transfer-Encoding"),
        (Some(t), None) if t.eq_ignore_ascii_case("chunked") => Ok(Framing::Chunked(0)),
        (Some(_), None) => Err("unsupported Transfer-Encoding"),
        (None, Some(n)) if !n.is_empty() && n.len() <= 12 && n.bytes().all(|b| b.is_ascii_digit()) => {
            Ok(Framing::Len(n.parse().map_err(|_| "malformed Content-Length")?))
        }
        (None, Some(_)) => Err("malformed Content-Length"),
        (None, None) => Ok(none),
    }
}

const COMMON: &str = "Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n";

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Content Too Large",
        415 => "Unsupported Media Type",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        503 => "Service Unavailable",
        505 => "HTTP Version Not Supported",
        _ => "Error",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    const IDLE: Duration = Duration::from_secs(5);

    /// A connected pair: (server side, client side).
    fn pair() -> (Conn, TcpStream) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let c = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        (Conn::new(l.accept().unwrap().0), c)
    }

    fn read(raw: &[u8]) -> Result<Request, Fail> {
        let (mut s, mut c) = pair();
        c.write_all(raw).unwrap();
        c.shutdown(std::net::Shutdown::Write).unwrap();
        s.read_request(IDLE)
    }

    #[test]
    fn reads_requests() {
        let r = read(b"POST /mcp?a=b HTTP/1.1\r\nHost: 127.0.0.1:4527\r\nCONTENT-length: 5\r\nX: a:b \r\n\r\nhello").unwrap();
        assert_eq!((r.method.as_str(), r.path.as_str(), &r.body[..], r.keep_alive), ("POST", "/mcp", &b"hello"[..], true));
        assert_eq!((r.headers.get("host"), r.headers.get("x"), r.headers.get("y")), (Some("127.0.0.1:4527"), Some("a:b"), None));
        let r = read(b"POST http://127.0.0.1:4527/mcp HTTP/1.0\r\n\r\n").unwrap();
        assert_eq!((r.path.as_str(), r.body.len(), r.keep_alive), ("/mcp", 0, false));
        let r = read(b"POST /mcp HTTP/1.1\r\nTransfer-Encoding: chunked\r\nConnection: Close\r\n\r\n5;x=y\r\nhello\r\n6\r\n world\r\n0\r\nT: 1\r\n\r\n").unwrap();
        assert_eq!((&r.body[..], r.keep_alive), (&b"hello world"[..], false));
    }

    /// Every way to split a request into packets gives the same request, and two on one connection stay apart.
    #[test]
    fn packets_do_not_matter() {
        let one = b"POST /mcp HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n";
        let two = b"POST /b HTTP/1.1\r\nContent-Length: 2\r\n\r\nhi";
        let all = [&one[..], &two[..]].concat();
        for cut in 1..all.len() {
            let (mut s, mut c) = pair();
            let (a, b) = all.split_at(cut);
            c.write_all(a).unwrap();
            let t = std::thread::spawn({
                let b = b.to_vec();
                move || {
                    std::thread::sleep(Duration::from_millis(1));
                    c.write_all(&b).unwrap();
                    c
                }
            });
            let r = s.read_request(IDLE).unwrap();
            assert_eq!((r.path.as_str(), &r.body[..]), ("/mcp", &b"abcde"[..]), "cut at {cut}");
            let r = s.read_request(IDLE).unwrap();
            assert_eq!((r.path.as_str(), &r.body[..]), ("/b", &b"hi"[..]), "cut at {cut}");
            t.join().unwrap();
        }
    }

    #[test]
    fn refuses_bad_requests() {
        let status = |raw: &[u8]| match read(raw) {
            Err(Fail::Bad(s, _)) => s,
            Err(Fail::Gone) => 0,
            Ok(_) => 200,
        };
        assert_eq!(status(b"nonsense\r\n\r\n"), 400);
        assert_eq!(status(b"GET / HTTP/2\r\n\r\n"), 505);
        assert_eq!(status(b"POST / HTTP/1.1\r\nno colon\r\n\r\n"), 400);
        assert_eq!(status(b"POST / HTTP/1.1\r\nHost : x\r\n\r\n"), 400); // smuggling classic: space before the colon
        assert_eq!(status(b"POST / HTTP/1.1\r\nA: b\r\n folded\r\n\r\n"), 400);
        assert_eq!(status(b"POST / HTTP/1.1\r\nHost: a\r\nHost: b\r\n\r\n"), 400);
        assert_eq!(status(b"POST / HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 1\r\n\r\nx"), 400);
        assert_eq!(status(b"POST / HTTP/1.1\r\nContent-Length: 1\r\nTransfer-Encoding: chunked\r\n\r\n"), 400);
        assert_eq!(status(b"POST / HTTP/1.1\r\nContent-Length: -1\r\n\r\n"), 400);
        assert_eq!(status(b"POST / HTTP/1.1\r\nContent-Length: +1\r\n\r\nx"), 400);
        assert_eq!(status(b"POST / HTTP/1.1\r\nTransfer-Encoding: gzip, chunked\r\n\r\n"), 400);
        assert_eq!(status(b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n"), 400);
        assert_eq!(status(b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nabXX"), 400);
        assert_eq!(status(b"POST / HTTP/1.1\r\nContent-Length: 99999999\r\n\r\n"), 413);
        assert_eq!(status(&[b"GET / HTTP/1.1\r\nA: ", vec![b'x'; 40_000].as_slice(), b"\r\n\r\n"].concat()), 431);
        // Cut off: the client is gone, there is nobody to answer.
        assert_eq!(status(b""), 0);
        assert_eq!(status(b"POST / HTTP/1.1\r\nContent-Length: 5\r\n\r\nab"), 0);
        assert_eq!(status(b"POST / HTTP/1.1\r\nHos"), 0);
    }

    #[test]
    fn an_idle_connection_times_out() {
        let (mut s, _c) = pair();
        let t = Instant::now();
        assert!(matches!(s.read_request(Duration::from_millis(60)), Err(Fail::Gone)));
        assert!(t.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn notices_a_hang_up() {
        let (s, c) = pair();
        assert!(!s.gone());
        drop(c);
        let end = Instant::now() + Duration::from_secs(2);
        while !s.gone() {
            assert!(Instant::now() < end, "never noticed");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The bridge's client reads what the server writes: plain replies, event streams, errors.
    #[test]
    fn client_and_server_agree() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for i in 0..3 {
                let mut s = Conn::new(l.accept().unwrap().0);
                let r = s.read_request(IDLE).unwrap();
                assert_eq!((&r.body[..], r.headers.get("a"), r.keep_alive), (&b"{\"q\":1}"[..], Some("b"), false));
                match i {
                    0 => s.reply(200, "application/json", "Mcp-Session-Id: abc\r\n", "{\"r\":\"\u{e9}\"}", false).unwrap(),
                    1 => {
                        s.start_events("").unwrap();
                        assert!(s.streaming());
                        s.event("{\"n\":1}").unwrap();
                        s.keep_alive().unwrap();
                        std::thread::sleep(Duration::from_millis(20));
                        s.event("{\"n\":2}").unwrap();
                        s.end_events().unwrap();
                        assert!(!s.streaming());
                    }
                    _ => s.reply(202, "", "", "", false).unwrap(),
                }
            }
        });
        let ask = || {
            let mut got = Vec::new();
            let mut c = Conn::new(TcpStream::connect(addr).unwrap());
            let r = c.post("127.0.0.1", "A: b\r\n", "{\"q\":1}", IDLE, &mut |m| got.push(m.to_owned())).unwrap();
            (r, got)
        };
        assert_eq!(ask(), ((200, Some("abc".into())), vec!["{\"r\":\"\u{e9}\"}".to_string()]));
        assert_eq!(ask(), ((200, None), vec!["{\"n\":1}".to_string(), "{\"n\":2}".to_string()]));
        assert_eq!(ask(), ((202, None), vec![]));
        server.join().unwrap();
    }
}
