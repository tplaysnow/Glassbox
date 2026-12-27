//! The made-up network: a view for every moment, and stand-ins for the workers behind the Network tab. A scan
//! finds devices one after the other, a port scan counts up, a lookup answers a second later; all of it a function
//! of the lab's clock. Nothing is sent anywhere. `demo/net.blood` is the same in Blood: change both.

use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex};

use super::sys::{net_rx, net_tx};
use super::{at, data, lock, noise, now, wave};
use crate::net::model::*;
use crate::net::NetView;

const SCAN: f64 = 6.0;
/// Until here a scan looks for devices, then it asks them who they are.
const FOUND: f64 = 2.5;
const PORTS: f64 = 3.0;
const PORTS_TOTAL: u16 = 120;
const WIFI: f64 = 2.0;
const PUBLIC: f64 = 1.2;

/// What the user started, on the lab's clock.
#[derive(Default)]
pub struct Sim {
    /// (start, when it was stopped)
    pub scan: Option<(f64, Option<f64>)>,
    pub names: Vec<(String, Option<String>)>,
    pub ports: Vec<(Ipv4Addr, f64)>,
    pub watch: Option<(String, f64)>,
    pub public: Option<f64>,
    pub wifi: Option<f64>,
    /// Changes with every action, so that views made before it are made again.
    pub acts: u64,
    pub made: Option<(u64, i64, NetView)>,
}

static SIM: Mutex<Option<Sim>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut Sim) -> R) -> R {
    f(lock(&SIM).get_or_insert_with(Sim::default))
}

/// Something the user did.
fn act(f: impl FnOnce(&mut Sim, f64)) {
    with(|s| {
        s.acts += 1;
        f(s, now());
    });
}

pub fn scan() {
    if !is_scanning() {
        act(|s, t| s.scan = Some((t, None)));
    }
}
pub fn cancel_scan() {
    if is_scanning() {
        act(|s, t| s.scan = s.scan.map(|(a, _)| (a, Some(t))));
    }
}
pub fn is_scanning() -> bool {
    with(|s| s.scanning(now()))
}
pub fn scan_ports(ip: Ipv4Addr) {
    if !ports_scanning(ip) {
        act(|s, t| {
            s.ports.retain(|p| p.0 != ip);
            s.ports.push((ip, t));
        });
    }
}
pub fn cancel_ports() {
    act(|s, t| s.ports.retain(|p| t - p.1 >= PORTS));
}
pub fn ports_scanning(ip: Ipv4Addr) -> bool {
    with(|s| s.ports.iter().any(|p| p.0 == ip && now() - p.1 < PORTS))
}
pub fn rename(key: &str, name: Option<String>) {
    let name = name.map(|n| n.trim().to_owned()).filter(|n| !n.is_empty());
    act(|s, _| {
        s.names.retain(|n| n.0 != key);
        s.names.push((key.to_owned(), name));
    });
}
pub fn watch(key: Option<&str>) {
    if with(|s| s.watch.as_ref().map(|w| w.0.as_str()) != key) {
        act(|s, t| s.watch = key.map(|k| (k.to_owned(), t)));
    }
}
pub fn fetch_public_ip() {
    if with(|s| s.public.is_none_or(|t| now() - t >= PUBLIC)) {
        act(|s, t| s.public = Some(t));
    }
}
pub fn wifi_scan() {
    if with(|s| s.wifi.is_none_or(|t| now() - t >= WIFI)) {
        act(|s, t| s.wifi = Some(t));
    }
}

/// What the tab shows now. The same view is handed out until something in it changes (ten times a second at most).
pub fn view() -> NetView {
    with(|s| {
        let t = now();
        // (The first visit looks around by itself.)
        if super::data_is("fresh") && s.scan.is_none() {
            s.scan = Some((t, None));
        }
        let turn = (t * if s.busy(t) { 10.0 } else { 1.0 }).floor() as i64 + if s.busy(t) { 1 << 40 } else { 0 };
        if s.made.as_ref().is_none_or(|(a, k, _)| (*a, *k) != (s.acts, turn)) {
            s.made = Some((s.acts, turn, s.make(t)));
        }
        s.made.as_ref().map(|m| m.2.clone()).unwrap_or_default()
    })
}

/// A round trip in ms at second `k`; NaN = no answer.
fn trip(seed: u64, base: f64, k: i64) -> f32 {
    if noise(seed, k) > 0.985 {
        return f32::NAN;
    }
    let spike = if noise(seed + 1, k) > 0.95 { 1.8 } else { 1.0 };
    let v = base * (1.0 + 0.12 * wave(k as f64 * 0.031 + 0.1)) * (0.92 + 0.2 * noise(seed + 2, k)) * spike;
    ((v * 100.0).round() / 100.0) as f32
}

fn answer(v: f32) -> Option<f32> {
    (!v.is_nan()).then_some(v)
}

impl Sim {
    fn scanning(&self, t: f64) -> bool {
        self.scan.is_some_and(|(a, stop)| stop.is_none() && t - a < SCAN)
    }

    fn busy(&self, t: f64) -> bool {
        self.scanning(t) || self.ports.iter().any(|p| t - p.1 < PORTS + 1.0)
    }

    pub fn make(&self, t: f64) -> NetView {
        let k = t.floor() as i64;
        NetView {
            overview: Arc::new(self.overview(t, k)),
            devices: Arc::new(self.devices(t, k)),
            conns: Arc::new(conns(k)),
            wifi: Arc::new(self.wifi(t)),
        }
    }

    fn overview(&self, t: f64, k: i64) -> Overview {
        let mut o = Overview { hostname: "LARKSPUR".into(), ..Default::default() };
        o.public_ip = match self.public {
            None => PublicIp::Unknown,
            Some(a) if t - a < PUBLIC => PublicIp::Loading,
            Some(_) if super::data_is("error") => PublicIp::Failed("The address service didn\u{2019}t answer.".into()),
            Some(_) => PublicIp::Known(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 42))),
        };
        o.updated = Some(at(k as f64));
        if super::data_is("empty") {
            return o;
        }
        o.adapters = data::adapters();
        for (i, a) in o.adapters.iter_mut().enumerate().filter(|(_, a)| a.up && a.index != 1) {
            let share = [1.0, 0.06, 0.11, 0.02][i.min(3)];
            a.rx_ps = (net_rx(k as f64) * share).round();
            a.tx_ps = (net_tx(k as f64) * share).round();
            a.rx_bytes += (3.4e6 * share * (k + 200) as f64) as u64;
            a.tx_bytes += (4.4e5 * share * (k + 200) as f64) as u64;
        }
        o.primary = Some(0);
        let mut w = data::wifi();
        w.signal = (86.0 + 5.0 * wave(k as f64 * 0.07)).round() as u8;
        w.rssi = Some((-52.0 + 3.0 * wave(k as f64 * 0.07)).round() as i32);
        o.wifi = Some(w);
        o.gateway_mac = Some([0x00, 0x50, 0xF1, 0x00, 0x00, 0x01]);
        o.gateway_vendor = Some("Tideline");
        // A round of pings every other second; after a fresh start the histories begin with the visit.
        let (n, fresh) = (k.div_euclid(2), super::data_is("fresh"));
        let first = if fresh { 0 } else { n - NET_HIST as i64 + 1 };
        o.pinged = Some(at(n as f64 * 2.0));
        o.ping_run = (n - first + 1).max(0) as usize;
        o.gateway_ms = answer(trip(11, 0.74, n));
        o.dns_ms = answer(trip(21, 5.6, n));
        o.internet_ms = answer(trip(31, 11.8, n));
        let from = first.max(n - NET_HIST as i64 + 1);
        o.gateway_hist = (from..=n).map(|i| trip(11, 0.74, i)).collect();
        o.internet_hist = (from..=n).map(|i| trip(31, 11.8, i)).collect();
        let from = if fresh { 0 } else { k - NET_HIST as i64 + 1 };
        let from = from.max(k - NET_HIST as i64 + 1);
        o.rx_hist = (from..=k).map(|i| net_rx(i as f64) as f32).collect();
        o.tx_hist = (from..=k).map(|i| net_tx(i as f64) as f32).collect();
        if super::data_is("error") {
            o.error = Some("Windows didn\u{2019}t list the network adapters.".into());
        }
        o
    }

    fn devices(&self, t: f64, k: i64) -> DeviceTable {
        let mut d = DeviceTable {
            subnet: Some((Ipv4Addr::new(192, 168, 1, 0), 24)),
            interface: Some("Ethernet".into()),
            phase: ScanPhase::Done,
            progress: 1.0,
            hosts_total: 254,
            started: Some(at(-48.0)),
            finished: Some(data::UNIX - 42),
            ..Default::default()
        };
        if super::data_is("empty") {
            return DeviceTable::default();
        }
        if super::data_is("error") {
            d.phase = ScanPhase::Idle;
            d.finished = None;
            d.error = Some("This PC isn\u{2019}t connected to a network that can be scanned.".into());
            return d;
        }
        let all = data::devices();
        let n = all.len();
        // How far the scan is (6 s = done), and whether this PC had looked before.
        let e = self.scan.map(|(a, stop)| stop.unwrap_or(t).min(a + SCAN) - a);
        let stopped = self.scan.is_some_and(|s| s.1.is_some());
        let knew = !super::data_is("fresh");
        if let (Some(e), Some((a, _))) = (e, self.scan) {
            d.started = Some(at(a));
            if stopped {
                (d.phase, d.progress) = (ScanPhase::Idle, 0.0);
            } else if e < SCAN {
                d.phase = if e < FOUND { ScanPhase::Discovering } else { ScanPhase::Identifying };
                d.progress = (if e < FOUND { e / FOUND * 0.55 } else { 0.55 + (e - FOUND) / (SCAN - FOUND) * 0.45 }) as f32;
            }
            d.finished = if e >= SCAN { Some(data::UNIX + (a + SCAN) as u64) } else { d.finished.filter(|_| knew) };
        }
        for (i, mut x) in all.into_iter().enumerate() {
            // The last one is only there since a scan that the user started.
            let late = i == n - 1;
            let seen = e.map_or(!late, |e| x.is_self || e >= FOUND * (i + 1) as f64 / n as f64);
            let named = e.map_or(!late, |e| x.is_self || e >= FOUND + (SCAN - FOUND) * (i + 1) as f64 / n as f64);
            if !seen && (late || !knew) || !x.online && !knew {
                continue;
            }
            if !seen {
                (x.online, x.rtt_ms) = (false, None);
            } else if x.online {
                x.last_seen = data::UNIX + e.map_or(0, |_| self.scan.map_or(0, |s| s.0 as u64)) - if e.is_none() { 42 } else { 0 };
            }
            if !named && !knew {
                (x.hostname, x.mdns, x.netbios, x.upnp) = (None, None, None, None);
                (x.services, x.ports) = (Vec::new(), Vec::new());
                if !x.is_self && !x.is_gateway {
                    x.kind = DeviceKind::Unknown;
                }
            }
            if let Some((_, name)) = self.names.iter().find(|n| n.0 == x.key) {
                x.custom_name = name.clone();
            }
            if let Some((_, a)) = self.ports.iter().find(|p| p.0 == x.ip) {
                let gone = t - a;
                if gone < PORTS {
                    x.port_scan = PortScan::Running { done: (gone / PORTS * PORTS_TOTAL as f64) as u16, total: PORTS_TOTAL };
                } else {
                    x.port_scan = PortScan::Done { at: data::UNIX + (a + PORTS) as u64 };
                }
                if gone > PORTS * 0.7 && x.ports.iter().all(|p| p.port != 8080) {
                    x.ports.push(OpenPort { port: 8080, service: "http-alt", banner: None });
                    x.ports.sort_by_key(|p| p.port);
                }
            }
            if let Some((_, since)) = self.watch.as_ref().filter(|w| w.0 == x.key && x.online) {
                let base = x.rtt_ms.unwrap_or(1.0) as f64;
                let from = (since.floor() as i64).max(k - NET_HIST as i64 + 1);
                x.ping_hist = (from..=k).map(|i| trip(100 + i64::from(x.ip.octets()[3]) as u64 * 3, base, i)).collect();
                x.rtt_ms = x.ping_hist.back().copied().and_then(answer);
            }
            d.devices.push(x);
        }
        d
    }

    fn wifi(&self, t: f64) -> WifiScan {
        let mut w = WifiScan::default();
        if let Some(a) = self.wifi {
            w.scanning = t - a < WIFI;
            if !w.scanning {
                w.at = Some(at(a + WIFI));
                if super::data_is("error") {
                    w.error = Some("Wi\u{2011}Fi is turned off.".into());
                } else if !super::data_is("empty") {
                    w.networks = data::wifi_networks();
                }
            }
        }
        w
    }
}

fn conns(k: i64) -> ConnTable {
    let mut t = ConnTable { updated: Some(at(k as f64)), ..Default::default() };
    if super::data_is("error") {
        t.error = Some("Windows didn\u{2019}t list the connections.".into());
    } else if !super::data_is("empty") {
        let here = |every: u32, phase: u32| every == 0 || (k + phase as i64).rem_euclid(every as i64) * 5 < every as i64 * 3;
        t.conns = data::conns().into_iter().filter(|c| here(c.every, c.phase)).map(|c| c.conn).collect();
    }
    t
}
