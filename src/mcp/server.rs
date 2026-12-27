//! The local endpoint: http://127.0.0.1:4527/mcp (Streamable HTTP).
//!
//! Only this PC can reach it, and it only listens to programs that know the user's key. Web pages can't get in:
//! a page's requests carry its Origin, a DNS trick shows in the Host header, and neither knows the key.
//!
//! One thread waits for connections (and costs nothing while it does), one more serves each connection.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use super::http::{Conn, Fail, Request};
use super::json::Json;
use super::rpc::{self, Answer};
use super::{who, Caller, McpHub, Status, PORT};

/// A connection may stay open this long without a request.
const IDLE: Duration = Duration::from_secs(120);
const MAX_CONNS: u32 = 48;
/// How often another Glassbox, or a taken port, is looked at again.
const RETRY: Duration = Duration::from_secs(2);
/// On an open event stream something is sent this often.
const PULSE: Duration = Duration::from_secs(10);

/// Requests being worked on, by session and request id, with the flag that calls each off.
type Running = Arc<Mutex<HashMap<(String, String), Arc<AtomicBool>>>>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Starts serving if the user wants it. Called again whenever that changes: a server that was started for older
/// choices notices and stops.
pub fn start(hub: &McpHub) {
    let epoch = hub.inner.epoch.load(Ordering::Acquire);
    if hub.inner.quiet || !hub.view().on {
        return;
    }
    let hub = hub.clone();
    let _ = std::thread::Builder::new().name("glassbox-mcp".into()).spawn(move || serve(hub, epoch));
}

fn current(hub: &McpHub, epoch: u64) -> bool {
    hub.inner.epoch.load(Ordering::Acquire) == epoch
}

enum Bound {
    Ours(TcpListener),
    /// This Glassbox still has it: the server that was just switched off is about to let go.
    Soon,
    /// Another Glassbox has it.
    Elsewhere,
    Failed(String),
}

/// The usual port, or the one used last time; if other programs have both, any free one (the bridge finds it).
fn bind(last: u16) -> Bound {
    // GLASSBOX_MCP_PORT=<port> listens there only (testing).
    if let Some(p) = std::env::var("GLASSBOX_MCP_PORT").ok().and_then(|p| p.trim().parse::<u16>().ok()) {
        return match TcpListener::bind((Ipv4Addr::LOCALHOST, p)) {
            Ok(l) => Bound::Ours(l),
            Err(e) => Bound::Failed(e.to_string()),
        };
    }
    for port in [last, PORT] {
        match TcpListener::bind((Ipv4Addr::LOCALHOST, port)) {
            Ok(l) => return Bound::Ours(l),
            Err(_) => match who::listener(port) {
                Some(pid) if pid == std::process::id() => return Bound::Soon,
                // Only this user's: another account's Glassbox (fast user switching) serves that account.
                Some(pid) if who::same_session(pid) && crate::collector::program_of(pid).is_some_and(|p| who::is_glassbox(&p)) => return Bound::Elsewhere,
                _ => {}
            },
        }
    }
    match TcpListener::bind((Ipv4Addr::LOCALHOST, 0)) {
        Ok(l) => Bound::Ours(l),
        Err(e) => Bound::Failed(e.to_string()),
    }
}

fn serve(hub: McpHub, epoch: u64) {
    let listener = loop {
        if !current(&hub, epoch) {
            return;
        }
        let last = hub.lock().prefs.port;
        match bind(last) {
            Bound::Ours(l) => break l,
            Bound::Soon => {
                std::thread::sleep(Duration::from_millis(60));
                continue;
            }
            Bound::Elsewhere => hub.set_status(Status::Elsewhere),
            Bound::Failed(e) => hub.set_status(Status::Failed(e)),
        }
        std::thread::sleep(RETRY);
    };
    let Ok(local) = listener.local_addr() else {
        hub.set_status(Status::Failed("Windows closed the port again.".into()));
        return;
    };
    hub.set_port(local.port());
    hub.set_status(Status::On { port: local.port() });

    // `accept` waits without a time limit; switching the server off knocks on its own door to end that.
    let watch = hub.clone();
    let _ = std::thread::Builder::new().name("glassbox-mcp-off".into()).spawn(move || {
        watch.until_off(epoch);
        let _ = TcpStream::connect_timeout(&local, Duration::from_secs(1));
    });

    let conns = Arc::new(AtomicU32::new(0));
    let running: Running = Default::default();
    loop {
        let (stream, peer) = match listener.accept() {
            Ok(c) => c,
            Err(_) if current(&hub, epoch) => {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            Err(_) => return,
        };
        if !current(&hub, epoch) {
            return;
        }
        if conns.fetch_add(1, Ordering::AcqRel) >= MAX_CONNS {
            conns.fetch_sub(1, Ordering::AcqRel);
            let _ = Conn::new(stream).reply(503, TEXT, "", "Too many connections.", false);
            continue;
        }
        let (hub, conns2, running) = (hub.clone(), conns.clone(), running.clone());
        let work = move || {
            Session { hub, epoch, local, peer, program: None, running }.run(Conn::new(stream));
            conns2.fetch_sub(1, Ordering::AcqRel);
        };
        if std::thread::Builder::new().name("glassbox-mcp-conn".into()).spawn(work).is_err() {
            conns.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

const TEXT: &str = "text/plain; charset=utf-8";
const JSON: &str = "application/json";

struct Session {
    hub: McpHub,
    epoch: u64,
    local: SocketAddr,
    peer: SocketAddr,
    /// Looked up with the first real request.
    program: Option<Option<String>>,
    running: Running,
}

/// Same time for a wrong key as for the right one.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

/// "localhost", "127.0.0.1" or "[::1]", with or without a port.
fn local_host(host: &str) -> bool {
    let name = match host.strip_prefix('[') {
        Some(rest) => return rest.split(']').next() == Some("::1"),
        None => host.rsplit_once(':').map_or(host, |(h, p)| if p.bytes().all(|b| b.is_ascii_digit()) { h } else { host }),
    };
    name == "127.0.0.1" || name.eq_ignore_ascii_case("localhost")
}

/// Requests from web pages say where the page is from. Only pages of this PC may ask (they need the key too);
/// apps built on web technology use schemes of their own.
fn good_origin(origin: &str) -> bool {
    match origin.split_once("://") {
        Some(("http" | "https", host)) => local_host(host),
        Some((_, _)) => true,
        None => false, // "null": a sandboxed page or a local file
    }
}

/// What is wrong with a request before its content matters: (status, header line, message).
fn door(r: &Request, key: &str) -> Result<(), (u16, &'static str, &'static str)> {
    if !r.headers.get("host").is_none_or(local_host) {
        return Err((403, "", "Only this PC can use Glassbox."));
    }
    if !r.headers.get("origin").is_none_or(good_origin) {
        return Err((403, "", "Web pages can't use Glassbox."));
    }
    let path = r.path.trim_end_matches('/');
    if path.is_empty() && r.method == "GET" {
        return Err((200, "", "Glassbox is open. AI apps connect to /mcp here; the AI page in Glassbox sets them up."));
    }
    if path != "/mcp" {
        return Err((404, "", "There is nothing here. AI apps connect to /mcp."));
    }
    if r.method != "POST" {
        return Err((405, "Allow: POST\r\n", "Send messages with POST."));
    }
    let sent = r.headers.get("authorization").and_then(|a| a.split_once(' ')).filter(|(s, _)| s.eq_ignore_ascii_case("bearer")).map(|(_, k)| k.trim());
    if !sent.is_some_and(|k| same(k, key)) {
        return Err((401, "WWW-Authenticate: Bearer realm=\"Glassbox\"\r\n", "The key is missing or out of date. Copy the setup from the AI page in Glassbox again."));
    }
    let kind = r.headers.get("content-type").unwrap_or("");
    if !kind.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case(JSON) {
        return Err((415, "", "Messages are application/json."));
    }
    Ok(())
}

impl Session {
    fn run(mut self, mut conn: Conn) {
        loop {
            let r = match conn.read_request(IDLE) {
                Ok(r) => r,
                Err(Fail::Bad(status, why)) => {
                    let _ = conn.reply(status, TEXT, "", why, false);
                    return;
                }
                Err(Fail::Gone) => return,
            };
            if !current(&self.hub, self.epoch) || self.serve(&mut conn, &r).is_err() || !r.keep_alive {
                return;
            }
        }
    }

    fn serve(&mut self, conn: &mut Conn, r: &Request) -> Result<(), Fail> {
        let key = self.hub.lock().prefs.key.clone();
        if let Err((status, extra, why)) = door(r, &key) {
            return conn.reply(status, TEXT, extra, why, r.keep_alive);
        }
        let msg = match std::str::from_utf8(&r.body).map_err(|_| "not UTF-8".to_owned()).and_then(Json::parse) {
            Ok(m) => m,
            Err(e) => return conn.reply(400, JSON, "", &rpc::not_json(&e).text(), r.keep_alive),
        };
        // One revision (2025-03-26) allowed several messages at once.
        if let Json::Arr(list) = &msg {
            let mut out = Vec::new();
            for m in list.iter().take(32) {
                if let Answer::Message { body, .. } = self.handle(conn, r, m, false)? {
                    out.push(body);
                }
            }
            return if out.is_empty() { conn.reply(202, "", "", "", r.keep_alive) } else { conn.reply(200, JSON, "", &Json::Arr(out).text(), r.keep_alive) };
        }
        match self.handle(conn, r, &msg, true)? {
            Answer::Accepted | Answer::Cancel(_) => conn.reply(202, "", "", "", r.keep_alive),
            Answer::Message { body, .. } if conn.streaming() => {
                conn.event(&body.text())?;
                conn.end_events()
            }
            Answer::Message { status, body, session } => {
                let extra = session.map_or_else(String::new, |s| format!("Mcp-Session-Id: {s}\r\n"));
                conn.reply(status, JSON, &extra, &body.text(), r.keep_alive)
            }
            Answer::Listen { ack, end } => {
                conn.start_events("")?;
                conn.event(&ack.text())?;
                while current(&self.hub, self.epoch) {
                    for _ in 0..PULSE.as_millis() / 250 {
                        std::thread::sleep(Duration::from_millis(250));
                        if conn.gone() {
                            return Err(Fail::Gone);
                        }
                    }
                    conn.keep_alive()?;
                }
                conn.event(&end.text())?;
                conn.end_events()
            }
        }
    }

    /// Answers one message; a tool runs here, on this connection's thread. `stream`: progress may be sent.
    fn handle(&mut self, conn: &mut Conn, r: &Request, msg: &Json, stream: bool) -> Result<Answer, Fail> {
        let program = self.program.get_or_insert_with(|| who::program(self.peer, self.local)).clone();
        let session = r.headers.get("mcp-session-id").unwrap_or_default().to_owned();
        let stream = stream && r.headers.get("accept").is_some_and(|a| a.contains("text/event-stream"));
        let conn = std::cell::RefCell::new(conn);
        let (hub, running) = (&self.hub, &self.running);
        let answer = rpc::handle(msg, Some(&r.headers), &mut |call| {
            let key = (session.clone(), call.id.text());
            let off = Arc::new(AtomicBool::new(false));
            lock(running).insert(key.clone(), off.clone());
            let gone = || off.load(Ordering::Relaxed) || conn.borrow().gone();
            let progress = |done: f64, total: Option<f64>, message: &str| {
                let Some(token) = call.progress.as_ref().filter(|_| stream) else {
                    return;
                };
                let mut c = conn.borrow_mut();
                if c.streaming() || c.start_events("").is_ok() {
                    let _ = c.event(&rpc::progress_note(token, done, total, message).text());
                }
            };
            let from = Caller { name: call.client, program: program.clone(), gone: &gone, progress: &progress };
            let reply = hub.call(&from, call.tool, &call.args);
            lock(running).remove(&key);
            reply
        });
        if let Answer::Cancel(id) = &answer {
            if let Some(off) = lock(running).get(&(session.clone(), id.text())) {
                off.store(true, Ordering::Relaxed);
            }
        }
        Ok(answer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::http::Headers;

    #[test]
    fn hosts_and_origins() {
        for h in ["127.0.0.1", "127.0.0.1:4527", "localhost:4527", "LOCALHOST", "[::1]:4527", "[::1]"] {
            assert!(local_host(h), "{h}");
        }
        for h in ["", "evil.com", "evil.com:4527", "127.0.0.1.evil.com", "localhost.evil.com:4527", "127.0.0.1:x", "[::2]:4527", "0.0.0.0", "192.168.1.5:4527"] {
            assert!(!local_host(h), "{h}");
        }
        for o in ["http://localhost:6274", "http://127.0.0.1", "https://localhost", "vscode-webview://abc", "app://obsidian.md"] {
            assert!(good_origin(o), "{o}");
        }
        for o in ["https://evil.com", "http://evil.com:4527", "null", "", "http://127.0.0.1.evil.com", "http://localhost@evil.com"] {
            assert!(!good_origin(o), "{o}");
        }
    }

    #[test]
    fn the_door() {
        let key = "k".repeat(48);
        let bearer = format!("Bearer {key}");
        let ask = |method: &str, path: &str, h: &[(&str, &str)]| {
            let r = Request { method: method.into(), path: path.into(), headers: Headers::of(h), body: vec![], keep_alive: true };
            door(&r, &key).map_or_else(|e| e.0, |()| 0)
        };
        let good = [("host", "127.0.0.1:4527"), ("authorization", bearer.as_str()), ("content-type", "application/json; charset=utf-8")];
        assert_eq!(ask("POST", "/mcp", &good), 0);
        assert_eq!(ask("POST", "/mcp/", &good), 0);
        assert_eq!(ask("GET", "/mcp", &good), 405);
        assert_eq!(ask("DELETE", "/mcp", &good), 405);
        assert_eq!(ask("POST", "/", &good), 404);
        assert_eq!(ask("POST", "/.well-known/oauth-protected-resource", &good), 404);
        assert_eq!(ask("GET", "/", &[]), 200);
        assert_eq!(ask("POST", "/mcp", &good[..1]), 401);
        assert_eq!(ask("POST", "/mcp", &[good[0], ("authorization", "Bearer nope"), good[2]]), 401);
        assert_eq!(ask("POST", "/mcp", &[good[0], ("authorization", &key), good[2]]), 401);
        assert_eq!(ask("POST", "/mcp", &[good[0], ("authorization", &format!("Bearer {key}x")), good[2]]), 401);
        // What a web page could send without asking the browser first.
        assert_eq!(ask("POST", "/mcp", &[good[0], good[1], ("content-type", "text/plain")]), 415);
        // DNS rebinding: the name in the address bar is the attacker's. A page elsewhere: its Origin is.
        assert_eq!(ask("POST", "/mcp", &[("host", "evil.com:4527"), good[1], good[2]]), 403);
        assert_eq!(ask("POST", "/mcp", &[good[0], good[1], good[2], ("origin", "https://evil.com")]), 403);
        assert_eq!(ask("GET", "/", &[("host", "evil.com")]), 403);
    }

    /// Serves `hub` on a port of its own for as long as the test runs.
    fn serve_on(hub: &McpHub) -> SocketAddr {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let local = l.local_addr().unwrap();
        let (hub, running) = (hub.clone(), Running::default());
        let epoch = hub.inner.epoch.load(Ordering::Acquire);
        std::thread::spawn(move || {
            while let Ok((s, peer)) = l.accept() {
                let session = Session { hub: hub.clone(), epoch, local, peer, program: None, running: running.clone() };
                std::thread::spawn(move || session.run(Conn::new(s)));
            }
        });
        local
    }

    /// The whole way: an app's bytes in, what the tool did, and the answer out.
    #[test]
    fn a_conversation() {
        let hub = crate::mcp::tests::hub();
        let key = hub.lock().prefs.key.clone();
        let at = serve_on(&hub);
        let send = |key: &str, extra: &str, body: &str| {
            let (mut conn, mut got) = (Conn::new(TcpStream::connect(at).unwrap()), Vec::new());
            let extra = format!("Authorization: Bearer {key}\r\n{extra}");
            let (status, session) = conn.post(&at.to_string(), &extra, body, Duration::from_secs(20), &mut |m| got.push(m.to_owned())).ok().unwrap();
            (status, session, got.iter().filter_map(|m| Json::parse(m).ok()).collect::<Vec<_>>())
        };

        // A stranger gets nowhere, and nothing is noted about them.
        assert_eq!(send(&"0".repeat(48), "", r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#).0, 401);
        assert!(hub.view().clients.is_empty());

        // An older app shakes hands; its name goes along in the session id.
        let (status, session, got) = send(&key, "", r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"claude-code","version":"2"}}}"#);
        assert_eq!((status, got[0].at(&["result", "protocolVersion"]).and_then(Json::as_str)), (200, Some("2025-06-18")));
        let session = format!("Mcp-Session-Id: {}\r\n", session.unwrap());
        assert_eq!(send(&key, &session, r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).0, 202);
        let (_, _, got) = send(&key, &session, r#"{"jsonrpc":"2.0","id":"a","method":"tools/call","params":{"name":"change_glassbox","arguments":{"refresh":"2s"}}}"#);
        assert_eq!(got[0].at(&["result", "isError"]), Some(&Json::Bool(false)), "{}", got[0].text());
        assert_eq!(got[0].get("id").and_then(Json::as_str), Some("a"));
        assert!(matches!(hub.take_ui().pop_front(), Some(crate::mcp::UiCmd::Speed(2000))));
        let v = hub.view();
        assert_eq!((v.clients[0].name.as_str(), v.log[0].client.as_str()), ("Claude Code", "Claude Code"));
        // This very test is the program on the other end.
        assert!(v.clients[0].program.as_deref().is_some_and(|p| p.starts_with("glassbox")), "{:?}", v.clients[0].program);

        // A current one says everything with each request.
        let meta = r#""_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"opencode","version":"2"},"io.modelcontextprotocol/clientCapabilities":{}}"#;
        let msg = Json::parse(&format!(r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"change_glassbox","arguments":{{}},{meta}}}}}"#)).unwrap();
        let (status, _, got) = send(&key, &rpc::headers_for(&msg, None), &msg.text());
        assert_eq!((status, got[0].at(&["result", "isError"])), (200, Some(&Json::Bool(true))), "nothing to change was named");
        assert_eq!(hub.view().clients[0].name, "OpenCode");

        // Several at once, as one revision allowed; the notification among them has no answer.
        let (status, _, got) = send(&key, &session, r#"[{"jsonrpc":"2.0","id":1,"method":"ping"},{"jsonrpc":"2.0","method":"notifications/x"},{"jsonrpc":"2.0","id":2,"method":"ping"}]"#);
        assert_eq!((status, got[0].as_arr().map(<[Json]>::len)), (200, Some(2)));

        // Switched off, the next request finds the door closed.
        hub.set_on(false);
        let mut late = Conn::new(TcpStream::connect(at).unwrap());
        assert!(late.post(&at.to_string(), &format!("Authorization: Bearer {key}\r\n"), r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#, Duration::from_secs(5), &mut |_| {}).is_err());
    }

    #[test]
    fn keys_are_compared_whole() {
        assert!(same("abc", "abc") && !same("abc", "abd") && !same("abc", "ab") && !same("", "a") && same("", ""));
    }
}
