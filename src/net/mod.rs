//! Network: interface info, latency, LAN discovery and this PC's connections.
//!
//! `NetHub` owns one background thread ("glassbox-net") that only does work while the Network tab is on
//! screen, plus short-lived worker threads for scans and lookups. The UI reads cheap `Arc` snapshots via
//! `NetHub::view()` and never blocks on the network.

pub mod conns;
pub mod info;
pub mod known;
pub mod model;
pub mod oui;
pub mod ports;
pub mod probe;
pub mod resolve;
pub mod scan;

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::demand::Demand;
use model::*;

/// Sub-tabs of the Network tab.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Page {
    #[default]
    Overview,
    Devices,
    Connections,
    Interfaces,
}

impl Page {
    pub const ALL: [Page; 4] = [Page::Overview, Page::Devices, Page::Connections, Page::Interfaces];

    pub fn label(self) -> &'static str {
        match self {
            Page::Overview => "Overview",
            Page::Devices => "Devices",
            Page::Connections => "Connections",
            Page::Interfaces => "Interfaces",
        }
    }

    fn code(self) -> u8 {
        self as u8 + 1
    }

    fn from_code(c: u8) -> Option<Page> {
        Page::ALL.get(c.checked_sub(1)? as usize).copied()
    }
}

/// Public address used to measure internet latency (ICMP echo only, while the Overview page is open).
pub const INTERNET_PROBE: Ipv4Addr = Ipv4Addr::new(1, 1, 1, 1);
const RESCAN_EVERY: Duration = Duration::from_secs(180);

#[derive(Default)]
struct State {
    overview: Arc<Overview>,
    devices: Arc<DeviceTable>,
    conns: Arc<ConnTable>,
    wifi: Arc<WifiScan>,
}

/// Immutable snapshot of everything the Network tab shows. Cheap to take every frame.
#[derive(Clone, Default)]
pub struct NetView {
    pub overview: Arc<Overview>,
    pub devices: Arc<DeviceTable>,
    pub conns: Arc<ConnTable>,
    pub wifi: Arc<WifiScan>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Write access to the device table for scan code. Each `with` call takes the lock briefly and repaints the UI.
#[derive(Clone)]
pub struct ScanSink {
    state: Arc<Mutex<State>>,
    ctx: egui::Context,
}

impl ScanSink {
    pub fn with<R>(&self, f: impl FnOnce(&mut DeviceTable) -> R) -> R {
        let r = {
            let mut s = lock(&self.state);
            f(Arc::make_mut(&mut s.devices))
        };
        self.ctx.request_repaint();
        r
    }

    /// Latest interface snapshot (for the scan to know the gateway, this PC's addresses…).
    pub fn overview(&self) -> Arc<Overview> {
        lock(&self.state).overview.clone()
    }
}

#[derive(Default)]
struct Ctl {
    /// 0 = Network tab hidden, else `Page::code()`.
    visible: AtomicU8,
    /// Pages whose data an AI app asked for, by `Page as usize`.
    wanted: Demand<4>,
    worker_started: AtomicBool,
    scanning: AtomicBool,
    scan_cancel: Arc<AtomicBool>,
    /// Running port scans, each with its own stop flag (a new scan must not clear another's Stop).
    port_jobs: Mutex<HashMap<Ipv4Addr, Arc<AtomicBool>>>,
    /// Device key and address of the device being live-pinged.
    watch: Mutex<Option<(String, Ipv4Addr)>>,
    watch_busy: AtomicBool,
    ping_busy: AtomicBool,
    public_ip_busy: AtomicBool,
    wifi_busy: AtomicBool,
    auto_scanned: AtomicBool,
    last_scan_end: Mutex<Option<Instant>>,
}

#[derive(Clone)]
pub struct NetHub {
    state: Arc<Mutex<State>>,
    ctl: Arc<Ctl>,
    known: Arc<Mutex<known::Store>>,
    ctx: egui::Context,
}

fn spawn_named(name: &str, f: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new().name(name.to_owned()).spawn(f);
}

/// Run `f` on a new thread unless the previous run guarded by `busy` is still going.
fn spawn_guarded(busy: &Arc<Ctl>, flag: fn(&Ctl) -> &AtomicBool, name: &str, f: impl FnOnce() + Send + 'static) {
    spawn_guarded_after(busy, flag, name, || {}, f);
}

/// `spawn_guarded`, with `first` run here once it is certain that `f` will follow (to say "loading").
fn spawn_guarded_after(busy: &Arc<Ctl>, flag: fn(&Ctl) -> &AtomicBool, name: &str, first: impl FnOnce(), f: impl FnOnce() + Send + 'static) {
    if flag(busy).swap(true, Ordering::AcqRel) {
        return;
    }
    first();
    let ctl = busy.clone();
    spawn_named(name, move || {
        f();
        flag(&ctl).store(false, Ordering::Release);
    });
}

impl NetHub {
    pub fn new(ctx: &egui::Context) -> Self {
        Self {
            state: Arc::new(Mutex::new(State::default())),
            ctl: Arc::new(Ctl::default()),
            known: Arc::new(Mutex::new(known::Store::load())),
            ctx: ctx.clone(),
        }
    }

    pub fn view(&self) -> NetView {
        let s = lock(&self.state);
        NetView {
            overview: s.overview.clone(),
            devices: s.devices.clone(),
            conns: s.conns.clone(),
            wifi: s.wifi.clone(),
        }
    }

    fn sink(&self) -> ScanSink {
        ScanSink {
            state: self.state.clone(),
            ctx: self.ctx.clone(),
        }
    }

    /// Call every frame: Some(page) while the Network tab is on screen, None otherwise.
    pub fn set_visible(&self, page: Option<Page>) {
        self.ctl.visible.store(page.map_or(0, Page::code), Ordering::Relaxed);
        if page.is_some() {
            self.start_worker();
        }
    }

    /// An AI app asked for this page's data: keep it fresh for `time`, whatever is on screen.
    pub fn want(&self, page: Page, time: Duration) {
        self.ctl.wanted.want(page as usize, time);
        self.start_worker();
    }

    fn start_worker(&self) {
        if !self.ctl.worker_started.swap(true, Ordering::AcqRel) {
            let (state, ctl, ctx) = (self.state.clone(), self.ctl.clone(), self.ctx.clone());
            let hub = self.clone();
            spawn_named("glassbox-net", move || worker(state, ctl, ctx, hub));
        }
    }

    pub fn is_scanning(&self) -> bool {
        self.ctl.scanning.load(Ordering::Relaxed)
    }

    /// Start LAN discovery. No-op while a scan is already running.
    pub fn scan(&self) {
        if self.ctl.scanning.swap(true, Ordering::AcqRel) {
            return;
        }
        self.ctl.auto_scanned.store(true, Ordering::Relaxed);
        self.ctl.scan_cancel.store(false, Ordering::Relaxed);
        let (ctl, known, sink) = (self.ctl.clone(), self.known.clone(), self.sink());
        spawn_named("glassbox-scan", move || {
            // The first scan can be requested before the first interface poll lands.
            let deadline = Instant::now() + Duration::from_secs(4);
            let mut ov = sink.overview();
            while ov.updated.is_none() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(100));
                ov = sink.overview();
            }
            match scan::plan(&ov) {
                Ok(target) => scan::sweep(&target, &sink, &known, &ctl.scan_cancel),
                Err(e) => sink.with(|t| {
                    t.error = Some(e);
                    t.phase = ScanPhase::Idle;
                    t.progress = 0.0;
                }),
            }
            *lock(&ctl.last_scan_end) = Some(Instant::now());
            ctl.scanning.store(false, Ordering::Release);
            sink.ctx.request_repaint();
        });
    }

    pub fn cancel_scan(&self) {
        self.ctl.scan_cancel.store(true, Ordering::Relaxed);
    }

    /// Full TCP port scan of one device. No-op if that device is already being scanned.
    pub fn scan_ports(&self, ip: Ipv4Addr) {
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut jobs = lock(&self.ctl.port_jobs);
            if jobs.contains_key(&ip) {
                return;
            }
            jobs.insert(ip, cancel.clone());
        }
        let (ctl, sink) = (self.ctl.clone(), self.sink());
        spawn_named("glassbox-ports", move || {
            scan::port_scan(ip, &sink, &cancel);
            lock(&ctl.port_jobs).remove(&ip);
        });
    }

    /// Stop every running port scan (results found so far are kept).
    pub fn cancel_ports(&self) {
        for cancel in lock(&self.ctl.port_jobs).values() {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    pub fn ports_scanning(&self, ip: Ipv4Addr) -> bool {
        lock(&self.ctl.port_jobs).contains_key(&ip)
    }

    /// Live-ping one device (the selected one: its key and address) about once a second while the Devices page
    /// is open. Cheap to call every frame.
    pub fn watch(&self, target: Option<(&str, Ipv4Addr)>) {
        let mut w = lock(&self.ctl.watch);
        if w.as_ref().map(|(k, ip)| (k.as_str(), *ip)) != target {
            *w = target.map(|(k, ip)| (k.to_owned(), ip));
        }
    }

    pub fn wake(&self, mac: Mac) -> Result<(), String> {
        let bcast = self.view().devices.subnet.map(|(net, prefix)| {
            let host_bits = 32 - prefix.min(32) as u32;
            let mask = if host_bits >= 32 { 0 } else { u32::MAX << host_bits };
            Ipv4Addr::from(u32::from(net) | !mask)
        });
        scan::wake(mac, bcast)
    }

    /// Give a device a name (None clears it). Persisted in %APPDATA%\Glassbox\devices.tsv.
    pub fn rename(&self, key: &str, name: Option<String>) {
        let name = name.map(|n| n.trim().to_owned()).filter(|n| !n.is_empty());
        lock(&self.known).set_name(key, name.clone());
        // Render and write off the UI thread; the store's lock is never held during file I/O.
        let known = self.known.clone();
        spawn_named("glassbox-known", move || {
            let snapshot = lock(&known).snapshot();
            if let Some(s) = snapshot {
                s.write();
            }
        });
        self.sink().with(|t| {
            for d in t.devices.iter_mut().filter(|d| d.key == key) {
                d.custom_name = name.clone();
            }
        });
    }

    /// Look up the public IP (contacts an outside service; only on the user's request).
    pub fn fetch_public_ip(&self) {
        let (state, ctx) = (self.state.clone(), self.ctx.clone());
        let set = move |v: PublicIp| {
            Arc::make_mut(&mut lock(&state).overview).public_ip = v;
            ctx.request_repaint();
        };
        let begin = set.clone();
        spawn_guarded_after(&self.ctl, |c| &c.public_ip_busy, "glassbox-pubip", move || begin(PublicIp::Loading), move || {
            set(match info::public_ip() {
                Ok(ip) => PublicIp::Known(ip),
                Err(e) => PublicIp::Failed(e),
            })
        });
    }

    /// Scan for nearby Wi‑Fi networks.
    pub fn wifi_scan(&self) {
        let (state, ctx) = (self.state.clone(), self.ctx.clone());
        let begin = || Arc::make_mut(&mut lock(&self.state).wifi).scanning = true;
        spawn_guarded_after(&self.ctl, |c| &c.wifi_busy, "glassbox-wifi", begin, move || {
            let res = info::wifi_scan();
            {
                let mut s = lock(&state);
                let w = Arc::make_mut(&mut s.wifi);
                w.scanning = false;
                w.at = Some(Instant::now());
                match res {
                    Ok(n) => {
                        w.networks = n;
                        w.error = None;
                    }
                    Err(e) => w.error = Some(e),
                }
            }
            ctx.request_repaint();
        });
    }

    /// Reset a TCP connection (needs administrator).
    pub fn close_conn(&self, c: &Conn) -> Result<(), String> {
        conns::close(c)
    }
}

fn worker(state: Arc<Mutex<State>>, ctl: Arc<Ctl>, ctx: egui::Context, hub: NetHub) {
    let mut poller = info::Poller::new();
    let resolver = resolve::Resolver::new(ctx.clone());
    let mut last_info: Option<Instant> = None;
    let mut last_ping: Option<Instant> = None;
    let mut last_conns: Option<Instant> = None;
    let mut last_watch: Option<Instant> = None;
    let due = |t: Option<Instant>, every: Duration| t.is_none_or(|t| t.elapsed() >= every);

    loop {
        let shown = Page::from_code(ctl.visible.load(Ordering::Relaxed));
        if shown.is_none() && !ctl.wanted.any() {
            std::thread::sleep(Duration::from_millis(250));
            continue;
        }
        // On screen, or asked for by an AI app.
        let on = |p: Page| shown == Some(p) || ctl.wanted.wants(p as usize);
        // Nobody sees the tab while only an AI app wants its data: no frames for that.
        let repaint = || {
            if shown.is_some() {
                ctx.request_repaint();
            }
        };

        // Interfaces: every page needs them (scan planning, scopes, overview).
        if due(last_info, Duration::from_secs(1)) {
            last_info = Some(Instant::now());
            let sample = poller.poll();
            {
                let mut s = lock(&state);
                let ov = Arc::make_mut(&mut s.overview);
                // The router card's MAC belongs to this adapter's gateway: forget it when either changes.
                let gw_before = ov.primary().map(|a| (a.index, a.gateway_v4()));
                ov.hostname = sample.hostname;
                ov.adapters = sample.adapters;
                ov.primary = sample.primary;
                ov.wifi = sample.wifi;
                ov.updated = Some(Instant::now());
                ov.error = None;
                let (rx, tx) = ov.primary().map_or((0.0, 0.0), |a| (a.rx_ps as f32, a.tx_ps as f32));
                push_hist(&mut ov.rx_hist, rx);
                push_hist(&mut ov.tx_hist, tx);
                if ov.primary().map(|a| (a.index, a.gateway_v4())) != gw_before {
                    ov.gateway_mac = None;
                    ov.gateway_vendor = None;
                    ov.gateway_hist.clear();
                }
            }
            repaint();
        }

        // First visit: discover the LAN once so Overview and Devices have something to show.
        if !ctl.auto_scanned.load(Ordering::Relaxed) && last_info.is_some() && (shown.is_some() || on(Page::Devices)) {
            hub.scan();
        }
        if on(Page::Devices) && !ctl.scanning.load(Ordering::Relaxed) {
            let stale = lock(&ctl.last_scan_end).is_some_and(|t| t.elapsed() >= RESCAN_EVERY);
            if stale {
                hub.scan();
            }
        }

        // Latency to the router, DNS and the internet.
        if on(Page::Overview) && due(last_ping, Duration::from_secs(2)) {
            last_ping = Some(Instant::now());
            let (state, ctx) = (state.clone(), ctx.clone());
            spawn_guarded(&ctl, |c| &c.ping_busy, "glassbox-ping", move || ping_round(&state, &ctx));
        }

        // Connections table.
        if on(Page::Connections) && due(last_conns, Duration::from_secs(1)) {
            last_conns = Some(Instant::now());
            let mut res = conns::snapshot();
            // Resolve outside the state lock: lookups may start resolver threads.
            if let Ok(list) = &mut res {
                for c in list.iter_mut() {
                    if let Some(r) = c.remote {
                        if !r.ip().is_unspecified() && !r.ip().is_loopback() {
                            c.remote_host = resolver.lookup(r.ip());
                        }
                    }
                }
            }
            let mut s = lock(&state);
            match res {
                // A fresh table: the UI holds the previous one, so `make_mut` would deep-copy it only to drop it.
                Ok(list) => s.conns = Arc::new(ConnTable { conns: list, updated: Some(Instant::now()), error: None }),
                Err(e) => {
                    let t = Arc::make_mut(&mut s.conns);
                    t.error = Some(e);
                    t.updated = Some(Instant::now());
                }
            }
            drop(s);
            repaint();
        }

        // Live ping of the selected device.
        if on(Page::Devices) && due(last_watch, Duration::from_secs(1)) {
            let watched = lock(&ctl.watch).clone();
            if let Some((key, ip)) = watched {
                last_watch = Some(Instant::now());
                let (state, ctx) = (state.clone(), ctx.clone());
                spawn_guarded(&ctl, |c| &c.watch_busy, "glassbox-watch", move || {
                    let reply = probe::ping(IpAddr::V4(ip), 900);
                    record_watch(&mut lock(&state).devices, &key, ip, reply);
                    ctx.request_repaint();
                });
            }
        }

        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Record one live ping of the watched device: that device only, and only while it still has that address. An
/// echo reply proves someone holds the address, not that it is this device (an offline device's address may have
/// been handed to another), so online state is left to ARP-confirmed sweeps.
fn record_watch(devices: &mut Arc<DeviceTable>, key: &str, ip: Ipv4Addr, reply: Option<probe::PingReply>) {
    let Some(i) = devices.devices.iter().position(|d| d.key == key && d.ip == ip) else {
        return;
    };
    let d = &mut Arc::make_mut(devices).devices[i];
    push_hist(&mut d.ping_hist, reply.map_or(f32::NAN, |r| r.rtt_ms));
    if let Some(r) = reply.filter(|_| d.online) {
        d.rtt_ms = Some(r.rtt_ms);
        d.ttl = Some(r.ttl);
    }
}

fn ping_round(state: &Arc<Mutex<State>>, ctx: &egui::Context) {
    let ov = lock(state).overview.clone();
    let Some(primary) = ov.primary() else {
        return;
    };
    let gw = primary.gateway_v4();
    let if_index = primary.index;
    let dns = primary.dns.iter().copied().find(|d| Some(*d) != gw.map(IpAddr::V4) && !d.is_unspecified());
    let need_mac = ov.gateway_mac.is_none();
    let (g, d, i, mac) = std::thread::scope(|sc| {
        let g = sc.spawn(|| gw.and_then(|g| probe::ping(IpAddr::V4(g), 900)));
        // A link-local resolver (a router's fe80:: RDNSS address) is only reachable through the primary adapter.
        let d = sc.spawn(|| dns.and_then(|d| probe::ping_on(d, if_index, 900)));
        let i = sc.spawn(|| probe::ping(IpAddr::V4(INTERNET_PROBE), 900));
        let mac = sc.spawn(move || {
            let gw = gw?;
            if !need_mac {
                return None;
            }
            // The primary adapter's entry: another interface can have a neighbor at the same address.
            probe::neighbors()
                .into_iter()
                .find_map(|(idx, ip, m)| (idx == if_index && ip == gw).then_some(m))
                .or_else(|| probe::arp(gw))
        });
        (g.join().ok().flatten(), d.join().ok().flatten(), i.join().ok().flatten(), mac.join().ok().flatten())
    });
    {
        let mut s = lock(state);
        let ov = Arc::make_mut(&mut s.overview);
        let pause = ov.pinged.is_none_or(|t| t.elapsed() > Duration::from_secs(15));
        ov.ping_run = if pause { 1 } else { ov.ping_run + 1 };
        ov.pinged = Some(Instant::now());
        ov.internet_ms = i.map(|r| r.rtt_ms);
        push_hist(&mut ov.internet_hist, i.map_or(f32::NAN, |r| r.rtt_ms));
        // The router results only apply if the network didn't change while we were probing it.
        let same = ov.primary().map(|a| (a.index, a.gateway_v4())) == Some((if_index, gw));
        if same {
            ov.gateway_ms = g.map(|r| r.rtt_ms);
            ov.dns_ms = if dns.is_some() { d.map(|r| r.rtt_ms) } else { ov.gateway_ms };
            if gw.is_some() {
                push_hist(&mut ov.gateway_hist, g.map_or(f32::NAN, |r| r.rtt_ms));
            }
            if let Some(m) = mac {
                ov.gateway_mac = Some(m);
                ov.gateway_vendor = oui::vendor(&m);
            }
        }
    }
    ctx.request_repaint();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(key: &str, ip: Ipv4Addr, online: bool) -> Device {
        Device { key: key.into(), ip, online, ..Default::default() }
    }

    #[test]
    fn watch_updates_only_that_device() {
        let ip = Ipv4Addr::new(192, 168, 1, 20);
        let reply = Some(probe::PingReply { rtt_ms: 3.0, ttl: 128 });
        // Phone A left (offline); its address now answers for someone the table doesn't have yet.
        let mut t = Arc::new(DeviceTable { devices: vec![dev("aa", ip, false), dev("bb", Ipv4Addr::new(192, 168, 1, 9), true)], ..Default::default() });
        record_watch(&mut t, "aa", ip, reply);
        let a = &t.devices[0];
        assert!(!a.online && a.rtt_ms.is_none() && a.ttl.is_none() && a.last_seen == 0);
        assert_eq!(a.ping_hist.len(), 1);
        // The new holder got its own (online) row: watching A never touches it, watching it does.
        Arc::make_mut(&mut t).devices.insert(0, dev("cc", ip, true));
        record_watch(&mut t, "aa", ip, reply);
        assert!(t.devices[0].ping_hist.is_empty() && t.devices[0].rtt_ms.is_none());
        record_watch(&mut t, "cc", ip, reply);
        assert_eq!((t.devices[0].rtt_ms, t.devices[0].ttl, t.devices[0].ping_hist.len()), (Some(3.0), Some(128), 1));
        // A stale target (the device moved to another address) is ignored.
        record_watch(&mut t, "bb", ip, reply);
        assert!(t.devices.iter().find(|d| d.key == "bb").unwrap().ping_hist.is_empty());
    }

    #[test]
    fn port_scan_stop_is_per_job() {
        let hub = NetHub::new(&egui::Context::default());
        let a = Ipv4Addr::new(192, 168, 1, 10);
        let a_flag = Arc::new(AtomicBool::new(false));
        lock(&hub.ctl.port_jobs).insert(a, a_flag.clone());
        assert!(hub.ports_scanning(a));
        hub.cancel_ports();
        assert!(a_flag.load(Ordering::Relaxed));
        // Starting another scan right after Stop leaves A stopped. (A public address: port_scan refuses it,
        // so nothing is sent.)
        let b = Ipv4Addr::new(203, 0, 113, 7);
        hub.scan_ports(b);
        assert!(a_flag.load(Ordering::Relaxed));
        let deadline = Instant::now() + Duration::from_secs(5);
        while hub.ports_scanning(b) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!hub.ports_scanning(b) && hub.ports_scanning(a));
        assert!(a_flag.load(Ordering::Relaxed));
    }
}
