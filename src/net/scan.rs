//! LAN discovery ("a light nmap for your own network"), device identification and port scans.
//! Only ever scans private IPv4 subnets this PC is directly attached to.
//!
//! A sweep has two phases:
//! 1. Discovering: who answers ARP. Cached neighbors are re-confirmed directly (ResolveIpNetEntry2), every
//!    other address gets one 1-byte UDP datagram to the discard port, which makes Windows ARP for it (up to
//!    3 tries); the neighbor table is harvested every 100 ms. Kicks are paced (≤ 128 addresses in flight,
//!    ~250/s) so the kernel's neighbor cache isn't flooded and Wi-Fi isn't swamped with broadcasts.
//!    Answering ARP = online: many phones ignore ping.
//! 2. Identifying, all at once: ping + reverse DNS per device, one NetBIOS node-status query per device,
//!    one mDNS reverse lookup per device, one DNS-SD browse, one SSDP search (+ the UPnP descriptions it
//!    points to) and a TCP connect probe of a few telltale ports. Results stream into the table as they land.

mod classify;
mod proto;

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};

use super::ScanSink;
use super::known::Store;
use super::model::{
    Device, DeviceTable, LinkKind, Mac, OpenPort, Overview, PortScan, ScanPhase, UpnpInfo, mac_is_random,
};
use super::{oui, ports, probe, resolve};
use classify::Hints;

/// What a sweep will cover.
#[derive(Clone, Debug)]
pub struct ScanTarget {
    pub iface_index: u32,
    pub iface_name: String,
    pub local_ip: Ipv4Addr,
    pub local_mac: Option<Mac>,
    pub network: Ipv4Addr,
    pub prefix: u8,
    pub gateway: Option<Ipv4Addr>,
    /// Addresses to probe (capped for very large subnets).
    pub hosts: Vec<Ipv4Addr>,
    /// Shown to the user, e.g. when the subnet was too large to scan whole.
    pub note: Option<String>,
}

/// Largest number of addresses a sweep covers (a /22).
const MAX_HOSTS: usize = 1024;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn now_unix() -> u64 {
    crate::win::now_unix()
}

/// 10/8, 172.16/12, 192.168/16.
fn is_private(ip: Ipv4Addr) -> bool {
    ip.is_private()
}

fn is_cgnat(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 100 && (64..128).contains(&o[1])
}

fn mask(prefix: u8) -> u32 {
    if prefix == 0 { 0 } else { u32::MAX << (32 - prefix.min(32) as u32) }
}

fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn mac_key(m: &Mac) -> String {
    format!("{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}", m[0], m[1], m[2], m[3], m[4], m[5])
}

fn key_for(ip: Ipv4Addr, mac: Option<Mac>) -> String {
    match mac {
        Some(m) => mac_key(&m),
        None => format!("ip:{ip}"),
    }
}

/// Table keys for newly confirmed (ip, mac) pairs. One MAC can answer for several addresses (VMs bridged over
/// Wi-Fi, range extenders that NAT MACs, secondary IPs): the MAC's own key stays with the address its row
/// already has, every other address gets its own row keyed "mac@ip", so no device hides another.
fn assign_keys(tab: &DeviceTable, list: &[(Ipv4Addr, Mac)]) -> Vec<String> {
    // MAC key -> the address it went to in this batch.
    let mut claimed: HashMap<String, Ipv4Addr> = HashMap::new();
    list.iter()
        .map(|&(ip, mac)| {
            let base = mac_key(&mac);
            let alias = format!("{base}@{ip}");
            let taken = claimed.get(&base).is_some_and(|&c| c != ip);
            let extra = taken
                || match tab.devices.iter().find(|d| d.key == base) {
                    None => false,
                    Some(row) if row.ip == ip => false,
                    // The MAC's row was already confirmed at its own address this sweep (`begin` takes every row
                    // offline), that address answers in this batch too, or this address was an extra one before.
                    // A MAC already known to be shared (it has `mac@ip` rows) doesn't "move": a new address is
                    // one more device behind it (range extender, bridged VMs), not the plain row relocating.
                    Some(row) => {
                        let shared = format!("{base}@");
                        row.online
                            || list.iter().any(|&(i, m)| m == mac && i == row.ip)
                            || tab.devices.iter().any(|d| d.key == alias || d.key.starts_with(&shared))
                    }
                };
            if extra {
                alias
            } else {
                claimed.insert(base.clone(), ip);
                base
            }
        })
        .collect()
}

// ------------------------------------------------------------------ plan

/// Pick the network to scan: the primary interface's private IPv4 subnet. Err explains why not (no LAN, public range…).
pub fn plan(ov: &Overview) -> Result<ScanTarget, String> {
    let primary = ov.primary().ok_or_else(|| "Not connected to a network.".to_string())?;
    // A VPN carrying the default route isn't "your network": fall back to a physical Ethernet / Wi-Fi
    // connection that has a private address, if there is one. A virtual primary is a switch or bridge that
    // holds the LAN itself (Hyper-V external switch, Network Bridge: see `info`), so it is scanned directly.
    let tunnel = matches!(primary.kind, LinkKind::Vpn | LinkKind::Loopback);
    let adapter = if tunnel {
        ov.adapters
            .iter()
            .find(|a| {
                a.up && a.hardware
                    && matches!(a.kind, LinkKind::Ethernet | LinkKind::WiFi)
                    && a.ipv4.iter().any(|(ip, p)| is_private(*ip) && (8..=30).contains(p))
            })
            .ok_or_else(|| {
                "You're connected through a VPN or virtual adapter, so there's no local network to scan.".to_string()
            })?
    } else {
        primary
    };

    // With several addresses (a static alias next to the DHCP one), the one on the gateway's subnet is the LAN.
    let scannable = |&&(ip, p): &&(Ipv4Addr, u8)| is_private(ip) && (8..=30).contains(&p);
    let gw = adapter.gateway_v4();
    let pick = adapter
        .ipv4
        .iter()
        .filter(scannable)
        .find(|(ip, p)| gw.is_some_and(|g| u32::from(g) & mask(*p) == u32::from(*ip) & mask(*p)))
        .or_else(|| adapter.ipv4.iter().find(scannable));
    let Some(&(ip, prefix)) = pick else {
        let v4 = &adapter.ipv4;
        return Err(if v4.is_empty() {
            "This connection has no IPv4 address yet, so there's nothing to scan.".into()
        } else if v4.iter().all(|(ip, _)| ip.is_link_local()) {
            "This PC only has a self-assigned address (169.254.x.x): no router handed it one, so there's no \
             network to scan yet."
                .into()
        } else if v4.iter().any(|(ip, _)| is_cgnat(*ip)) {
            "This connection uses a carrier-grade NAT address (100.64.0.0/10) shared with your provider's other \
             customers. Glassbox only scans private home and office networks."
                .into()
        } else if let Some((ip, _)) = v4.iter().find(|(ip, _)| is_private(*ip)) {
            format!("{ip} is on a point-to-point link with no other devices to find.")
        } else {
            format!(
                "This connection has a public address ({}), so it isn't a private home or office network. \
                 Glassbox only scans private networks.",
                v4[0].0
            )
        });
    };

    let m = mask(prefix);
    let net = u32::from(ip) & m;
    let bcast = net | !m;
    let size = (bcast - net + 1) as u64;
    let usable = |a: u32| a != net && a != bcast;
    let gateway =
        adapter.gateway_v4().filter(|g| u32::from(*g) & m == net && usable(u32::from(*g)) && is_private(*g));

    let (hosts, note): (Vec<Ipv4Addr>, Option<String>) = if size - 2 <= MAX_HOSTS as u64 {
        ((net + 1..bcast).map(Ipv4Addr::from).collect(), None)
    } else {
        // The aligned /22 around this PC, plus the gateway if it lies outside it.
        let block = u32::from(ip) & mask(22);
        let mut hosts: Vec<Ipv4Addr> =
            (block..=block + (MAX_HOSTS as u32 - 1)).filter(|a| usable(*a)).map(Ipv4Addr::from).collect();
        if let Some(g) = gateway {
            if !hosts.contains(&g) {
                hosts.insert(0, g);
            }
        }
        let note = format!(
            "This network has {} addresses; scanned the {} nearest this PC ({} – {}).",
            thousands(size - 2),
            thousands(MAX_HOSTS as u64),
            Ipv4Addr::from(block),
            Ipv4Addr::from(block + MAX_HOSTS as u32 - 1)
        );
        (hosts, Some(note))
    };

    Ok(ScanTarget {
        iface_index: adapter.index,
        iface_name: adapter.name.clone(),
        local_ip: ip,
        local_mac: adapter.mac,
        network: Ipv4Addr::from(net),
        prefix,
        gateway,
        hosts,
        note,
    })
}

// ------------------------------------------------------------------ sweep

/// Share of the progress bar for discovery (identification gets the rest).
const DISCOVERY_SHARE: f32 = 0.6;
/// At most this many addresses waiting for an ARP answer at once.
const KICK_WINDOW: usize = 128;
/// An unanswered kick stops counting against the window after this long.
const IN_FLIGHT_FOR: Duration = Duration::from_millis(500);
/// Kicks per 25 ms tick.
const KICKS_PER_TICK: usize = 16;
/// Windows tries ARP 3 times, a second apart; after this an address is settled either way.
const SETTLE_AFTER: Duration = Duration::from_millis(3300);
const DISCOVERY_LIMIT: Duration = Duration::from_secs(25);

#[derive(Clone, Copy, PartialEq)]
enum Host {
    Waiting,
    /// Being re-confirmed by the resolver pool.
    Resolving,
    Kicked(Instant),
    Done,
}

/// Discovery's share of the progress bar so far. An address counts fully once answered or given up on; one
/// waiting on ARP earns credit as its time runs out, so the bar keeps moving through the quiet tail.
fn discovery_progress(state: &[Host], now: Instant) -> f32 {
    let credit: f32 = state
        .iter()
        .map(|s| match s {
            Host::Waiting => 0.0,
            Host::Resolving => 0.5,
            Host::Kicked(at) => {
                let waited = now.saturating_duration_since(*at).as_secs_f32() / SETTLE_AFTER.as_secs_f32();
                0.2 + 0.8 * waited.min(1.0)
            }
            Host::Done => 1.0,
        })
        .sum();
    DISCOVERY_SHARE * credit / state.len().max(1) as f32
}

/// Expected identification time (drives the progress bar between finished passes).
const IDENTIFY_EXPECTED: Duration = Duration::from_millis(3000);
/// Longest the sweep waits for reverse DNS; later answers still land in the table.
const DNS_BUDGET: Duration = Duration::from_millis(3000);
/// DNS-SD browse listening time, and how long to wait after asking a service type for its instances.
const BROWSE: Duration = Duration::from_millis(1500);
const INSTANCE_WAIT: Duration = Duration::from_millis(1000);
/// SSDP listening time: devices answer within MX = 2 s.
const SSDP_LISTEN: Duration = Duration::from_millis(2200);
/// Most connect attempts the quick port probe makes in one sweep (~3 s at 48 in flight).
const QUICK_PROBE_BUDGET: usize = 480;

/// Evidence per address that the Device model doesn't carry (mDNS models, SSDP servers). Kept between
/// sweeps so a later port scan can re-classify with it; reset at the start of each sweep.
static HINTS: LazyLock<Mutex<HashMap<Ipv4Addr, Hints>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn hints(ip: Ipv4Addr) -> Hints {
    lock(&HINTS).get(&ip).cloned().unwrap_or_default()
}

/// Change one online device and re-classify it.
fn apply_update(sink: &ScanSink, ip: Ipv4Addr, f: impl FnOnce(&mut Device)) {
    let h = hints(ip);
    sink.with(|tab| {
        if let Some(d) = tab.devices.iter_mut().find(|d| d.ip == ip && d.online) {
            f(d);
            classify::apply(d, &h);
        }
    });
}

struct Run<'a> {
    t: &'a ScanTarget,
    sink: &'a ScanSink,
    known: &'a Mutex<Store>,
    cancel: &'a AtomicBool,
    /// The store knew at least one device before this scan, so never-seen devices are "new".
    had_known: bool,
    self_ips: HashSet<Ipv4Addr>,
    hostname: String,
    /// Identification progress units.
    units_total: AtomicUsize,
    units_done: AtomicUsize,
    /// Device changes waiting for the next flush: applied in batches so the table (which the UI may be
    /// sharing, making every write a copy) is written a few times a second, not once per answer.
    pending: Mutex<Vec<(Ipv4Addr, DeviceEdit)>>,
}

type DeviceEdit = Box<dyn FnOnce(&mut Device) + Send>;

/// Discover and identify devices on `target`, streaming results into `sink`. Blocking; honours `cancel`.
/// Sets phase/progress on the table, ends in ScanPhase::Done (or Idle when cancelled).
pub fn sweep(target: &ScanTarget, sink: &ScanSink, known: &Mutex<Store>, cancel: &AtomicBool) {
    let ov = sink.overview();
    let mut self_ips: HashSet<Ipv4Addr> = ov.adapters.iter().flat_map(|a| a.ipv4.iter().map(|(ip, _)| *ip)).collect();
    self_ips.insert(target.local_ip);
    lock(&HINTS).clear();
    let run = Run {
        t: target,
        sink,
        known,
        cancel,
        had_known: !lock(known).is_empty(),
        self_ips,
        hostname: ov.hostname.clone(),
        units_total: AtomicUsize::new(1),
        units_done: AtomicUsize::new(0),
        pending: Mutex::new(Vec::new()),
    };
    run.begin();
    let found = run.discover();
    if !run.cancelled() {
        sink.with(|t| {
            t.phase = ScanPhase::Identifying;
            t.progress = t.progress.max(DISCOVERY_SHARE);
        });
        let mut ips: Vec<Ipv4Addr> = found.keys().copied().collect();
        ips.push(target.local_ip);
        ips.sort();
        run.identify(&ips);
    }
    run.finish();
}

impl Run<'_> {
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// On the scanned subnet, and private (a misconfigured /8 mustn't reach public addresses).
    fn in_subnet(&self, ip: Ipv4Addr) -> bool {
        let m = mask(self.t.prefix);
        let net = u32::from(self.t.network);
        let a = u32::from(ip);
        a & m == net && a != net && a != (net | !m) && is_private(ip)
    }

    /// Reset the table for this scan: previous devices stay, offline until re-confirmed; this PC goes in first.
    fn begin(&self) {
        let t = self.t;
        let now = now_unix();
        let self_key = key_for(t.local_ip, t.local_mac);
        // This PC is recorded in the store by `finish`, like every other device it saw.
        let (self_name, self_first) = {
            let k = lock(self.known);
            (k.name(&self_key), k.first_seen(&self_key).unwrap_or(now))
        };
        self.sink.with(|tab| {
            let same_net = tab.subnet == Some((t.network, t.prefix)) && tab.interface.as_deref() == Some(&t.iface_name);
            if !same_net {
                tab.devices.clear();
            }
            tab.subnet = Some((t.network, t.prefix));
            tab.interface = Some(t.iface_name.clone());
            tab.phase = ScanPhase::Discovering;
            tab.progress = 0.0;
            tab.hosts_total = t.hosts.len() as u32;
            tab.started = Some(Instant::now());
            tab.note = t.note.clone();
            tab.error = None;
            for d in &mut tab.devices {
                d.online = false;
                d.rtt_ms = None;
            }
            let d = upsert(tab, &self_key, t.local_ip, t.local_mac);
            d.is_self = true;
            d.online = true;
            d.last_seen = now;
            d.first_seen = self_first;
            d.custom_name = self_name;
            if !self.hostname.is_empty() {
                d.hostname = Some(self.hostname.clone());
            }
            classify::apply(d, &Hints::default());
            sort(tab);
        });
    }

    /// Add confirmed-online devices to the table (and the known store), with the current progress.
    fn admit(&self, list: &[(Ipv4Addr, Mac)], progress: f32) {
        let now = now_unix();
        // Only this thread admits devices, so the keys can't go stale before the table write below.
        let keys = if list.is_empty() { Vec::new() } else { self.sink.with(|tab| assign_keys(tab, list)) };
        type Names = (Option<String>, Option<String>);
        let info: Vec<(String, Names, u64, bool)> = {
            let mut k = lock(self.known);
            keys.into_iter()
                .map(|key| {
                    let new = k.seen(&key, now, None);
                    let name = k.name(&key);
                    let first = k.first_seen(&key).unwrap_or(now);
                    // Older stores kept vendor fallbacks ("HP device") as labels: those aren't names.
                    let remembered = k.label(&key).filter(|l| !l.ends_with(" device"));
                    (key, (name, remembered), first, new && self.had_known)
                })
                .collect()
        };
        let gw = self.t.gateway;
        self.sink.with(|tab| {
            for ((ip, mac), (key, (name, remembered), first, is_new)) in list.iter().zip(info) {
                let is_self = self.self_ips.contains(ip);
                let d = upsert(tab, &key, *ip, Some(*mac));
                d.online = true;
                d.last_seen = now;
                d.first_seen = first;
                d.custom_name = name;
                d.remembered = remembered;
                d.is_new = (d.is_new || is_new) && !is_self;
                d.is_gateway = Some(*ip) == gw;
                d.is_self = is_self;
                classify::apply(d, &Hints::default());
            }
            tab.progress = tab.progress.max(progress);
            sort(tab);
        });
    }

    fn discover(&self) -> HashMap<Ipv4Addr, Mac> {
        let t = self.t;
        let t0 = Instant::now();
        let mut found: HashMap<Ipv4Addr, Mac> = HashMap::new();
        let mut to_resolve: Vec<Ipv4Addr> = Vec::new();
        for n in probe::neighbor_table() {
            if n.if_index != t.iface_index || !self.in_subnet(n.ip) || self.self_ips.contains(&n.ip) {
                continue;
            }
            match (n.state, n.mac) {
                (probe::NeighborState::Reachable | probe::NeighborState::Permanent, Some(m)) => {
                    found.insert(n.ip, m);
                }
                (probe::NeighborState::Stale | probe::NeighborState::Delay | probe::NeighborState::Probe, Some(_)) => {
                    to_resolve.push(n.ip)
                }
                _ => {}
            }
        }
        // Devices from earlier scans: ask for them directly (answers in milliseconds when present).
        let previous: Vec<Ipv4Addr> = self.sink.with(|tab| tab.devices.iter().filter(|d| !d.is_self).map(|d| d.ip).collect());
        for ip in previous {
            if self.in_subnet(ip) && !found.contains_key(&ip) && !to_resolve.contains(&ip) && !self.self_ips.contains(&ip) {
                to_resolve.push(ip);
            }
        }
        let initial: Vec<(Ipv4Addr, Mac)> = found.iter().map(|(ip, m)| (*ip, *m)).collect();
        self.admit(&initial, 0.0);

        // Per-host state, and the kick order: the /24s that already have devices (and this PC's) first,
        // since DHCP pools are contiguous; then everything else in address order.
        let index: HashMap<Ipv4Addr, usize> = t.hosts.iter().enumerate().map(|(i, ip)| (*ip, i)).collect();
        let resolving: HashSet<Ipv4Addr> = to_resolve.iter().copied().collect();
        let mut state: Vec<Host> = t
            .hosts
            .iter()
            .map(|ip| {
                if self.self_ips.contains(ip) || found.contains_key(ip) {
                    Host::Done
                } else if resolving.contains(ip) {
                    Host::Resolving
                } else {
                    Host::Waiting
                }
            })
            .collect();
        let hot: HashSet<u32> = found
            .keys()
            .chain(to_resolve.iter())
            .chain([t.local_ip].iter())
            .chain(t.gateway.iter())
            .map(|ip| u32::from(*ip) >> 8)
            .collect();
        let mut order: Vec<usize> = (0..t.hosts.len()).filter(|&i| state[i] == Host::Waiting).collect();
        order.sort_by_key(|&i| (!hot.contains(&(u32::from(t.hosts[i]) >> 8)), u32::from(t.hosts[i])));

        let kick = UdpSocket::bind((t.local_ip, 0)).ok();
        if kick.is_none() {
            self.sink.with(|tab| tab.error = Some("Couldn't open a network socket for discovery.".into()));
        }
        let if_index = t.iface_index;

        let next = AtomicUsize::new(0);
        std::thread::scope(|sc| {
            let (tx, rx) = mpsc::channel::<(Ipv4Addr, Option<Mac>)>();
            let workers = to_resolve.len().min(32);
            for _ in 0..workers {
                let (tx, next, to_resolve) = (tx.clone(), &next, &to_resolve);
                spawn_small(sc, move || {
                    loop {
                        if self.cancelled() {
                            break;
                        }
                        let Some(&ip) = to_resolve.get(next.fetch_add(1, Ordering::Relaxed)) else { break };
                        let mac = match probe::resolve(if_index, ip) {
                            Ok(m) => Some(m),
                            // ERROR_BAD_NET_NAME / ERROR_NOT_FOUND: nobody answered.
                            Err(67 | 1168 | 1231) => None,
                            // Anything else (access denied on locked-down PCs…): plain SendARP.
                            Err(_) => probe::arp(ip),
                        };
                        if tx.send((ip, mac)).is_err() {
                            break;
                        }
                    }
                });
            }
            drop(tx);

            let mut pool_done = workers == 0;
            let mut cursor = 0;
            let mut fresh: Vec<(Ipv4Addr, Mac)> = Vec::new();
            let mut last_harvest: Option<Instant> = None;
            let mut last_publish = Instant::now();
            loop {
                if self.cancelled() || t0.elapsed() > DISCOVERY_LIMIT {
                    break;
                }
                // Answers from the resolver pool.
                loop {
                    match rx.try_recv() {
                        Ok((ip, mac)) => {
                            if let Some(&i) = index.get(&ip) {
                                state[i] = Host::Done;
                            }
                            if let Some(m) = mac {
                                if found.insert(ip, m).is_none() {
                                    fresh.push((ip, m));
                                }
                            }
                        }
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => {
                            pool_done = true;
                            for s in state.iter_mut().filter(|s| **s == Host::Resolving) {
                                *s = Host::Done;
                            }
                            break;
                        }
                    }
                }
                // Harvest the neighbor table.
                if last_harvest.is_none_or(|h| h.elapsed() >= Duration::from_millis(100)) {
                    last_harvest = Some(Instant::now());
                    for n in probe::neighbor_table() {
                        if n.if_index != if_index || !self.in_subnet(n.ip) || self.self_ips.contains(&n.ip) {
                            continue;
                        }
                        let slot = index.get(&n.ip).copied();
                        match (n.state, n.mac) {
                            (probe::NeighborState::Reachable | probe::NeighborState::Permanent, Some(m)) => {
                                if found.insert(n.ip, m).is_none() {
                                    fresh.push((n.ip, m));
                                }
                                if let Some(i) = slot {
                                    if state[i] != Host::Resolving {
                                        state[i] = Host::Done;
                                    }
                                }
                            }
                            (probe::NeighborState::Unreachable, _) => {
                                // Ignore the "unreachable" left over from an earlier scan until our kick had time to
                                // turn it back into an ARP attempt.
                                if let Some(i) = slot {
                                    if let Host::Kicked(at) = state[i] {
                                        if at.elapsed() >= Duration::from_millis(300) {
                                            state[i] = Host::Done;
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    for s in state.iter_mut() {
                        if let Host::Kicked(at) = *s {
                            if at.elapsed() >= SETTLE_AFTER {
                                *s = Host::Done;
                            }
                        }
                    }
                }
                // Kick the next addresses, keeping at most KICK_WINDOW unanswered ones in flight.
                if let Some(sock) = &kick {
                    let now = Instant::now();
                    let in_flight = state
                        .iter()
                        .filter(|s| matches!(s, Host::Kicked(at) if now.duration_since(*at) < IN_FLIGHT_FOR))
                        .count();
                    let mut budget = KICK_WINDOW.saturating_sub(in_flight).min(KICKS_PER_TICK);
                    while budget > 0 && cursor < order.len() {
                        let i = order[cursor];
                        cursor += 1;
                        if state[i] != Host::Waiting {
                            continue;
                        }
                        let _ = sock.send_to(&[0u8], (t.hosts[i], 9));
                        state[i] = Host::Kicked(now);
                        budget -= 1;
                    }
                } else {
                    for s in state.iter_mut().filter(|s| **s == Host::Waiting) {
                        *s = Host::Done;
                    }
                }
                let all_done = state.iter().all(|s| *s == Host::Done) && pool_done;
                if all_done || last_publish.elapsed() >= Duration::from_millis(150) {
                    last_publish = Instant::now();
                    self.admit(&fresh, discovery_progress(&state, Instant::now()));
                    fresh.clear();
                }
                if all_done {
                    break;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            if !fresh.is_empty() {
                self.admit(&fresh, 0.0);
            }
        });
        found
    }

    // -------------------------------------------------------------- identification

    /// Queue a change to one online device; `flush` applies it and re-classifies the device.
    fn update(&self, ip: Ipv4Addr, f: impl FnOnce(&mut Device) + Send + 'static) {
        lock(&self.pending).push((ip, Box::new(f)));
    }

    fn unit_done(&self) {
        self.units_done.fetch_add(1, Ordering::Relaxed);
    }

    /// Apply queued changes and move the progress bar: finished work and elapsed time against the expected
    /// duration, half and half, so it keeps moving between finished passes.
    fn flush(&self, started: Instant) {
        let batch = std::mem::take(&mut *lock(&self.pending));
        let hints: HashMap<Ipv4Addr, Hints> = {
            let all = lock(&HINTS);
            batch.iter().filter_map(|(ip, _)| Some((*ip, all.get(ip)?.clone()))).collect()
        };
        let total = self.units_total.load(Ordering::Relaxed).max(1) as f32;
        let done = self.units_done.load(Ordering::Relaxed) as f32;
        let by_time = (started.elapsed().as_secs_f32() / IDENTIFY_EXPECTED.as_secs_f32()).min(1.0);
        let f = (0.5 * (done / total).min(1.0) + 0.5 * by_time).min(0.97);
        let p = DISCOVERY_SHARE + (1.0 - DISCOVERY_SHARE) * f;
        let none = Hints::default();
        self.sink.with(|tab| {
            let mut touched: Vec<Ipv4Addr> = Vec::new();
            for (ip, edit) in batch {
                if let Some(d) = tab.devices.iter_mut().find(|d| d.ip == ip && d.online) {
                    edit(d);
                    if !touched.contains(&ip) {
                        touched.push(ip);
                    }
                }
            }
            for ip in touched {
                if let Some(d) = tab.devices.iter_mut().find(|d| d.ip == ip && d.online) {
                    classify::apply(d, hints.get(&ip).unwrap_or(&none));
                }
            }
            tab.progress = tab.progress.max(p);
        });
    }

    fn identify(&self, ips: &[Ipv4Addr]) {
        if ips.is_empty() {
            return;
        }
        let started = Instant::now();
        let dns_list: Vec<Ipv4Addr> = ips.iter().copied().filter(|ip| !self.self_ips.contains(ip)).collect();
        // Units: a ping and a reverse lookup per device, plus the five protocol passes.
        self.units_total.store(ips.len() + dns_list.len() + 5, Ordering::Relaxed);
        let dns_done = reverse_dns(self.sink, dns_list.clone());
        let ipset: HashSet<Ipv4Addr> = ips.iter().copied().collect();
        let next = AtomicUsize::new(0);
        let running = AtomicUsize::new(0);
        std::thread::scope(|sc| {
            let (running, next, ipset) = (&running, &next, &ipset);
            task(sc, running, || {
                self.netbios(ips);
                self.unit_done();
            });
            task(sc, running, || {
                self.mdns_reverse(ips);
                self.unit_done();
            });
            task(sc, running, || {
                self.dnssd(ipset);
                self.unit_done();
            });
            task(sc, running, || {
                self.ssdp(ipset);
                self.unit_done();
            });
            task(sc, running, || {
                self.quick_ports(ips);
                self.unit_done();
            });
            for _ in 0..ips.len().min(32) {
                task(sc, running, move || {
                    while !self.cancelled() {
                        let Some(&ip) = ips.get(next.fetch_add(1, Ordering::Relaxed)) else { break };
                        self.ping(ip);
                        self.unit_done();
                    }
                });
            }
            // Reverse DNS runs detached so a slow resolver can't hold the scan; wait for it only so long.
            task(sc, running, move || {
                let deadline = started + DNS_BUDGET;
                for _ in 0..dns_list.len() {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() || self.cancelled() || dns_done.recv_timeout(left).is_err() {
                        break;
                    }
                    self.unit_done();
                }
            });
            // Apply results and keep the progress bar moving while the passes run.
            while running.load(Ordering::Acquire) > 0 {
                std::thread::sleep(Duration::from_millis(150));
                self.flush(started);
            }
        });
        self.flush(started);
    }

    /// One ICMP echo for round-trip time and TTL (the TTL hints at the OS).
    fn ping(&self, ip: Ipv4Addr) {
        if self.self_ips.contains(&ip) {
            return;
        }
        if let Some(r) = probe::ping(IpAddr::V4(ip), 900) {
            self.update(ip, move |d| {
                d.rtt_ms = Some(r.rtt_ms);
                d.ttl = Some(r.ttl);
            });
        }
    }

    /// NetBIOS node status (UDP 137) to every device from one socket.
    fn netbios(&self, ips: &[Ipv4Addr]) {
        let Some(sock) = proto::udp_on(self.t.local_ip, None) else { return };
        for (i, ip) in ips.iter().enumerate() {
            let _ = sock.send_to(&proto::netbios_query(0x4700 + i as u16), (*ip, 137));
        }
        let mut pending: HashSet<Ipv4Addr> = ips.iter().copied().collect();
        let deadline = Instant::now() + Duration::from_millis(1200);
        proto::recv_until(&sock, deadline, &|| self.cancelled(), |from, msg| {
            if pending.remove(&from) {
                if let Some(name) = proto::netbios_name(msg) {
                    self.update(from, move |d| d.netbios = Some(name));
                }
            }
            pending.is_empty()
        });
    }

    /// mDNS reverse lookup ("x.x.x.x.in-addr.arpa" PTR) sent unicast to each device's port 5353.
    /// The ephemeral source port makes it a legacy query, so the device answers us directly.
    fn mdns_reverse(&self, ips: &[Ipv4Addr]) {
        let Some(sock) = proto::udp_on(self.t.local_ip, None) else { return };
        let mut want: HashMap<String, Ipv4Addr> = HashMap::new();
        for (i, ip) in ips.iter().enumerate() {
            let name = proto::reverse_name(*ip);
            let q = proto::dns_query(0x6d00 + i as u16, &[(&name, proto::TYPE_PTR)]);
            let _ = sock.send_to(&q, (*ip, proto::MDNS_PORT));
            want.insert(name.to_ascii_lowercase(), *ip);
        }
        let mut pending: HashSet<Ipv4Addr> = ips.iter().copied().collect();
        let deadline = Instant::now() + Duration::from_millis(1200);
        proto::recv_until(&sock, deadline, &|| self.cancelled(), |from, msg| {
            for r in proto::dns_records(msg).unwrap_or_default() {
                let proto::RData::Ptr(target) = &r.data else { continue };
                let Some(&ip) = want.get(&proto::join(&r.name).to_ascii_lowercase()) else { continue };
                if ip != from {
                    continue;
                }
                let host = proto::join(target);
                if clean_host(&host).is_some() {
                    pending.remove(&ip);
                    // A friendly Bonjour name from DNS-SD may already be there; keep it.
                    self.update(ip, move |d| {
                        if d.mdns.as_deref().is_none_or(|m| m.ends_with(".local")) {
                            d.mdns = Some(host);
                        }
                    });
                }
            }
            pending.is_empty()
        });
    }

    /// One DNS-SD browse for the service types each device offers. Each new type is asked for its instances
    /// right away; those carry friendly names, models and host names.
    fn dnssd(&self, ips: &HashSet<Ipv4Addr>) {
        let Some(sock) = proto::udp_on(self.t.local_ip, Some(255)) else { return };
        let q = proto::dns_query(0, &[("_services._dns-sd._udp.local", proto::TYPE_PTR)]);
        if sock.send_to(&q, (proto::MDNS_GROUP, proto::MDNS_PORT)).is_err() {
            return;
        }
        let started = Instant::now();
        let mut asked: HashSet<String> = HashSet::new();
        let mut last_ask: Option<Instant> = None;
        let mut seen: HashMap<Ipv4Addr, Seen> = HashMap::new();
        let mut buf = vec![0u8; 9000];
        while !self.cancelled() {
            let end = (started + BROWSE).max(last_ask.map_or(started, |t| t + INSTANCE_WAIT));
            if Instant::now() >= end {
                break;
            }
            let Some((from, n)) = proto::recv_slice(&sock, end, &mut buf) else { continue };
            let recs = proto::dns_records(&buf[..n]).unwrap_or_default();
            let mut new_types: Vec<String> = Vec::new();
            let mut device_types: Vec<String> = Vec::new();
            for r in &recs {
                let proto::RData::Ptr(t) = &r.data else { continue };
                if !proto::join(&r.name).eq_ignore_ascii_case("_services._dns-sd._udp.local") {
                    continue;
                }
                let Some(ty) = service_type(t) else { continue };
                device_types.push(ty.clone());
                if asked.len() < 32 && asked.insert(ty.clone()) {
                    new_types.push(ty);
                }
            }
            if !device_types.is_empty() && ips.contains(&from) {
                self.update(from, move |d| merge_services(&mut d.services, device_types));
            }
            for chunk in new_types.chunks(8) {
                let names: Vec<String> = chunk.iter().map(|t| format!("{t}.local")).collect();
                let qs: Vec<(&str, u16)> = names.iter().map(|n| (n.as_str(), proto::TYPE_PTR)).collect();
                if sock.send_to(&proto::dns_query(0, &qs), (proto::MDNS_GROUP, proto::MDNS_PORT)).is_ok() {
                    last_ask = Some(Instant::now());
                }
            }
            collect_instances(&recs, from, ips, &mut seen);
        }
        for (ip, s) in seen {
            if let Some((_, m)) = &s.model {
                lock(&HINTS).entry(ip).or_default().model = Some(m.clone());
            }
            self.update(ip, move |d| {
                // Friendly Bonjour names beat host names ("John's MacBook Pro" vs "Johns-MacBook-Pro.local").
                if let Some((_, n)) = s.name {
                    d.mdns = Some(n);
                } else if d.mdns.is_none() {
                    d.mdns = s.host;
                }
            });
        }
    }

    /// One SSDP M-SEARCH. Each responder's UPnP description is fetched as soon as its LOCATION arrives.
    fn ssdp(&self, ips: &HashSet<Ipv4Addr>) {
        let Some(sock) = proto::udp_on(self.t.local_ip, Some(2)) else { return };
        if sock.send_to(proto::ssdp_search(), (proto::SSDP_GROUP, proto::SSDP_PORT)).is_err() {
            return;
        }
        let deadline = Instant::now() + SSDP_LISTEN;
        let (job_tx, job_rx) = mpsc::channel::<(Ipv4Addr, String)>();
        let job_rx = Mutex::new(job_rx);
        std::thread::scope(|sc| {
            for _ in 0..6 {
                let job_rx = &job_rx;
                spawn_small(sc, move || {
                    loop {
                        let job = lock(job_rx).recv();
                        let Ok((ip, loc)) = job else { break };
                        if self.cancelled() {
                            continue;
                        }
                        if let Some(info) = self.describe(ip, &loc) {
                            self.update(ip, move |d| {
                                if let Some(dt) = &info.device_type {
                                    merge_services(&mut d.services, vec![dt.clone()]);
                                }
                                d.upnp = Some(info);
                            });
                        }
                    }
                });
            }
            let mut asked: HashSet<Ipv4Addr> = HashSet::new();
            let mut types: HashMap<Ipv4Addr, HashSet<String>> = HashMap::new();
            proto::recv_until(&sock, deadline, &|| self.cancelled(), |from, msg| {
                if !ips.contains(&from) {
                    return false;
                }
                let Some(r) = proto::ssdp_parse(msg) else { return false };
                if let Some(loc) = r.location {
                    if asked.insert(from) {
                        let _ = job_tx.send((from, loc));
                    }
                }
                if let Some(st) = r.st.filter(|s| s.to_ascii_lowercase().contains(":device:")) {
                    if types.entry(from).or_default().insert(st.clone()) {
                        self.update(from, move |d| merge_services(&mut d.services, vec![st]));
                    }
                }
                if let Some(server) = r.server {
                    lock(&HINTS).entry(from).or_default().server.get_or_insert(server);
                }
                false
            });
            drop(job_tx);
        });
    }

    /// Fetch a UPnP description, only from the responding device itself.
    fn describe(&self, ip: Ipv4Addr, loc: &str) -> Option<UpnpInfo> {
        let (host, port, path) = proto::parse_http_url(loc)?;
        if host != ip || !self.in_subnet(host) {
            return None;
        }
        let body = proto::http_get(host, port, &path, Duration::from_millis(1500), 64 * 1024)?;
        let mut info = proto::upnp_info(&body)?;
        if let Some(n) = info.friendly_name.take() {
            info.friendly_name = clean_upnp_name(&n, ip);
        }
        Some(info)
    }

    /// Connect probe of a few telltale ports on every device.
    fn quick_ports(&self, ips: &[Ipv4Addr]) {
        // Port-major order spreads each burst across devices; big networks get fewer ports per device.
        let per_device = (QUICK_PROBE_BUDGET / ips.len().max(1)).clamp(6, ports::QUICK_LIST.len());
        let probed: Vec<u16> = ports::QUICK_LIST[..per_device].to_vec();
        let jobs: Vec<(Ipv4Addr, u16)> = probed.iter().flat_map(|p| ips.iter().map(move |ip| (*ip, *p))).collect();
        let open: Mutex<HashMap<Ipv4Addr, Vec<u16>>> = Mutex::new(HashMap::new());
        let next = AtomicUsize::new(0);
        std::thread::scope(|sc| {
            for _ in 0..jobs.len().min(48) {
                let (jobs, next, open) = (&jobs, &next, &open);
                spawn_small(sc, move || {
                    while !self.cancelled() {
                        let Some(&(ip, port)) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) else { break };
                        if TcpStream::connect_timeout(&SocketAddr::from((ip, port)), Duration::from_millis(300)).is_ok() {
                            lock(open).entry(ip).or_default().push(port);
                            self.update(ip, move |d| merge_ports(d, &[port], &[], None));
                        }
                    }
                });
            }
        });
        if self.cancelled() {
            return;
        }
        // Authoritative for the probed ports: drop ones a previous scan saw open that are closed now.
        let open = open.into_inner().unwrap_or_else(|e| e.into_inner());
        for ip in ips {
            let now_open = open.get(ip).cloned().unwrap_or_default();
            let probed = probed.clone();
            self.update(*ip, move |d| merge_ports(d, &now_open, &probed, None));
        }
    }

    /// Record the sightings with their final names, save the store, sort and close the scan.
    fn finish(&self) {
        let now = now_unix();
        let cancelled = self.cancelled();
        // Only names the devices announced themselves: a sweep that missed a name must not replace the
        // remembered one with a vendor fallback ("Sonos device").
        let labels: Vec<(String, String)> = self.sink.with(|tab| {
            tab.devices
                .iter()
                .filter(|d| d.online && !d.key.starts_with("ip:"))
                .filter_map(|d| Some((d.key.clone(), d.discovered_name()?)))
                .filter(|(_, label)| label.parse::<Ipv4Addr>().is_err())
                .collect()
        });
        let snapshot = {
            let mut k = lock(self.known);
            for (key, label) in &labels {
                k.seen(key, now, Some(label));
            }
            k.snapshot()
        };
        // File I/O without the store's lock: a rename on the UI thread must never wait for the disk.
        if let Some(s) = snapshot {
            s.write();
        }
        self.sink.with(|tab| {
            sort(tab);
            if cancelled {
                tab.phase = ScanPhase::Idle;
                tab.progress = 0.0;
            } else {
                tab.phase = ScanPhase::Done;
                tab.progress = 1.0;
                tab.finished = Some(now);
            }
        });
    }
}

/// What DNS-SD said about one device.
#[derive(Default)]
struct Seen {
    /// (priority, friendly instance name)
    name: Option<(u8, String)>,
    host: Option<String>,
    model: Option<(u8, String)>,
}

/// Instance PTRs (with their SRV / TXT / A records) from one DNS-SD response, credited to the device that owns
/// them: the A record of the SRV target when present (a sleep proxy may answer for another device), else the sender.
fn collect_instances(recs: &[proto::Record], from: Ipv4Addr, ips: &HashSet<Ipv4Addr>, seen: &mut HashMap<Ipv4Addr, Seen>) {
    let by_name = |pick: &dyn Fn(&proto::RData) -> bool| -> HashMap<String, &proto::RData> {
        recs.iter().filter(|r| pick(&r.data)).map(|r| (proto::join(&r.name).to_ascii_lowercase(), &r.data)).collect()
    };
    let a = by_name(&|d| matches!(d, proto::RData::A(_)));
    let srv = by_name(&|d| matches!(d, proto::RData::Srv { .. }));
    let txt = by_name(&|d| matches!(d, proto::RData::Txt(_)));
    for r in recs {
        let proto::RData::Ptr(inst) = &r.data else { continue };
        let Some(ty) = service_type(&r.name) else { continue };
        if inst.len() < 4 || ty == "_dns-sd._udp" {
            continue;
        }
        let inst_key = proto::join(inst).to_ascii_lowercase();
        let host = match srv.get(&inst_key) {
            Some(proto::RData::Srv { target, .. }) => Some(target.clone()),
            _ => None,
        };
        let owner = host
            .as_ref()
            .and_then(|h| match a.get(&h.to_ascii_lowercase()) {
                Some(proto::RData::A(ip)) => Some(*ip),
                _ => None,
            })
            .filter(|ip| ips.contains(ip))
            .unwrap_or(from);
        if !ips.contains(&owner) {
            continue;
        }
        let e = seen.entry(owner).or_default();
        let txt: &[String] = match txt.get(&inst_key) {
            Some(proto::RData::Txt(t)) => t,
            _ => &[],
        };
        let prio = instance_priority(&ty);
        if let Some(name) = friendly_instance(&ty, &inst[0], txt) {
            if e.name.as_ref().is_none_or(|(p, _)| prio < *p) {
                e.name = Some((prio, name));
            }
        }
        if let Some(h) = host.filter(|h| clean_host(h).is_some()) {
            e.host.get_or_insert(h);
        }
        if let Some(m) = txt_model(&ty, txt) {
            if e.model.as_ref().is_none_or(|(p, _)| prio < *p) {
                e.model = Some((prio, m));
            }
        }
    }
}

/// Reverse DNS for each address on a detached thread (≤ 8 lookups at once). Names land in the table whenever
/// they arrive, even after the sweep finished. The receiver gets one message per finished lookup.
fn reverse_dns(sink: &ScanSink, ips: Vec<Ipv4Addr>) -> mpsc::Receiver<()> {
    let (tx, rx) = mpsc::channel();
    let sink = sink.clone();
    let _ = std::thread::Builder::new().name("glassbox-scan-dns".into()).stack_size(256 * 1024).spawn(move || {
        let next = AtomicUsize::new(0);
        std::thread::scope(|sc| {
            for _ in 0..ips.len().min(8) {
                let (ips, next, sink, tx) = (&ips, &next, &sink, tx.clone());
                spawn_small(sc, move || {
                    while let Some(&ip) = ips.get(next.fetch_add(1, Ordering::Relaxed)) {
                        let name = resolve::reverse(IpAddr::V4(ip)).map(|n| n.trim().trim_end_matches('.').to_owned());
                        if let Some(name) = name.filter(|n| !n.is_empty() && n.parse::<IpAddr>().is_err()) {
                            apply_update(sink, ip, |d| d.hostname = Some(name));
                        }
                        let _ = tx.send(());
                    }
                });
            }
        });
    });
    rx
}

/// Run `f` on a scoped worker, counted in `running` until it returns.
fn task<'scope, F>(sc: &'scope std::thread::Scope<'scope, '_>, running: &'scope AtomicUsize, f: F)
where
    F: FnOnce() + Send + 'scope,
{
    running.fetch_add(1, Ordering::AcqRel);
    let started = spawn_small(sc, move || {
        f();
        running.fetch_sub(1, Ordering::AcqRel);
    });
    if !started {
        running.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Find a device by key (or upgrade an IP-keyed one that now has a MAC), else add it. Fills ip/mac/vendor.
fn upsert<'a>(tab: &'a mut DeviceTable, key: &str, ip: Ipv4Addr, mac: Option<Mac>) -> &'a mut Device {
    let ip_key = format!("ip:{ip}");
    let i = match tab.devices.iter().position(|d| d.key == key) {
        Some(i) => i,
        None => match tab.devices.iter().position(|d| d.key == ip_key && mac.is_some()) {
            Some(i) => i,
            None => {
                tab.devices.push(Device { key: key.to_owned(), ip, ..Default::default() });
                tab.devices.len() - 1
            }
        },
    };
    // Someone else held this IP before: it's gone now (or moved).
    for (j, o) in tab.devices.iter_mut().enumerate() {
        if j != i && o.ip == ip {
            o.online = false;
        }
    }
    let d = &mut tab.devices[i];
    d.key = key.to_owned();
    d.ip = ip;
    if let Some(m) = mac {
        d.mac = Some(m);
        d.randomized_mac = mac_is_random(&m);
        d.vendor = if d.randomized_mac { None } else { oui::vendor(&m) };
    }
    d
}

/// Gateway, this PC, then by address (online first when two share one).
fn sort(tab: &mut DeviceTable) {
    tab.devices.sort_by_key(|d| (!d.is_gateway, !d.is_self, u32::from(d.ip), !d.online));
}

fn merge_services(into: &mut Vec<String>, add: Vec<String>) {
    for s in add {
        if !into.iter().any(|x| x.eq_ignore_ascii_case(&s)) {
            into.push(s);
        }
    }
    into.sort_by_key(|s| (s.starts_with("urn:"), s.to_ascii_lowercase()));
}

/// Set the open ports among `probed` to exactly `open` (other ports untouched); keep or set banners.
fn merge_ports(d: &mut Device, open: &[u16], probed: &[u16], banners: Option<&HashMap<u16, String>>) {
    d.ports.retain(|p| !probed.contains(&p.port) || open.contains(&p.port));
    for &port in open {
        let banner = banners.and_then(|b| b.get(&port)).cloned();
        match d.ports.iter_mut().find(|p| p.port == port) {
            Some(p) => {
                if banner.is_some() {
                    p.banner = banner;
                }
            }
            None => d.ports.push(OpenPort { port, service: ports::name(port).unwrap_or(""), banner }),
        }
    }
    d.ports.sort_by_key(|p| p.port);
    d.ports.dedup_by_key(|p| p.port);
}

/// "Johns-iPhone.local" is a usable host name; "6d4c1f0a-…​.local" or "Android.local" aren't.
fn clean_host(h: &str) -> Option<&str> {
    let first = h.trim_end_matches('.').split('.').next()?;
    if first.is_empty() || first.len() > 63 || looks_like_id(first) || first.eq_ignore_ascii_case("android") {
        return None;
    }
    Some(first)
}

/// UUIDs, serial numbers and MAC-ish strings make bad names: 12+ hex digits in a row (ignoring - and :),
/// or mostly hex overall.
fn looks_like_id(s: &str) -> bool {
    let mut run = 0;
    let mut longest = 0;
    for c in s.chars() {
        if c.is_ascii_hexdigit() {
            run += 1;
            longest = longest.max(run);
        } else if c != '-' && c != ':' {
            run = 0;
        }
    }
    let hex = s.chars().filter(|c| c.is_ascii_hexdigit()).count();
    longest >= 12 || (s.len() >= 24 && hex * 10 >= s.len() * 7)
}

/// ["_airplay", "_tcp", "local"] -> "_airplay._tcp".
fn service_type(labels: &[String]) -> Option<String> {
    let n = labels.len();
    if n < 3 || !labels[n - 1].eq_ignore_ascii_case("local") {
        return None;
    }
    let (svc, proto) = (&labels[n - 3], &labels[n - 2]);
    let proto_ok = proto.eq_ignore_ascii_case("_tcp") || proto.eq_ignore_ascii_case("_udp");
    if !svc.starts_with('_') || !proto_ok || svc.len() > 40 {
        return None;
    }
    Some(format!("{}.{}", svc.to_ascii_lowercase(), proto.to_ascii_lowercase()))
}

/// Which service's instance name makes the best device name (lower is better).
fn instance_priority(ty: &str) -> u8 {
    match ty {
        "_airplay._tcp" => 0,
        "_googlecast._tcp" => 1,
        "_companion-link._tcp" => 2,
        "_raop._tcp" => 3,
        "_device-info._tcp" => 4,
        "_ipp._tcp" | "_ipps._tcp" | "_printer._tcp" | "_pdl-datastream._tcp" => 5,
        "_smb._tcp" | "_afpovertcp._tcp" | "_adisk._tcp" => 6,
        "_hap._tcp" | "_hap._udp" => 7,
        "_sonos._tcp" => 3,
        "_spotify-connect._tcp" => 8,
        _ => 20,
    }
}

/// A human instance name. Cast devices put theirs in TXT "fn"; AirPlay audio and Sonos use "ID@Name";
/// Spotify's generated "SpZc-…" names aren't names.
fn friendly_instance(ty: &str, instance: &str, txt: &[String]) -> Option<String> {
    if instance_priority(ty) >= 20 {
        return None;
    }
    let name = match ty {
        "_googlecast._tcp" => proto::txt_get(txt, "fn")?,
        _ => match instance.split_once('@') {
            Some((id, n)) if looks_like_id(id) || id.starts_with("RINCON_") => n,
            _ => instance,
        },
    };
    let name = name.trim();
    let ok = !name.is_empty()
        && name.len() <= 80
        && !looks_like_id(name)
        && !name.starts_with("SpZc-")
        && !name.chars().any(char::is_control);
    ok.then(|| name.to_owned())
}

/// Tidy UPnP friendly names: Sonos says "192.168.1.27 - Sonos One - RINCON_…" (keep "Sonos One"),
/// others embed their IP or serial.
fn clean_upnp_name(n: &str, ip: Ipv4Addr) -> Option<String> {
    let ip_s = ip.to_string();
    let parts: Vec<&str> = n
        .split(" - ")
        .map(str::trim)
        .filter(|p| !p.is_empty() && *p != ip_s && !p.starts_with("RINCON_") && !looks_like_id(p))
        .collect();
    let out = parts.join(" - ");
    let out = out.trim_matches(|c: char| c == '-' || c.is_whitespace()).to_owned();
    (!out.is_empty() && out.parse::<Ipv4Addr>().is_err()).then_some(out)
}

/// Model strings from TXT records: Apple model identifiers, Cast "md", printer "ty".
fn txt_model(ty: &str, txt: &[String]) -> Option<String> {
    let key = match ty {
        "_device-info._tcp" | "_airplay._tcp" => "model",
        "_raop._tcp" => "am",
        "_googlecast._tcp" => "md",
        "_ipp._tcp" | "_ipps._tcp" | "_printer._tcp" | "_pdl-datastream._tcp" => "ty",
        _ => return None,
    };
    proto::txt_get(txt, key).filter(|m| m.len() <= 80).map(str::to_owned)
}

/// Scoped thread with a small stack (the scan uses dozens of short-lived workers).
/// False when the OS refused a thread: callers must not wait for work it would have done.
fn spawn_small<'scope, F>(sc: &'scope std::thread::Scope<'scope, '_>, f: F) -> bool
where
    F: FnOnce() + Send + 'scope,
{
    let b = std::thread::Builder::new().name("glassbox-scan-worker".into()).stack_size(256 * 1024);
    b.spawn_scoped(sc, f).is_ok()
}

// ------------------------------------------------------------------ port scan

/// Concurrent connects during a port scan: gentle enough that small devices don't drop SYNs.
const PORT_WORKERS: usize = 32;

/// Full TCP port scan of one device (ports::SCAN_LIST), streaming into the device's `ports` / `port_scan`.
/// Refuses addresses outside private ranges. Blocking; honours `cancel`.
pub fn port_scan(ip: Ipv4Addr, sink: &ScanSink, cancel: &AtomicBool) {
    let ov = sink.overview();
    let attached = ov.adapters.iter().flat_map(|a| a.ipv4.iter()).any(|(a, p)| {
        let m = mask(*p);
        *p >= 8 && u32::from(*a) & m == u32::from(ip) & m
    });
    let scanned = sink.with(|t| t.subnet).is_some_and(|(net, p)| u32::from(ip) & mask(p) == u32::from(net));
    if !is_private(ip) || ip.is_broadcast() || ip.is_unspecified() || !(attached || scanned) {
        return;
    }
    let total = ports::SCAN_LIST.len() as u16;
    let set_state = |s: PortScan| {
        sink.with(|t| {
            if let Some(d) = t.devices.iter_mut().find(|d| d.ip == ip) {
                d.port_scan = s;
            }
        })
    };
    set_state(PortScan::Running { done: 0, total });

    // Ports already known open (quick probe, earlier scans) get a second, slower look before being dropped:
    // a busy device can miss a SYN in a burst.
    let known_open: Vec<u16> =
        sink.with(|t| t.devices.iter().find(|d| d.ip == ip).map(|d| d.ports.iter().map(|p| p.port).collect()))
            .unwrap_or_default();

    let done = AtomicUsize::new(0);
    let next = AtomicUsize::new(0);
    let found: Mutex<Vec<(u16, Option<String>)>> = Mutex::new(Vec::new());
    let mut reported = 0usize;
    std::thread::scope(|sc| {
        let mut workers = 0;
        for _ in 0..PORT_WORKERS {
            let (done, next, found) = (&done, &next, &found);
            workers += spawn_small(sc, move || {
                while !cancel.load(Ordering::Relaxed) {
                    let Some(&(port, _)) = ports::SCAN_LIST.get(next.fetch_add(1, Ordering::Relaxed)) else { break };
                    if let Ok(s) = TcpStream::connect_timeout(&SocketAddr::from((ip, port)), Duration::from_millis(400)) {
                        let b = banner(s, ip, port);
                        lock(found).push((port, b));
                    }
                    done.fetch_add(1, Ordering::Relaxed);
                }
            }) as usize;
        }
        // Stream progress and open ports every 100 ms.
        while workers > 0 {
            std::thread::sleep(Duration::from_millis(100));
            let d = done.load(Ordering::Relaxed);
            let new: Vec<(u16, Option<String>)> = lock(&found)[reported..].to_vec();
            reported += new.len();
            sink.with(|t| {
                if let Some(dev) = t.devices.iter_mut().find(|x| x.ip == ip) {
                    if !new.is_empty() {
                        let open: Vec<u16> = new.iter().map(|(p, _)| *p).collect();
                        let banners: HashMap<u16, String> =
                            new.iter().filter_map(|(p, b)| Some((*p, b.clone()?))).collect();
                        merge_ports(dev, &open, &[], Some(&banners));
                        dev.online = true;
                        dev.last_seen = now_unix();
                    }
                    dev.port_scan = PortScan::Running { done: (d as u16).min(total), total };
                }
            });
            if d >= total as usize || cancel.load(Ordering::Relaxed) {
                break;
            }
        }
    });
    let mut found = found.into_inner().unwrap_or_else(|e| e.into_inner());
    let cancelled = cancel.load(Ordering::Relaxed) && done.load(Ordering::Relaxed) < total as usize;
    if !cancelled {
        // Second look at previously open ports that didn't answer.
        for &port in &known_open {
            if cancel.load(Ordering::Relaxed) || found.iter().any(|(p, _)| *p == port) {
                continue;
            }
            if let Ok(s) = TcpStream::connect_timeout(&SocketAddr::from((ip, port)), Duration::from_millis(1000)) {
                found.push((port, banner(s, ip, port)));
            }
        }
    }
    let scanned: Vec<u16> = ports::SCAN_LIST.iter().map(|(p, _)| *p).collect();
    let open: Vec<u16> = found.iter().map(|(p, _)| *p).collect();
    let banners: HashMap<u16, String> = found.iter().filter_map(|(p, b)| Some((*p, b.clone()?))).collect();
    let h = hints(ip);
    sink.with(|t| {
        if let Some(d) = t.devices.iter_mut().find(|d| d.ip == ip) {
            if cancelled {
                merge_ports(d, &open, &[], Some(&banners));
                d.port_scan = PortScan::NotScanned;
            } else {
                merge_ports(d, &open, &scanned, Some(&banners));
                d.port_scan = PortScan::Done { at: now_unix() };
            }
            // New open ports (9100, 62078…) and banners sharpen the guess.
            classify::apply(d, &h);
        }
    });
}

/// Read what an open service volunteers (≤ 600 ms): the first line, or the Server header for HTTP / RTSP.
fn banner(mut s: TcpStream, ip: Ipv4Addr, port: u16) -> Option<String> {
    if ports::is_tls(port) {
        return None;
    }
    let deadline = Instant::now() + Duration::from_millis(600);
    let http = ports::is_http(port);
    let rtsp = ports::is_rtsp(port);
    let _ = s.set_write_timeout(Some(Duration::from_millis(300)));
    if http {
        s.write_all(format!("HEAD / HTTP/1.0\r\nHost: {ip}\r\n\r\n").as_bytes()).ok()?;
    } else if rtsp {
        s.write_all(format!("OPTIONS rtsp://{ip}:{port}/ RTSP/1.0\r\nCSeq: 1\r\n\r\n").as_bytes()).ok()?;
    }
    let mut data = Vec::with_capacity(1024);
    let mut buf = [0u8; 1024];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left < Duration::from_millis(5) || s.set_read_timeout(Some(left)).is_err() {
            break;
        }
        match s.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                data.extend_from_slice(&buf[..n]);
                let complete = if http || rtsp {
                    data.windows(4).any(|w| w == b"\r\n\r\n")
                } else {
                    data.contains(&b'\n')
                };
                if complete || data.len() >= 4096 {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let _ = s.shutdown(std::net::Shutdown::Both);
    if data.is_empty() {
        return None;
    }
    let text = String::from_utf8_lossy(&data);
    if http || rtsp {
        return text
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.trim().eq_ignore_ascii_case("server").then(|| v.trim().to_owned())
            })
            .and_then(|v| printable(&v));
    }
    printable(text.lines().next().unwrap_or(""))
}

/// Keep a banner only if it's mostly readable text; trimmed to 120 chars.
fn printable(s: &str) -> Option<String> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let good = s.chars().filter(|c| (' '..='~').contains(c)).count();
    if good < 3 || good * 10 < s.chars().count() * 9 {
        return None;
    }
    let out: String = s.chars().filter(|c| (' '..='~').contains(c)).take(120).collect();
    Some(out.trim().to_owned()).filter(|o| !o.is_empty())
}

// ------------------------------------------------------------------ wake

/// Send a Wake-on-LAN magic packet.
pub fn wake(mac: Mac, broadcast: Option<Ipv4Addr>) -> Result<(), String> {
    if mac == [0; 6] || mac[0] & 1 != 0 {
        return Err("That isn't a device's hardware address.".into());
    }
    let mut pkt = [0xFFu8; 102];
    for i in 0..16 {
        pkt[6 + i * 6..12 + i * 6].copy_from_slice(&mac);
    }
    let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).map_err(|e| format!("Couldn't open a socket: {e}"))?;
    sock.set_broadcast(true).map_err(|e| format!("Couldn't enable broadcast: {e}"))?;
    let mut sent = 0;
    let mut targets = Vec::new();
    if let Some(b) = broadcast.filter(|b| !b.is_unspecified()) {
        targets.push(b);
    }
    targets.push(Ipv4Addr::BROADCAST);
    for addr in targets {
        for port in [9u16, 7] {
            if sock.send_to(&pkt, (addr, port)).is_ok() {
                sent += 1;
            }
        }
    }
    if sent == 0 { Err("Couldn't send the wake-up packet.".into()) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::model::Adapter;

    fn ov_with(ip: Ipv4Addr, prefix: u8, gw: Option<Ipv4Addr>, kind: LinkKind) -> Overview {
        let a = Adapter {
            index: 22,
            name: "Ethernet 2".into(),
            kind,
            up: true,
            hardware: true,
            ipv4: vec![(ip, prefix)],
            gateways: gw.map(IpAddr::V4).into_iter().collect(),
            ..Default::default()
        };
        Overview { adapters: vec![a], primary: Some(0), ..Default::default() }
    }

    #[test]
    fn plans() {
        let t = plan(&ov_with(Ipv4Addr::new(192, 168, 0, 28), 22, Some(Ipv4Addr::new(192, 168, 0, 1)), LinkKind::Ethernet))
            .unwrap();
        assert_eq!(t.hosts.len(), 1022);
        assert_eq!(t.network, Ipv4Addr::new(192, 168, 0, 0));
        assert_eq!(t.gateway, Some(Ipv4Addr::new(192, 168, 0, 1)));
        assert!(t.note.is_none());

        let t = plan(&ov_with(Ipv4Addr::new(10, 1, 37, 5), 16, Some(Ipv4Addr::new(10, 1, 0, 1)), LinkKind::WiFi)).unwrap();
        assert_eq!(t.hosts.len(), 1025);
        assert_eq!(t.hosts[0], Ipv4Addr::new(10, 1, 0, 1));
        assert!(t.note.as_deref().unwrap().contains("65,534"));

        assert!(plan(&ov_with(Ipv4Addr::new(100, 70, 1, 2), 10, None, LinkKind::Ethernet)).is_err());
        assert!(plan(&ov_with(Ipv4Addr::new(8, 8, 8, 8), 24, None, LinkKind::Ethernet)).is_err());
        assert!(plan(&ov_with(Ipv4Addr::new(169, 254, 3, 3), 16, None, LinkKind::Ethernet)).is_err());
        assert!(plan(&ov_with(Ipv4Addr::new(10, 8, 0, 2), 24, None, LinkKind::Vpn)).is_err());
        assert_eq!(plan(&Overview::default()).unwrap_err(), "Not connected to a network.");
    }

    #[test]
    fn plans_a_virtual_switch_lan() {
        // Hyper-V external switch / Network Bridge: the virtual adapter holds the LAN (primary picks it only then).
        let mut ov = ov_with(Ipv4Addr::new(192, 168, 1, 50), 24, Some(Ipv4Addr::new(192, 168, 1, 1)), LinkKind::Virtual);
        ov.adapters[0].hardware = false;
        ov.adapters[0].name = "vEthernet (External)".into();
        let t = plan(&ov).unwrap();
        assert_eq!((t.network, t.prefix, t.iface_index), (Ipv4Addr::new(192, 168, 1, 0), 24, 22));
        assert_eq!(t.gateway, Some(Ipv4Addr::new(192, 168, 1, 1)));
        // A VPN primary still isn't scanned.
        let mut vpn = ov_with(Ipv4Addr::new(192, 168, 9, 2), 24, Some(Ipv4Addr::new(192, 168, 9, 1)), LinkKind::Vpn);
        vpn.adapters[0].hardware = false;
        assert!(plan(&vpn).is_err());
    }

    #[test]
    fn plans_the_gateway_subnet() {
        // A static alias listed before the DHCP address: the gateway's subnet is the LAN.
        let mut ov = ov_with(Ipv4Addr::new(192, 168, 0, 50), 24, Some(Ipv4Addr::new(192, 168, 1, 1)), LinkKind::Ethernet);
        ov.adapters[0].ipv4.push((Ipv4Addr::new(192, 168, 1, 20), 24));
        let t = plan(&ov).unwrap();
        assert_eq!((t.local_ip, t.network), (Ipv4Addr::new(192, 168, 1, 20), Ipv4Addr::new(192, 168, 1, 0)));
        assert_eq!(t.gateway, Some(Ipv4Addr::new(192, 168, 1, 1)));
        // No gateway: the first private address, as before.
        ov.adapters[0].gateways.clear();
        assert_eq!(plan(&ov).unwrap().local_ip, Ipv4Addr::new(192, 168, 0, 50));
    }

    #[test]
    fn one_mac_at_several_addresses() {
        let ip = |n: u8| Ipv4Addr::new(192, 168, 1, n);
        let mac: Mac = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];
        let other: Mac = [0x00, 0x11, 0x22, 0x33, 0x44, 0x66];
        let base = mac_key(&mac);
        let mut tab = DeviceTable::default();
        // Admit as `admit` does: keys first, then upsert.
        let admit = |tab: &mut DeviceTable, list: &[(Ipv4Addr, Mac)]| {
            let keys = assign_keys(tab, list);
            for ((ip, m), key) in list.iter().zip(&keys) {
                let d = upsert(tab, key, *ip, Some(*m));
                d.online = true;
                d.is_gateway = *ip == Ipv4Addr::new(192, 168, 1, 1);
            }
            keys
        };
        // First sweep: the gateway and a VM behind the same MAC, in one batch, plus another device.
        let keys = admit(&mut tab, &[(ip(1), mac), (ip(30), other), (ip(40), mac)]);
        assert_eq!(keys, vec![base.clone(), mac_key(&other), format!("{base}@192.168.1.40")]);
        assert_eq!(tab.devices.len(), 3);
        assert!(tab.devices.iter().any(|d| d.key == base && d.ip == ip(1) && d.is_gateway));
        // A later batch of the same sweep: the MAC's row was confirmed at .1, so .41 gets its own row too.
        assert_eq!(admit(&mut tab, &[(ip(41), mac)]), vec![format!("{base}@192.168.1.41")]);
        assert!(tab.devices.iter().all(|d| d.online));
        assert!(tab.devices.iter().any(|d| d.key == base && d.ip == ip(1) && d.is_gateway));

        // Next sweep (`begin` takes every row offline). The extra address answers first: it keeps its row.
        for d in &mut tab.devices {
            d.online = false;
        }
        assert_eq!(admit(&mut tab, &[(ip(40), mac)]), vec![format!("{base}@192.168.1.40")]);
        assert_eq!(admit(&mut tab, &[(ip(1), mac)]), vec![base.clone()]);
        assert_eq!(tab.devices.len(), 4);
        // Both in one batch with the extra address listed first: same keys.
        for d in &mut tab.devices {
            d.online = false;
        }
        assert_eq!(admit(&mut tab, &[(ip(41), mac), (ip(1), mac)]), vec![format!("{base}@192.168.1.41"), base.clone()]);

        // A single-address device that moved (DHCP) keeps its key.
        for d in &mut tab.devices {
            d.online = false;
        }
        assert_eq!(admit(&mut tab, &[(ip(31), other)]), vec![mac_key(&other)]);
        assert_eq!(tab.devices.iter().filter(|d| d.key == mac_key(&other)).count(), 1);
        assert!(tab.devices.iter().any(|d| d.key == mac_key(&other) && d.ip == ip(31)));
    }

    #[test]
    fn discovery_progress_moves() {
        let t0 = Instant::now();
        let state = [Host::Waiting, Host::Kicked(t0), Host::Done, Host::Resolving];
        let a = discovery_progress(&state, t0);
        let b = discovery_progress(&state, t0 + Duration::from_millis(1000));
        let c = discovery_progress(&state, t0 + Duration::from_secs(10));
        assert!(a > 0.0 && a < b && b < c && c < DISCOVERY_SHARE);
        assert!((discovery_progress(&[Host::Done; 3], t0) - DISCOVERY_SHARE).abs() < 1e-6);
        assert_eq!(discovery_progress(&[], t0), 0.0);
    }

    #[test]
    fn names_and_ids() {
        assert!(looks_like_id("6d4c1f0a2b3c4d5e"));
        assert!(looks_like_id("6d4c1f0a-2b3c-4d5e-8f90-123456789abc"));
        assert!(!looks_like_id("Johns-iPhone"));
        assert_eq!(clean_host("Johns-iPhone.local."), Some("Johns-iPhone"));
        assert_eq!(clean_host("Android.local"), None);
        assert_eq!(service_type(&["_airplay".into(), "_tcp".into(), "local".into()]).as_deref(), Some("_airplay._tcp"));
        assert_eq!(
            friendly_instance("_raop._tcp", "AABBCCDDEEFF@Living Room", &[]).as_deref(),
            Some("Living Room")
        );
        assert_eq!(printable("SSH-2.0-OpenSSH_9.6\r"), Some("SSH-2.0-OpenSSH_9.6".into()));
        assert_eq!(printable("\u{1}\u{2}\u{3}J8.0"), None);
        assert_eq!(thousands(65534), "65,534");
    }
}
