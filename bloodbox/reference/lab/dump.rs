//! GLASSBOX_LAB_DUMP=<file>: writes every made-up value at a few moments as text and leaves, without a window.
//! `demo/dump.blood` writes the same from Blood's side; comparing the two proves that both programs show the same
//! PC. Fractions are written as their bits, so nothing is rounded away.

use std::fmt::{Debug, Write};
use std::sync::Arc;

use super::{at, data, net, stor, sys, Instant};
use crate::net::model::*;
use crate::net::NetView;
use crate::storage::model::*;
use crate::storage::StorView;

#[derive(Default)]
struct Out(String);

impl Out {
    fn s(&mut self, v: impl AsRef<str>) -> &mut Self {
        self.0.push_str(v.as_ref());
        self.0.push('\t');
        self
    }
    fn u(&mut self, v: impl Into<u64>) -> &mut Self {
        let _ = write!(self.0, "{}\t", v.into());
        self
    }
    fn n(&mut self, v: usize) -> &mut Self {
        self.u(v as u64)
    }
    fn f(&mut self, v: f32) -> &mut Self {
        // Every "not a number" counts as the same one.
        let _ = if v.is_nan() { write!(self.0, "nan\t") } else { write!(self.0, "{:08x}\t", v.to_bits()) };
        self
    }
    fn d(&mut self, v: f64) -> &mut Self {
        let _ = write!(self.0, "{:016x}\t", v.to_bits());
        self
    }
    fn b(&mut self, v: bool) -> &mut Self {
        self.s(if v { "1" } else { "0" })
    }
    fn e(&mut self, v: impl Debug) -> &mut Self {
        self.s(format!("{v:?}"))
    }
    fn t(&mut self, v: Option<Instant>) -> &mut Self {
        let zero = at(0.0);
        match v {
            Some(v) if v < zero => self.s(format!("-{}", (zero - v).as_nanos())),
            Some(v) => self.s((v - zero).as_nanos().to_string()),
            None => self.s("-"),
        }
    }
    fn o<T>(&mut self, v: Option<T>, f: impl FnOnce(&mut Self, T)) -> &mut Self {
        match v {
            Some(v) => f(self, v),
            None => {
                self.s("-");
            }
        }
        self
    }
    fn os(&mut self, v: Option<impl AsRef<str>>) -> &mut Self {
        self.o(v, |o, v| {
            o.s(v);
        })
    }
    fn ou(&mut self, v: Option<impl Into<u64>>) -> &mut Self {
        self.o(v, |o, v| {
            o.u(v);
        })
    }
    fn of(&mut self, v: Option<f32>) -> &mut Self {
        self.o(v, |o, v| {
            o.f(v);
        })
    }
    fn hist<'a>(&mut self, v: impl IntoIterator<Item = &'a f32>) -> &mut Self {
        for x in v {
            self.f(*x);
        }
        self
    }
    fn nl(&mut self) {
        self.0.push('\n');
    }
}

fn fnv(b: &[u8]) -> u64 {
    b.iter().fold(0xcbf2_9ce4_8422_2325, |h, x| (h ^ *x as u64).wrapping_mul(0x100_0000_01b3))
}

fn mac(m: Option<Mac>) -> Option<String> {
    m.map(|m| mac_str(&m))
}

fn snapshot(o: &mut Out, t: f64) {
    let s = sys::snapshot(t);
    o.s("snapshot").d(t).f(s.cpu_total).n(s.logical).n(s.physical.unwrap_or(0)).s(&s.cpu_brand).u(s.mem_used).u(s.mem_total);
    o.d(s.net_rx_ps).d(s.net_tx_ps).d(s.io_read_ps).d(s.io_write_ps).u(s.uptime).hist(&s.per_core).nl();
    for p in &s.procs {
        o.s("proc").u(p.pid).ou(p.ppid).s(&p.name).os(p.exe.as_ref()).s(&p.cmd).os(p.user.as_ref()).f(p.cpu).f(p.cores).u(p.mem);
        o.d(p.read_ps).d(p.write_ps).u(p.start_time).u(p.create as u64).u(p.cpu_time_ms).nl();
    }
}

fn network(o: &mut Out, name: &str, v: &NetView) {
    let w = &v.overview;
    o.s("overview").s(name).s(&w.hostname).n(w.primary.map_or(99, |p| p)).os(mac(w.gateway_mac)).os(w.gateway_vendor).t(w.pinged).n(w.ping_run);
    o.of(w.gateway_ms).of(w.dns_ms).of(w.internet_ms).t(w.updated).os(w.error.as_ref());
    match &w.public_ip {
        PublicIp::Known(ip) => o.s(ip.to_string()),
        PublicIp::Failed(e) => o.s(e),
        x => o.e(x),
    };
    o.nl();
    o.s("latency").hist(&w.gateway_hist).s("|").hist(&w.internet_hist).nl();
    o.s("traffic").hist(&w.rx_hist).s("|").hist(&w.tx_hist).nl();
    for a in &w.adapters {
        o.s("adapter").u(a.index).u(a.luid).s(&a.name).s(&a.description).s(a.kind.label()).b(a.up).b(a.hardware).os(mac(a.mac));
        for (ip, n) in &a.ipv4 {
            o.s(ip.to_string()).u(*n);
        }
        for (ip, n) in &a.ipv6 {
            o.s(ip.to_string()).u(*n);
        }
        for ip in a.gateways.iter().chain(&a.dns) {
            o.s(ip.to_string());
        }
        o.s(&a.dns_suffix).b(a.dhcp).os(a.dhcp_server.map(|i| i.to_string())).ou(a.lease_obtained).ou(a.lease_expires).u(a.mtu).u(a.link_rx_bps).u(a.link_tx_bps);
        o.u(a.rx_bytes).u(a.tx_bytes).d(a.rx_ps).d(a.tx_ps).u(a.metric).nl();
    }
    if let Some(i) = &w.wifi {
        o.s("wifi").s(&i.interface).b(i.connected).os(i.ssid.as_ref()).os(mac(i.bssid)).u(i.signal).os(i.rssi.map(|r| r.to_string())).ou(i.channel).of(i.band_ghz);
        o.s(&i.phy).s(&i.security).of(i.rx_mbps).of(i.tx_mbps).os(i.note.as_ref()).nl();
    }
    let d = &v.devices;
    o.s("devices").os(d.subnet.map(|(ip, n)| format!("{ip}/{n}"))).os(d.interface.as_ref()).e(d.phase).f(d.progress).u(d.hosts_total).t(d.started).ou(d.finished);
    o.os(d.note.as_ref()).os(d.error.as_ref()).nl();
    for x in &d.devices {
        o.s("device").s(&x.key).s(x.ip.to_string()).os(mac(x.mac)).os(x.vendor).b(x.randomized_mac).os(x.hostname.as_ref()).os(x.mdns.as_ref()).os(x.netbios.as_ref());
        if let Some(u) = &x.upnp {
            o.os(u.friendly_name.as_ref()).os(u.manufacturer.as_ref()).os(u.model.as_ref()).os(u.device_type.as_ref());
        }
        for s in &x.services {
            o.s(s);
        }
        o.os(x.custom_name.as_ref()).os(x.remembered.as_ref()).s(x.kind.label()).b(x.is_gateway).b(x.is_self).b(x.online).of(x.rtt_ms).ou(x.ttl).os(x.os_hint);
        o.u(x.first_seen).u(x.last_seen).b(x.is_new);
        for p in &x.ports {
            o.u(p.port).s(p.service).os(p.banner.as_ref());
        }
        match x.port_scan {
            PortScan::NotScanned => o.s("-"),
            PortScan::Running { done, total } => o.u(done).u(total),
            PortScan::Done { at } => o.u(at),
        };
        o.hist(&x.ping_hist).s(x.display_name()).nl();
    }
    let c = &v.conns;
    o.s("conns").n(c.conns.len()).t(c.updated).os(c.error.as_ref()).nl();
    for x in &c.conns {
        o.s("conn").s(x.proto.label()).s(x.local.to_string()).os(x.remote.map(|r| r.to_string())).os(x.state.map(|s| format!("{s:?}"))).u(x.pid).s(x.scope.label());
        o.os(x.remote_host.as_ref()).nl();
    }
    let w = &v.wifi;
    o.s("nearby").b(w.scanning).os(w.error.as_ref()).t(w.at).nl();
    for x in &w.networks {
        o.s("net").s(&x.ssid).s(mac_str(&x.bssid)).s(x.rssi.to_string()).u(x.signal).u(x.channel).f(x.band_ghz).s(&x.security).b(x.connected).nl();
    }
}

fn storage(o: &mut Out, name: &str, v: &StorView) {
    let d = &v.drives;
    o.s("drives").s(name).t(d.updated).t(d.disks_updated).t(d.rates_updated).os(d.error.as_ref()).hist(&d.read_hist).s("|").hist(&d.write_hist).nl();
    for x in &d.volumes {
        o.s("volume").os(x.letter.map(|c| c.to_string())).s(&x.root).s(&x.guid_path).s(&x.label).s(&x.fs).s(x.kind.label()).u(x.total).u(x.free).u(x.cluster).u(x.serial);
        o.b(x.read_only).b(x.compressed).b(x.is_system).b(x.has_pagefile);
        for n in &x.disks {
            o.u(*n);
        }
        o.d(x.read_ps).d(x.write_ps).f(x.active).nl();
    }
    for x in &d.disks {
        o.s("disk").u(x.number).s(&x.model).s(&x.serial).s(&x.firmware).s(x.bus.label()).e(x.media).u(x.size).b(x.removable).os(x.trim.map(|t| if t { "1" } else { "0" })).e(x.style);
        o.of(x.temperature_c).of(x.temperature_warn_c).f(x.active).d(x.read_ps).d(x.write_ps).f(x.queue).f(x.latency_ms).nl();
        let h = &x.health;
        o.s("health").e(h.status).ou(h.wear_percent).ou(h.available_spare).ou(h.power_on_hours).ou(h.power_cycles).ou(h.unsafe_shutdowns).ou(h.media_errors).ou(h.data_read).ou(h.data_written);
        o.b(h.needs_admin).b(h.unread).os(h.note.as_ref()).nl();
        for p in &x.partitions {
            let kind = if let PartKind::Other(n) = &p.kind { n.clone() } else { format!("{:?}", p.kind) };
            o.s("part").u(p.number).u(p.offset).u(p.length).s(kind).os(p.letter.map(|c| c.to_string())).s(&p.label).nl();
        }
        o.s("activity").hist(&x.active_hist).s("|").hist(&x.read_hist).s("|").hist(&x.write_hist).nl();
    }
    let s = &v.space;
    o.s("space").b(s.scanning).os(s.target.as_ref()).t(s.started).os(s.error.as_ref()).u(s.progress.files).u(s.progress.dirs).u(s.progress.bytes).s(&s.progress.current).u(s.progress.expected_bytes);
    for (n, size) in &s.progress.top {
        o.s(n).u(*size);
    }
    o.nl();
    if let Some(t) = &s.tree {
        o.s("tree").s(&t.root_path).n(t.nodes.len()).u(t.denied_dirs).u(t.skipped_links).u(t.elapsed.as_nanos() as u64).u(t.scanned_at);
        for (c, bytes, files) in &t.categories {
            o.s(c.label()).u(*bytes).u(*files);
        }
        for id in &t.largest {
            o.u(*id);
        }
        o.nl();
        for n in &t.nodes {
            o.s("node").s(&n.name).e(n.kind).u(n.size).u(n.files).u(n.dirs).u(n.parent).u(n.modified).b(n.denied).b(n.removed);
            for c in &n.children {
                o.u(*c);
            }
            o.nl();
        }
    }
    let c = &v.cleanup;
    o.s("cleanup").b(c.scanning).b(c.sense_loaded).u(c.freed).t(c.updated);
    let s = &c.sense;
    o.b(s.available).b(s.managed).b(s.enabled).u(s.cadence_days).b(s.delete_temp_files).u(s.recycle_bin_days).u(s.downloads_days).u(s.cloud_days).os(s.error.as_ref()).nl();
    for i in &c.items {
        o.s("item").s(&i.id).s(&i.title).s(&i.detail);
        for p in &i.paths {
            o.s(p);
        }
        o.ou(i.size).u(i.files).e(i.action).e(i.safety).b(i.needs_admin).b(i.busy).os(i.result.as_ref()).b(i.result_ok).nl();
    }
}

fn graphics(o: &mut Out, t: f32) {
    let v = crate::gpu::GpuView::demo(t);
    for g in v.gpus.iter() {
        o.s("gpu").f(t).u(g.key).s(&g.name).f(g.util).ou(g.dedicated_used).ou(g.dedicated_total).ou(g.shared_used).ou(g.shared_total).of(g.sensors.temp_c).of(g.sensors.power_w).nl();
        o.s("gpu-hist").hist(&g.util_hist).s("|").hist(&g.mem_hist).s("|").hist(&g.temp_hist).s("|").hist(&g.power_hist).nl();
        for e in &g.engines {
            o.s("engine").s(&e.name).f(e.util).hist(&e.hist).nl();
        }
    }
    for p in v.procs.iter() {
        o.s("gpu-proc").u(p.pid).u(p.gpu).f(p.util).s(&p.engine).u(p.dedicated).u(p.shared).nl();
    }
}

fn text() -> String {
    let mut o = Out::default();
    for i in 0..256 {
        let x = i as f64 * 0.0371 - 3.3;
        o.d(super::wave(x)).d(super::noise(i, i as i64 * 7 - 900));
    }
    o.nl();
    if ["fresh", "empty", "error"].iter().all(|w| !super::data_is(w)) {
        for t in [-89.0, 0.0, 1.0, 2.5, 7.300000000000001, 33.0, 61.7, 3599.0] {
            snapshot(&mut o, t);
        }
        for (path, px) in sys::icons() {
            o.s("icon").s(path).u(fnv(&px)).nl();
        }
        for t in [0.0, 0.016666668, 1.5, 33.3, 600.0] {
            graphics(&mut o, t);
        }
    }
    let ip = std::net::Ipv4Addr::new(192, 168, 1, 40);
    let key = data::devices()[7].key.clone();
    let nets = [
        ("idle", net::Sim::default(), [0.0, 1.0, 7.3, 200.0].to_vec()),
        ("scan", net::Sim { scan: Some((2.0, None)), ..Default::default() }, vec![2.0, 2.9, 4.5, 6.2, 7.9, 8.0, 30.0]),
        ("stopped", net::Sim { scan: Some((2.0, Some(3.7))), ..Default::default() }, vec![4.0]),
        (
            "asked",
            net::Sim { ports: vec![(ip, 1.5)], watch: Some((key.clone(), 2.2)), public: Some(1.0), wifi: Some(1.0), names: vec![(key, Some("Big screen".into()))], ..Default::default() },
            vec![1.5, 2.6, 3.9, 9.0, 130.0],
        ),
    ];
    for (name, sim, times) in nets {
        for t in times {
            network(&mut o, name, &sim.make(t));
        }
    }
    let tree = Some(Arc::new(stor::tree("C:\\", -1500.0)));
    let root = || Some(("C:\\".to_owned(), -1500.0));
    let new = StorageSense { enabled: false, ..data::sense() };
    let stors = [
        ("idle", stor::Sim { shown: root(), tree: tree.clone(), ..Default::default() }, vec![0.0, 1.0, 7.3, 200.0]),
        ("first", stor::Sim::default(), vec![0.0]),
        ("analyze", stor::Sim { space: Some(("G:\\".into(), 2.0, None)), ..Default::default() }, vec![2.0, 2.5, 4.4, 5.9, 6.1]),
        ("cancelled", stor::Sim { space: Some(("C:\\Users\\alex".into(), 2.0, Some(3.0))), shown: root(), tree, ..Default::default() }, vec![4.0]),
        ("measure", stor::Sim { scan: Some(1.0), refresh: Some(1.0), ..Default::default() }, vec![1.0, 1.2, 2.3, 3.0, 4.0]),
        ("clean", stor::Sim { cleaned: vec![("temp".into(), 1.0), ("node-modules".into(), 1.6)], sense: Some(new), labels: vec![("S:\\".into(), "Bench".into())], ..Default::default() }, vec![1.2, 2.6, 3.4]),
    ];
    for (name, sim, times) in stors {
        for t in times {
            storage(&mut o, name, &sim.make(t));
        }
    }
    o.0
}

/// Writes the dump if it was asked for. True: that was all.
pub fn wanted() -> bool {
    let Some(path) = super::var("GLASSBOX_LAB_DUMP") else { return false };
    let _ = std::fs::write(path, text());
    true
}
