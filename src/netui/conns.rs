//! Network ▸ Connections: what this PC is talking to, by app.
//!
//! A virtualized table of every TCP/UDP endpoint (flat, or grouped per app), a detail panel for the selected
//! connection and a guarded "Close connection" action. Rows are rebuilt only when the collector publishes a new
//! table or a view setting changes; painting touches only the visible rows.
//!
//! Test hooks (read once): GLASSBOX_CONN_VIEW=apps, GLASSBOX_CONN_FILTER=active|listening|udp,
//! GLASSBOX_CONN_SEARCH=<text>, GLASSBOX_CONN_SELECT=<text> (selects the first row matching it).

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{
    pos2, vec2, Align2, Color32, CursorIcon, FontId, Galley, Id, Key, Painter, Pos2, Rect, Response, ScrollArea, Sense,
    Shape, Stroke, StrokeKind, Ui, UiBuilder,
};

use super::{widgets, Action, Cx};
use crate::glass::{self, rgba, text2, text3, white, Rgb, Tone, TEXT};
use crate::net::model::{Conn, ConnTable, Proto, Scope, TcpState};
use crate::net::ports;

const ROW_H: f32 = widgets::ROW_H;
const CONFIRM_SECS: f32 = 4.0;
const GREY: Rgb = (152, 152, 160);
const SEARCH_ID: &str = "conn-search";
/// Rows listed under "Same app" in the detail panel.
const SIBLINGS: usize = 6;

// ------------------------------------------------------------------ state

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
enum Filter {
    #[default]
    All,
    Active,
    Listening,
    Udp,
}

impl Filter {
    const ALL: [Filter; 4] = [Filter::All, Filter::Active, Filter::Listening, Filter::Udp];

    fn admits(self, c: &Conn) -> bool {
        match self {
            Filter::All => true,
            Filter::Active => c.proto == Proto::Tcp && c.state.is_some_and(is_active),
            Filter::Listening => c.proto == Proto::Tcp && c.state == Some(TcpState::Listen),
            Filter::Udp => c.proto == Proto::Udp,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
enum Mode {
    #[default]
    List,
    ByApp,
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
enum SortKey {
    #[default]
    App,
    Proto,
    Local,
    Remote,
    State,
}

/// Identity of a connection across refreshes.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct ConnKey {
    proto: Proto,
    local: SocketAddr,
    remote: Option<SocketAddr>,
    pid: u32,
}

impl ConnKey {
    fn of(c: &Conn) -> Self {
        Self {
            proto: c.proto,
            local: c.local,
            remote: c.remote,
            pid: c.pid,
        }
    }
}

/// Per-connection facts derived once per rebuild.
struct Info {
    ci: usize,
    key: ConnKey,
    name: String,
    name_lc: String,
    group: usize,
    /// Accepted by one of this PC's listening ports (vs. opened by this PC).
    inbound: bool,
    rank: u8,
    /// Remote sort key (only filled while sorting by Remote).
    rsort: (u8, String),
}

struct Group {
    name: String,
    key: String,
    /// PID whose icon represents the app.
    pid: u32,
    pids: usize,
    shown: usize,
    /// Shown rows that aren't leftovers (time wait): orders groups so live apps come first.
    live: usize,
    listening: usize,
    /// "1e100.net, cloudfront.net +3" or "Listening on 135, 445".
    peers: String,
    collapsed: bool,
}

#[derive(Clone, Copy)]
enum Item {
    Group(usize),
    Conn(usize),
}

#[derive(Default)]
struct Built {
    /// Held so every collector update is a new allocation, never this one reused (pointer change = new data).
    data: Option<Arc<ConnTable>>,
    procs_len: usize,
    infos: Vec<Info>,
    groups: Vec<Group>,
    items: Vec<Item>,
    total: usize,
    apps: usize,
    shown: usize,
    shown_apps: usize,
}

/// The selected connection as last seen, so the detail panel survives the connection closing and slides out intact.
#[derive(Clone)]
struct Shown {
    conn: Conn,
    name: String,
    inbound: bool,
    gone: bool,
}

pub struct ConnsUi {
    search: String,
    /// Compact toolbar: the search capsule is expanded.
    search_open: bool,
    /// The search field had focus at the end of the previous frame (Esc clears focus before pages run).
    search_focus: bool,
    filter: Filter,
    mode: Mode,
    sort: SortKey,
    desc: bool,
    collapsed: HashSet<String>,
    selected: Option<ConnKey>,
    shown: Option<Shown>,
    confirm: Option<(ConnKey, Instant)>,
    scroll_to: Option<usize>,
    /// Scroll the selection into view on the next paint.
    reveal: bool,
    scroll_state: (f32, f32),
    /// Selected row and its index at the last paint, to hold it still when a refresh moves it.
    anchor: Option<(ConnKey, usize)>,
    /// The last rebuild came from new data rather than a view change.
    refreshed: bool,
    detail_w: f32,
    dirty: bool,
    pass: Option<u64>,
    built: Built,
    pending_select: Option<String>,
}

impl ConnsUi {
    pub fn find(&mut self, text: &str) {
        self.search = text.to_owned();
        self.dirty = true;
    }

    pub fn search_text(&self) -> &str {
        self.search.trim()
    }
}

impl Default for ConnsUi {
    fn default() -> Self {
        let env = |k: &str| std::env::var(k).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
        let filter = match env("GLASSBOX_CONN_FILTER").map(|v| v.to_lowercase()).as_deref() {
            Some("active") => Filter::Active,
            Some("listening") => Filter::Listening,
            Some("udp") => Filter::Udp,
            _ => Filter::All,
        };
        let mode = if env("GLASSBOX_CONN_VIEW").is_some_and(|v| v.eq_ignore_ascii_case("apps")) { Mode::ByApp } else { Mode::List };
        Self {
            search: env("GLASSBOX_CONN_SEARCH").unwrap_or_default(),
            search_open: false,
            search_focus: false,
            filter,
            mode,
            sort: SortKey::App,
            desc: false,
            collapsed: HashSet::new(),
            selected: None,
            shown: None,
            confirm: None,
            scroll_to: None,
            reveal: false,
            scroll_state: (0.0, 0.0),
            anchor: None,
            refreshed: false,
            detail_w: widgets::DETAIL_W,
            dirty: true,
            pass: None,
            built: Built::default(),
            pending_select: env("GLASSBOX_CONN_SELECT"),
        }
    }
}

// ------------------------------------------------------------------ classification

pub(crate) fn is_active(s: TcpState) -> bool {
    use TcpState::*;
    matches!(s, SynSent | SynReceived | Established | FinWait1 | FinWait2 | CloseWait | Closing | LastAck)
}

/// Sort order for the State column: live traffic first, leftovers last.
fn rank(c: &Conn) -> u8 {
    use TcpState::*;
    match c.state {
        None => 6,
        Some(Established) => 0,
        Some(SynSent | SynReceived) => 1,
        Some(CloseWait | FinWait1 | FinWait2 | Closing | LastAck) => 2,
        Some(Listen) => 5,
        Some(TimeWait) => 7,
        Some(_) => 8,
    }
}

/// (label, color, lit) for the state column.
fn state_look(c: &Conn) -> (&'static str, Rgb, bool) {
    use TcpState::*;
    match c.state {
        None => ("Open", glass::TEAL, true),
        Some(s @ Established) => (s.label(), glass::GREEN, true),
        Some(s @ Listen) => (s.label(), glass::BLUE, true),
        Some(s @ (SynSent | SynReceived | CloseWait | FinWait1 | FinWait2 | Closing | LastAck)) => (s.label(), glass::ORANGE, true),
        Some(s) => (s.label(), GREY, false),
    }
}

fn scope_tint(s: Scope) -> Rgb {
    match s {
        Scope::Internet => glass::BLUE,
        Scope::Lan => glass::TEAL,
        Scope::Loopback | Scope::Any => GREY,
    }
}

/// Scope of a remote address, trusting the collector unless it had no remote to judge.
pub(crate) fn remote_scope(c: &Conn) -> Scope {
    match (c.scope, c.remote) {
        (Scope::Any, Some(r)) => classify(r.ip()),
        (s, _) => s,
    }
}

fn classify(ip: IpAddr) -> Scope {
    match ip {
        IpAddr::V4(v) if v.is_loopback() => Scope::Loopback,
        IpAddr::V4(v) if v.is_private() || v.is_link_local() => Scope::Lan,
        IpAddr::V6(v) if v.is_loopback() => Scope::Loopback,
        IpAddr::V6(v) if (v.segments()[0] & 0xffc0) == 0xfe80 || (v.segments()[0] & 0xfe00) == 0xfc00 => Scope::Lan,
        IpAddr::V6(v) => match v.to_ipv4_mapped() {
            Some(m) => classify(IpAddr::V4(m)),
            None => Scope::Internet,
        },
        _ => Scope::Internet,
    }
}

/// Who can reach an endpoint that has no remote end (listening TCP, UDP): (short label, detail-panel value).
pub(crate) fn reach(local: SocketAddr) -> (String, String) {
    let ip = local.ip();
    if ip.is_unspecified() {
        ("Any address".into(), "Any network".into())
    } else if ip.is_loopback() {
        ("This PC only".into(), "This PC only".into())
    } else {
        (format!("{ip} only"), format!("Only via {ip}"))
    }
}

/// "any address" / "this PC only" / "192.168.1.28", for "Listening on …".
fn reach_phrase(local: SocketAddr) -> String {
    let ip = local.ip();
    if ip.is_unspecified() {
        "any address".into()
    } else if ip.is_loopback() {
        "this PC only".into()
    } else {
        ip.to_string()
    }
}

fn service(port: u16) -> Option<&'static str> {
    ports::name(port).filter(|s| !s.is_empty())
}

/// "lga25s71-in-f14.1e100.net" -> "1e100.net"; "bbc.co.uk" stays; IPs and single-label names are returned whole.
pub(crate) fn site_of(host: &str) -> &str {
    let h = host.trim_end_matches('.');
    if h.parse::<IpAddr>().is_ok() {
        return h;
    }
    let dots: Vec<usize> = h.match_indices('.').map(|(i, _)| i).collect();
    let n = dots.len();
    if n < 2 {
        return h;
    }
    let tld = &h[dots[n - 1] + 1..];
    let sld = &h[dots[n - 2] + 1..dots[n - 1]];
    let three = tld.len() == 2 && matches!(sld, "co" | "com" | "net" | "org" | "ac" | "gov" | "edu" | "ne" | "or" | "go");
    match (three, n) {
        (true, 2) => h,
        (true, _) => &h[dots[n - 3] + 1..],
        (false, _) => &h[dots[n - 2] + 1..],
    }
}

/// ("192.168.1.28", ":52344") / ("[::]", ":135").
fn split_addr(a: SocketAddr) -> (String, String) {
    let port = format!(":{}", a.port());
    match a {
        SocketAddr::V4(v) => (v.ip().to_string(), port),
        SocketAddr::V6(v) if v.scope_id() != 0 => (format!("[{}%{}]", v.ip(), v.scope_id()), port),
        SocketAddr::V6(v) => (format!("[{}]", v.ip()), port),
    }
}

fn haystack(inf: &Info, c: &Conn) -> String {
    let mut h = format!(
        "{} {} {} {} {}",
        inf.name_lc,
        c.pid,
        c.proto.label(),
        c.local,
        c.remote.map(|r| r.to_string()).unwrap_or_default()
    );
    if let Some(host) = &c.remote_host {
        h.push(' ');
        h.push_str(host);
    }
    for port in [Some(c.local.port()), c.remote.map(|r| r.port())].into_iter().flatten() {
        if let Some(s) = service(port) {
            h.push(' ');
            h.push_str(s);
        }
    }
    h.push(' ');
    h.push_str(state_look(c).0);
    h.to_lowercase()
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{} {}", thousands(n), if n == 1 { one } else { many })
}

fn thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

// ------------------------------------------------------------------ rebuild

fn cmp_infos(a: &Info, b: &Info, conns: &[Conn], key: SortKey, desc: bool) -> Ordering {
    let (ca, cb) = (&conns[a.ci], &conns[b.ci]);
    let proto = |c: &Conn| ((c.proto == Proto::Udp) as u8, c.local.is_ipv6() as u8);
    let o = match key {
        SortKey::App => a.name_lc.cmp(&b.name_lc),
        SortKey::Proto => proto(ca).cmp(&proto(cb)),
        SortKey::Local => (ca.local.port(), ca.local.ip()).cmp(&(cb.local.port(), cb.local.ip())),
        SortKey::Remote => a.rsort.cmp(&b.rsort).then_with(|| ca.remote.cmp(&cb.remote)),
        SortKey::State => a.rank.cmp(&b.rank),
    };
    let o = if desc { o.reverse() } else { o };
    o.then_with(|| a.name_lc.cmp(&b.name_lc))
        .then_with(|| a.rank.cmp(&b.rank))
        .then_with(|| ca.pid.cmp(&cb.pid))
        .then_with(|| ca.remote.cmp(&cb.remote))
        .then_with(|| ca.local.cmp(&cb.local))
        .then_with(|| proto(ca).cmp(&proto(cb)))
}

/// Rebuild rows when the data, the process list or a view setting changed. Returns true if it rebuilt.
fn ensure_built(st: &mut ConnsUi, cx: &Cx) -> bool {
    let data = &cx.view.conns;
    let same = st.built.data.as_ref().is_some_and(|d| Arc::ptr_eq(d, data)) && st.built.procs_len == cx.procs.len();
    if same && !st.dirty {
        return false;
    }
    st.refreshed |= !st.dirty;
    st.dirty = false;
    rebuild(st, cx);
    true
}

fn rebuild(st: &mut ConnsUi, cx: &Cx) {
    let data = cx.view.conns.clone();
    let conns = &data.conns;
    let listen: HashSet<(bool, u16)> = conns
        .iter()
        .filter(|c| c.proto == Proto::Tcp && c.state == Some(TcpState::Listen))
        .map(|c| (c.local.is_ipv6(), c.local.port()))
        .collect();

    let mut group_of: HashMap<String, usize> = HashMap::new();
    let mut groups: Vec<Group> = Vec::new();
    let mut group_pids: Vec<HashSet<u32>> = Vec::new();
    let mut names: HashMap<u32, (String, String)> = HashMap::new();
    let mut infos = Vec::with_capacity(conns.len());
    for (ci, c) in conns.iter().enumerate() {
        let (name, name_lc) = names
            .entry(c.pid)
            .or_insert_with(|| {
                let n = cx.proc_name(c.pid).to_owned();
                let lc = n.to_lowercase();
                (n, lc)
            })
            .clone();
        let group = match group_of.get(&name_lc) {
            Some(&g) => g,
            None => {
                let g = groups.len();
                groups.push(Group {
                    name: name.clone(),
                    key: name_lc.clone(),
                    pid: c.pid,
                    pids: 0,
                    shown: 0,
                    live: 0,
                    listening: 0,
                    peers: String::new(),
                    collapsed: false,
                });
                group_pids.push(HashSet::new());
                group_of.insert(name_lc.clone(), g);
                g
            }
        };
        if group_pids[group].insert(c.pid) {
            // Prefer a PID that has a real icon to represent the app.
            let has_icon = |pid: u32| cx.procs.get(&pid).is_some_and(|p| p.icon.is_some());
            if !has_icon(groups[group].pid) && has_icon(c.pid) {
                groups[group].pid = c.pid;
            }
        }
        let inbound = c.proto == Proto::Tcp
            && c.remote.is_some()
            && c.state != Some(TcpState::Listen)
            && listen.contains(&(c.local.is_ipv6(), c.local.port()));
        let rsort = if st.sort == SortKey::Remote {
            match (&c.remote_host, c.remote) {
                (_, None) => (2, String::new()),
                (Some(h), _) => (0, h.to_lowercase()),
                (None, Some(_)) => (1, String::new()),
            }
        } else {
            (0, String::new())
        };
        infos.push(Info {
            ci,
            key: ConnKey::of(c),
            name,
            name_lc,
            group,
            inbound,
            rank: rank(c),
            rsort,
        });
    }
    for (g, pids) in groups.iter_mut().zip(&group_pids) {
        g.pids = pids.len();
    }

    let terms: Vec<String> = st.search.split_whitespace().map(str::to_lowercase).collect();
    let mut idx: Vec<usize> = (0..infos.len())
        .filter(|&i| {
            let (inf, c) = (&infos[i], &conns[infos[i].ci]);
            st.filter.admits(c) && (terms.is_empty() || {
                let hay = haystack(inf, c);
                terms.iter().all(|t| hay.contains(t.as_str()))
            })
        })
        .collect();
    idx.sort_by(|&a, &b| cmp_infos(&infos[a], &infos[b], conns, st.sort, st.desc));

    for &i in &idx {
        let g = &mut groups[infos[i].group];
        g.shown += 1;
        if infos[i].rank < 7 {
            g.live += 1;
        }
        if conns[infos[i].ci].state == Some(TcpState::Listen) {
            g.listening += 1;
        }
    }
    let shown_apps = groups.iter().filter(|g| g.shown > 0).count();

    let mut items = Vec::with_capacity(idx.len() + shown_apps);
    match st.mode {
        Mode::List => items.extend(idx.iter().map(|&i| Item::Conn(i))),
        Mode::ByApp => {
            let mut buckets: Vec<Vec<usize>> = vec![Vec::new(); groups.len()];
            for &i in &idx {
                buckets[infos[i].group].push(i);
            }
            for (g, rows) in groups.iter_mut().zip(&buckets) {
                g.peers = peers_summary(rows, &infos, conns);
            }
            let mut order: Vec<usize> = (0..groups.len()).filter(|&g| groups[g].shown > 0).collect();
            order.sort_by(|&a, &b| {
                let (ga, gb) = (&groups[a], &groups[b]);
                (gb.live, gb.shown).cmp(&(ga.live, ga.shown)).then_with(|| ga.key.cmp(&gb.key))
            });
            let searching = !terms.is_empty();
            for g in order {
                let collapsed = !searching && st.collapsed.contains(&groups[g].key);
                groups[g].collapsed = collapsed;
                items.push(Item::Group(g));
                if !collapsed {
                    items.extend(buckets[g].iter().map(|&i| Item::Conn(i)));
                }
            }
        }
    }

    st.built = Built {
        procs_len: cx.procs.len(),
        total: conns.len(),
        apps: groups.len(),
        shown: idx.len(),
        shown_apps,
        infos,
        groups,
        items,
        data: Some(data),
    };
}

/// What an app talks to: its busiest remote sites, else the ports it listens on.
fn peers_summary(rows: &[usize], infos: &[Info], conns: &[Conn]) -> String {
    let mut sites: HashMap<&str, usize> = HashMap::new();
    let mut ips: Vec<String> = Vec::new();
    let mut listening: Vec<u16> = Vec::new();
    let mut udp: Vec<u16> = Vec::new();
    let mut local_only = false;
    for &i in rows {
        let c = &conns[infos[i].ci];
        match c.remote {
            Some(r) if remote_scope(c) == Scope::Loopback || r.ip().is_unspecified() => local_only = true,
            Some(r) => match &c.remote_host {
                Some(h) => *sites.entry(site_of(h)).or_default() += 1,
                None => ips.push(r.ip().to_string()),
            },
            None if c.proto == Proto::Udp => udp.push(c.local.port()),
            None => listening.push(c.local.port()),
        }
    }
    let mut ranked: Vec<(String, usize)> = sites.into_iter().map(|(s, n)| (s.to_owned(), n)).collect();
    let mut ip_counts: HashMap<String, usize> = HashMap::new();
    for ip in ips {
        *ip_counts.entry(ip).or_default() += 1;
    }
    ranked.extend(ip_counts);
    if !ranked.is_empty() {
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let head: Vec<&str> = ranked.iter().take(2).map(|(s, _)| s.as_str()).collect();
        let more = ranked.len().saturating_sub(2);
        return if more > 0 { format!("{} +{more}", head.join(", ")) } else { head.join(", ") };
    }
    let list = |mut v: Vec<u16>, what: &str| {
        v.sort_unstable();
        v.dedup();
        let head: Vec<String> = v.iter().take(3).map(u16::to_string).collect();
        let more = v.len().saturating_sub(3);
        format!("{what} {}{}", head.join(", "), if more > 0 { format!(" +{more}") } else { String::new() })
    };
    if !listening.is_empty() {
        list(listening, "Listening on")
    } else if !udp.is_empty() {
        list(udp, "UDP")
    } else if local_only {
        "This PC only".into()
    } else {
        String::new()
    }
}

// ------------------------------------------------------------------ per-frame bookkeeping

/// Runs once per frame from whichever of toolbar/body comes first.
fn begin_frame(ui: &Ui, st: &mut ConnsUi, cx: &mut Cx) {
    let nr = ui.ctx().cumulative_pass_nr();
    if st.pass == Some(nr) {
        return;
    }
    st.pass = Some(nr);
    ensure_built(st, cx);
    apply_pending_select(st, cx);
    handle_keys(ui, st);
    ensure_built(st, cx);
    sync_shown(st);
}

fn apply_pending_select(st: &mut ConnsUi, cx: &Cx) {
    let Some(q) = st.pending_select.clone() else {
        return;
    };
    let Some(data) = st.built.data.clone() else {
        return;
    };
    if data.conns.is_empty() || cx.procs.is_empty() {
        return;
    }
    let q = q.to_lowercase();
    let hit = st.built.items.iter().find_map(|it| match *it {
        Item::Conn(i) if haystack(&st.built.infos[i], &data.conns[st.built.infos[i].ci]).contains(&q) => Some(st.built.infos[i].key),
        _ => None,
    });
    st.pending_select = None;
    if let Some(k) = hit {
        select(st, Some(k));
        st.reveal = true;
    }
}

fn select(st: &mut ConnsUi, key: Option<ConnKey>) {
    if st.selected != key {
        st.confirm = None;
    }
    st.selected = key;
    sync_shown(st);
}

/// Keep the detail snapshot in step with the selected connection (or mark it closed).
fn sync_shown(st: &mut ConnsUi) {
    let Some(sel) = st.selected else {
        return;
    };
    let Some(data) = st.built.data.as_ref() else {
        return;
    };
    match st.built.infos.iter().find(|i| i.key == sel) {
        Some(inf) => {
            let c = &data.conns[inf.ci];
            let fresh = st.shown.as_ref().is_some_and(|s| {
                !s.gone
                    && ConnKey::of(&s.conn) == sel
                    && s.conn.state == c.state
                    && s.conn.remote_host == c.remote_host
                    && s.conn.scope == c.scope
                    && s.name == inf.name
            });
            if !fresh {
                st.shown = Some(Shown {
                    conn: c.clone(),
                    name: inf.name.clone(),
                    inbound: inf.inbound,
                    gone: false,
                });
            }
        }
        None => match &mut st.shown {
            Some(s) if ConnKey::of(&s.conn) == sel => s.gone = true,
            _ => st.shown = None,
        },
    }
}

fn conn_item_index(b: &Built, key: ConnKey) -> Option<usize> {
    b.items.iter().position(|it| matches!(*it, Item::Conn(i) if b.infos[i].key == key))
}

fn handle_keys(ui: &Ui, st: &mut ConnsUi) {
    let ctx = ui.ctx().clone();
    let sid = Id::new(SEARCH_ID);
    let (find, esc, up, down, home, end) = ctx.input(|i| {
        (
            i.modifiers.command && i.key_pressed(Key::F),
            i.key_pressed(Key::Escape),
            i.key_pressed(Key::ArrowUp),
            i.key_pressed(Key::ArrowDown),
            i.key_pressed(Key::Home),
            i.key_pressed(Key::End),
        )
    });
    if find {
        st.search_open = true;
        ctx.memory_mut(|m| m.request_focus(sid));
    }
    let in_search = st.search_focus || ctx.memory(|m| m.has_focus(sid));
    // Another text field owns the keyboard.
    if ctx.wants_keyboard_input() && !in_search {
        return;
    }
    if esc {
        if st.search_focus {
            if !st.search.is_empty() {
                st.search.clear();
                st.dirty = true;
            }
            st.search_open = false;
            ctx.memory_mut(|m| m.surrender_focus(sid));
        } else if st.confirm.is_some() {
            st.confirm = None;
        } else if st.selected.is_some() {
            select(st, None);
        } else if !st.search.is_empty() {
            st.search.clear();
            st.search_open = false;
            st.dirty = true;
        }
        return;
    }
    let jump = !in_search && (home || end);
    if !(up || down || jump) {
        return;
    }
    let b = &st.built;
    let conn_pos: Vec<usize> = b.items.iter().enumerate().filter(|(_, it)| matches!(it, Item::Conn(_))).map(|(i, _)| i).collect();
    let (Some(&first), Some(&last)) = (conn_pos.first(), conn_pos.last()) else {
        return;
    };
    let cur = st.selected.and_then(|k| conn_item_index(b, k));
    let next = if jump {
        if home { first } else { last }
    } else {
        match cur {
            None if up => last,
            None => first,
            Some(c) if up => conn_pos.iter().rev().copied().find(|&p| p < c).unwrap_or(c),
            Some(c) => conn_pos.iter().copied().find(|&p| p > c).unwrap_or(c),
        }
    };
    if let Item::Conn(i) = b.items[next] {
        let key = b.infos[i].key;
        select(st, Some(key));
        st.scroll_to = Some(next);
    }
}

// ------------------------------------------------------------------ toolbar

pub fn toolbar(ui: &mut Ui, rect: Rect, st: &mut ConnsUi, cx: &mut Cx) {
    begin_frame(ui, st, cx);
    if rect.width() < 60.0 {
        return;
    }
    let p = ui.painter().clone();
    let sid = Id::new(SEARCH_ID);
    let gap = 12.0;
    let w = rect.width();
    let h = rect.height();
    let focused = ui.ctx().memory(|m| m.has_focus(sid));

    // Widest layout that fits: (filter segment, short labels, view segment, view as icons, min search width).
    let tiers = [(68.0, false, 64.0, false, 200.0), (56.0, true, 64.0, false, 160.0), (56.0, true, 36.0, true, 150.0)];
    let tier = tiers.into_iter().find(|t| w + 0.5 >= t.4 + gap + 4.0 * t.0 + gap + 2.0 * t.2);
    let compact = tier.is_none();
    let (fseg, short, vseg, icons, smin) = tier.unwrap_or((((w - h - 2.0 * gap - 72.0) / 4.0).clamp(40.0, 56.0), true, 36.0, true, 0.0));
    let (filter_w, view_w) = (4.0 * fseg, 2.0 * vseg);
    let seg_h = h - 6.0;

    let (count_full, count_short) = count_labels(st);
    let mut count: Option<String> = None;
    let mut x;
    let mut show_filter = true;
    if compact {
        let open = st.search_open || focused || !st.search.is_empty();
        if open {
            let sr = Rect::from_min_size(rect.min, vec2((w - gap - view_w).max(80.0), h));
            if widgets::search_field(ui, sid, sr, &mut st.search, "Search") {
                st.dirty = true;
            }
            show_filter = false;
            x = rect.right() - view_w - gap;
        } else {
            let br = Rect::from_min_size(rect.min, vec2(h, h));
            let resp = ui.interact(br, Id::new("conn-search-btn"), Sense::click());
            glass::capsule(&p, br, if resp.hovered() { 0.5 } else { 0.0 }, None);
            glass::magnifier(&p, br.center(), if resp.hovered() { TEXT } else { text2() });
            if resp.hovered() {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            }
            if resp.clicked() {
                st.search_open = true;
                ui.ctx().memory_mut(|m| m.request_focus(sid));
            }
            x = br.right() + gap;
        }
    } else {
        let avail = w - filter_w - view_w - 2.0 * gap;
        let cw = |s: &str| p.layout_no_wrap(s.to_owned(), glass::font(12.5), text2()).size().x;
        let mut sw = avail.min(300.0);
        for label in [&count_full, &count_short].into_iter().filter(|l| !l.is_empty()) {
            let fit = (avail - cw(label) - 24.0).min(300.0);
            if fit >= smin.max(210.0) {
                sw = fit;
                count = Some(label.clone());
                break;
            }
        }
        let sr = Rect::from_min_size(rect.min, vec2(sw, h));
        let hint = if sw >= 230.0 { "Search app, address or port" } else { "Search" };
        if widgets::search_field(ui, sid, sr, &mut st.search, hint) {
            st.dirty = true;
        }
        x = sr.right() + gap;
    }

    if show_filter {
        let fr = Rect::from_min_size(pos2(x, rect.top() + 3.0), vec2(filter_w, seg_h));
        let labels: [&str; 4] = if short { ["All", "Active", "Listen", "UDP"] } else { ["All", "Active", "Listening", "UDP"] };
        let mut fi = Filter::ALL.iter().position(|f| *f == st.filter).unwrap_or(0);
        if glass::segmented(ui, Id::new("conn-filter"), fr, &labels, &mut fi) {
            st.filter = Filter::ALL[fi];
            st.dirty = true;
            st.reveal = true;
        }
        x = fr.right() + gap;
    }

    let vr = Rect::from_min_size(pos2(x, rect.top() + 3.0), vec2(view_w, seg_h));
    let mut vi = if st.mode == Mode::List { 0 } else { 1 };
    let labels: [&str; 2] = if icons { ["", ""] } else { ["List", "By app"] };
    if glass::segmented(ui, Id::new("conn-mode"), vr, &labels, &mut vi) {
        st.mode = if vi == 0 { Mode::List } else { Mode::ByApp };
        st.dirty = true;
        st.reveal = true;
    }
    if icons {
        let half = vr.width() / 2.0;
        let c0 = pos2(vr.left() + half / 2.0, vr.center().y);
        let c1 = pos2(vr.left() + half * 1.5, vr.center().y);
        glyph_list(&p, c0, if vi == 0 { TEXT } else { text2() });
        glyph_groups(&p, c1, if vi == 1 { TEXT } else { text2() });
    }

    if let Some(label) = count {
        let err = st.built.data.as_ref().and_then(|d| d.error.as_ref()).is_some();
        let (label, col) = if err { ("Couldn't refresh".to_owned(), rgba(glass::ORANGE, 230)) } else { (label, text2()) };
        p.text(pos2(rect.right(), rect.center().y), Align2::RIGHT_CENTER, label, glass::font(12.5), col);
    }

    let now = ui.ctx().memory(|m| m.has_focus(sid));
    if st.search_focus && !now && st.search.is_empty() {
        st.search_open = false;
    }
    st.search_focus = now;
}

fn count_labels(st: &ConnsUi) -> (String, String) {
    let b = &st.built;
    if b.data.is_none() {
        return (String::new(), String::new());
    }
    if st.filter == Filter::All && st.search.trim().is_empty() {
        (format!("{} · {}", plural(b.total, "connection", "connections"), plural(b.apps, "app", "apps")), plural(b.total, "connection", "connections"))
    } else {
        (
            format!("{} of {} · {}", thousands(b.shown), thousands(b.total), plural(b.shown_apps, "app", "apps")),
            format!("{} of {}", thousands(b.shown), thousands(b.total)),
        )
    }
}

// ------------------------------------------------------------------ body

pub fn body(ui: &mut Ui, rect: Rect, st: &mut ConnsUi, cx: &mut Cx) {
    begin_frame(ui, st, cx);
    let open = st.selected.is_some() && st.shown.is_some();
    let target = if open { widgets::DETAIL_W.min(rect.width() * 0.45) } else { 0.0 };
    if open {
        st.detail_w = target;
    }
    let dw = ui.ctx().animate_value_with_time(Id::new("conn-detail-w"), target, 0.2);
    if dw <= 0.5 && st.selected.is_none() {
        st.shown = None;
    }
    let gap = 12.0 * (dw / widgets::DETAIL_W).min(1.0);
    let table_rect = Rect::from_min_max(rect.min, pos2(rect.right() - dw - gap, rect.bottom()));
    widgets::panel(ui.painter(), table_rect);
    table(ui, table_rect, st, cx);
    if dw > 1.0 && st.shown.is_some() {
        let visible = Rect::from_min_max(pos2(rect.right() - dw, rect.top()), rect.max);
        widgets::panel(ui.painter(), visible);
        // Laid out at the open width and clipped, so it slides rather than squeezes.
        let full = Rect::from_min_size(visible.min, vec2(st.detail_w.max(dw), rect.height()));
        ui.scope_builder(UiBuilder::new().max_rect(full), |ui| {
            ui.set_clip_rect(visible.intersect(ui.clip_rect()));
            detail(ui, full, st, cx);
        });
    }
    // A click after the rows were built (group toggle, "Show all") needs one more frame to show.
    if st.dirty {
        ui.ctx().request_repaint();
    }
}

/// Column spans (x0, x1). Local, then Protocol, drop out as the table narrows; the state label shrinks to a dot.
struct Cols {
    app: (f32, f32),
    proto: Option<(f32, f32)>,
    local: Option<(f32, f32)>,
    remote: (f32, f32),
    state: (f32, f32),
    dot_state: bool,
}

impl Cols {
    /// `grouped`: By-app view, where app names live in the group headers and the first column only holds the tree.
    fn new(r: Rect, grouped: bool) -> Self {
        let w = r.width();
        let right = r.right() - 18.0;
        let dot_state = w < 520.0;
        let state = (right - if dot_state { 12.0 } else { 100.0 }, right);
        let app_w = if grouped {
            if w >= 520.0 { 112.0 } else { 96.0 }
        } else if w >= 900.0 {
            (w * 0.25).clamp(220.0, 360.0)
        } else if w >= 520.0 {
            (w * 0.28).clamp(170.0, 240.0)
        } else {
            (w * 0.38).clamp(120.0, 170.0)
        };
        let mut x = r.left() + 12.0;
        let app = (x, x + app_w);
        x += app_w + 14.0;
        let proto = (w >= 600.0).then(|| {
            let c = (x, x + 48.0);
            x += 48.0 + 14.0;
            c
        });
        let local = (w >= 900.0 || (grouped && w >= 720.0)).then(|| {
            let lw = (w * 0.16).clamp(150.0, 250.0);
            let c = (x, x + lw);
            x += lw + 16.0;
            c
        });
        Cols {
            app,
            proto,
            local,
            remote: (x, state.0 - 16.0),
            state,
            dot_state,
        }
    }
}

fn table(ui: &mut Ui, rect: Rect, st: &mut ConnsUi, cx: &mut Cx) {
    let p = ui.painter().clone();
    let t = &cx.view.conns;
    let Some(data) = st.built.data.clone().filter(|_| t.updated.is_some()) else {
        widgets::empty_state(&p, rect, "Reading connections\u{2026}", None);
        return;
    };
    if data.conns.is_empty() {
        match &data.error {
            Some(e) => widgets::empty_state(&p, rect, "Couldn't read connections", Some(e)),
            None => widgets::empty_state(&p, rect, "No connections", Some("Nothing on this PC is using the network right now.")),
        }
        return;
    }

    let cols = Cols::new(rect, st.mode == Mode::ByApp);
    let header = Rect::from_min_size(rect.min + vec2(0.0, 6.0), vec2(rect.width(), 28.0));
    let mut specs: Vec<(SortKey, &str, (f32, f32))> = vec![(SortKey::App, "App", cols.app)];
    if let Some(c) = cols.proto {
        specs.push((SortKey::Proto, "Protocol", c));
    }
    if let Some(c) = cols.local {
        specs.push((SortKey::Local, "Local", c));
    }
    specs.push((SortKey::Remote, "Remote", cols.remote));
    if !cols.dot_state {
        specs.push((SortKey::State, "State", cols.state));
    }
    for (key, label, (x0, x1)) in specs {
        let r = Rect::from_min_max(pos2(x0, header.top()), pos2(x1, header.bottom()));
        let active = st.sort == key;
        if widgets::header_cell(ui, Id::new(("conn-hdr", label)), r, label, false, active, st.desc) {
            if active {
                st.desc = !st.desc;
            } else {
                st.sort = key;
                st.desc = false;
            }
            st.dirty = true;
            st.reveal = true;
        }
    }
    widgets::hline(&p, rect.left() + 12.0, rect.right() - 12.0, header.bottom() + 3.0);
    if ensure_built(st, cx) {
        sync_shown(st);
    }
    let body = Rect::from_min_max(pos2(rect.left(), header.bottom() + 6.0), pos2(rect.right(), rect.bottom() - 6.0));

    if st.built.items.is_empty() {
        let q = st.search.trim();
        let (title, detail) = if !q.is_empty() {
            (format!("No connections match \u{201c}{q}\u{201d}"), Some("Try an app name, an address, a port or a service like https."))
        } else {
            match st.filter {
                Filter::Active => ("No active connections".to_owned(), Some("Nothing is exchanging data right now.")),
                Filter::Listening => ("Nothing is listening".to_owned(), Some("No app on this PC is accepting TCP connections.")),
                Filter::Udp => ("No UDP endpoints".to_owned(), None),
                Filter::All => ("No connections".to_owned(), None),
            }
        };
        widgets::empty_state(&p, body, &title, detail);
        return;
    }

    let sel_index = st.selected.and_then(|k| conn_item_index(&st.built, k));
    let spring_id = Id::new("conn-sel-spring");
    let mut area = ScrollArea::vertical().id_salt(("conn-rows", st.mode as u8)).auto_shrink([false, false]);
    // New data moved the selected row (rows came or went above it): scroll by the same amount so it stays put.
    let refreshed = std::mem::take(&mut st.refreshed);
    if let (true, Some(si), Some((k, prev))) = (refreshed, sel_index, st.anchor) {
        if st.selected == Some(k) && si != prev && st.scroll_to.is_none() && !st.reveal {
            let offset = st.scroll_state.0 + (si as f32 - prev as f32) * ROW_H;
            area = area.vertical_scroll_offset(offset.max(0.0));
            glass::forget_spring(ui.ctx(), spring_id);
        }
    }
    st.anchor = st.selected.zip(sel_index);
    if std::mem::take(&mut st.reveal) {
        st.scroll_to = st.scroll_to.or(sel_index);
    }
    if let Some(target) = st.scroll_to.take() {
        let (offset, view_h) = st.scroll_state;
        let top = target as f32 * ROW_H;
        if top < offset {
            area = area.vertical_scroll_offset(top);
        } else if view_h > ROW_H && top + ROW_H > offset + view_h {
            area = area.vertical_scroll_offset(top + ROW_H - view_h);
        }
    }
    if sel_index.is_none() {
        glass::forget_spring(ui.ctx(), spring_id);
    }

    let mut clicked: Option<ConnKey> = None;
    let mut toggled: Option<String> = None;
    let grouped = st.mode == Mode::ByApp;
    let built = &st.built;
    let cxr: &Cx = cx;
    let n = built.items.len();
    let out = ui
        .scope_builder(UiBuilder::new().max_rect(body), |ui| {
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            area.show_rows(ui, ROW_H, n, |ui, range| {
                let content_top = ui.cursor().top() - range.start as f32 * ROW_H;
                let full_w = ui.available_width();
                let left = ui.max_rect().left();
                if let Some(si) = sel_index {
                    let (y, vel) = glass::spring(ui.ctx(), spring_id, si as f32);
                    let stretch = (vel.abs() * 0.9).min(10.0);
                    widgets::selection_pill(ui.painter(), left, full_w, content_top + y * ROW_H, ROW_H, stretch);
                }
                for i in range {
                    let (r, resp) = ui.allocate_exact_size(vec2(full_w, ROW_H), Sense::click());
                    match built.items[i] {
                        Item::Group(g) => {
                            let grp = &built.groups[g];
                            paint_group(ui, r, &resp, &cols, grp, cxr);
                            if resp.clicked() {
                                toggled = Some(grp.key.clone());
                            }
                        }
                        Item::Conn(ii) => {
                            let inf = &built.infos[ii];
                            let c = &data.conns[inf.ci];
                            let tree = grouped.then(|| {
                                let last = !matches!(built.items.get(i + 1), Some(Item::Conn(_)));
                                (built.groups[inf.group].pids > 1, last)
                            });
                            paint_conn(ui, r, &resp, &cols, inf, c, cxr, tree, Some(i) == sel_index);
                            if resp.clicked() {
                                clicked = Some(inf.key);
                            }
                        }
                    }
                }
            })
        })
        .inner;
    st.scroll_state = (out.state.offset.y, out.inner_rect.height());
    if let Some(k) = clicked {
        select(st, Some(k));
    }
    if let Some(g) = toggled {
        if !st.collapsed.remove(&g) {
            st.collapsed.insert(g);
        }
        st.dirty = true;
    }
}

fn paint_group(ui: &Ui, r: Rect, resp: &Response, cols: &Cols, g: &Group, cx: &Cx) {
    let p = ui.painter();
    glass::material(
        p,
        r.shrink2(vec2(4.0, 3.0)),
        11.0,
        &glass::Mat {
            fill: (9, 4),
            band: 4.0,
            band_strength: 0.45,
            rim: 0.3,
            shadow: None,
            spot: 0,
            ..Default::default()
        },
    );
    let hot = resp.hovered();
    if hot {
        widgets::row_hover(p, r);
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let cy = r.center().y;
    let x0 = cols.app.0;
    glass::chevron(p, pos2(x0 + 5.0, cy), 3.6, !g.collapsed, if hot { TEXT } else { text2() });
    cx.proc_icon(p, Rect::from_center_size(pos2(x0 + 27.0, cy), vec2(20.0, 20.0)), g.pid);
    let nx = x0 + 44.0;
    // Narrow tables: the name takes the whole row and the peers summary is dropped.
    let roomy = cols.remote.0 - 16.0 - nx >= 170.0;
    let limit = if roomy { cols.remote.0 - 16.0 } else { cols.state.1 };
    let name = glass::elided(p, &g.name, (limit - nx).max(40.0), glass::font_sb(13.5), TEXT);
    let name_end = nx + name.size().x;
    p.galley(pos2(nx, cy - name.size().y / 2.0), name, TEXT);
    let mut sub = plural(g.shown, "connection", "connections");
    if g.listening > 0 {
        sub.push_str(&format!(" · {} listening", thousands(g.listening)));
    }
    if g.pids > 1 {
        sub.push_str(&format!(" · {} processes", g.pids));
    }
    if limit - name_end > 60.0 {
        let s = glass::elided(p, &sub, limit - name_end - 10.0, glass::font(12.0), text2());
        p.galley(pos2(name_end + 10.0, cy - s.size().y / 2.0 + 0.5), s, text2());
    }
    if roomy && !g.peers.is_empty() {
        let (r0, r1) = (cols.remote.0, cols.state.1);
        let s = glass::elided(p, &g.peers, r1 - r0, glass::font(12.5), text2());
        p.galley(pos2(r0, cy - s.size().y / 2.0), s, text2());
    }
}

/// `tree`: Some((app has several PIDs, last row of its group)) when drawn inside a By-app group.
#[allow(clippy::too_many_arguments)]
fn paint_conn(ui: &Ui, r: Rect, resp: &Response, cols: &Cols, inf: &Info, c: &Conn, cx: &Cx, tree: Option<(bool, bool)>, selected: bool) {
    let p = ui.painter();
    if resp.hovered() && !selected {
        widgets::row_hover(p, r);
    }
    let cy = r.center().y;
    let dim = inf.rank >= 7;
    let main = if dim { text2() } else { TEXT };
    let sub = if dim { text3() } else { text2() };
    let small = glass::font(12.5);
    let place = |g: Arc<Galley>, x: f32, col: Color32| -> f32 {
        let w = g.size().x;
        p.galley(pos2(x, cy - g.size().y / 2.0), g, col);
        x + w
    };

    // App
    let (a0, a1) = cols.app;
    match tree {
        Some((multi, last)) => {
            // Tree line hanging from the group's icon.
            let tx = a0 + 27.0;
            let line = Stroke::new(1.0, white(34));
            p.line_segment([pos2(tx, r.top()), pos2(tx, if last { cy } else { r.bottom() })], line);
            p.line_segment([pos2(tx, cy), pos2(tx + 9.0, cy)], line);
            if multi {
                place(glass::elided(p, &format!("PID {}", c.pid), a1 - a0 - 44.0, glass::font(12.0), text3()), a0 + 44.0, text3());
            }
        }
        None => {
            cx.proc_icon(p, Rect::from_center_size(pos2(a0 + 10.0, cy), vec2(20.0, 20.0)), c.pid);
            let x = a0 + 30.0;
            let pid = p.layout_no_wrap(c.pid.to_string(), glass::font(11.5), text3());
            let room = a1 - x;
            let with_pid = room >= 110.0;
            let name_w = if with_pid { room - pid.size().x - 8.0 } else { room };
            let end = place(glass::elided(p, &inf.name, name_w, glass::font(13.5), main), x, main);
            if with_pid {
                place(pid, end + 7.0, text3());
            }
        }
    }

    // Protocol
    if let Some((x0, _)) = cols.proto {
        let end = place(p.layout_no_wrap(c.proto.label().to_owned(), small.clone(), sub), x0, sub);
        if c.local.is_ipv6() {
            place(p.layout_no_wrap("v6".to_owned(), glass::font(10.5), text3()), end + 2.0, text3());
        }
    }

    let waiting = c.remote.is_none();

    // Local: listening endpoints emphasize the port.
    if let Some((x0, x1)) = cols.local {
        let (ip, port) = split_addr(c.local);
        let (ip_col, port_col, port_font) = if waiting { (text3(), main, glass::font_sb(12.5)) } else { (sub, sub, small.clone()) };
        let pg = p.layout_no_wrap(port, port_font, port_col);
        let ig = glass::elided(p, &ip, x1 - x0 - pg.size().x, small.clone(), ip_col);
        let end = place(ig, x0, ip_col);
        place(pg, end, port_col);
    }

    // Remote: name (or address), port, service, scope.
    let (r0, r1) = cols.remote;
    match c.remote {
        None => {
            let (who, _) = reach(c.local);
            let text = if cols.local.is_none() { format!("{who} · port {}", c.local.port()) } else { who };
            place(glass::elided(p, &text, r1 - r0, small.clone(), text3()), r0, text3());
        }
        Some(ra) => {
            let scope = remote_scope(c);
            // Scope badges form their own column at the end of Remote (pulled in on very wide tables).
            let chip_x = (r1 - r0 >= 250.0).then(|| r0 + (r1 - r0).min(500.0) - CHIP_W);
            let mut x = r0;
            if chip_x.is_none() {
                let col = scope_tint(scope);
                p.circle_filled(pos2(x + 3.0, cy), 3.0, rgba(col, if dim { 120 } else { 230 }));
                x += 12.0;
            }
            let budget = chip_x.map_or(r1, |x0| x0 - 12.0) - x;
            let pg = p.layout_no_wrap(format!(":{}", ra.port()), small.clone(), sub);
            let sg = service(ra.port()).map(|s| p.layout_no_wrap(s.to_owned(), glass::font(11.5), text3()));
            let svc_w = sg.as_ref().map_or(0.0, |g| g.size().x + 7.0);
            let show_svc = budget - pg.size().x - svc_w >= 110.0;
            let name_w = budget - pg.size().x - if show_svc { svc_w } else { 0.0 };
            let ng = match &c.remote_host {
                Some(h) => elide_left(p, h, name_w, glass::font(13.0), main),
                None => glass::elided(p, &ra.ip().to_string(), name_w, glass::font(13.0), main),
            };
            let end = place(ng, x, main);
            let end = place(pg, end, sub);
            if let (Some(g), true) = (sg, show_svc) {
                place(g, end + 7.0, text3());
            }
            if let Some(chip_x) = chip_x {
                scope_chip(p, chip_x, cy, scope, dim);
            }
        }
    }

    // State
    let (label, col, lit) = state_look(c);
    let (s0, _) = cols.state;
    if cols.dot_state {
        widgets::status_dot(p, pos2(s0 + 6.0, cy), col, lit);
    } else {
        widgets::status_dot(p, pos2(s0 + 5.0, cy), col, lit);
        let tc = if dim {
            text3()
        } else if matches!(c.state, Some(TcpState::Established | TcpState::Listen)) {
            TEXT
        } else {
            text2()
        };
        p.text(pos2(s0 + 16.0, cy), Align2::LEFT_CENTER, label, small, tc);
    }
}

// ------------------------------------------------------------------ detail panel

enum DetailEvent {
    Copied(&'static str),
    Select(ConnKey),
    ShowAll(String),
}

fn detail(ui: &mut Ui, rect: Rect, st: &mut ConnsUi, cx: &mut Cx) {
    let Some(sh) = st.shown.clone() else {
        return;
    };
    let c = &sh.conn;
    let key = ConnKey::of(c);
    let inner = rect.shrink2(vec2(18.0, 16.0));
    let painter = ui.painter_at(rect);

    // Header: app icon, name, PID and a link to the Processes tab.
    let icon_r = Rect::from_min_size(inner.min + vec2(0.0, 2.0), vec2(40.0, 40.0));
    cx.proc_icon(&painter, icon_r, c.pid);
    let tx = icon_r.right() + 12.0;
    let g = glass::elided(&painter, &sh.name, inner.right() - tx - 30.0, glass::font_sb(17.0), TEXT);
    painter.galley(pos2(tx, icon_r.top() - 1.0), g, TEXT);
    let sy = icon_r.top() + 31.0;
    let pid_r = painter.text(pos2(tx, sy), Align2::LEFT_CENTER, format!("PID {}", c.pid), glass::font(12.5), text2());
    let alive = cx.procs.contains_key(&c.pid);
    if alive {
        let dot = painter.text(pos2(pid_r.right() + 6.0, sy), Align2::LEFT_CENTER, "·", glass::font(12.5), text3());
        let lg = glass::elided(&painter, "Show in Processes", inner.right() - dot.right() - 10.0, glass::font(12.5), widgets::LINK);
        let lr = Rect::from_min_size(pos2(dot.right() + 6.0, sy - lg.size().y / 2.0), lg.size());
        let resp = ui.interact(lr.expand2(vec2(3.0, 3.0)), Id::new("conn-show-proc"), Sense::click());
        painter.galley(lr.min, lg, widgets::LINK);
        if resp.hovered() {
            painter.line_segment([pos2(lr.left(), lr.bottom()), pos2(lr.right(), lr.bottom())], Stroke::new(1.0, widgets::LINK));
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        if resp.clicked() {
            cx.actions.push(Action::ShowProcess(c.pid));
        }
    } else if c.pid != 0 && c.pid != 4 {
        painter.text(pos2(pid_r.right() + 8.0, sy), Align2::LEFT_CENTER, "· process ended", glass::font(12.5), text3());
    }
    let close_r = Rect::from_center_size(pos2(inner.right() - 8.0, inner.top() + 10.0), vec2(24.0, 24.0));
    let close = ui.interact(close_r, Id::new("conn-detail-close"), Sense::click());
    glass::close_glyph(&painter, close_r.center(), close.hovered());
    if close.clicked() {
        select(st, None);
        return;
    }

    // Footer: Close connection (IPv4 TCP only; Windows has no API to reset IPv6 connections).
    let established = c.proto == Proto::Tcp && c.state == Some(TcpState::Established) && !sh.gone;
    let closable = established && c.local.is_ipv4();
    let btn_h = 32.0;
    let footer_h = if closable {
        btn_h + if cx.is_admin { 0.0 } else { 22.0 }
    } else if established {
        18.0
    } else {
        0.0
    };
    let body_bottom = inner.bottom() - if footer_h > 0.0 { footer_h + 12.0 } else { 0.0 };
    let body = Rect::from_min_max(pos2(inner.left(), icon_r.bottom() + 16.0), pos2(inner.right() + 8.0, body_bottom));
    let mut events = Vec::new();
    if body.height() > 20.0 {
        let built = &st.built;
        ui.scope_builder(UiBuilder::new().max_rect(body), |ui| {
            ui.set_clip_rect(body.intersect(ui.clip_rect()));
            ScrollArea::vertical()
                .id_salt("conn-detail-scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| detail_body(ui, &sh, built, &mut events));
        });
    }

    if closable {
        let br = Rect::from_min_size(pos2(inner.left(), inner.bottom() - footer_h), vec2(inner.width(), btn_h));
        if cx.is_admin {
            if let Some((_, t)) = st.confirm {
                let left = CONFIRM_SECS - t.elapsed().as_secs_f32();
                if left > 0.0 {
                    ui.ctx().request_repaint_after(Duration::from_secs_f32(left + 0.05));
                } else {
                    st.confirm = None;
                }
            }
            let confirming = st.confirm.is_some_and(|(k, _)| k == key);
            let label = if confirming { "Click again to close" } else { "Close connection" };
            let resp = glass::pill_button(ui, Id::new("conn-close"), br, label, Tone::Danger, confirming);
            // Like End task: the rest of a double-click, or a click right after arming, is no decision.
            let min = crate::win::double_click_secs().clamp(0.45, 1.0);
            let hasty = confirming && (resp.double_clicked() || resp.triple_clicked() || st.confirm.is_some_and(|(_, t)| t.elapsed().as_secs_f32() < min));
            if resp.clicked() && !hasty {
                if confirming {
                    st.confirm = None;
                    match cx.hub.close_conn(c) {
                        Ok(()) => {
                            let to = c.remote_host.clone().or_else(|| c.remote.map(|r| r.ip().to_string())).unwrap_or_default();
                            cx.toast(format!("Closed {}'s connection to {to}", sh.name), false);
                        }
                        Err(e) => cx.toast(format!("Couldn't close the connection: {e}"), true),
                    }
                } else {
                    st.confirm = Some((key, Instant::now()));
                }
            }
        } else {
            let resp = ui.interact(br, Id::new("conn-close-na"), Sense::click());
            glass::capsule(&painter, br, 0.0, Some((glass::RED, 0.06)));
            painter.text(br.center(), Align2::CENTER_CENTER, "Close connection", glass::font_sb(13.0), text3());
            painter.text(pos2(br.center().x, br.bottom() + 12.0), Align2::CENTER_CENTER, "Needs administrator", glass::font(11.5), text3());
            if resp.hovered() {
                ui.ctx().set_cursor_icon(CursorIcon::NotAllowed);
            }
            if resp.clicked() {
                cx.toast("Run Glassbox as administrator to close connections", false);
            }
        }
    } else if established {
        painter.text(
            pos2(inner.center().x, inner.bottom() - 9.0),
            Align2::CENTER_CENTER,
            "Windows can only close IPv4 connections",
            glass::font(11.5),
            text3(),
        );
    }

    for e in events {
        match e {
            DetailEvent::Copied(what) => cx.toast(what, false),
            DetailEvent::Select(k) => {
                if let Some(inf) = st.built.infos.iter().find(|i| i.key == k) {
                    let gk = st.built.groups[inf.group].key.clone();
                    if st.mode == Mode::ByApp && st.collapsed.remove(&gk) {
                        st.dirty = true;
                    }
                }
                select(st, Some(k));
                st.reveal = true;
            }
            DetailEvent::ShowAll(name) => {
                st.search = name;
                st.filter = Filter::All;
                st.dirty = true;
                st.reveal = true;
            }
        }
    }
}

fn detail_body(ui: &mut Ui, sh: &Shown, built: &Built, events: &mut Vec<DetailEvent>) {
    let w = ui.available_width() - 8.0;
    let c = &sh.conn;
    diagram(ui, w, sh);
    ui.add_space(6.0);
    widgets::divider(ui, w);

    let (state_label, state_col, lit) = if sh.gone { ("Closed", GREY, false) } else { state_look(c) };
    let ver = if c.local.is_ipv6() { "IPv6" } else { "IPv4" };
    kv_ex(ui, w, "Protocol", &format!("{} · {ver}", c.proto.label()), TEXT, KvOpt::default());
    kv_ex(ui, w, "State", state_label, TEXT, KvOpt { dot: Some((state_col, lit)), ..Default::default() });
    if c.remote.is_some() && c.proto == Proto::Tcp {
        kv_ex(ui, w, "Direction", if sh.inbound { "Incoming" } else { "Outgoing" }, TEXT, KvOpt::default());
    }
    if kv_ex(ui, w, "Local address", &c.local.to_string(), TEXT, KvOpt { copy: true, left: true, ..Default::default() }) {
        ui.ctx().copy_text(c.local.to_string());
        events.push(DetailEvent::Copied("Local address copied"));
    }
    match c.remote {
        Some(ra) => {
            if kv_ex(ui, w, "Remote address", &ra.to_string(), TEXT, KvOpt { copy: true, left: true, ..Default::default() }) {
                ui.ctx().copy_text(ra.to_string());
                events.push(DetailEvent::Copied("Remote address copied"));
            }
            match (&c.remote_host, remote_scope(c)) {
                (Some(h), _) => {
                    if kv_ex(ui, w, "Remote host", h, TEXT, KvOpt { copy: true, left: true, ..Default::default() }) {
                        ui.ctx().copy_text(h.clone());
                        events.push(DetailEvent::Copied("Host name copied"));
                    }
                }
                (None, Scope::Loopback) => {
                    kv_ex(ui, w, "Remote host", "localhost", TEXT, KvOpt::default());
                }
                (None, _) => {
                    kv_ex(ui, w, "Remote host", "No reverse DNS", text3(), KvOpt::default());
                }
            }
            let svc_port = if sh.inbound { c.local.port() } else { ra.port() };
            kv_ex(ui, w, "Service", &service_text(svc_port), TEXT, KvOpt::default());
            kv_ex(ui, w, "Scope", remote_scope(c).label(), TEXT, KvOpt { dot: Some((scope_tint(remote_scope(c)), true)), ..Default::default() });
        }
        None => {
            kv_ex(ui, w, "Service", &service_text(c.local.port()), TEXT, KvOpt::default());
            kv_ex(ui, w, "Reachable from", &reach(c.local).1, TEXT, KvOpt::default());
        }
    }

    // Other endpoints of the same app.
    let Some(data) = built.data.as_ref() else {
        return;
    };
    let me = ConnKey::of(c);
    let lc = sh.name.to_lowercase();
    let mut sibs: Vec<&Info> = built.infos.iter().filter(|i| i.name_lc == lc && i.key != me).collect();
    if sibs.is_empty() {
        return;
    }
    let total = sibs.len();
    sibs.sort_by(|a, b| {
        let (ca, cb) = (&data.conns[a.ci], &data.conns[b.ci]);
        a.rank.cmp(&b.rank).then_with(|| ca.remote.cmp(&cb.remote)).then_with(|| ca.local.cmp(&cb.local))
    });
    ui.add_space(4.0);
    widgets::divider(ui, w);
    let (hr, _) = ui.allocate_exact_size(vec2(w, 20.0), Sense::hover());
    glass::caps(ui.painter(), hr.min + vec2(0.0, 2.0), "Same app", text2());
    ui.painter().text(
        pos2(hr.right(), hr.top() + 8.0),
        Align2::RIGHT_CENTER,
        plural(total, "other", "others"),
        glass::font(11.5),
        text3(),
    );
    ui.add_space(2.0);
    for inf in sibs.iter().take(SIBLINGS) {
        let sc = &data.conns[inf.ci];
        if sibling_row(ui, w, sc) {
            events.push(DetailEvent::Select(inf.key));
        }
    }
    if total > SIBLINGS {
        let label = format!("Show all {} in the list", thousands(total + 1));
        if widgets::kv_link(ui, w, "", &label) {
            events.push(DetailEvent::ShowAll(sh.name.clone()));
        }
    }
}

fn service_text(port: u16) -> String {
    match service(port) {
        Some(s) => format!("{s} ({port})"),
        None => format!("Port {port}"),
    }
}

/// One compact row in "Same app": status dot, remote (or how it listens), port. Returns true when clicked.
fn sibling_row(ui: &mut Ui, w: f32, c: &Conn) -> bool {
    let (r, resp) = ui.allocate_exact_size(vec2(w, 26.0), Sense::click());
    let p = ui.painter();
    if resp.hovered() {
        p.rect_filled(r.expand2(vec2(4.0, 0.0)), 7.0, white(12));
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let cy = r.center().y;
    let (_, col, lit) = state_look(c);
    widgets::status_dot(p, pos2(r.left() + 5.0, cy), col, lit);
    let (what, port) = match c.remote {
        Some(ra) => (
            c.remote_host.clone().unwrap_or_else(|| ra.ip().to_string()),
            match service(ra.port()) {
                Some(s) => s.to_owned(),
                None => format!(":{}", ra.port()),
            },
        ),
        None => (
            format!("{} on {}", if c.proto == Proto::Udp { "UDP" } else { "Listening" }, reach_phrase(c.local)),
            format!(":{}", c.local.port()),
        ),
    };
    let pg = p.layout_no_wrap(port, glass::font(11.5), text3());
    let x = r.left() + 16.0;
    let ng = if c.remote_host.is_some() {
        elide_left(p, &what, r.right() - x - pg.size().x - 10.0, glass::font(12.5), TEXT)
    } else {
        glass::elided(p, &what, r.right() - x - pg.size().x - 10.0, glass::font(12.5), TEXT)
    };
    let col = if rank(c) >= 7 { text2() } else { TEXT };
    p.galley(pos2(x, cy - ng.size().y / 2.0), ng, col);
    let pw = pg.size();
    p.galley(pos2(r.right() - pw.x, cy - pw.y / 2.0), pg, text3());
    resp.clicked()
}

#[derive(Default)]
struct KvOpt {
    copy: bool,
    /// Elide from the left (host names keep their domain, addresses their port).
    left: bool,
    dot: Option<(Rgb, bool)>,
}

/// widgets::kv with a value color, left elision and a status dot. Returns true when a copyable value is clicked.
fn kv_ex(ui: &mut Ui, w: f32, key: &str, value: &str, color: Color32, o: KvOpt) -> bool {
    let (r, resp) = ui.allocate_exact_size(vec2(w, 24.0), if o.copy { Sense::click() } else { Sense::hover() });
    let p = ui.painter();
    let cy = r.center().y;
    p.text(pos2(r.left(), cy), Align2::LEFT_CENTER, key, glass::font(12.5), text2());
    let max_w = w * 0.64 - if o.dot.is_some() { 12.0 } else { 0.0 };
    let g = if o.left {
        elide_left(p, value, max_w, glass::font_sb(12.5), color)
    } else {
        glass::elided(p, value, max_w, glass::font_sb(12.5), color)
    };
    let vx = r.right() - g.size().x;
    let hot = o.copy && resp.hovered();
    if hot {
        p.rect_filled(Rect::from_min_size(pos2(vx - 5.0, r.top() + 1.0), vec2(g.size().x + 10.0, r.height() - 2.0)), 6.0, white(12));
        ui.ctx().set_cursor_icon(CursorIcon::Copy);
    }
    if let Some((col, lit)) = o.dot {
        widgets::status_dot(p, pos2(vx - 10.0, cy), col, lit);
    }
    p.galley(pos2(vx, cy - g.size().y / 2.0), g, color);
    o.copy && resp.clicked()
}

/// This PC ── state ── remote, as two glass nodes joined by a wire that shows the connection's state and direction.
fn diagram(ui: &mut Ui, w: f32, sh: &Shown) {
    let (r, _) = ui.allocate_exact_size(vec2(w, 98.0), Sense::hover());
    let p = ui.painter();
    let c = &sh.conn;
    let nd = 46.0;
    let lc = pos2(r.left() + nd / 2.0, r.top() + nd / 2.0 + 2.0);
    let rc = pos2(r.right() - nd / 2.0, lc.y);
    let (label, scol, lit) = if sh.gone { ("Closed", GREY, false) } else { state_look(c) };
    let scope = c.remote.map(|_| remote_scope(c));
    let live = lit && c.remote.is_some();

    // Wire.
    let a = lc + vec2(nd / 2.0 + 7.0, 0.0);
    let b = rc - vec2(nd / 2.0 + 7.0, 0.0);
    if live {
        glass::glow(p, Rect::from_min_max(a - vec2(0.0, 1.5), b + vec2(0.0, 1.5)), 1.5, rgba(scol, 90), 10.0);
        p.line_segment([a, b], Stroke::new(1.8, glass::lerp_color(rgba(scol, 255), Color32::WHITE, 0.25)));
    } else {
        let col = if lit { rgba(scol, 190) } else { text3() };
        p.extend(Shape::dashed_line(&[a, b], Stroke::new(1.5, col), 5.0, 4.0));
    }
    // Direction: toward the remote for outgoing, toward this PC for incoming or waiting endpoints.
    let toward_pc = sh.inbound || c.remote.is_none();
    let arrow_col = if live { glass::lerp_color(rgba(scol, 255), Color32::WHITE, 0.35) } else { text3() };
    for t in [0.2f32, 0.8] {
        let m = a + (b - a) * t;
        let d = if toward_pc { -1.0 } else { 1.0 };
        let pts = vec![m + vec2(4.0 * d, 0.0), m + vec2(-3.0 * d, -4.0), m + vec2(-3.0 * d, 4.0)];
        p.add(Shape::convex_polygon(pts, arrow_col, Stroke::NONE));
    }
    // State chip in the middle of the wire.
    let cw = p.layout_no_wrap(label.to_owned(), glass::font_sb(11.0), TEXT).size().x + 16.0;
    let mid = pos2((a.x + b.x) / 2.0, a.y);
    if lit && !sh.gone {
        widgets::chip(p, pos2(mid.x - cw / 2.0, mid.y), label, scol, live);
    } else {
        let cr = Rect::from_center_size(mid, vec2(cw, 20.0));
        glass::capsule(p, cr, 0.0, None);
        p.text(cr.center(), Align2::CENTER_CENTER, label, glass::font_sb(11.0), text2());
    }

    // Nodes.
    let node = |center: Pos2, tint: Option<Rgb>, glowing: bool| {
        let nr = Rect::from_center_size(center, vec2(nd, nd));
        if let (Some(t), true) = (tint, glowing) {
            glass::glow(p, nr, nd / 2.0, rgba(t, 60), 16.0);
        }
        glass::capsule(p, nr, 0.0, tint.map(|t| (t, 0.24)));
    };
    node(lc, None, false);
    glyph_pc(p, lc, nd * 0.5, TEXT);
    match scope {
        Some(s) => {
            node(rc, Some(scope_tint(s)), live);
            let col = TEXT;
            match s {
                Scope::Internet => glyph_globe(p, rc, nd * 0.5, col),
                Scope::Lan => glyph_house(p, rc, nd * 0.5, col),
                Scope::Loopback | Scope::Any => glyph_pc(p, rc, nd * 0.5, col),
            }
        }
        None => {
            node(rc, None, false);
            glyph_waves(p, rc, nd * 0.5, text2());
        }
    }

    // Labels: left column under this PC, right column under the remote.
    let half = w / 2.0 - 10.0;
    let ty = r.top() + nd + 12.0;
    let svc_local = service(c.local.port());
    let left_sub = match (svc_local, c.remote.is_none() || sh.inbound) {
        (Some(s), true) => format!("Port {} · {s}", c.local.port()),
        _ => format!("Port {}", c.local.port()),
    };
    p.text(pos2(r.left(), ty), Align2::LEFT_TOP, "This PC", glass::font_sb(12.5), TEXT);
    let g = glass::elided(p, &left_sub, half, glass::font(11.5), text2());
    p.galley(pos2(r.left(), ty + 18.0), g, text2());

    let (title, sub) = match c.remote {
        Some(ra) => {
            let title = c.remote_host.as_deref().map_or_else(|| ra.ip().to_string(), |h| site_of(h).to_owned());
            let what = match (service(ra.port()), sh.inbound) {
                (Some(s), false) => s.to_owned(),
                _ => format!("port {}", ra.port()),
            };
            (title, format!("{} · {what}", remote_scope(c).label()))
        }
        None => {
            let (who, _) = reach(c.local);
            (who, if c.proto == Proto::Udp { "Receives datagrams".to_owned() } else { "Waiting for connections".to_owned() })
        }
    };
    let tg = elide_left(p, &title, half, glass::font_sb(12.5), TEXT);
    p.galley(pos2(r.right() - tg.size().x, ty), tg, TEXT);
    let sg = glass::elided(p, &sub, half, glass::font(11.5), text2());
    p.galley(pos2(r.right() - sg.size().x, ty + 18.0), sg, text2());
}

// ------------------------------------------------------------------ painting helpers

const CHIP_W: f32 = 88.0;

/// Fixed-width scope badge (widgets::chip look) so a column of them lines up; leftovers (time wait) are faded.
fn scope_chip(p: &Painter, x: f32, cy: f32, scope: Scope, dim: bool) {
    let tint = scope_tint(scope);
    let r = Rect::from_min_size(pos2(x, cy - 10.0), vec2(CHIP_W, 20.0));
    glass::capsule(p, r, 0.0, Some((tint, if dim { 0.12 } else { 0.32 })));
    let col = glass::lerp_color(rgba(tint, 255), Color32::WHITE, 0.55);
    let col = if dim { col.gamma_multiply(0.5) } else { col };
    p.text(r.center(), Align2::CENTER_CENTER, scope.label(), glass::font_sb(11.0), col);
}

/// Single-line text that keeps its end when too wide: "…in-f14.1e100.net".
fn elide_left(p: &Painter, text: &str, max_w: f32, font: FontId, color: Color32) -> Arc<Galley> {
    let g = p.layout_no_wrap(text.to_owned(), font.clone(), color);
    if g.size().x <= max_w {
        return g;
    }
    let ell = p.layout_no_wrap("\u{2026}".to_owned(), font.clone(), color).size().x;
    let budget = (max_w - ell).max(0.0);
    let Some(row) = g.rows.first() else {
        return g;
    };
    let total = row.rect().width();
    let cut = row.glyphs.iter().position(|gl| total - gl.pos.x <= budget).unwrap_or(row.glyphs.len());
    let tail: String = row.glyphs[cut..].iter().map(|gl| gl.chr).collect();
    p.layout_no_wrap(format!("\u{2026}{tail}"), font, color)
}

fn glyph_list(p: &Painter, c: Pos2, col: Color32) {
    let st = Stroke::new(1.5, col);
    for dy in [-4.0, 0.0, 4.0] {
        p.circle_filled(c + vec2(-5.5, dy), 1.15, col);
        p.line_segment([c + vec2(-2.5, dy), c + vec2(6.0, dy)], st);
    }
}

fn glyph_groups(p: &Painter, c: Pos2, col: Color32) {
    let st = Stroke::new(1.5, col);
    for dy in [-3.6, 3.6] {
        p.rect_filled(Rect::from_center_size(c + vec2(-4.0, dy), vec2(5.0, 5.0)), 1.5, col);
        p.line_segment([c + vec2(0.5, dy), c + vec2(6.5, dy)], st);
    }
}

fn glyph_pc(p: &Painter, c: Pos2, s: f32, col: Color32) {
    let st = Stroke::new(1.5, col);
    let scr = Rect::from_center_size(c - vec2(0.0, s * 0.1), vec2(s * 0.9, s * 0.6));
    p.rect_stroke(scr, 2.5, st, StrokeKind::Middle);
    let base = scr.bottom() + s * 0.17;
    p.line_segment([pos2(c.x, scr.bottom()), pos2(c.x, base)], st);
    p.line_segment([pos2(c.x - s * 0.22, base), pos2(c.x + s * 0.22, base)], st);
}

fn glyph_globe(p: &Painter, c: Pos2, s: f32, col: Color32) {
    let st = Stroke::new(1.4, col);
    let r = s * 0.46;
    p.circle_stroke(c, r, st);
    let n = 28;
    let meridian: Vec<Pos2> = (0..=n)
        .map(|i| {
            let a = i as f32 / n as f32 * std::f32::consts::TAU;
            c + vec2(a.cos() * r * 0.42, a.sin() * r)
        })
        .collect();
    p.add(Shape::line(meridian, st));
    p.line_segment([c - vec2(r, 0.0), c + vec2(r, 0.0)], st);
    let thin = Stroke::new(1.1, col.gamma_multiply(0.75));
    let k = r * 0.52;
    let hw = (r * r - k * k).sqrt();
    p.line_segment([pos2(c.x - hw, c.y - k), pos2(c.x + hw, c.y - k)], thin);
    p.line_segment([pos2(c.x - hw, c.y + k), pos2(c.x + hw, c.y + k)], thin);
}

fn glyph_house(p: &Painter, c: Pos2, s: f32, col: Color32) {
    let st = Stroke::new(1.5, col);
    let w = s * 0.36;
    p.add(Shape::line(vec![pos2(c.x - w * 1.25, c.y - s * 0.02), pos2(c.x, c.y - s * 0.4), pos2(c.x + w * 1.25, c.y - s * 0.02)], st));
    p.add(Shape::line(
        vec![pos2(c.x - w, c.y - s * 0.13), pos2(c.x - w, c.y + s * 0.36), pos2(c.x + w, c.y + s * 0.36), pos2(c.x + w, c.y - s * 0.13)],
        st,
    ));
    p.rect_stroke(Rect::from_min_max(pos2(c.x - s * 0.09, c.y + s * 0.12), pos2(c.x + s * 0.09, c.y + s * 0.36)), 1.0, Stroke::new(1.2, col), StrokeKind::Middle);
}

/// A point radiating in both directions: an endpoint waiting for anyone.
fn glyph_waves(p: &Painter, c: Pos2, s: f32, col: Color32) {
    p.circle_filled(c, s * 0.08, col);
    for (k, alpha) in [(0.22f32, 1.0f32), (0.40, 0.65)] {
        let st = Stroke::new(1.5, col.gamma_multiply(alpha));
        for side in [0.0f32, std::f32::consts::PI] {
            let arc: Vec<Pos2> = (0..=10)
                .map(|i| {
                    let a = side + (-0.75 + 1.5 * i as f32 / 10.0);
                    c + vec2(a.cos(), a.sin()) * s * k
                })
                .collect();
            p.add(Shape::line(arc, st));
        }
    }
}
