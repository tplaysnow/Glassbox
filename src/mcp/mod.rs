//! Glassbox for AI apps: a local MCP server (modelcontextprotocol.io) that lets the user's own AI use what the
//! window shows and does. It runs only while Glassbox is open, only on this PC, and the user stays in charge:
//! reading is free, and anything that changes the PC is asked first unless they chose otherwise.
//!
//! - `server` listens on 127.0.0.1 and checks who is asking; `bridge` is `glassbox.exe --mcp`, the small
//!   stand-in that AI apps start and that passes their messages on.
//! - `rpc` speaks the protocol, both the current stateless revision and the older ones with a handshake.
//! - `tool` and `tools` are what the AI can do; `guide` is what it is told about it.
//! - [`McpHub`] holds the user's choices, the requests waiting for an answer and the activity list. The window
//!   reads them through [`McpHub::view`].

mod base64;
pub mod bridge;
pub mod connect;
mod guide;
mod http;
pub mod json;
mod rpc;
mod server;
pub mod tool;
mod tools;
mod who;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::collector::Control;
use crate::gpu::{GPage, GpuHub};
use crate::net::{NetHub, Page};
use crate::storage::{SPage, StorHub};
use json::{json, Json};
use tool::{Args, Reply, Risk, Tool};

/// "GLAS" on a phone's keypad.
pub const PORT: u16 = 4527;
/// How long a call waits for the user before it says "still waiting" (some AI apps give up after 30 s).
const ASK_WAIT: Duration = Duration::from_millis(if cfg!(test) { 400 } else { 25_000 });
/// A request nobody answers goes away after this.
const ASK_LIFE: Duration = Duration::from_secs(300);
/// The outcome of a request is kept this long for the AI to collect.
const ANSWER_LIFE: Duration = Duration::from_secs(900);
/// Asking again for what the user just declined is answered for them within this.
const NO_MEANS_NO: Duration = Duration::from_secs(120);
const MAX_WAITING: usize = 5;
const LOG_LEN: usize = 200;
/// Calls at once, over all AI apps; and per second, with some room for bursts.
const MAX_RUNNING: u32 = 16;
const RATE: f64 = 20.0;
const BURST: f64 = 60.0;

/// What the user lets AI apps do.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Access {
    /// Read everything, change nothing.
    Look,
    /// Read freely; anything that changes the PC is asked first.
    #[default]
    Ask,
    /// Everything the user can do, without asking.
    Full,
}

impl Access {
    pub const ALL: [Access; 3] = [Access::Look, Access::Ask, Access::Full];

    pub fn label(self) -> &'static str {
        match self {
            Access::Look => "Look only",
            Access::Ask => "Ask me first",
            Access::Full => "Full access",
        }
    }

    fn word(self) -> &'static str {
        match self {
            Access::Look => "look",
            Access::Ask => "ask",
            Access::Full => "full",
        }
    }
}

#[derive(Clone, PartialEq, Debug, Default)]
pub enum Status {
    #[default]
    Off,
    Starting,
    On {
        port: u16,
    },
    /// Another Glassbox window serves AI apps; this one takes over when that closes.
    Elsewhere,
    Failed(String),
}

/// An AI app that has used Glassbox since it opened.
#[derive(Clone, Debug)]
pub struct Client {
    /// As it calls itself: "Claude Code".
    pub name: String,
    /// The program behind it, as Windows knows it: "claude.exe".
    pub program: Option<String>,
    pub last: Instant,
    pub calls: u32,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Outcome {
    Running,
    Done,
    Failed(String),
    /// Refused because of the access the user chose.
    Blocked,
    /// The user said no.
    Declined,
}

/// One line of the activity list.
#[derive(Clone, Debug)]
pub struct Entry {
    id: u64,
    /// Unix seconds.
    pub at: u64,
    pub client: String,
    /// "Looked at processes".
    pub text: String,
    pub risk: Risk,
    pub outcome: Outcome,
    /// The same thing this many times in a row.
    pub times: u32,
}

/// What allowing a request costs, for the card that asks.
#[derive(Clone, PartialEq, Debug)]
pub enum Cost {
    /// Nothing is lost.
    Free,
    /// Work could be lost, or it takes effort to undo: said in a few words.
    Care(String),
    /// Can't be undone.
    Permanent(String),
}

/// What a tool asks the user before it changes something.
pub struct Ask {
    /// "End chrome.exe".
    pub title: String,
    /// "PID 14220 · 1.3 GB · opened by you".
    pub detail: String,
    /// The things it would touch, when there are several.
    pub items: Vec<String>,
    pub cost: Cost,
    /// Offer "Always allow" for this tool until Glassbox closes.
    pub always: bool,
}

/// A request on the user's screen.
#[derive(Clone, Debug)]
pub struct Request {
    pub id: u64,
    pub client: String,
    pub program: Option<String>,
    pub title: String,
    pub detail: String,
    pub items: Vec<String>,
    /// Why the AI wants it, in its own words.
    pub reason: Option<String>,
    pub cost: Cost,
    pub always: bool,
    pub at: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Answer {
    Allow,
    /// Allow, and don't ask again for this kind of thing from this app until Glassbox closes.
    Always,
    Deny,
}

/// "Claude Code may end processes", until Glassbox closes.
#[derive(Clone, PartialEq, Debug)]
pub struct Grant {
    pub client: String,
    /// The program behind it: the name alone is only what an app calls itself.
    program: Option<String>,
    tool: &'static str,
    /// The tool's title: "End a process".
    pub what: &'static str,
}

/// What the AI page and the request card show. Cheap to take every frame.
#[derive(Clone, Default)]
pub struct McpView {
    pub on: bool,
    pub status: Status,
    pub access: Access,
    /// Glassbox runs as administrator: Full access asks anyway (see [`McpHub::asks_anyway`]).
    pub admin: bool,
    /// Most recently active first.
    pub clients: Vec<Client>,
    /// Newest first.
    pub log: VecDeque<Entry>,
    /// Oldest first.
    pub requests: Vec<Request>,
    pub grants: Vec<Grant>,
    /// Calls running now.
    pub running: u32,
    pub last_call: Option<Instant>,
}

/// Something for the window to do; it does them in order, on its next frame.
pub enum UiCmd {
    Show(Box<Show>),
    /// Refresh speed in ms; 0 = paused.
    Speed(u32),
    Look(LookChange),
    Window(WindowCmd),
    /// A picture of the window, as a PNG.
    Shot(std::sync::mpsc::Sender<Result<Vec<u8>, String>>),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WindowCmd {
    Minimize,
    Restore,
    Maximize,
    Close,
}

/// Where to take the window, and what to pick there.
#[derive(Clone, Debug, Default)]
pub struct Show {
    /// "processes", "network", "storage", "gpu", "ai".
    pub tab: Option<&'static str>,
    pub net: Option<Page>,
    pub stor: Option<SPage>,
    pub gpu: Option<GPage>,
    /// Select this process.
    pub pid: Option<u32>,
    pub search: Option<String>,
    pub tree: Option<bool>,
    /// Select the device with this key.
    pub device: Option<String>,
    /// Select this drive (Overview) or go to this folder of the analyzed drive (Space).
    pub drive: Option<char>,
    pub disk: Option<u32>,
    pub folder: Option<String>,
}

/// Changes to the Appearance settings; None leaves one as it is.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LookChange {
    pub reset: bool,
    pub transparency: Option<f32>,
    pub glow: Option<f32>,
    pub shine: Option<f32>,
    pub ambient: Option<f32>,
    pub frosted: Option<bool>,
}

/// What the user sees right now, so an AI can tell what "this" means.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WindowState {
    pub tab: &'static str,
    pub page: &'static str,
    /// "chrome.exe (PID 14220)".
    pub selected: Option<String>,
    pub search: Option<String>,
    pub minimized: bool,
    pub transparency: f32,
    pub glow: f32,
    pub shine: f32,
    pub ambient: f32,
    pub frosted: bool,
}

/// What the tools work with: the same samplers and hubs the window uses.
#[derive(Clone)]
pub struct Backend {
    pub ctl: Arc<Control>,
    pub net: NetHub,
    pub stor: StorHub,
    pub gpu: GpuHub,
    pub hwnd: Option<isize>,
    pub admin: bool,
}

// ------------------------------------------------------------------ the user's choices

/// Kept in %APPDATA%\Glassbox\mcp.ini.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Prefs {
    pub on: bool,
    pub access: Access,
    /// What an AI app must send with every message. Its folder is open only to this Windows user and administrators.
    pub key: String,
    /// The port used last (the bridge looks here for a running Glassbox).
    pub port: u16,
}

impl Prefs {
    /// GLASSBOX_MCP_DIR=<folder> keeps the AI settings (and the key) there instead (testing).
    pub fn path() -> Option<PathBuf> {
        let dir = match std::env::var_os("GLASSBOX_MCP_DIR") {
            Some(d) => PathBuf::from(d),
            None => PathBuf::from(std::env::var_os("APPDATA")?).join("Glassbox"),
        };
        Some(dir.join("mcp.ini"))
    }

    /// None if there is no file, or no usable key in it.
    pub fn load() -> Option<Prefs> {
        Self::parse(&std::fs::read_to_string(Self::path()?).ok()?)
    }

    fn parse(text: &str) -> Option<Prefs> {
        let mut p = Prefs { on: true, access: Access::default(), key: String::new(), port: PORT };
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let v = v.trim();
            match k.trim() {
                "on" => p.on = v != "0",
                "access" => p.access = Access::ALL.into_iter().find(|a| a.word() == v).unwrap_or_default(),
                "key" => p.key = v.to_owned(),
                "port" => p.port = v.parse().ok().filter(|p| *p >= 1024).unwrap_or(PORT),
                _ => {}
            }
        }
        (p.key.len() >= 32 && p.key.bytes().all(|b| b.is_ascii_alphanumeric())).then_some(p)
    }

    fn text(&self) -> String {
        format!("on={}\naccess={}\nport={}\nkey={}\n", self.on as u8, self.access.word(), self.port, self.key)
    }

    fn save(&self) {
        let Some(path) = Self::path() else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        // Whole or not at all: the bridge may be reading it.
        let tmp = path.with_extension("tmp");
        if std::fs::write(&tmp, self.text()).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

#[link(name = "bcryptprimitives", kind = "raw-dylib")]
unsafe extern "system" {
    /// The system's random number generator; it never fails.
    fn ProcessPrng(data: *mut u8, len: usize) -> i32;
}

/// `n` random bytes as hex.
fn random_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    // SAFETY: the buffer is `n` writable bytes.
    unsafe { ProcessPrng(b.as_mut_ptr(), n) };
    b.iter().map(|b| format!("{b:02x}")).collect()
}

// ------------------------------------------------------------------ the hub

type Act = Box<dyn FnOnce() -> Reply + Send>;

enum AskState {
    Waiting(Act),
    Running,
    Done(Reply),
    Declined,
    Expired,
}

struct AskSlot {
    id: u64,
    client: String,
    program: Option<String>,
    tool: &'static str,
    /// What was asked for (see [`Args::same`]).
    what: String,
    at: Instant,
    /// The activity line about it.
    entry: u64,
    state: AskState,
}

struct State {
    prefs: Prefs,
    view: Arc<McpView>,
    asks: Vec<AskSlot>,
    /// (client, tool, what, when) of what the user declined lately.
    declined: Vec<(String, &'static str, String, Instant)>,
    ui: VecDeque<UiCmd>,
    notices: Vec<(String, bool)>,
    window: WindowState,
    next: u64,
    /// Calls left in the bucket, and when it was last filled.
    bucket: (f64, Instant),
}

struct Inner {
    st: Mutex<State>,
    /// Signalled whenever a request is answered or done.
    cv: Condvar,
    back: Backend,
    ctx: egui::Context,
    /// The AI page is on screen: draw every change right away.
    seen: AtomicBool,
    /// Bumped to make the server look at the preferences again.
    epoch: AtomicU64,
    /// Nothing is served or saved (tests and screenshots of the app).
    quiet: bool,
}

#[derive(Clone)]
pub struct McpHub {
    inner: Arc<Inner>,
}

fn now_unix() -> u64 {
    crate::win::now_unix()
}

/// Text from an AI app or a device, made safe to show: one line, no control or direction-changing characters
/// (they could make a request read like a different one), not too long.
pub fn plain(s: &str, max: usize) -> String {
    let clean: String = s
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|c| !c.is_control() && !matches!(*c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FEFF}'))
        .collect();
    let clean = clean.split(' ').filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
    if clean.chars().count() <= max {
        return clean;
    }
    let cut: String = clean.chars().take(max.saturating_sub(1)).collect();
    format!("{}\u{2026}", cut.trim_end())
}

impl McpHub {
    /// Starts serving AI apps, unless the user switched that off. (Automated runs of the app, which set the
    /// GLASSBOX_OFFSCREEN or GLASSBOX_SNAPSHOT test hooks, don't serve or save anything unless they also say
    /// where, with GLASSBOX_MCP_DIR.)
    pub fn new(ctx: &egui::Context, back: Backend) -> McpHub {
        let set = |k: &str| std::env::var_os(k).is_some();
        let quiet = (set("GLASSBOX_OFFSCREEN") || set("GLASSBOX_SNAPSHOT")) && !set("GLASSBOX_MCP_DIR");
        let hub = Self::with(ctx, back, quiet);
        if !quiet {
            server::start(&hub);
        }
        hub
    }

    fn with(ctx: &egui::Context, back: Backend, quiet: bool) -> McpHub {
        let saved = if quiet { None } else { Prefs::load() };
        let fresh = saved.is_none();
        let prefs = saved.unwrap_or_else(|| Prefs { on: true, access: Access::default(), key: random_hex(24), port: PORT });
        if fresh && !quiet {
            prefs.save();
        }
        let view = McpView {
            on: prefs.on && !quiet,
            status: if prefs.on && !quiet { Status::Starting } else { Status::Off },
            access: prefs.access,
            admin: back.admin,
            ..Default::default()
        };
        McpHub {
            inner: Arc::new(Inner {
                st: Mutex::new(State {
                    prefs,
                    view: Arc::new(view),
                    asks: Vec::new(),
                    declined: Vec::new(),
                    ui: VecDeque::new(),
                    notices: Vec::new(),
                    window: WindowState::default(),
                    next: 1,
                    bucket: (BURST, Instant::now()),
                }),
                cv: Condvar::new(),
                back,
                ctx: ctx.clone(),
                seen: AtomicBool::new(false),
                epoch: AtomicU64::new(1),
                quiet,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.inner.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Changes the view; `now` draws it right away even if the AI page isn't on screen.
    fn edit<R>(&self, now: bool, f: impl FnOnce(&mut State) -> R) -> R {
        let r = f(&mut self.lock());
        if now || self.inner.seen.load(Ordering::Relaxed) {
            self.inner.ctx.request_repaint();
        }
        r
    }

    // -------------------------------------------------------------- for the window

    pub fn view(&self) -> Arc<McpView> {
        self.lock().view.clone()
    }

    /// Call every frame: whether the AI page is on screen, and what the window shows.
    pub fn frame(&self, ai_page: bool, window: WindowState) {
        self.inner.seen.store(ai_page, Ordering::Relaxed);
        let mut s = self.lock();
        if s.window != window {
            s.window = window;
        }
        self.expire(&mut s);
    }

    pub fn take_ui(&self) -> VecDeque<UiCmd> {
        std::mem::take(&mut self.lock().ui)
    }

    /// Messages for the user (text, is_error) since the last call.
    pub fn take_notices(&self) -> Vec<(String, bool)> {
        std::mem::take(&mut self.lock().notices)
    }

    pub fn set_on(&self, on: bool) {
        self.edit(true, |s| {
            s.prefs.on = on;
            let v = Arc::make_mut(&mut s.view);
            v.on = on;
            v.status = if on { Status::Starting } else { Status::Off };
            if !on {
                v.running = 0;
                Self::drop_waiting(s);
            }
            // While the lock is held, so a server waiting for this (see `until_off`) can't miss it.
            self.inner.epoch.fetch_add(1, Ordering::AcqRel);
            self.keep(s);
        });
        self.inner.cv.notify_all();
        server::start(self);
    }

    /// Waits until the server that was started for `epoch` is no longer wanted.
    fn until_off(&self, epoch: u64) {
        let mut s = self.lock();
        while self.inner.epoch.load(Ordering::Acquire) == epoch {
            s = self.inner.cv.wait(s).unwrap_or_else(|e| e.into_inner());
        }
    }

    pub fn set_access(&self, access: Access) {
        self.edit(true, |s| {
            s.prefs.access = access;
            let v = Arc::make_mut(&mut s.view);
            v.access = access;
            // "Look only" means it from now on: what was allowed for this session, and what is still waiting.
            if access == Access::Look {
                v.grants.clear();
                Self::drop_waiting(s);
            }
            self.keep(s);
        });
        self.inner.cv.notify_all();
    }

    /// Everything still waiting for an answer is declined.
    fn drop_waiting(s: &mut State) {
        let gone: Vec<u64> = s.asks.iter().filter(|a| matches!(a.state, AskState::Waiting(_))).map(|a| a.id).collect();
        for id in gone {
            Self::settle(s, id, AskState::Declined, Outcome::Declined);
        }
    }

    pub fn revoke(&self, g: &Grant) {
        self.edit(true, |s| Arc::make_mut(&mut s.view).grants.retain(|x| x != g));
    }

    pub fn clear_log(&self) {
        self.edit(true, |s| Arc::make_mut(&mut s.view).log.retain(|e| e.outcome == Outcome::Running));
    }

    /// The address and key for AI apps that connect by themselves instead of through the bridge.
    pub fn address(&self) -> (String, String) {
        let s = self.lock();
        let port = if let Status::On { port } = s.view.status { port } else { s.prefs.port };
        (format!("http://127.0.0.1:{port}/mcp"), s.prefs.key.clone())
    }

    /// Makes a new key: apps set up with the old one can't connect any more (the bridge reads the new one).
    pub fn new_key(&self) {
        self.edit(true, |s| {
            s.prefs.key = random_hex(24);
            self.keep(s);
        });
    }

    fn keep(&self, s: &State) {
        if !self.inner.quiet {
            s.prefs.save();
        }
    }

    /// Glassbox runs as administrator, so "Full access" asks anyway: any program of this user can reach the
    /// server, and without a question it could borrow rights that Windows didn't give it.
    pub fn asks_anyway(v: &McpView) -> bool {
        v.admin && v.access == Access::Full
    }

    /// The user's answer to a request.
    pub fn answer(&self, id: u64, a: Answer) {
        let act = self.edit(true, |s| {
            let i = s.asks.iter().position(|x| x.id == id && matches!(x.state, AskState::Waiting(_)))?;
            if a == Answer::Deny {
                let (client, tool, what) = (s.asks[i].client.clone(), s.asks[i].tool, s.asks[i].what.clone());
                s.declined.push((client, tool, what, Instant::now()));
                Self::settle(s, id, AskState::Declined, Outcome::Declined);
                return None;
            }
            let slot = &mut s.asks[i];
            let AskState::Waiting(act) = std::mem::replace(&mut slot.state, AskState::Running) else {
                return None;
            };
            let (client, program, tool) = (slot.client.clone(), slot.program.clone(), slot.tool);
            let v = Arc::make_mut(&mut s.view);
            v.requests.retain(|r| r.id != id);
            if a == Answer::Always && !v.admin {
                let what = tools::find(tool).map_or(tool, |t| t.title);
                let g = Grant { client, program, tool, what };
                if !v.grants.contains(&g) {
                    v.grants.push(g);
                }
            }
            Some(act)
        });
        self.inner.cv.notify_all();
        if let Some(act) = act {
            self.carry_out(id, act, None);
        }
    }

    /// Does what was allowed as request `id`, on a thread of its own: it may take longer than the app that asked
    /// for it waits. `tell` (app, title): nobody was asked, so a message says what happened.
    fn carry_out(&self, id: u64, act: Act, tell: Option<(String, String)>) {
        let hub = self.clone();
        let run = move || {
            let reply = act();
            if let (Some((client, title)), Ok(out)) = (&tell, &reply) {
                let done = out.data.get("done").and_then(Json::as_str).unwrap_or(title);
                hub.notice(format!("{client}: {}", plain(done, 140)), false);
            }
            let outcome = match &reply {
                Ok(_) => Outcome::Done,
                Err(e) => Outcome::Failed(plain(e, 160)),
            };
            hub.edit(true, |s| Self::settle(s, id, AskState::Done(reply), outcome));
            hub.inner.cv.notify_all();
        };
        if std::thread::Builder::new().name("glassbox-mcp-act".into()).spawn(run).is_err() {
            let why = "Windows is too busy to start this. Try again in a minute.";
            self.edit(true, |s| Self::settle(s, id, AskState::Done(Err(why.into())), Outcome::Failed(why.into())));
        }
    }

    /// Ends a request with `state` and says so in the activity list.
    fn settle(s: &mut State, id: u64, state: AskState, outcome: Outcome) {
        let Some(slot) = s.asks.iter_mut().find(|a| a.id == id) else {
            return;
        };
        slot.state = state;
        let entry = slot.entry;
        let v = Arc::make_mut(&mut s.view);
        v.requests.retain(|r| r.id != id);
        if let Some(e) = v.log.iter_mut().find(|e| e.id == entry) {
            e.outcome = outcome;
        }
    }

    /// Lets go of requests nobody answered and of outcomes nobody collected.
    fn expire(&self, s: &mut State) {
        let old: Vec<u64> = s.asks.iter().filter(|a| matches!(a.state, AskState::Waiting(_)) && a.at.elapsed() >= ASK_LIFE).map(|a| a.id).collect();
        for id in &old {
            Self::settle(s, *id, AskState::Expired, Outcome::Failed("Nobody answered in time.".into()));
        }
        s.asks.retain(|a| matches!(a.state, AskState::Waiting(_) | AskState::Running) || a.at.elapsed() < ANSWER_LIFE);
        s.declined.retain(|d| d.3.elapsed() < NO_MEANS_NO);
        if !old.is_empty() {
            self.inner.cv.notify_all();
        }
    }

    // -------------------------------------------------------------- for the server

    fn set_status(&self, status: Status) {
        let mut s = self.lock();
        if s.view.status != status {
            Arc::make_mut(&mut s.view).status = status;
            drop(s);
            self.inner.ctx.request_repaint();
        }
    }

    /// Remembers the port in use, for the bridge and for the next start.
    fn set_port(&self, port: u16) {
        self.edit(false, |s| {
            if s.prefs.port != port {
                s.prefs.port = port;
                self.keep(s);
            }
        });
    }

    fn notice(&self, text: String, error: bool) {
        self.edit(true, |s| s.notices.push((text, error)));
    }

    /// Runs a tool for an AI app: checks the user's choices, keeps the activity list, limits the pace.
    fn call(&self, from: &Caller<'_>, t: &'static Tool, args: &Args) -> Reply {
        let id = match self.begin(from, t, args) {
            Ok(id) => id,
            Err(why) => return Err(why),
        };
        let cx = Ctx { hub: self, back: &self.inner.back, from, tool: t, what: args.same(), entry: id, reason: args.text("reason").map(|r| plain(r, 220)) };
        let reply = (t.run)(&cx, args);
        self.edit(false, |s| {
            let v = Arc::make_mut(&mut s.view);
            v.running = v.running.saturating_sub(1);
            v.last_call = Some(Instant::now());
            // A request that is still open (or was declined) has its own say about the line.
            let open = s.asks.iter().any(|a| a.entry == id);
            let v = Arc::make_mut(&mut s.view);
            if let Some(e) = v.log.iter_mut().find(|e| e.id == id).filter(|e| e.outcome == Outcome::Running && !open) {
                e.outcome = match &reply {
                    Ok(_) => Outcome::Done,
                    Err(e) => Outcome::Failed(plain(e, 160)),
                };
            }
        });
        reply
    }

    /// The first half of `call`: Ok(activity line) if the tool may run.
    fn begin(&self, from: &Caller<'_>, t: &'static Tool, args: &Args) -> Result<u64, String> {
        self.edit(false, |s| {
            self.expire(s);
            let new = Self::greet(s, from);
            if new {
                s.notices.push((format!("{} is using Glassbox", from.name), false));
                self.inner.ctx.request_repaint();
            }
            // The pace: a bucket that refills steadily.
            let (left, at) = s.bucket;
            let left = (left + at.elapsed().as_secs_f64() * RATE).min(BURST);
            s.bucket = (left, Instant::now());
            if left < 1.0 || s.view.running >= MAX_RUNNING {
                return Err("Glassbox is getting too many calls at once. Wait a moment, then go on one call at a time.".into());
            }
            s.bucket.0 -= 1.0;

            let blocked = s.view.access == Access::Look && t.risk != Risk::Look;
            let id = s.next;
            s.next += 1;
            let v = Arc::make_mut(&mut s.view);
            v.last_call = Some(Instant::now());
            let text = plain(&(t.doing)(args), 120);
            let outcome = if blocked { Outcome::Blocked } else { Outcome::Running };
            // The same look again right after itself (an AI keeping an eye on something) stays one line.
            match v.log.front_mut() {
                Some(e) if t.risk == Risk::Look && e.client == from.name && e.text == text && e.outcome == Outcome::Done => {
                    e.id = id;
                    e.at = now_unix();
                    e.times += 1;
                    e.outcome = outcome;
                }
                _ => v.log.push_front(Entry { id, at: now_unix(), client: from.name.clone(), text, risk: t.risk, outcome, times: 1 }),
            }
            v.log.truncate(LOG_LEN);
            if blocked {
                return Err(format!(
                    "The user set Glassbox to \"{}\" for AI apps, so {} isn't available. Tell them what you wanted to do; they can do it themselves or change the setting on Glassbox's AI page.",
                    Access::Look.label(),
                    t.name
                ));
            }
            v.running += 1;
            Ok(id)
        })
    }

    /// Notes that an app is here. True the first time.
    fn greet(s: &mut State, from: &Caller<'_>) -> bool {
        let v = Arc::make_mut(&mut s.view);
        let found = v.clients.iter().position(|c| c.name == from.name && c.program == from.program);
        let mut c = match found {
            Some(i) => v.clients.remove(i),
            None => Client { name: from.name.clone(), program: from.program.clone(), last: Instant::now(), calls: 0 },
        };
        c.last = Instant::now();
        c.calls += 1;
        v.clients.insert(0, c);
        v.clients.truncate(12);
        found.is_none()
    }

    /// Asks the user, then does it. Returns when it is done or declined, or after ASK_WAIT with "still waiting":
    /// then the request stays on screen, and `check_request` has the outcome.
    fn ask(&self, cx: &Ctx, ask: Ask, act: Act) -> Reply {
        let from = cx.from;
        let tool = cx.tool.name;
        let title = plain(&ask.title, 120);
        let slot = |id, state| AskSlot { id, client: from.name.clone(), program: from.program.clone(), tool, what: cx.what.clone(), at: Instant::now(), entry: cx.entry, state };
        let (id, act) = self.edit(true, |s| -> Result<(u64, Option<Act>), String> {
            let v = &s.view;
            // As administrator every single request is asked: "Always" was said to an app, but any program can start
            // the bridge and call itself like one, and would get rights that Windows never gave it.
            let granted = !v.admin && v.grants.iter().any(|g| g.client == from.name && g.program == from.program && g.tool == tool);
            if granted || (v.access == Access::Full && !Self::asks_anyway(v)) {
                if s.asks.iter().filter(|a| matches!(a.state, AskState::Running)).count() >= MAX_RUNNING as usize {
                    return Err("Glassbox is still busy with what was asked before. Wait for that with check_request.".into());
                }
                let id = s.next;
                s.next += 1;
                s.asks.push(slot(id, AskState::Running));
                return Ok((id, Some(act)));
            }
            if s.declined.iter().any(|(c, t, what, at)| *c == from.name && *t == tool && *what == cx.what && at.elapsed() < NO_MEANS_NO) {
                return Err(DECLINED.into());
            }
            if s.asks.iter().any(|a| a.client == from.name && a.tool == tool && a.what == cx.what && matches!(a.state, AskState::Waiting(_))) {
                return Err("The user is already looking at this very request in Glassbox. Wait for their answer with check_request.".into());
            }
            if v.requests.len() >= MAX_WAITING {
                return Err(format!("{MAX_WAITING} requests are already waiting for the user in Glassbox. Let them answer those first."));
            }
            let id = s.next;
            s.next += 1;
            s.asks.push(slot(id, AskState::Waiting(act)));
            let v = Arc::make_mut(&mut s.view);
            let always = ask.always && !v.admin;
            v.requests.push(Request {
                id,
                client: from.name.clone(),
                program: from.program.clone(),
                title: title.clone(),
                detail: plain(&ask.detail, 200),
                items: ask.items.iter().map(|i| plain(i, 260)).collect(),
                reason: cx.reason.clone(),
                cost: ask.cost,
                always,
                at: Instant::now(),
            });
            Ok((id, None))
        })?;
        match act {
            Some(act) => self.carry_out(id, act, Some((from.name.clone(), title))),
            // Flashes the taskbar button until the user comes to the window; nothing happens if they are there.
            None => self.inner.ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Informational)),
        }
        self.await_answer(cx, id, ASK_WAIT, true)
    }

    /// Waits for request `id`. `mine`: the call that made the request is waiting; if its app hangs up, the
    /// request is withdrawn.
    fn await_answer(&self, cx: &Ctx, id: u64, time: Duration, mine: bool) -> Reply {
        let start = Instant::now();
        let mut said = Instant::now();
        let mut s = self.lock();
        loop {
            self.expire(&mut s);
            // (Another app's request is none of its business.)
            let Some(i) = s.asks.iter().position(|a| a.id == id && a.client == cx.from.name) else {
                return Err(UNKNOWN_REQUEST.into());
            };
            match &s.asks[i].state {
                AskState::Waiting(_) | AskState::Running => {}
                AskState::Declined => {
                    s.asks.remove(i);
                    return Err(DECLINED.into());
                }
                AskState::Expired => {
                    s.asks.remove(i);
                    return Err("The user didn't answer in time, so nothing was done. Ask them in the chat before you try again.".into());
                }
                AskState::Done(_) => {
                    let AskState::Done(reply) = s.asks.remove(i).state else { unreachable!() };
                    return reply;
                }
            }
            let waiting = matches!(s.asks[i].state, AskState::Waiting(_));
            if start.elapsed() >= time {
                let what = if waiting { "waiting_for_user" } else { "running" };
                let message = if waiting {
                    "Glassbox is asking the user about this on their screen. Tell them to look at the Glassbox window, then call check_request with this request number."
                } else {
                    "It is still running. Call check_request with this request number for the outcome."
                };
                return Ok(json!({"status": what, "request": id, "message": message}).into());
            }
            drop(s);
            if cx.gone() {
                if mine && waiting {
                    self.edit(true, |s| Self::settle(s, id, AskState::Expired, Outcome::Failed("The app stopped asking.".into())));
                }
                return Err("The app hung up.".into());
            }
            if said.elapsed() >= Duration::from_secs(5) {
                said = Instant::now();
                cx.progress(start.elapsed().as_secs_f64(), None, if waiting { "Waiting for the user to answer in Glassbox" } else { "Working on it" });
            }
            s = self.lock();
            if s.asks.iter().any(|a| a.id == id && matches!(a.state, AskState::Waiting(_) | AskState::Running)) {
                s = self.inner.cv.wait_timeout(s, Duration::from_millis(250)).unwrap_or_else(|e| e.into_inner()).0;
            }
        }
    }

    /// The window as it was on its last frame.
    fn window(&self) -> WindowState {
        self.lock().window.clone()
    }

    /// Queues something for the window.
    fn ui(&self, cmd: UiCmd) {
        self.edit(true, |s| s.ui.push_back(cmd));
    }
}

const DECLINED: &str =
    "The user said no to this in Glassbox. Don't try it again or look for a way around it; tell them it wasn't done and ask what they'd like instead.";
const UNKNOWN_REQUEST: &str = "There is no such request (any more). Its outcome may already have been collected.";

// ------------------------------------------------------------------ one call

/// Who is calling, and how to reach them while a call runs.
pub(crate) struct Caller<'a> {
    pub name: String,
    pub program: Option<String>,
    /// The app closed the connection: nobody waits for the outcome.
    pub gone: &'a dyn Fn() -> bool,
    /// (progress, total, message) for apps that show how a call is going.
    pub progress: &'a dyn Fn(f64, Option<f64>, &str),
}

/// What a tool gets to work with.
pub struct Ctx<'a> {
    pub hub: &'a McpHub,
    pub back: &'a Backend,
    from: &'a Caller<'a>,
    tool: &'static Tool,
    /// The call without its reason (see [`Args::same`]).
    what: String,
    entry: u64,
    reason: Option<String>,
}

impl Ctx<'_> {
    pub fn gone(&self) -> bool {
        (self.from.gone)()
    }

    pub fn progress(&self, done: f64, total: Option<f64>, message: &str) {
        (self.from.progress)(done, total, message);
    }

    /// Tries `f` until it has something, `time` is up or the app hangs up.
    pub fn wait<T>(&self, time: Duration, mut f: impl FnMut() -> Option<T>) -> Option<T> {
        let end = Instant::now() + time;
        loop {
            if let Some(v) = f() {
                return Some(v);
            }
            if Instant::now() >= end || self.gone() {
                return None;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
    }

    /// Everything that changes the PC goes through here: asks the user first (unless they chose otherwise),
    /// then runs `act`. `act` may run after this call has returned, so it owns what it needs.
    pub fn ask(&self, ask: Ask, act: impl FnOnce() -> Reply + Send + 'static) -> Reply {
        self.hub.ask(self, ask, Box::new(act))
    }

    /// Something for the window to do.
    pub fn ui(&self, cmd: UiCmd) {
        self.hub.ui(cmd);
    }

    pub fn window(&self) -> WindowState {
        self.hub.window()
    }

    /// The outcome of an earlier request, waiting a little for it.
    pub fn collect(&self, id: u64) -> Reply {
        self.hub.await_answer(self, id, ASK_WAIT, false)
    }
}

// ------------------------------------------------------------------ demo

impl McpHub {
    /// GLASSBOX_MCP_DEMO=1: made-up apps, activity and a request, for working on the AI page and for
    /// screenshots. Nothing is served and allowing a request does nothing.
    pub fn demo(ctx: &egui::Context, back: Backend) -> McpHub {
        let hub = Self::with(ctx, back, true);
        hub.edit(false, |s| {
            let now = Instant::now();
            let ago = |secs: u64| now.checked_sub(Duration::from_secs(secs)).unwrap_or(now);
            let at = now_unix();
            let v = Arc::make_mut(&mut s.view);
            v.on = true;
            v.status = Status::On { port: PORT };
            let client = |name: &str, program: &str, secs, calls| Client { name: name.into(), program: Some(program.into()), last: ago(secs), calls };
            v.clients = vec![client("Claude Code", "claude.exe", 2, 23), client("Codex", "codex.exe", 340, 6)];
            let mut id = 1000;
            let mut line = |secs: u64, client: &str, text: &str, risk, outcome, times| {
                id += 1;
                v.log.push_back(Entry { id, at: at - secs, client: client.into(), text: text.into(), risk, outcome, times });
            };
            line(2, "Claude Code", "Asked to end node.exe", Risk::Change, Outcome::Running, 1);
            line(9, "Claude Code", "Looked at processes, by CPU", Risk::Look, Outcome::Done, 4);
            line(31, "Claude Code", "Showed node.exe in Glassbox", Risk::App, Outcome::Done, 1);
            line(48, "Claude Code", "Moved 2 items to the Recycle Bin", Risk::Change, Outcome::Done, 1);
            line(75, "Claude Code", "Looked into C:\\Users\\alex\\Videos", Risk::Look, Outcome::Done, 1);
            line(130, "Claude Code", "Analyzed C:\\", Risk::Look, Outcome::Done, 1);
            line(340, "Codex", "Asked to empty the Recycle Bin", Risk::Change, Outcome::Declined, 1);
            line(352, "Codex", "Looked at cleanup suggestions", Risk::Look, Outcome::Done, 1);
            line(371, "Codex", "Asked to close a connection of chrome.exe", Risk::Change, Outcome::Failed("Closing connections needs administrator rights.".into()), 1);
            line(395, "Codex", "Looked at the overview", Risk::Look, Outcome::Done, 1);
            v.grants = vec![Grant { client: "Claude Code".into(), program: Some("claude.exe".into()), tool: "move_to_recycle_bin", what: "Move to the Recycle Bin" }];
            v.running = 1;
            v.last_call = Some(now);
        });
        // GLASSBOX_MCP_DEMO=<words, comma-separated> picks the situation:
        //   quiet      no request, nothing running
        //   empty      nobody has connected yet
        //   many       three requests: one that costs work, one with a list of files, one that can't be undone
        //   files, permanent   only the second or the third of those
        //   off, starting, elsewhere, failed   the server's other states
        //   look, full, admin   the other access levels; admin = full access while running as administrator
        let kind = std::env::var("GLASSBOX_MCP_DEMO").unwrap_or_default().to_ascii_lowercase();
        let is = |w: &str| kind.split(',').any(|k| k.trim() == w);
        hub.edit(false, |s| {
            let v = Arc::make_mut(&mut s.view);
            v.admin = is("admin");
            v.access = if is("look") { Access::Look } else if is("full") || is("admin") { Access::Full } else { Access::Ask };
            for (word, status) in [("off", Status::Off), ("starting", Status::Starting), ("elsewhere", Status::Elsewhere), ("failed", Status::Failed("No free port was found on this PC.".into()))] {
                if is(word) {
                    (v.on, v.status) = (word != "off", status);
                }
            }
            if is("empty") {
                (v.clients, v.log, v.grants, v.running, v.last_call) = (Vec::new(), VecDeque::new(), Vec::new(), 0, None);
            }
        });
        let still = ["quiet", "empty", "off", "starting", "elsewhere", "failed", "look"].iter().any(|w| is(w));
        if still {
            hub.edit(false, |s| {
                let v = Arc::make_mut(&mut s.view);
                v.log.retain(|e| e.outcome != Outcome::Running);
                v.running = 0;
            });
            return hub;
        }
        if !is("files") && !is("permanent") {
            hub.demo_request("End node.exe", "PID 9832 \u{b7} 1.4 GB \u{b7} alex", &[], Cost::Care("Unsaved work in it is lost.".into()), "It has been using a whole CPU core for 20 minutes and nothing is connected to it.", true);
        }
        if is("many") || is("files") {
            let files = [r"C:\Users\alex\Videos\Captures\2026-11-02 match.mp4 (14.2 GB)", r"C:\Users\alex\Videos\Captures\2026-11-09 match.mp4 (11.8 GB)", r"C:\Users\alex\Downloads\ubuntu-24.04.iso (5.7 GB)"];
            hub.demo_request("Move 3 items to the Recycle Bin", "31.7 GB \u{b7} You can restore them from there", &files, Cost::Free, "These are the largest files you haven\u{2019}t opened since November.", true);
        }
        if is("many") || is("permanent") {
            hub.demo_request("Empty the Recycle Bin", "2,184 items \u{b7} 31.7 GB", &[], Cost::Permanent("What is in it can\u{2019}t be restored.".into()), "", false);
        }
        hub
    }

    fn demo_request(&self, title: &str, detail: &str, items: &[&str], cost: Cost, reason: &str, always: bool) {
        self.edit(false, |s| {
            let id = s.next;
            s.next += 1;
            let act: Act = Box::new(|| Ok(json!({"done": "Done"}).into()));
            s.asks.push(AskSlot { id, client: "Claude Code".into(), program: Some("claude.exe".into()), tool: "end_process", what: title.into(), at: Instant::now(), entry: 1001, state: AskState::Waiting(act) });
            Arc::make_mut(&mut s.view).requests.push(Request {
                id,
                client: "Claude Code".into(),
                program: Some("claude.exe".into()),
                title: title.into(),
                detail: detail.into(),
                items: items.iter().map(|i| i.to_string()).collect(),
                reason: (!reason.is_empty()).then(|| reason.to_owned()),
                cost,
                always,
                at: Instant::now(),
            });
        });
    }
}

#[cfg(test)]
mod tests;
