//! `glassbox.exe --mcp`: what AI apps start to talk to Glassbox. No window; messages come in on stdin and go out
//! on stdout, one per line, and calls are passed on to the Glassbox that is open.
//!
//! It introduces itself and lists the tools on its own, so an app that starts before Glassbox does finds
//! everything in place; only using a tool needs Glassbox open. It never opens Glassbox: closing the window is
//! how the user shuts the door.

use std::collections::HashMap;
use std::io::{BufRead, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpStream};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::http::{Conn, Fail, MAX_BODY};
use super::json::{json, Json};
use super::rpc::{self, Answer};
use super::{who, Prefs, PORT};

/// Longer than any call takes: they answer within half a minute (see ASK_WAIT) or send progress.
const WAIT: Duration = Duration::from_secs(180);
/// How long calls may still take once the app has closed stdin.
const LINGER: Duration = Duration::from_secs(6);

const CLOSED: &str = "Glassbox isn't open on this PC. Its tools only work while the window is open: ask the user to open Glassbox, then try again.";
const OFF: &str = "AI access is switched off in Glassbox. The user can switch it on with the AI page in the Glassbox window.";
const LOST: &str = "Glassbox closed, or stopped answering, while it worked on this. Check what happened before you try again.";

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Requests on their way, by id: hanging up on one calls it off.
type Flying = Arc<Mutex<HashMap<String, Option<TcpStream>>>>;

struct Out(Mutex<std::io::Stdout>);

impl Out {
    fn line(&self, text: &str) {
        let mut o = lock(&self.0);
        let _ = o.write_all(text.as_bytes()).and_then(|()| o.write_all(b"\n")).and_then(|()| o.flush());
    }
}

/// Is this process meant to be the bridge?
pub fn wanted() -> bool {
    std::env::args().skip(1).any(|a| a == "--mcp")
}

/// Runs until the AI app closes stdin.
pub fn run() {
    let out = Arc::new(Out(Mutex::new(std::io::stdout())));
    let flying: Flying = Default::default();
    // The session id the app would have got from Glassbox: it carries the app's name.
    let mut session: Option<String> = None;
    let mut input = std::io::stdin().lock();
    let mut line = Vec::new();
    loop {
        line.clear();
        match input.by_ref().take(MAX_BODY as u64 + 2).read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let text = String::from_utf8_lossy(&line);
        let text = text.trim_start_matches('\u{FEFF}').trim();
        if text.is_empty() {
            continue;
        }
        let msg = match Json::parse(text) {
            Ok(m) => m,
            Err(e) => {
                out.line(&rpc::not_json(&e).text());
                continue;
            }
        };
        // Everything but using a tool (or reading a resource, which uses one) is the same whether Glassbox is
        // open or not, so it is answered right here.
        let mut pass = false;
        let answer = rpc::handle(&msg, None, &mut |_| {
            pass = true;
            Err(String::new())
        });
        if pass {
            forward(&msg, session.as_deref(), &out, &flying);
            continue;
        }
        match answer {
            Answer::Accepted => {}
            Answer::Cancel(id) => {
                if let Some(Some(s)) = lock(&flying).remove(&id.text()) {
                    let _ = s.shutdown(Shutdown::Both);
                }
            }
            Answer::Message { body, session: s, .. } => {
                session = s.or(session);
                out.line(&body.text());
            }
            // Nothing will ever change, so there is only the confirmation; the app ends it by hanging up.
            Answer::Listen { ack, .. } => out.line(&ack.text()),
        }
    }
    // A script closes stdin right after its last message. What is still on its way gets a moment to come back;
    // then this process ends, which hangs up on the rest (and so takes back what the user is being asked).
    let end = Instant::now() + LINGER;
    while Instant::now() < end && !lock(&flying).is_empty() {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Passes a message on, on a thread of its own: apps ask for several things at once.
fn forward(msg: &Json, session: Option<&str>, out: &Arc<Out>, flying: &Flying) {
    let id = msg.get("id").cloned().unwrap_or(Json::Null);
    let (msg, session, out2, flying2) = (msg.clone(), session.map(str::to_owned), out.clone(), flying.clone());
    lock(flying).insert(id.text(), None);
    let key = id.text();
    let work = move || {
        let sent = send(&msg, session.as_deref(), &out2, &flying2, &key);
        // Called off, it is gone from the list: then the app doesn't want to hear about it any more.
        let there = lock(&flying2).contains_key(&key);
        if let (Err(why), true) = (sent, there) {
            out2.line(&failed(&msg, why).text());
        }
        lock(&flying2).remove(&key);
    };
    if std::thread::Builder::new().name("bridge".into()).spawn(work).is_err() {
        lock(flying).remove(&id.text());
    }
}

/// `why` as the outcome of the call `msg`, in a way that reaches the AI.
fn failed(msg: &Json, why: &str) -> Json {
    match rpc::handle(msg, None, &mut |_| Err(why.to_owned())) {
        Answer::Message { body, .. } => body,
        _ => json!({}),
    }
}

/// Where the open Glassbox listens, and the key; or why nobody can be asked.
fn find() -> Result<(TcpStream, String), &'static str> {
    let prefs = Prefs::load().ok_or(CLOSED)?;
    if !prefs.on {
        return Err(OFF);
    }
    let port = std::env::var("GLASSBOX_MCP_PORT").ok().and_then(|p| p.trim().parse().ok()).unwrap_or(prefs.port);
    for port in [port, PORT] {
        let Ok(s) = TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)), Duration::from_secs(2)) else {
            continue;
        };
        // Another program, or another user's (fast user switching), could have the port: the key is only for this
        // user's Glassbox. (Windows may not say what program it is if that runs as administrator.)
        let ours = |pid| who::same_session(pid) && crate::collector::program_of(pid).is_none_or(|p| who::is_glassbox(&p));
        if who::listener(port).is_some_and(ours) {
            return Ok((s, prefs.key));
        }
    }
    Err(CLOSED)
}

/// Sends `msg` and passes every message of the reply on.
fn send(msg: &Json, session: Option<&str>, out: &Out, flying: &Flying, key: &str) -> Result<(), &'static str> {
    let (stream, secret) = find()?;
    match lock(flying).get_mut(key) {
        Some(slot) => *slot = stream.try_clone().ok(),
        None => return Ok(()), // called off meanwhile
    }
    let host = stream.peer_addr().map_or_else(|_| "127.0.0.1".into(), |a| a.to_string());
    let extra = format!("Authorization: Bearer {secret}\r\n{}", rpc::headers_for(msg, session));
    let mut answered = false;
    let id = msg.get("id");
    let done = Conn::new(stream).post(&host, &extra, &msg.text(), WAIT, &mut |m| {
        // Only what is a message goes out: plain-text errors (a wrong key, say) aren't.
        if let Ok(j) = Json::parse(m) {
            answered |= j.get("id") == id && j.get("method").is_none();
            out.line(&j.text());
        }
    });
    match done {
        _ if answered => Ok(()),
        Ok((401, _)) => Err("Glassbox didn't accept the key. Close and reopen Glassbox, then try again."),
        Ok(_) | Err(Fail::Bad(..) | Fail::Gone) => Err(LOST),
    }
}
