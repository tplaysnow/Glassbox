//! Network ▸ Overview: the network you're connected to at a glance.
//! Hero (link, name, addresses) → live cards (download, upload, latency, devices) → connection details,
//! Wi‑Fi and the other active adapters.

use std::fmt::Write as _;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;

use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{pos2, vec2, Align2, Color32, CursorIcon, FontId, Galley, Id, Mesh, Painter, Pos2, Rect, ScrollArea, Sense, Shape, Stroke, Ui, UiBuilder};

use super::{glyphs, widgets, Cx};
use crate::fmt;
use crate::glass::{self, rgba, text2, text3, white, Rgb, Tone, TEXT};
use crate::net::model::{mac_str, Adapter, Device, DeviceTable, LinkKind, Overview, PublicIp, WifiStatus, NET_HIST};
use crate::net::{NetView, Page};
use crate::win;

#[derive(Default)]
pub struct OverviewUi {}

const HERO_H: f32 = 152.0;
const CARD_H: f32 = 124.0;
const GAP: f32 = 12.0;
const PAD: f32 = 18.0;
/// Height of a `widgets::kv` row.
const KV: f32 = 24.0;
const OTHER_ROW: f32 = 36.0;
const HEAD: f32 = 50.0;
const FOOT: f32 = 12.0;
const WIFI_BLOCK: f32 = 66.0;
const WIFI_OFF_BLOCK: f32 = 112.0;
const DEVICES: Rgb = glass::ORANGE;

/// Temp-memory keys the Interfaces page reads when Overview sends the user there.
pub(super) const FOCUS_ADAPTER: &str = "net-if-focus";
pub(super) const FOCUS_WIFI: &str = "net-if-wifi";

// ------------------------------------------------------------------ shared helpers (also used by Interfaces)

/// Word-wrapped text (glass::wrapped breaks inside words), ending in "…" past `max_rows`.
pub(super) fn wrap(p: &Painter, text: &str, max_w: f32, font: FontId, color: Color32, max_rows: usize) -> Arc<Galley> {
    let mut job = LayoutJob::single_section(text.to_owned(), TextFormat { font_id: font, color, ..Default::default() });
    job.wrap = TextWrapping { max_width: max_w.max(8.0), max_rows, break_anywhere: false, overflow_character: Some('\u{2026}') };
    p.layout_job(job)
}

/// Accent color for a link type.
pub(super) fn link_color(kind: LinkKind) -> Rgb {
    match kind {
        LinkKind::Ethernet => glass::BLUE,
        LinkKind::WiFi => glass::TEAL,
        LinkKind::Cellular => glass::GREEN,
        LinkKind::Vpn => glass::PURPLE,
        LinkKind::Virtual => (94, 92, 230),
        LinkKind::Bluetooth => (64, 156, 255),
        LinkKind::Loopback | LinkKind::Other => (142, 142, 160),
    }
}

/// "Intel(R) Ethernet Controller (3) I225-V" -> "Intel I225-V": drops trademarks, instance numbers and generic words.
pub(crate) fn clean_description(d: &str) -> String {
    let mut s = String::with_capacity(d.len());
    let mut rest = d;
    while let Some(i) = rest.find('(') {
        s.push_str(&rest[..i]);
        let tail = &rest[i..];
        match tail.find(')') {
            Some(j) => {
                let inner = tail[1..j].trim();
                let noise = inner.eq_ignore_ascii_case("r")
                    || inner.eq_ignore_ascii_case("tm")
                    || (!inner.is_empty() && inner.bytes().all(|b| b.is_ascii_digit()));
                if !noise {
                    s.push_str(&tail[..=j]);
                }
                rest = &tail[j + 1..];
            }
            None => {
                s.push_str(tail);
                rest = "";
            }
        }
    }
    s.push_str(rest);
    let mut s = s.replace(['\u{ae}', '\u{2122}'], "").split_whitespace().collect::<Vec<_>>().join(" ");
    for generic in ["Ethernet Controller", "Ethernet Connection", "Family Controller", "Controller"] {
        s = s.replace(generic, "");
    }
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.is_empty() { d.trim().to_owned() } else { s }
}

/// Dotted subnet mask for a prefix length: 22 -> 255.255.252.0.
pub(super) fn mask(prefix: u8) -> Ipv4Addr {
    let p = prefix.min(32) as u32;
    Ipv4Addr::from(if p == 0 { 0 } else { u32::MAX << (32 - p) })
}

/// First routable (non link-local) IPv6 address.
pub(crate) fn global_v6(a: &Adapter) -> Option<Ipv6Addr> {
    a.ipv6
        .iter()
        .map(|(ip, _)| *ip)
        .find(|ip| !ip.is_loopback() && !ip.is_unspecified() && !ip.is_unicast_link_local())
}

/// "1 Gbps", or "↓ 1.2 Gbps  ↑ 960 Mbps" when the directions differ.
pub(crate) fn link_speed(a: &Adapter) -> Option<String> {
    match (a.link_rx_bps, a.link_tx_bps) {
        (0, 0) => None,
        (r, t) if r == t || t == 0 => Some(fmt::bits(r)),
        (0, t) => Some(fmt::bits(t)),
        (r, t) => Some(format!("\u{2193} {}  \u{2191} {}", fmt::bits(r), fmt::bits(t))),
    }
}

/// "Today 7:23 AM · 3 h ago" / "Dec 20, 6:12 AM · in 20 h".
pub(crate) fn when(unix: u64) -> String {
    let now = win::now_unix();
    if unix > now {
        let d = unix - now;
        if d > 400 * 86_400 {
            return "Never".into();
        }
        let rel = match d {
            0..60 => "in under a minute".to_owned(),
            60..3_600 => format!("in {} min", d / 60),
            3_600..172_800 => format!("in {} h", d / 3_600),
            _ => format!("in {} days", d / 86_400),
        };
        format!("{} \u{b7} {rel}", win::format_start(unix))
    } else {
        format!("{} \u{b7} {}", win::format_start(unix), fmt::ago(unix))
    }
}

/// Wi‑Fi signal quality in words, with a color.
pub(crate) fn quality_label(q: u8) -> (&'static str, Rgb) {
    match q {
        75.. => ("Excellent", glass::GREEN),
        50..75 => ("Good", glass::GREEN),
        30..50 => ("Fair", glass::ORANGE),
        _ => ("Weak", glass::RED),
    }
}

/// Four rising signal bars, lit by quality (0..=100).
pub(super) fn signal_bars(p: &Painter, r: Rect, quality: u8, color: Rgb) {
    let lit = match quality {
        75.. => 4,
        50..75 => 3,
        25..50 => 2,
        1..25 => 1,
        _ => 0,
    };
    let gap = (r.width() * 0.12).max(1.5);
    let bw = (r.width() - gap * 3.0) / 4.0;
    let rad = (bw * 0.4).min(2.5);
    for i in 0..4 {
        let h = r.height() * (0.34 + 0.22 * i as f32);
        let x = r.left() + i as f32 * (bw + gap);
        let b = Rect::from_min_max(pos2(x, r.bottom() - h), pos2(x + bw, r.bottom()));
        if i < lit {
            glass::glow(p, b, rad + 1.0, rgba(color, 80), 9.0);
            glass::gradient_rrect(p, b, rad, rgba(glass::lerp_rgb(color, (255, 255, 255), 0.4), 255), rgba(color, 225));
        } else {
            p.rect_filled(b, rad, white(28));
        }
    }
}

/// Link glyph in a round glass badge tinted with the link color.
pub(super) fn badge(p: &Painter, c: Pos2, d: f32, kind: LinkKind, lit: bool) {
    let col = link_color(kind);
    let r = Rect::from_center_size(c, vec2(d, d));
    if lit {
        glass::glow(p, r, d / 2.0, rgba(col, 46), 14.0);
    }
    glass::capsule(p, r, 0.0, Some((col, if lit { 0.34 } else { 0.08 })));
    glyphs::link(p, c, d * 0.56, kind, if lit { TEXT } else { text2() });
}

/// Small glowing legend dot, as on the Processes cards.
pub(super) fn legend_dot(p: &Painter, c: Pos2, accent: Rgb) {
    glass::glow(p, Rect::from_center_size(c, vec2(8.0, 8.0)), 4.0, rgba(accent, 170), 10.0);
    p.circle_filled(c, 3.5, glass::lerp_color(rgba(accent, 255), Color32::WHITE, 0.25));
}

/// Text that copies itself on click (hover shows a soft plate and the copy cursor). Returns (rect, clicked).
#[allow(clippy::too_many_arguments)]
pub(super) fn copyable(ui: &mut Ui, id: Id, pos: Pos2, align: Align2, text: &str, font: FontId, color: Color32, max_w: f32) -> (Rect, bool) {
    let p = ui.painter().clone();
    let g = glass::elided(&p, text, max_w, font, color);
    let r = align.anchor_size(pos, g.size());
    let hit = r.expand2(vec2(5.0, 2.0));
    let resp = ui.interact(hit, id, Sense::click());
    if resp.hovered() {
        p.rect_filled(hit, 6.0, white(14));
        ui.ctx().set_cursor_icon(CursorIcon::Copy);
    }
    p.galley(r.min, g, color);
    (r, resp.clicked())
}

/// A sparkline for series with gaps: NaN (a timeout) breaks the line and leaves a small red tick on the baseline.
pub(super) fn spark_gaps(p: &Painter, rect: Rect, vals: &[f32], max: f32, cap: usize, color: Rgb) {
    let n = vals.len();
    if n == 0 || !rect.is_positive() {
        return;
    }
    let dx = rect.width() / (cap.max(2) - 1) as f32;
    let x_of = |i: usize| rect.right() - (n - 1 - i) as f32 * dx;
    let mut i = 0;
    while i < n {
        if !vals[i].is_finite() {
            let x = x_of(i);
            if x >= rect.left() - 0.5 {
                p.circle_filled(pos2(x, rect.bottom() - 1.0), 1.8, rgba(glass::RED, 220));
            }
            i += 1;
            continue;
        }
        let s = i;
        while i < n && vals[i].is_finite() {
            i += 1;
        }
        let run = &vals[s..i];
        let end_x = x_of(i - 1);
        if i == n && run.len() >= 2 {
            glass::sparkline(p, rect, run, max, cap, color);
        } else if run.len() >= 2 {
            spark_run(p, rect, run, end_x, dx, max, color);
        } else {
            let y = rect.bottom() - (run[0] / max.max(1e-6)).clamp(0.0, 1.0) * rect.height();
            p.circle_filled(pos2(end_x, y), 1.8, rgba(glass::lerp_rgb(color, (255, 255, 255), 0.35), 255));
        }
    }
}

/// One finished segment of a gapped sparkline (the glass::sparkline look, without the glowing head).
fn spark_run(p: &Painter, rect: Rect, vals: &[f32], end_x: f32, dx: f32, max: f32, color: Rgb) {
    let max = max.max(1e-6);
    let n = vals.len();
    let pts: Vec<Pos2> = vals
        .iter()
        .enumerate()
        .map(|(k, v)| pos2(end_x - (n - 1 - k) as f32 * dx, rect.bottom() - (v / max).clamp(0.0, 1.0) * rect.height()))
        .collect();
    let mut mesh = Mesh::default();
    for q in &pts {
        let lift = (rect.bottom() - q.y) / rect.height();
        mesh.colored_vertex(*q, rgba(color, (60.0 + 90.0 * lift) as u8));
        mesh.colored_vertex(pos2(q.x, rect.bottom()), rgba(color, 0));
    }
    for k in 0..(pts.len() as u32 - 1) {
        let (a, b, c, d) = (2 * k, 2 * k + 1, 2 * k + 2, 2 * k + 3);
        mesh.add_triangle(a, b, c);
        mesh.add_triangle(b, d, c);
    }
    p.add(Shape::mesh(mesh));
    p.add(Shape::line(pts.clone(), Stroke::new(10.0, rgba(color, 22))));
    p.add(Shape::line(pts.clone(), Stroke::new(5.0, rgba(color, 52))));
    p.add(Shape::line(pts, Stroke::new(1.8, rgba(glass::lerp_rgb(color, (255, 255, 255), 0.35), 255))));
}

pub(super) fn band_str(b: f32) -> String {
    if (b - b.round()).abs() < 0.05 { format!("{b:.0}") } else { format!("{b:.1}") }
}

/// Wi‑Fi network name when connected over Wi‑Fi, else the adapter's friendly name.
pub(crate) fn network_name(ov: &Overview, a: &Adapter) -> String {
    if a.kind == LinkKind::WiFi {
        if let Some(ssid) = ov.wifi.as_ref().filter(|w| w.connected).and_then(|w| w.ssid.as_deref()) {
            if !ssid.trim().is_empty() {
                return ssid.to_owned();
            }
        }
    }
    a.name.clone()
}

fn internet_down(ov: &Overview) -> bool {
    let h = &ov.internet_hist;
    h.len() >= 3 && h.iter().rev().take(3).all(|v| !v.is_finite())
}

fn ms_parts(v: Option<f32>) -> (String, &'static str) {
    match v {
        Some(v) if v.is_finite() && v < 10.0 => (format!("{v:.1}"), "ms"),
        Some(v) if v.is_finite() => (format!("{v:.0}"), "ms"),
        _ => ("\u{2014}".into(), ""),
    }
}

/// (loss %, jitter ms) over an RTT history.
pub(crate) fn loss_jitter(h: &[f32]) -> Option<(f32, f32)> {
    if h.len() < 3 {
        return None;
    }
    let lost = h.iter().filter(|v| !v.is_finite()).count() as f32 / h.len() as f32 * 100.0;
    let (mut sum, mut n) = (0.0f32, 0u32);
    for w in h.windows(2) {
        if w[0].is_finite() && w[1].is_finite() {
            sum += (w[1] - w[0]).abs();
            n += 1;
        }
    }
    Some((lost, if n > 0 { sum / n as f32 } else { 0.0 }))
}

/// Up adapters other than the primary: physical first, then VPNs, then virtual switches.
pub(crate) fn other_adapters(ov: &Overview) -> Vec<&Adapter> {
    let primary = ov.primary().map(|a| a.index);
    let mut v: Vec<&Adapter> =
        ov.adapters.iter().filter(|a| a.up && Some(a.index) != primary && a.kind != LinkKind::Loopback).collect();
    let rank = |k: LinkKind| match k {
        LinkKind::Ethernet | LinkKind::WiFi | LinkKind::Cellular => 0,
        LinkKind::Vpn => 1,
        _ => 2,
    };
    v.sort_by_key(|a| (rank(a.kind), a.name.to_lowercase()));
    v
}

// ------------------------------------------------------------------ toolbar

/// Right side of the toolbar row while this page is shown (`rect` is the free space right of the sub-tabs).
pub fn toolbar(ui: &mut Ui, rect: Rect, _st: &mut OverviewUi, cx: &mut Cx) {
    let ov = cx.view.overview.clone();
    let bw = 122.0;
    if ov.updated.is_none() || rect.width() < bw + 8.0 {
        return;
    }
    let br = Rect::from_min_size(pos2(rect.right() - bw, rect.top() + 2.0), vec2(bw, rect.height() - 4.0));
    if glass::pill_button(ui, Id::new("net-ov-copy"), br, "Copy details", Tone::Glass, false).clicked() {
        ui.ctx().copy_text(summary(&ov, cx.view));
        cx.toast("Network details copied", false);
    }
    let room = br.left() - 14.0 - rect.left();
    let up = ov.adapters.iter().filter(|x| x.up && x.kind != LinkKind::Loopback).count();
    if room > 110.0 && !ov.adapters.is_empty() {
        let label = format!("{up} of {} adapters up", ov.adapters.len());
        let p = ui.painter();
        let g = glass::elided(p, &label, room, glass::font(12.5), text2());
        p.galley(pos2(br.left() - 14.0 - g.size().x, rect.center().y - g.size().y / 2.0), g, text2());
    }
}

/// Plain-text summary for "Copy details" (support tickets, notes).
fn summary(ov: &Overview, view: &NetView) -> String {
    let mut s = String::new();
    if !ov.hostname.is_empty() {
        let _ = writeln!(s, "Computer: {}", ov.hostname);
    }
    let Some(a) = ov.primary() else {
        s.push_str("Network: not connected\n");
        return s;
    };
    let _ = writeln!(s, "Network: {} ({})", network_name(ov, a), a.kind.label().replace('\u{2011}', "-"));
    let _ = writeln!(s, "Adapter: {} ({})", a.name, a.description);
    if let Some((ip, pre)) = a.first_ipv4() {
        let _ = writeln!(s, "IPv4: {ip}/{pre} (mask {})", mask(pre));
    }
    if let Some(v6) = global_v6(a) {
        let _ = writeln!(s, "IPv6: {v6}");
    }
    if let Some(m) = &a.mac {
        let _ = writeln!(s, "MAC: {}", mac_str(m));
    }
    if let Some(gw) = a.gateway_v4() {
        let _ = write!(s, "Gateway: {gw}");
        if let Some(m) = &ov.gateway_mac {
            let _ = write!(s, " ({}{})", mac_str(m), ov.gateway_vendor.map(|v| format!(", {v}")).unwrap_or_default());
        }
        s.push('\n');
    }
    if !a.dns.is_empty() {
        let dns: Vec<String> = a.dns.iter().map(|d| d.to_string()).collect();
        let _ = writeln!(s, "DNS: {}", dns.join(", "));
    }
    match (a.dhcp, a.dhcp_server) {
        (true, Some(d)) => {
            let _ = writeln!(s, "DHCP server: {d}");
        }
        (true, None) => s.push_str("DHCP: yes\n"),
        _ => s.push_str("Addressing: static\n"),
    }
    if let Some(e) = a.lease_expires.filter(|e| a.dhcp && *e > 0) {
        let _ = writeln!(s, "Lease expires: {}", when(e));
    }
    if !a.dns_suffix.is_empty() {
        let _ = writeln!(s, "DNS suffix: {}", a.dns_suffix);
    }
    if let Some(l) = link_speed(a) {
        let _ = writeln!(s, "Link speed: {}", l.replace('\u{2193}', "down").replace('\u{2191}', "up"));
    }
    if a.mtu > 0 {
        let _ = writeln!(s, "MTU: {}", a.mtu);
    }
    if let Some(w) = ov.wifi.as_ref().filter(|w| w.connected && a.kind == LinkKind::WiFi) {
        let _ = write!(s, "Wi-Fi: {}% signal", w.signal);
        if let Some(r) = w.rssi {
            let _ = write!(s, ", {r} dBm");
        }
        if let (Some(ch), Some(b)) = (w.channel, w.band_ghz) {
            let _ = write!(s, ", channel {ch} ({} GHz)", band_str(b));
        }
        if !w.security.is_empty() {
            let _ = write!(s, ", {}", w.security.replace('\u{2011}', "-"));
        }
        s.push('\n');
    }
    let _ = writeln!(s, "Latency: router {}, internet {}", fmt::ms(ov.gateway_ms), fmt::ms(ov.internet_ms));
    if let PublicIp::Known(ip) = &ov.public_ip {
        let _ = writeln!(s, "Public IP: {ip}");
    }
    if view.devices.finished.is_some() {
        let _ = writeln!(s, "Devices online: {}", view.devices.online());
    }
    s
}

// ------------------------------------------------------------------ body

/// A key/value row; `copy` is what a click copies.
pub(super) struct Kv {
    pub key: &'static str,
    pub val: String,
    pub copy: Option<String>,
}

pub(super) fn kv(key: &'static str, val: impl Into<String>) -> Kv {
    Kv { key, val: val.into(), copy: None }
}

pub(super) fn kv_copy(key: &'static str, val: impl Into<String>, copy: impl Into<String>) -> Kv {
    Kv { key, val: val.into(), copy: Some(copy.into()) }
}

/// "Addresses" and "Configuration" columns of the Connection panel.
fn conn_rows(ov: &Overview, a: &Adapter) -> (Vec<Kv>, Vec<Kv>) {
    let mut addr = Vec::new();
    match a.first_ipv4() {
        Some((ip, pre)) => {
            addr.push(kv_copy("IPv4 address", format!("{ip}/{pre}"), ip.to_string()));
            addr.push(kv("Subnet mask", mask(pre).to_string()));
        }
        None => addr.push(kv("IPv4 address", "None")),
    }
    match global_v6(a) {
        Some(v6) => addr.push(kv_copy("IPv6 address", v6.to_string(), v6.to_string())),
        None if !a.ipv6.is_empty() => addr.push(kv("IPv6 address", "Link-local only")),
        None => addr.push(kv("IPv6 address", "Not configured")),
    }
    if let Some(m) = &a.mac {
        addr.push(kv_copy("MAC address", mac_str(m), mac_str(m)));
    }
    match a.gateway_v4() {
        Some(gw) => {
            addr.push(kv_copy("Gateway", gw.to_string(), gw.to_string()));
            if let Some(m) = &ov.gateway_mac {
                let v = match ov.gateway_vendor {
                    Some(vendor) => format!("{vendor} \u{b7} {}", mac_str(m)),
                    None => mac_str(m),
                };
                addr.push(kv_copy("Router", v, mac_str(m)));
            }
        }
        None => addr.push(kv("Gateway", "None")),
    }
    if !a.dns.is_empty() {
        let all: Vec<String> = a.dns.iter().map(|d| d.to_string()).collect();
        let shown = if all.len() > 1 { format!("{}  +{}", all[0], all.len() - 1) } else { all[0].clone() };
        addr.push(kv_copy("DNS servers", shown, all.join(", ")));
    }

    let mut cfg = vec![kv("Type", a.kind.label()), kv("Adapter", clean_description(&a.description))];
    if a.dhcp {
        cfg.push(match a.dhcp_server {
            Some(d) => kv_copy("DHCP server", d.to_string(), d.to_string()),
            None => kv("Addressing", "DHCP"),
        });
        if let Some(t) = a.lease_obtained.filter(|t| *t > 0) {
            cfg.push(kv("Lease obtained", when(t)));
        }
        if let Some(t) = a.lease_expires.filter(|t| *t > 0) {
            cfg.push(kv("Lease expires", when(t)));
        }
    } else {
        cfg.push(kv("Addressing", "Static (manual)"));
    }
    if !a.dns_suffix.is_empty() {
        cfg.push(kv("DNS suffix", a.dns_suffix.clone()));
    }
    if a.mtu > 0 {
        cfg.push(kv("MTU", format!("{} bytes", a.mtu)));
    }
    if let Some(l) = link_speed(a) {
        cfg.push(kv("Link speed", l));
    }
    (addr, cfg)
}

fn wifi_rows(w: &WifiStatus) -> Vec<Kv> {
    let mut v = Vec::new();
    match w.ssid.as_deref().filter(|s| !s.is_empty()) {
        Some(s) => v.push(kv_copy("Network", s, s)),
        None => v.push(kv("Network", "Hidden by Windows")),
    }
    if let Some(b) = &w.bssid {
        v.push(kv_copy("BSSID", mac_str(b), mac_str(b)));
    }
    match (w.channel, w.band_ghz) {
        (Some(c), Some(b)) => v.push(kv("Channel", format!("{c} \u{b7} {} GHz", band_str(b)))),
        (Some(c), None) => v.push(kv("Channel", c.to_string())),
        _ => {}
    }
    if !w.phy.is_empty() {
        v.push(kv("Standard", w.phy.clone()));
    }
    if !w.security.is_empty() {
        v.push(kv("Security", w.security.clone()));
    }
    match (w.rx_mbps, w.tx_mbps) {
        (Some(r), Some(t)) => v.push(kv("Link rate", format!("\u{2193} {r:.0}  \u{2191} {t:.0} Mbps"))),
        (Some(r), None) => v.push(kv("Link rate", format!("{r:.0} Mbps"))),
        _ => {}
    }
    v
}

/// What the right-hand lower panel shows.
struct Side<'a> {
    wifi: Option<&'a WifiStatus>,
    wifi_rows: Vec<Kv>,
    others: Vec<&'a Adapter>,
    /// The primary link is not Wi‑Fi (so a disconnected Wi‑Fi radio is expected).
    wired: bool,
}

impl Side<'_> {
    fn note(&self) -> Option<&str> {
        self.wifi.filter(|w| w.connected).and_then(|w| w.note.as_deref()).filter(|n| !n.is_empty())
    }

    fn height(&self, p: &Painter, w: f32) -> f32 {
        let wifi = match self.wifi {
            Some(s) if s.connected => {
                let note = self.note().map_or(0.0, |n| wrap(p, n, w, glass::font(11.5), text3(), 4).size().y + 10.0);
                WIFI_BLOCK + self.wifi_rows.len() as f32 * KV + note
            }
            Some(_) => WIFI_OFF_BLOCK,
            None => 0.0,
        };
        let rows = self.others.len() as f32 * OTHER_ROW;
        let others = match self.wifi {
            None => rows.max(70.0),
            Some(_) if self.others.is_empty() => 0.0,
            Some(_) => 36.0 + rows,
        };
        HEAD + wifi + others + FOOT
    }
}

struct Plan {
    four: bool,
    stacked: bool,
    lw: f32,
    two_col: bool,
    conn_h: f32,
    side_h: f32,
}

pub fn body(ui: &mut Ui, rect: Rect, _st: &mut OverviewUi, cx: &mut Cx) {
    let ov = cx.view.overview.clone();
    let w = rect.width();
    let four = w >= 956.0;
    let stacked = w < 860.0;
    let cards_h = if four { CARD_H } else { CARD_H * 2.0 + GAP };
    let top_h = HERO_H + GAP + cards_h + GAP;
    let lw = if stacked { w } else { ((w - GAP) * 0.57).round() };
    let rw = if stacked { w } else { w - GAP - lw };

    let primary = ov.primary().filter(|_| ov.updated.is_some());
    let (addr, cfg) = primary.map(|a| conn_rows(&ov, a)).unwrap_or_default();
    let two_col = lw - 2.0 * PAD >= 500.0;
    let conn_h = if primary.is_none() {
        180.0
    } else if two_col {
        HEAD + 22.0 + addr.len().max(cfg.len()) as f32 * KV + FOOT
    } else {
        HEAD + 22.0 + addr.len() as f32 * KV + 13.0 + 22.0 + cfg.len() as f32 * KV + FOOT
    };
    let side = Side {
        wifi: ov.wifi.as_ref().filter(|_| ov.updated.is_some()),
        wifi_rows: ov.wifi.as_ref().map(wifi_rows).unwrap_or_default(),
        others: other_adapters(&ov),
        wired: primary.is_some_and(|a| a.kind != LinkKind::WiFi),
    };
    let side_h = side.height(ui.painter(), rw - 2.0 * PAD);
    let plan = Plan { four, stacked, lw, two_col, conn_h, side_h };

    let lower = rect.height() - top_h;
    if !stacked && lower >= conn_h.max(side_h).min(250.0) {
        page(ui, rect, &ov, cx, &plan, (&addr, &cfg), &side, lower);
    } else {
        // Too short or too narrow: the whole page scrolls and the panels take their natural height.
        let lower = if stacked { conn_h + GAP + side_h } else { conn_h.max(side_h) };
        ui.scope_builder(UiBuilder::new().max_rect(rect), |ui| {
            ScrollArea::vertical().id_salt("net-ov-page").auto_shrink([false, false]).show(ui, |ui| {
                let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), top_h + lower), Sense::hover());
                page(ui, r, &ov, cx, &plan, (&addr, &cfg), &side, lower);
            });
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn page(ui: &mut Ui, r: Rect, ov: &Overview, cx: &mut Cx, plan: &Plan, conn: (&[Kv], &[Kv]), side: &Side, lower: f32) {
    let hero_r = Rect::from_min_size(r.min, vec2(r.width(), HERO_H));
    hero(ui, hero_r, ov, cx);
    let cards_h = if plan.four { CARD_H } else { CARD_H * 2.0 + GAP };
    let cards_r = Rect::from_min_size(pos2(r.left(), hero_r.bottom() + GAP), vec2(r.width(), cards_h));
    cards(ui, cards_r, ov, cx, plan.four);
    let top = cards_r.bottom() + GAP;
    let (conn_r, side_r) = if plan.stacked {
        let c = Rect::from_min_size(pos2(r.left(), top), vec2(r.width(), plan.conn_h));
        (c, Rect::from_min_size(pos2(r.left(), c.bottom() + GAP), vec2(r.width(), plan.side_h)))
    } else {
        (
            Rect::from_min_size(pos2(r.left(), top), vec2(plan.lw, lower)),
            Rect::from_min_max(pos2(r.left() + plan.lw + GAP, top), pos2(r.right(), top + lower)),
        )
    };
    conn_panel(ui, conn_r, ov, cx, conn, plan);
    side_panel(ui, side_r, ov, cx, side);
}

// ------------------------------------------------------------------ hero

/// The glass orb at the heart of the hero: a tinted glass sphere lit from inside, with the link glyph.
fn orb(p: &Painter, c: Pos2, d: f32, color: Rgb, kind: LinkKind, lit: bool) {
    let r = Rect::from_center_size(c, vec2(d, d));
    if lit {
        glass::glow(p, r.shrink(d * 0.08), d / 2.0, rgba(color, 74), 38.0);
    }
    glass::material(
        p,
        r,
        d / 2.0,
        &glass::Mat {
            fill: (30, 8),
            tint: Some((color, if lit { 0.26 } else { 0.07 })),
            edge_tint: Some((color, if lit { 0.5 } else { 0.15 })),
            band: d * 0.14,
            band_strength: 1.5,
            rim: 1.35,
            shadow: Some((26, 10, 64)),
            spot: 26,
            spill: Some((c + vec2(0.0, d * 0.22), rgba(color, if lit { 110 } else { 24 }), d * 0.75)),
        },
    );
    // Specular highlight high on the sphere.
    glass::blob(p, c + vec2(-d * 0.13, -d * 0.2), d * 0.2, white(if lit { 30 } else { 14 }));
    glyphs::link(p, c, d * 0.46, kind, if lit { white(245) } else { text2() });
}

fn hero(ui: &mut Ui, r: Rect, ov: &Overview, cx: &mut Cx) {
    let p = ui.painter().clone();
    let orb_d = (r.height() - 44.0).min(108.0);
    let orb_c = pos2(r.left() + 24.0 + orb_d / 2.0, r.center().y);
    let x0 = orb_c.x + orb_d / 2.0 + 24.0;

    if ov.updated.is_none() {
        glass::card(&p, r, widgets::RADIUS);
        orb(&p, orb_c, orb_d, (142, 142, 160), LinkKind::Other, false);
        p.text(pos2(x0, r.center().y - 4.0), Align2::LEFT_BOTTOM, "Reading network\u{2026}", glass::font_sb(22.0), text2());
        p.text(pos2(x0, r.center().y + 4.0), Align2::LEFT_TOP, "Looking at adapters, routes and Wi\u{2011}Fi", glass::font(13.0), text3());
        return;
    }
    let Some(a) = ov.primary() else {
        hero_offline(ui, r, ov, cx, orb_c, orb_d, x0);
        return;
    };
    let accent = link_color(a.kind);
    let load = ov.rx_hist.iter().rev().take(5).fold(0.0f32, |m, v| if v.is_finite() { m.max(*v) } else { m });
    let link = (a.link_rx_bps.max(1) as f32 / 8.0).max(1.0);
    glass::card_lit(&p, r, widgets::RADIUS, accent, 0.35 + 0.4 * (load / link * 20.0).min(1.0), orb_c);
    orb(&p, orb_c, orb_d, accent, a.kind, true);

    let stats_w = (r.width() * 0.4).clamp(300.0, 440.0);
    let stats_l = r.right() - PAD - 4.0 - stats_w;
    let tw = (stats_l - 34.0 - x0).max(60.0);
    p.line_segment([pos2(stats_l - 22.0, r.top() + 26.0), pos2(stats_l - 22.0, r.bottom() - 26.0)], Stroke::new(1.0, white(16)));

    // Left: status, name, adapter line, chips.
    let (status, scol) = if internet_down(ov) { ("Connected \u{b7} no internet", glass::ORANGE) } else { ("Connected", glass::GREEN) };
    let sy = r.top() + 30.0;
    widgets::status_dot(&p, pos2(x0 + 4.0, sy), scol, true);
    p.text(pos2(x0 + 14.0, sy), Align2::LEFT_CENTER, status, glass::font_sb(12.5), glass::lerp_color(rgba(scol, 255), Color32::WHITE, 0.35));
    let name = network_name(ov, a);
    let g = glass::elided(&p, &name, tw, glass::font_sb(26.0), TEXT);
    p.galley(pos2(x0 - 1.0, r.top() + 42.0), g, TEXT);
    let mut parts = Vec::new();
    if name != a.name {
        parts.push(a.name.clone());
    }
    parts.push(clean_description(&a.description));
    let speed = a.link_rx_bps.max(a.link_tx_bps);
    if speed > 0 {
        parts.push(fmt::bits(speed));
    }
    parts.push(if a.dhcp { "DHCP".into() } else { "Static IP".into() });
    let g = glass::elided(&p, &parts.join("  \u{b7}  "), tw, glass::font(13.0), text2());
    p.galley(pos2(x0, r.top() + 80.0), g, text2());
    let mut chip_x = x0;
    let neutral = (150, 150, 172);
    let mut chips: Vec<(String, Rgb, bool)> = vec![(a.kind.label().to_owned(), accent, true)];
    if global_v6(a).is_some() {
        chips.push(("IPv6".into(), neutral, false));
    }
    let vpn = ov.adapters.iter().find(|v| {
        v.up && v.kind == LinkKind::Vpn && v.index != a.index && v.first_ipv4().is_some_and(|(ip, _)| !ip.is_link_local())
    });
    if let Some(v) = vpn {
        let label = v.name.split(['[', '(']).next().unwrap_or("").trim();
        chips.push((if label.is_empty() || label.len() > 18 { "VPN".into() } else { format!("{label} VPN") }, glass::PURPLE, false));
    }
    for (label, tint, glow) in chips {
        let est = label.chars().count() as f32 * 7.0 + 16.0;
        if chip_x + est > x0 + tw {
            break;
        }
        let cr = widgets::chip(&p, pos2(chip_x, r.top() + 117.0), &label, tint, glow);
        chip_x = cr.right() + 6.0;
    }

    // Right: This PC / Router / DNS / Public IP.
    let col_w = (stats_w - 20.0) / 2.0;
    let cell_h = 50.0;
    let gy = r.center().y - (cell_h * 2.0 + 12.0) / 2.0;
    let cell = |i: usize| pos2(stats_l + (i % 2) as f32 * (col_w + 20.0), gy + (i / 2) as f32 * (cell_h + 12.0));
    let mut copied: Option<(String, &str)> = None;

    let (ip_txt, ip_copy) = match a.first_ipv4() {
        Some((ip, pre)) => (format!("{ip}/{pre}"), Some(ip.to_string())),
        None => ("No IPv4 address".to_owned(), None),
    };
    let host = if ov.hostname.is_empty() { "This computer".to_owned() } else { ov.hostname.clone() };
    if stat_cell(ui, cell(0), col_w, "This PC", &ip_txt, ip_copy.is_some(), &host, "ov-pc") {
        copied = ip_copy.map(|t| (t, "IP copied"));
    }

    let gw = a.gateway_v4();
    let router_sub = match (ov.gateway_vendor, ov.gateway_ms) {
        (Some(v), Some(ms)) => format!("{v} \u{b7} {}", fmt::ms(Some(ms))),
        (Some(v), None) => v.to_owned(),
        (None, Some(ms)) => format!("Responds in {}", fmt::ms(Some(ms))),
        (None, None) if gw.is_some() => "Default gateway".to_owned(),
        _ => "No default gateway".to_owned(),
    };
    let gw_txt = gw.map_or("None".to_owned(), |g| g.to_string());
    if stat_cell(ui, cell(1), col_w, "Router", &gw_txt, gw.is_some(), &router_sub, "ov-gw") {
        copied = gw.map(|g| (g.to_string(), "Router address copied"));
    }

    let dns_sub = match (a.dns.first(), gw) {
        (None, _) => "Not configured".to_owned(),
        (Some(IpAddr::V4(d)), Some(g)) if *d == g && a.dns.len() == 1 => "Your router".to_owned(),
        (Some(IpAddr::V4(d)), Some(g)) if *d == g => format!("Your router  +{}", a.dns.len() - 1),
        _ if a.dns.len() > 1 => format!("+{} more", a.dns.len() - 1),
        _ => match ov.dns_ms {
            Some(ms) => format!("Responds in {}", fmt::ms(Some(ms))),
            None => "Name server".to_owned(),
        },
    };
    let dns_txt = a.dns.first().map_or("None".to_owned(), |d| d.to_string());
    if stat_cell(ui, cell(2), col_w, "DNS", &dns_txt, !a.dns.is_empty(), &dns_sub, "ov-dns") {
        let all: Vec<String> = a.dns.iter().map(|d| d.to_string()).collect();
        copied = Some((all.join(", "), "DNS servers copied"));
    }

    // Public IP: looked up only on request (it asks an outside service).
    let pc = cell(3);
    glass::caps(&p, pc, "Public IP", text2());
    let vy = pc.y + 16.0;
    match &ov.public_ip {
        PublicIp::Unknown => {
            let br = Rect::from_min_size(pos2(pc.x, vy), vec2(64.0, 24.0));
            if glass::pill_button(ui, Id::new("ov-pubip"), br, "Show", Tone::Accent, false).clicked() {
                cx.hub.fetch_public_ip();
            }
            let g = glass::elided(&p, "Asks an outside service", col_w - 74.0, glass::font(11.5), text3());
            p.galley(pos2(br.right() + 10.0, br.center().y - g.size().y / 2.0), g, text3());
        }
        PublicIp::Loading => {
            p.text(pos2(pc.x, vy + 1.0), Align2::LEFT_TOP, "Looking up\u{2026}", glass::font_sb(14.5), text2());
        }
        PublicIp::Known(ip) => {
            let txt = ip.to_string();
            let (_, hit) = copyable(ui, Id::new("ov-pubip-copy"), pos2(pc.x, vy + 1.0), Align2::LEFT_TOP, &txt, glass::font_sb(14.5), TEXT, col_w);
            if hit {
                copied = Some((txt, "Public IP copied"));
            }
            let g = glass::elided(&p, "How websites see you", col_w, glass::font(11.5), text3());
            p.galley(pos2(pc.x, pc.y + 40.0), g, text3());
        }
        PublicIp::Failed(e) => {
            let br = Rect::from_min_size(pos2(pc.x, vy), vec2(64.0, 24.0));
            if glass::pill_button(ui, Id::new("ov-pubip-retry"), br, "Retry", Tone::Glass, false).clicked() {
                cx.hub.fetch_public_ip();
            }
            // A short label; the full reason on hover.
            let col = glass::lerp_color(rgba(glass::ORANGE, 255), Color32::WHITE, 0.35);
            let g = glass::elided(&p, "Lookup failed", col_w - 74.0, glass::font(11.5), col);
            let tr = Rect::from_min_size(pos2(br.right() + 10.0, br.center().y - g.size().y / 2.0), g.size());
            p.galley(tr.min, g, col);
            ui.interact(tr, Id::new("ov-pubip-err"), Sense::hover()).on_hover_text(e.as_str());
        }
    }

    if let Some((t, msg)) = copied {
        ui.ctx().copy_text(t);
        cx.toast(msg, false);
    }
}

/// Caps label, a (copyable) value and a quiet subline. Returns true when the value was clicked.
#[allow(clippy::too_many_arguments)]
fn stat_cell(ui: &mut Ui, pos: Pos2, w: f32, label: &str, value: &str, copy: bool, sub: &str, id: &str) -> bool {
    let p = ui.painter().clone();
    glass::caps(&p, pos, label, text2());
    let vpos = pos2(pos.x, pos.y + 17.0);
    let hit = if copy {
        copyable(ui, Id::new(id), vpos, Align2::LEFT_TOP, value, glass::font_sb(14.5), TEXT, w).1
    } else {
        let g = glass::elided(&p, value, w, glass::font_sb(14.5), text2());
        p.galley(vpos, g, text2());
        false
    };
    let g = glass::elided(&p, sub, w, glass::font(11.5), text3());
    p.galley(pos2(pos.x, pos.y + 40.0), g, text3());
    hit
}

#[allow(clippy::too_many_arguments)]
fn hero_offline(ui: &mut Ui, r: Rect, ov: &Overview, cx: &mut Cx, orb_c: Pos2, orb_d: f32, x0: f32) {
    let p = ui.painter().clone();
    glass::card_lit(&p, r, widgets::RADIUS, glass::ORANGE, 0.12, orb_c);
    orb(&p, orb_c, orb_d, (150, 150, 168), LinkKind::Other, false);
    let tw = r.right() - PAD - x0;
    let sy = r.top() + 30.0;
    widgets::status_dot(&p, pos2(x0 + 4.0, sy), glass::ORANGE, false);
    p.text(pos2(x0 + 14.0, sy), Align2::LEFT_CENTER, "Not connected", glass::font_sb(12.5), text2());
    let g = glass::elided(&p, "No network", tw, glass::font_sb(26.0), TEXT);
    p.galley(pos2(x0 - 1.0, r.top() + 42.0), g, TEXT);
    let has_wifi = ov.wifi.is_some();
    let msg = if ov.adapters.iter().any(|a| a.up) {
        "No adapter has a route to the internet. Check the cable or your router, or join a Wi\u{2011}Fi network."
    } else if has_wifi {
        "No adapter is connected. Plug in a network cable or join a Wi\u{2011}Fi network."
    } else {
        "No adapter is connected. Plug in a network cable to get online."
    };
    let g = glass::elided(&p, msg, tw, glass::font(13.0), text2());
    p.galley(pos2(x0, r.top() + 80.0), g, text2());
    let by = r.top() + 104.0;
    let b1 = Rect::from_min_size(pos2(x0, by), vec2(112.0, 28.0));
    if glass::pill_button(ui, Id::new("ov-off-if"), b1, "Interfaces", Tone::Glass, false).clicked() {
        cx.goto = Some(Page::Interfaces);
    }
    if has_wifi {
        let b2 = Rect::from_min_size(pos2(b1.right() + 8.0, by), vec2(144.0, 28.0));
        if glass::pill_button(ui, Id::new("ov-off-wifi"), b2, "Nearby Wi\u{2011}Fi", Tone::Accent, false).clicked() {
            ui.ctx().data_mut(|d| d.insert_temp(Id::new(FOCUS_WIFI), true));
            cx.hub.wifi_scan();
            cx.goto = Some(Page::Interfaces);
        }
    }
}

// ------------------------------------------------------------------ cards

/// Text column of a card, laid out exactly like the Processes tab cards.
#[allow(clippy::too_many_arguments)]
fn text_block(p: &Painter, r: Rect, label: &str, value: (&str, &str), sub: &str, sub2: Option<&str>, accent: Rgb, big: f32) {
    let x = r.left() + 18.0;
    let lr = glass::caps(p, pos2(x + 13.0, r.top() + 16.0), label, text2());
    legend_dot(p, pos2(x + 4.0, lr.center().y), accent);
    glass::big_value(p, pos2(x - 1.0, r.top() + 34.0), value.0, value.1, big);
    let w = r.width() - 30.0;
    let g = glass::elided(p, sub, w, glass::font(12.5), text2());
    p.galley(pos2(x, r.top() + 74.0), g, text2());
    if let Some(s2) = sub2 {
        let g = glass::elided(p, s2, w, glass::font(11.5), text3());
        p.galley(pos2(x, r.top() + 92.0), g, text3());
    }
}

fn cards(ui: &mut Ui, r: Rect, ov: &Overview, cx: &mut Cx, four: bool) {
    let p = ui.painter().clone();
    let rs: [Rect; 4] = if four {
        let w = (r.width() - GAP * 3.0) / 4.0;
        std::array::from_fn(|i| Rect::from_min_size(pos2(r.left() + i as f32 * (w + GAP), r.top()), vec2(w, CARD_H)))
    } else {
        let w = (r.width() - GAP) / 2.0;
        std::array::from_fn(|i| {
            Rect::from_min_size(pos2(r.left() + (i % 2) as f32 * (w + GAP), r.top() + (i / 2) as f32 * (CARD_H + GAP)), vec2(w, CARD_H))
        })
    };
    if ov.updated.is_none() {
        for c in rs {
            glass::card(&p, c, widgets::RADIUS);
        }
        return;
    }
    // Text on the left, chart on the right (as on the Processes tab).
    let split = |c: Rect| -> (Rect, Rect) {
        let cut = c.left() + c.width() * 0.5;
        (Rect::from_min_max(c.min, pos2(cut, c.max.y)), Rect::from_min_max(pos2(cut + 4.0, c.top() + 18.0), pos2(c.right() - 16.0, c.bottom() - 16.0)))
    };
    let big = |c: Rect| if c.width() >= 230.0 { 27.0 } else { 22.0 };
    let src = |c: Rect| pos2(c.center().x, c.bottom() - 6.0);
    let primary = ov.primary();

    // Download / Upload.
    let flows = [
        ("Download", glass::BLUE, &ov.rx_hist, primary.map_or(0.0, |a| a.rx_ps), primary.map_or(0, |a| a.rx_bytes), "received"),
        ("Upload", glass::PURPLE, &ov.tx_hist, primary.map_or(0.0, |a| a.tx_ps), primary.map_or(0, |a| a.tx_bytes), "sent"),
    ];
    for (i, (label, accent, hist, now, total, verb)) in flows.into_iter().enumerate() {
        let vals: Vec<f32> = hist.iter().map(|v| if v.is_finite() { v.max(0.0) } else { 0.0 }).collect();
        let peak = vals.iter().copied().fold(0.0f32, f32::max);
        let max = peak.max(64.0 * 1024.0) * 1.15;
        let (t, c) = split(rs[i]);
        glass::card_lit(&p, rs[i], widgets::RADIUS, accent, vals.last().copied().unwrap_or(0.0) / max, src(c));
        let (n, u) = fmt::rate_parts(now);
        let sub = if peak > 0.0 { format!("Peak {}", fmt::rate(peak as f64)) } else { "Idle".to_owned() };
        let sub2 = (total > 0).then(|| format!("{} {verb}", fmt::bytes(total)));
        text_block(&p, t, label, (&n, u), &sub, sub2.as_deref(), accent, big(rs[i]));
        glass::sparkline(&p, c, &vals, max, NET_HIST, accent);
    }

    // Latency: router RTT big, internet and DNS below, router loss and jitter from the history.
    {
        let accent = glass::GREEN;
        let (t, c) = split(rs[2]);
        let hist: Vec<f32> = ov.gateway_hist.iter().copied().collect();
        let max = hist.iter().copied().filter(|v| v.is_finite()).fold(1.0f32, f32::max) * 1.35;
        glass::card_lit(&p, rs[2], widgets::RADIUS, accent, if ov.gateway_ms.is_some() { 0.4 } else { 0.15 }, src(c));
        let has_gw = primary.and_then(|a| a.gateway_v4()).is_some();
        // One lost ping shouldn't blank the number: fall back to the latest reply of the last few rounds.
        let recent = ov.gateway_ms.or_else(|| hist.iter().rev().take(3).copied().find(|v| v.is_finite()));
        let (n, u) = ms_parts(recent);
        let w = t.width() - 30.0;
        let lj = loss_jitter(&hist);
        let long = format!("Internet {} \u{b7} DNS {}", fmt::ms(ov.internet_ms), fmt::ms(ov.dns_ms));
        let fits = p.layout_no_wrap(long.clone(), glass::font(12.5), TEXT).size().x <= w;
        let (sub, sub2) = if !has_gw {
            ("No router".to_owned(), format!("Internet {}", fmt::ms(ov.internet_ms)))
        } else if fits {
            let s2 = match lj {
                Some((loss, jit)) => format!("Router loss {loss:.0}% \u{b7} jitter {}", fmt::ms(Some(jit))),
                None => "Measuring\u{2026}".to_owned(),
            };
            (long, s2)
        } else {
            let s2 = match lj {
                Some((loss, _)) => format!("DNS {} \u{b7} {loss:.0}% loss", fmt::ms(ov.dns_ms)),
                None => format!("DNS {}", fmt::ms(ov.dns_ms)),
            };
            (format!("Internet {}", fmt::ms(ov.internet_ms)), s2)
        };
        let sub = if has_gw && recent.is_none() && hist.len() >= 2 {
            "No reply from router".to_owned()
        } else {
            sub
        };
        text_block(&p, t, "Latency", (&n, u), &sub, Some(&sub2), accent, big(rs[2]));
        spark_gaps(&p, c, &hist, max, NET_HIST, accent);
    }

    devices_card(ui, rs[3], split(rs[3]), cx, big(rs[3]));
}

fn devices_card(ui: &mut Ui, r: Rect, (t, c): (Rect, Rect), cx: &mut Cx, big: f32) {
    let p = ui.painter().clone();
    let dt = cx.view.devices.clone();
    let scanning = dt.scanning() || cx.hub.is_scanning();
    let online = dt.online();
    let load = if scanning { 0.5 } else { (online as f32 / 30.0).min(1.0) * 0.6 };
    glass::card_lit(&p, r, widgets::RADIUS, DEVICES, load, pos2(c.center().x, c.bottom() - 6.0));
    // The whole card opens the Devices page.
    let resp = ui.interact(r, Id::new("ov-devices-card"), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    glass::chevron(&p, pos2(r.right() - 20.0, r.top() + 22.0), 3.6, false, if resp.hovered() { TEXT } else { text3() });
    if resp.clicked() {
        cx.goto = Some(Page::Devices);
    }

    let never = !scanning && dt.finished.is_none() && dt.devices.is_empty();
    let x = t.left() + 18.0;
    if never || (!scanning && dt.error.is_some() && dt.devices.is_empty()) {
        let lr = glass::caps(&p, pos2(x + 13.0, t.top() + 16.0), "Devices", text2());
        legend_dot(&p, pos2(x + 4.0, lr.center().y), DEVICES);
        let (title, msg, btn) = match &dt.error {
            Some(e) => ("Can't scan", e.as_str(), "Try again"),
            None => ("Not scanned", "Find who's on your network", "Scan"),
        };
        p.text(pos2(x - 1.0, t.top() + 38.0), Align2::LEFT_TOP, title, glass::font_sb(19.0), TEXT);
        let g = wrap(&p, msg, t.width() - 30.0, glass::font(11.5), text3(), 3);
        p.galley(pos2(x, t.top() + 70.0), g, text3());
        let bw = 96.0f32.min(c.width());
        let br = Rect::from_center_size(pos2(c.center().x, c.center().y + 2.0), vec2(bw, 30.0));
        if glass::pill_button(ui, Id::new("ov-scan"), br, btn, Tone::Accent, true).clicked() {
            cx.hub.scan();
        }
        return;
    }

    let subnet = dt.subnet.map(|(n, pre)| format!("{n}/{pre}"));
    let n = online.to_string();
    if scanning {
        let sub = format!("Scanning\u{2026} {:.0}%", (dt.progress.clamp(0.0, 1.0) * 100.0).round());
        text_block(&p, t, "Devices", (&n, "found"), &sub, subnet.as_deref(), DEVICES, big);
        let bar = Rect::from_min_max(pos2(c.left(), c.bottom() - 8.0), c.max);
        widgets::progress(&p, bar, dt.progress, DEVICES);
        device_dots(&p, Rect::from_min_max(c.min + vec2(0.0, 6.0), pos2(c.right() - 14.0, bar.top() - 8.0)), &dt);
    } else {
        let fresh = dt.devices.iter().filter(|d| d.is_new && d.online).count();
        let sub = match (fresh, dt.devices.len()) {
            (0, total) if total > online => format!("{} offline", total - online),
            (0, _) => subnet.clone().unwrap_or_else(|| "On this network".into()),
            (1, _) => "1 new device".to_owned(),
            (f, _) => format!("{f} new devices"),
        };
        let sub2 = dt.finished.map(|f| format!("Scanned {}", fmt::ago(f)));
        text_block(&p, t, "Devices", (&n, "online"), &sub, sub2.as_deref(), DEVICES, big);
        device_dots(&p, Rect::from_min_max(c.min + vec2(0.0, 8.0), pos2(c.right() - 14.0, c.max.y)), &dt);
    }
}

/// One glowing dot per device in its kind's color, filling up from the bottom: a tiny map of the network.
fn device_dots(p: &Painter, area: Rect, dt: &DeviceTable) {
    if dt.devices.is_empty() || area.width() < 12.0 || area.height() < 12.0 {
        return;
    }
    let step = 13.0;
    let cols = ((area.width() + 3.0) / step).floor().max(1.0) as usize;
    let rows = ((area.height() + 3.0) / step).floor().max(1.0) as usize;
    let mut order: Vec<&Device> = dt.devices.iter().collect();
    order.sort_by_key(|d| (!d.is_gateway, !d.is_self, !d.online, d.ip));
    let cap = cols * rows;
    let (shown, more) = if order.len() > cap { (cap - 1, order.len() - (cap - 1)) } else { (order.len(), 0) };
    let block_w = cols.min(shown + usize::from(more > 0)) as f32 * step;
    let x0 = area.right() - block_w + step / 2.0;
    let pos = |k: usize| pos2(x0 + (k % cols) as f32 * step, area.bottom() - step / 2.0 - (k / cols) as f32 * step);
    for (k, d) in order.iter().take(shown).enumerate() {
        let c = pos(k);
        let col = glyphs::kind_color(d.kind);
        if d.online {
            glass::glow(p, Rect::from_center_size(c, vec2(8.0, 8.0)), 4.0, rgba(col, 120), 9.0);
            p.circle_filled(c, 3.3, glass::lerp_color(rgba(col, 255), Color32::WHITE, 0.3));
        } else {
            p.circle_stroke(c, 2.7, Stroke::new(1.1, text3()));
        }
        if d.is_new && d.online {
            p.circle_stroke(c, 5.6, Stroke::new(1.0, rgba(col, 150)));
        }
    }
    if more > 0 {
        p.text(pos(shown), Align2::CENTER_CENTER, format!("+{more}"), glass::font_sb(9.5), text2());
    }
}

// ------------------------------------------------------------------ lower panels

/// Panel title with a right-aligned quiet subtitle. Returns the content rect.
fn panel_frame(p: &Painter, r: Rect, title: &str, sub: &str) -> Rect {
    widgets::panel(p, r);
    let tr = p.text(pos2(r.left() + PAD, r.top() + 16.0), Align2::LEFT_TOP, title, glass::font_sb(15.0), TEXT);
    if !sub.is_empty() {
        let room = r.right() - PAD - tr.right() - 20.0;
        let g = glass::elided(p, sub, room, glass::font(12.0), text3());
        p.galley(pos2(r.right() - PAD - g.size().x, tr.center().y - g.size().y / 2.0), g, text3());
    }
    Rect::from_min_max(pos2(r.left() + PAD, r.top() + HEAD), pos2(r.right() - PAD, r.bottom() - FOOT))
}

/// Runs `add` with a content rect of height `h`, inside a ScrollArea when `r` is shorter than that.
fn scrolled(ui: &mut Ui, r: Rect, id: &str, h: f32, add: impl FnOnce(&mut Ui, Rect)) {
    ui.scope_builder(UiBuilder::new().max_rect(r), |ui| {
        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
        if h > r.height() + 0.5 {
            ScrollArea::vertical().id_salt(id).auto_shrink([false, false]).show(ui, |ui| {
                let (cr, _) = ui.allocate_exact_size(vec2(r.width(), h), Sense::hover());
                add(ui, cr);
            });
        } else {
            add(ui, Rect::from_min_size(r.min, vec2(r.width(), h)));
        }
    });
}

/// A column of key/value rows; returns (text, toast) when a copyable value was clicked.
pub(super) fn kv_column(ui: &mut Ui, r: Rect, section: Option<&str>, rows: &[Kv]) -> Option<(String, String)> {
    let mut out = None;
    ui.scope_builder(UiBuilder::new().max_rect(r), |ui| {
        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
        if let Some(s) = section {
            widgets::section(ui, r.width(), s);
            ui.add_space(2.0);
        }
        for row in rows {
            let (_, clicked) = widgets::kv(ui, r.width(), row.key, &row.val, row.copy.is_some());
            if let (true, Some(c)) = (clicked, &row.copy) {
                out = Some((c.clone(), format!("{} copied", row.key)));
            }
        }
    });
    out
}

fn conn_panel(ui: &mut Ui, r: Rect, ov: &Overview, cx: &mut Cx, (addr, cfg): (&[Kv], &[Kv]), plan: &Plan) {
    let p = ui.painter().clone();
    let primary = ov.primary().filter(|_| ov.updated.is_some());
    let content = panel_frame(&p, r, "Connection", primary.map_or("", |a| a.name.as_str()));
    if ov.updated.is_none() {
        return;
    }
    if primary.is_none() {
        widgets::empty_state(&p, content, "No active connection", Some("Details about your network appear here once an adapter is connected."));
        return;
    }
    let h = plan.conn_h - HEAD - FOOT;
    let mut copied = None;
    scrolled(ui, content, "ov-conn", h, |ui, cr| {
        if plan.two_col {
            let cw = (cr.width() - 40.0) / 2.0;
            let left = Rect::from_min_size(cr.min, vec2(cw, cr.height()));
            let right = Rect::from_min_size(pos2(cr.left() + cw + 40.0, cr.top()), vec2(cw, cr.height()));
            copied = kv_column(ui, left, Some("Addresses"), addr).or(copied.take());
            copied = kv_column(ui, right, Some("Configuration"), cfg).or(copied.take());
            let x = cr.left() + cw + 20.0;
            let bottom = cr.top() + 22.0 + addr.len().max(cfg.len()) as f32 * KV - 4.0;
            ui.painter().line_segment([pos2(x, cr.top() + 4.0), pos2(x, bottom)], Stroke::new(1.0, white(14)));
        } else {
            let a_h = 22.0 + addr.len() as f32 * KV;
            copied = kv_column(ui, Rect::from_min_size(cr.min, vec2(cr.width(), a_h)), Some("Addresses"), addr);
            let y = cr.top() + a_h + 6.5;
            ui.painter().line_segment([pos2(cr.left(), y), pos2(cr.right(), y)], Stroke::new(1.0, white(18)));
            let rest = Rect::from_min_max(pos2(cr.left(), cr.top() + a_h + 13.0), cr.max);
            copied = kv_column(ui, rest, Some("Configuration"), cfg).or(copied.take());
        }
    });
    if let Some((t, msg)) = copied {
        ui.ctx().copy_text(t);
        cx.toast(msg, false);
    }
}

fn side_panel(ui: &mut Ui, r: Rect, ov: &Overview, cx: &mut Cx, side: &Side) {
    let p = ui.painter().clone();
    let ready = ov.updated.is_some();
    let (title, sub) = match side.wifi {
        Some(w) => ("Wi\u{2011}Fi", clean_description(&w.interface)),
        None => {
            let n = side.others.len();
            ("Other connections", if n > 0 && ready { format!("{n} active") } else { String::new() })
        }
    };
    let content = panel_frame(&p, r, title, &sub);
    if !ready {
        return;
    }
    let h = side.height(&p, content.width()) - HEAD - FOOT;
    let mut copied = None;
    let mut nav: Option<u32> = None;
    let mut nearby = false;
    scrolled(ui, content, "ov-side", h, |ui, cr| {
        let mut y = cr.top();
        if let Some(w) = side.wifi {
            if w.connected {
                wifi_signal(ui.painter(), pos2(cr.left(), y), cr.width(), w);
                y += WIFI_BLOCK;
                let rows_h = side.wifi_rows.len() as f32 * KV;
                copied = kv_column(ui, Rect::from_min_size(pos2(cr.left(), y), vec2(cr.width(), rows_h)), None, &side.wifi_rows);
                y += rows_h;
                if let Some(note) = side.note() {
                    let g = wrap(ui.painter(), note, cr.width(), glass::font(11.5), text3(), 4);
                    let gh = g.size().y;
                    ui.painter().galley(pos2(cr.left(), y + 6.0), g, text3());
                    y += gh + 10.0;
                }
            } else {
                let p = ui.painter();
                p.text(pos2(cr.left(), y + 2.0), Align2::LEFT_TOP, "Wi\u{2011}Fi is on but not connected", glass::font_sb(14.0), TEXT);
                let msg = if side.wired {
                    "Your wired connection carries the traffic. You can still see what's around."
                } else {
                    "Join a network from the Windows quick settings."
                };
                let g = wrap(p, msg, cr.width(), glass::font(12.0), text3(), 2);
                p.galley(pos2(cr.left(), y + 25.0), g, text3());
                let br = Rect::from_min_size(pos2(cr.left(), y + 66.0), vec2(170.0f32.min(cr.width()), 30.0));
                if glass::pill_button(ui, Id::new("ov-nearby"), br, "See nearby networks", Tone::Accent, false).clicked() {
                    nearby = true;
                }
                y += WIFI_OFF_BLOCK;
            }
            if !side.others.is_empty() {
                let p = ui.painter();
                p.line_segment([pos2(cr.left(), y + 6.0), pos2(cr.right(), y + 6.0)], Stroke::new(1.0, white(18)));
                glass::caps(p, pos2(cr.left(), y + 17.0), "Other connections", text2());
                y += 36.0;
            }
        } else if side.others.is_empty() {
            widgets::empty_state(ui.painter(), Rect::from_min_size(cr.min, vec2(cr.width(), 70.0)), "No other active connections", None);
        }
        for (i, a) in side.others.iter().enumerate() {
            let rr = Rect::from_min_size(pos2(cr.left() - 8.0, y), vec2(cr.width() + 16.0, OTHER_ROW));
            if other_row(ui, rr, a, i) {
                nav = Some(a.index);
            }
            y += OTHER_ROW;
        }
    });
    if nearby {
        ui.ctx().data_mut(|d| d.insert_temp(Id::new(FOCUS_WIFI), true));
        cx.hub.wifi_scan();
        cx.goto = Some(Page::Interfaces);
    }
    if let Some(ix) = nav {
        ui.ctx().data_mut(|d| d.insert_temp(Id::new(FOCUS_ADAPTER), ix));
        cx.goto = Some(Page::Interfaces);
    }
    if let Some((t, msg)) = copied {
        ui.ctx().copy_text(t);
        cx.toast(msg, false);
    }
}

/// Signal bars, quality %, its word, then RSSI and band.
fn wifi_signal(p: &Painter, at: Pos2, w: f32, s: &WifiStatus) {
    let (word, col) = quality_label(s.signal);
    let bars = Rect::from_min_size(at + vec2(2.0, 6.0), vec2(32.0, 32.0));
    signal_bars(p, bars, s.signal, col);
    let vr = glass::big_value(p, pos2(bars.right() + 16.0, at.y + 2.0), &s.signal.to_string(), "%", 26.0);
    let tx = vr.right() + 14.0;
    p.text(pos2(tx, vr.top() + 4.0), Align2::LEFT_TOP, word, glass::font_sb(13.0), glass::lerp_color(rgba(col, 255), Color32::WHITE, 0.3));
    let mut bits = Vec::new();
    if let Some(r) = s.rssi {
        bits.push(format!("{} dBm", r.to_string().replace('-', "\u{2212}")));
    }
    if let Some(b) = s.band_ghz {
        bits.push(format!("{} GHz", band_str(b)));
    }
    if !bits.is_empty() {
        let g = glass::elided(p, &bits.join(" \u{b7} "), (at.x + w - tx).max(20.0), glass::font(12.0), text3());
        p.galley(pos2(tx, vr.top() + 22.0), g, text3());
    }
}

/// One adapter row in "Other connections". Returns true when clicked.
fn other_row(ui: &mut Ui, r: Rect, a: &Adapter, i: usize) -> bool {
    let resp = ui.interact(r, Id::new(("ov-other", i)), Sense::click());
    let p = ui.painter().clone();
    if resp.hovered() {
        widgets::row_hover(&p, r);
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let cy = r.center().y;
    badge(&p, pos2(r.left() + 8.0 + 13.0, cy), 26.0, a.kind, true);
    let x = r.left() + 8.0 + 26.0 + 12.0;
    let ip = a.first_ipv4().map(|(ip, pre)| format!("{ip}/{pre}")).unwrap_or_default();
    let ipg = p.layout_no_wrap(ip, glass::font(12.5), text2());
    let ip_w = ipg.size().x;
    p.galley(pos2(r.right() - 8.0 - ip_w, cy - ipg.size().y / 2.0), ipg, text2());
    let name_w = (r.right() - 8.0 - ip_w - 16.0 - x).max(30.0);
    let g = glass::elided(&p, &a.name, name_w, glass::font(13.0), TEXT);
    p.galley(pos2(x, cy - g.size().y + 1.0), g, TEXT);
    let sub = format!("{} \u{b7} {}", a.kind.label(), clean_description(&a.description));
    let g = glass::elided(&p, &sub, name_w, glass::font(11.0), text3());
    p.galley(pos2(x, cy + 1.0), g, text3());
    resp.clicked()
}
