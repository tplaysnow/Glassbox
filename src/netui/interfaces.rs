//! Network ▸ Interfaces: every adapter (physical, virtual, VPN), its addresses and live traffic, plus nearby Wi‑Fi.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use egui::{pos2, vec2, Align, Align2, Color32, CursorIcon, Id, Key, Mesh, Painter, Rect, ScrollArea, Sense, Shape, Stroke, Ui, UiBuilder};

use super::overview::{self as ovp, kv, kv_copy, Kv};
use super::{widgets, Cx};
use crate::fmt;
use crate::glass::{self, rgba, text2, text3, white, Rgb, Tone, TEXT};
use crate::net::model::{mac_str, push_hist, Adapter, LinkKind, Mac, Overview, WifiNetwork, WifiScan, NET_HIST};

const GAP: f32 = 12.0;
const PAD: f32 = 18.0;
/// Collapsed card height.
const BASE_H: f32 = 178.0;
const KV_H: f32 = 24.0;
const CHART_H: f32 = 190.0;
const ROW_H: f32 = widgets::ROW_H;
const HINT_H: f32 = 34.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum WifiSort {
    Name,
    Channel,
    Signal,
}

pub struct InterfacesUi {
    show_all: bool,
    /// Per-adapter (rx, tx) bytes/s history, keyed by interface index.
    hist: HashMap<u32, (VecDeque<f32>, VecDeque<f32>)>,
    /// `Overview::updated` of the last sample pushed into `hist`.
    seen: Option<Instant>,
    expanded: Option<u32>,
    pending_expand: Option<String>,
    scroll_card: bool,
    scroll_wifi: bool,
    auto_scanned: bool,
    scan_started: Option<Instant>,
    wifi_sel: Option<Mac>,
    wifi_hover: Option<Mac>,
    sort: WifiSort,
    desc: bool,
}

impl Default for InterfacesUi {
    fn default() -> Self {
        // Test hooks: GLASSBOX_NETIF_ALL=1 shows every adapter, GLASSBOX_NETIF_EXPAND=<name|index> opens one,
        // GLASSBOX_NETIF_WIFI=1 scrolls to Nearby Wi‑Fi.
        Self {
            show_all: std::env::var_os("GLASSBOX_NETIF_ALL").is_some(),
            hist: HashMap::new(),
            seen: None,
            expanded: None,
            pending_expand: std::env::var("GLASSBOX_NETIF_EXPAND").ok(),
            scroll_card: false,
            scroll_wifi: std::env::var_os("GLASSBOX_NETIF_WIFI").is_some(),
            auto_scanned: false,
            scan_started: None,
            wifi_sel: None,
            wifi_hover: None,
            sort: WifiSort::Signal,
            desc: true,
        }
    }
}

impl InterfacesUi {
    /// Push one sample per adapter whenever a new interface poll lands; forget adapters that vanished.
    fn track(&mut self, ov: &Overview) {
        let Some(at) = ov.updated else {
            return;
        };
        if self.seen == Some(at) {
            return;
        }
        self.seen = Some(at);
        let alive: HashSet<u32> = ov.adapters.iter().map(|a| a.index).collect();
        self.hist.retain(|k, _| alive.contains(k));
        let primary = ov.primary().map(|a| a.index);
        for a in &ov.adapters {
            let e = self.hist.entry(a.index).or_default();
            if e.0.is_empty() && Some(a.index) == primary && ov.rx_hist.len() > 1 {
                // The hub keeps the primary's history even while this page is hidden: start from it.
                e.0 = ov.rx_hist.iter().take(ov.rx_hist.len() - 1).copied().collect();
                e.1 = ov.tx_hist.iter().take(ov.tx_hist.len().saturating_sub(1)).copied().collect();
            }
            let f = |v: f64| if v.is_finite() { v.max(0.0) as f32 } else { 0.0 };
            push_hist(&mut e.0, f(a.rx_ps));
            push_hist(&mut e.1, f(a.tx_ps));
        }
    }

    fn focus(&mut self, ov: &Overview, index: u32) {
        let primary = ov.primary().map(|a| a.index);
        if let Some(a) = ov.adapters.iter().find(|a| a.index == index) {
            self.expanded = Some(index);
            self.scroll_card = true;
            if !physical(a, primary) {
                self.show_all = true;
            }
        }
    }
}

/// Shown by default: real network hardware (and whatever carries the default route).
fn physical(a: &Adapter, primary: Option<u32>) -> bool {
    Some(a.index) == primary || (a.hardware && matches!(a.kind, LinkKind::Ethernet | LinkKind::WiFi | LinkKind::Cellular))
}

fn chip_w(p: &Painter, text: &str) -> f32 {
    p.layout_no_wrap(text.to_owned(), glass::font_sb(11.0), TEXT).size().x + 16.0
}

/// Open Windows Settings ▸ Privacy & security ▸ Location (off the UI thread).
fn open_location_settings() {
    let _ = std::thread::Builder::new().name("glassbox-settings".into()).spawn(|| {
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
        let (verb, uri) = (wide("open"), wide(crate::net::info::LOCATION_SETTINGS_URI));
        crate::win::com_init();
        unsafe {
            ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), uri.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL);
        }
    });
}

// ------------------------------------------------------------------ toolbar

pub fn toolbar(ui: &mut Ui, rect: Rect, st: &mut InterfacesUi, cx: &mut Cx) {
    let ov = cx.view.overview.clone();
    if ov.updated.is_none() || ov.adapters.is_empty() {
        return;
    }
    let seg = Rect::from_min_size(pos2(rect.left(), rect.top() + 3.0), vec2(168.0, rect.height() - 6.0));
    let mut i = usize::from(st.show_all);
    if glass::segmented(ui, Id::new("net-if-filter"), seg, &["Physical", "All"], &mut i) {
        st.show_all = i == 1;
    }
    let primary = ov.primary().map(|a| a.index);
    let hidden = ov.adapters.iter().filter(|a| !physical(a, primary)).count();
    let mut right = rect.right();
    if ov.wifi.is_some() {
        let scanning = cx.view.wifi.scanning;
        let bw = 112.0;
        let br = Rect::from_min_size(pos2(right - bw, rect.top() + 2.0), vec2(bw, rect.height() - 4.0));
        let label = if scanning { "Scanning\u{2026}" } else { "Scan Wi\u{2011}Fi" };
        if glass::pill_button(ui, Id::new("net-if-scan"), br, label, Tone::Accent, false).clicked() && !scanning {
            cx.hub.wifi_scan();
            st.scan_started = Some(Instant::now());
        }
        right = br.left() - 12.0;
        if scanning {
            // A scan takes a few seconds and reports no progress: ease toward the end while it runs.
            let started = *st.scan_started.get_or_insert_with(Instant::now);
            let t = 1.0 - (-started.elapsed().as_secs_f32() / 1.4).exp();
            let pw = 72.0;
            if right - pw > seg.right() + 100.0 {
                let pr = Rect::from_min_size(pos2(right - pw, rect.center().y - 3.0), vec2(pw, 6.0));
                widgets::progress(ui.painter(), pr, t * 0.95, glass::TEAL);
                right = pr.left() - 12.0;
            }
            ui.ctx().request_repaint_after(Duration::from_millis(40));
        } else {
            st.scan_started = None;
        }
    }
    let label = if st.show_all {
        format!("{} adapters", ov.adapters.len())
    } else if hidden > 0 {
        format!("{hidden} hidden")
    } else {
        String::new()
    };
    let room = right - seg.right() - 14.0;
    if !label.is_empty() && room > 60.0 {
        let p = ui.painter();
        let g = glass::elided(p, &label, room, glass::font(12.5), text2());
        p.galley(pos2(seg.right() + 14.0, rect.center().y - g.size().y / 2.0), g, text2());
    }
}

// ------------------------------------------------------------------ body

/// Extra rows shown when a card is expanded: (full-width rows, short rows laid out in two columns).
fn details(a: &Adapter) -> (Vec<Kv>, Vec<Kv>) {
    let mut wide = Vec::new();
    let mut short = Vec::new();
    for (ip, pre) in &a.ipv6 {
        let key = if ip.is_unicast_link_local() { "IPv6 link-local" } else { "IPv6 address" };
        wide.push(kv_copy(key, format!("{ip}/{pre}"), ip.to_string()));
    }
    if !a.dns.is_empty() {
        let all: Vec<String> = a.dns.iter().map(|d| d.to_string()).collect();
        wide.push(kv_copy("DNS servers", all.join(", "), all.join(", ")));
    }
    wide.push(kv("Driver", a.description.clone()));

    for (ip, pre) in a.ipv4.iter().skip(1) {
        short.push(kv_copy("Also IPv4", format!("{ip}/{pre}"), ip.to_string()));
    }
    if let Some((_, pre)) = a.first_ipv4() {
        short.push(kv("Subnet mask", ovp::mask(pre).to_string()));
    }
    let gws: Vec<String> = a.gateways.iter().filter(|g| !g.is_unspecified()).map(|g| g.to_string()).collect();
    if !gws.is_empty() {
        short.push(kv_copy("Gateway", gws.join(", "), gws.join(", ")));
    }
    if a.up || !a.ipv4.is_empty() {
        short.push(match (a.dhcp, a.dhcp_server) {
            (true, Some(s)) => kv_copy("DHCP server", s.to_string(), s.to_string()),
            (true, None) => kv("DHCP", "On"),
            (false, _) => kv("DHCP", "Off (static)"),
        });
    }
    if let Some(t) = a.lease_expires.filter(|t| a.dhcp && *t > 0) {
        short.push(kv("Lease expires", ovp::when(t)));
    }
    if !a.dns_suffix.is_empty() {
        short.push(kv("DNS suffix", a.dns_suffix.clone()));
    }
    if a.mtu > 0 {
        short.push(kv("MTU", format!("{} bytes", a.mtu)));
    }
    if a.metric > 0 {
        short.push(kv("Route metric", a.metric.to_string()));
    }
    short.push(kv("Interface", format!("#{}", a.index)));
    short.push(kv("Received", fmt::bytes(a.rx_bytes)));
    short.push(kv("Sent", fmt::bytes(a.tx_bytes)));
    (wide, short)
}

fn details_h(d: &(Vec<Kv>, Vec<Kv>), two_col: bool) -> f32 {
    let short = if two_col { d.1.len().div_ceil(2) } else { d.1.len() };
    8.0 + (d.0.len() + short) as f32 * KV_H + 14.0
}

pub fn body(ui: &mut Ui, rect: Rect, st: &mut InterfacesUi, cx: &mut Cx) {
    let ov = cx.view.overview.clone();
    let wifi = cx.view.wifi.clone();
    let ctx = ui.ctx().clone();
    if ov.updated.is_none() {
        widgets::panel(ui.painter(), rect);
        widgets::empty_state(ui.painter(), rect, "Reading network\u{2026}", None);
        return;
    }
    st.track(&ov);
    // Arrivals from the Overview page.
    if let Some(ix) = ctx.data_mut(|d| d.remove_temp::<u32>(Id::new(ovp::FOCUS_ADAPTER))) {
        st.focus(&ov, ix);
    }
    if ctx.data_mut(|d| d.remove_temp::<bool>(Id::new(ovp::FOCUS_WIFI))).unwrap_or(false) {
        st.scroll_wifi = true;
    }
    if let Some(name) = st.pending_expand.take() {
        let hit = ov.adapters.iter().find(|a| a.name.eq_ignore_ascii_case(name.trim()) || a.index.to_string() == name.trim());
        if let Some(ix) = hit.map(|a| a.index) {
            st.focus(&ov, ix);
        }
    }
    if ov.adapters.is_empty() {
        widgets::panel(ui.painter(), rect);
        widgets::empty_state(ui.painter(), rect, "No network adapters", Some("Windows reports no network interfaces on this PC."));
        return;
    }
    // Look around once, so nearby Wi‑Fi is there without asking.
    if ov.wifi.is_some() && !st.auto_scanned {
        st.auto_scanned = true;
        if wifi.at.is_none() && !wifi.scanning {
            cx.hub.wifi_scan();
        }
    }

    let primary = ov.primary().map(|a| a.index);
    let mut list: Vec<&Adapter> = ov.adapters.iter().filter(|a| st.show_all || physical(a, primary)).collect();
    list.sort_by_key(|a| (Some(a.index) != primary, !a.up));
    let hidden = ov.adapters.len() - list.len();
    if st.expanded.is_some_and(|e| !ov.adapters.iter().any(|a| a.index == e)) {
        st.expanded = None;
    }

    if st.scroll_wifi && ctx.input(|i| i.raw_scroll_delta.y != 0.0) {
        st.scroll_wifi = false;
    }

    // Keyboard: ↑/↓ walk the cards (opening each), Esc closes.
    if !ctx.wants_keyboard_input() {
        let (up, down, esc) = ctx.input(|i| (i.key_pressed(Key::ArrowUp), i.key_pressed(Key::ArrowDown), i.key_pressed(Key::Escape)));
        if esc {
            st.expanded = None;
            st.wifi_sel = None;
        }
        if (up || down) && !list.is_empty() {
            let cur = st.expanded.and_then(|e| list.iter().position(|a| a.index == e));
            let next = match (cur, up) {
                (None, true) => list.len() - 1,
                (None, false) => 0,
                (Some(c), true) => c.saturating_sub(1),
                (Some(c), false) => (c + 1).min(list.len() - 1),
            };
            st.expanded = Some(list[next].index);
            st.scroll_card = true;
        }
    }

    // Grid geometry: 1 column when narrow, 2 at the default size, 3 when wide.
    let w = rect.width();
    let cols = if w >= 1500.0 {
        3
    } else if w >= 860.0 {
        2
    } else {
        1
    };
    let cw = ((w - GAP * (cols - 1) as f32) / cols as f32).floor();
    let two_col = cw - 2.0 * PAD >= 440.0;
    let cards: Vec<(&Adapter, f32, Option<(Vec<Kv>, Vec<Kv>)>)> = list
        .iter()
        .map(|a| {
            let open = st.expanded == Some(a.index);
            let t = ctx.animate_value_with_time(Id::new(("net-if-open", a.index)), if open { 1.0 } else { 0.0 }, 0.22);
            let d = (t > 0.001).then(|| details(a));
            (*a, t, d)
        })
        .collect();
    let heights: Vec<f32> = cards.iter().map(|(_, t, d)| BASE_H + d.as_ref().map_or(0.0, |d| details_h(d, two_col) * t)).collect();
    let mut grid_h = 0.0;
    for row in heights.chunks(cols) {
        grid_h += row.iter().copied().fold(0.0, f32::max) + GAP;
    }
    if list.is_empty() {
        grid_h = 150.0 + GAP;
    }
    let hint = !st.show_all && hidden > 0;
    let show_wifi = (ov.wifi.is_some() && (wifi.scanning || wifi.at.is_some())) || !wifi.networks.is_empty() || wifi.error.is_some();
    let wifi_h = if show_wifi { wifi_height(ui.painter(), w, &wifi) } else { 0.0 };
    let total = grid_h + if hint { HINT_H } else { 0.0 } + if show_wifi { wifi_h + GAP } else { 0.0 };

    let mut toggle: Option<u32> = None;
    let mut copied: Option<(String, String)> = None;
    let mut show_all = false;
    ui.scope_builder(UiBuilder::new().max_rect(rect), |ui| {
        ScrollArea::vertical().id_salt("net-if-scroll").auto_shrink([false, false]).show(ui, |ui| {
            let (content, _) = ui.allocate_exact_size(vec2(ui.available_width(), total), Sense::hover());
            let mut y = content.top();
            if list.is_empty() {
                let r = Rect::from_min_size(pos2(content.left(), y), vec2(content.width(), 150.0));
                widgets::panel(ui.painter(), r);
                widgets::empty_state(ui.painter(), r.translate(vec2(0.0, -16.0)), "No physical adapters", Some("Only virtual and VPN adapters are present."));
                let br = Rect::from_center_size(pos2(r.center().x, r.bottom() - 34.0), vec2(150.0, 30.0));
                if glass::pill_button(ui, Id::new("net-if-showall"), br, "Show all adapters", Tone::Accent, false).clicked() {
                    show_all = true;
                }
            }
            for (ri, chunk) in cards.chunks(cols).enumerate() {
                let row_h = heights[ri * cols..(ri * cols + chunk.len())].iter().copied().fold(0.0, f32::max);
                for (j, (a, t, d)) in chunk.iter().enumerate() {
                    let h = heights[ri * cols + j];
                    let r = Rect::from_min_size(pos2(content.left() + j as f32 * (cw + GAP), y), vec2(cw, h));
                    if st.scroll_card && st.expanded == Some(a.index) {
                        ui.scroll_to_rect(r, Some(Align::Center));
                        st.scroll_card = false;
                    }
                    if !ui.clip_rect().intersects(r) {
                        continue;
                    }
                    let hist = st.hist.get(&a.index);
                    let out = adapter_card(ui, r, a, Some(a.index) == primary, st.expanded == Some(a.index), *t, d.as_ref(), two_col, hist, ov.wifi.is_some());
                    if out.0 {
                        toggle = Some(a.index);
                    }
                    if out.1.is_some() {
                        copied = out.1;
                    }
                    if out.2 {
                        cx.hub.wifi_scan();
                        st.scroll_wifi = true;
                    }
                }
                y += row_h + GAP;
            }
            if list.is_empty() {
                y += 150.0 + GAP;
            }
            if hint {
                let r = Rect::from_min_size(pos2(content.left(), y - 4.0), vec2(content.width(), HINT_H - 4.0));
                let p = ui.painter();
                let txt = format!("{hidden} virtual, VPN and inactive adapters hidden");
                let g = p.layout_no_wrap(txt, glass::font(12.5), text3());
                let gw = g.size().x;
                let lx = r.center().x - (gw + 10.0 + 60.0) / 2.0;
                p.galley(pos2(lx, r.center().y - g.size().y / 2.0), g, text3());
                let lr = Rect::from_min_size(pos2(lx + gw + 10.0, r.center().y - 10.0), vec2(60.0, 20.0));
                let resp = ui.interact(lr, Id::new("net-if-hint"), Sense::click());
                let col = widgets::LINK;
                let tr = ui.painter().text(pos2(lr.left(), lr.center().y), Align2::LEFT_CENTER, "Show all", glass::font_sb(12.5), col);
                if resp.hovered() {
                    ui.painter().line_segment([pos2(tr.left(), tr.bottom()), pos2(tr.right(), tr.bottom())], Stroke::new(1.0, col));
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                }
                if resp.clicked() {
                    show_all = true;
                }
                y += HINT_H;
            }
            if show_wifi {
                let r = Rect::from_min_size(pos2(content.left(), y), vec2(content.width(), wifi_h));
                if let Some(c) = wifi_section(ui, r, st, cx, &wifi) {
                    copied = Some(c);
                }
                if st.scroll_wifi {
                    // Keep following the section while a scan grows it; done once results are in.
                    ui.scroll_to_rect(r, Some(Align::TOP));
                    if !wifi.scanning {
                        st.scroll_wifi = false;
                    }
                }
            } else if st.scroll_wifi && ov.wifi.is_none() {
                st.scroll_wifi = false;
            }
        });
    });
    if let Some(ix) = toggle {
        st.expanded = if st.expanded == Some(ix) { None } else { Some(ix) };
    }
    if show_all {
        st.show_all = true;
    }
    if let Some((t, msg)) = copied {
        ctx.copy_text(t);
        cx.toast(msg, false);
    }
}

/// One adapter as a glass card. Returns (clicked, copied, wants a Wi‑Fi scan).
#[allow(clippy::too_many_arguments)]
fn adapter_card(
    ui: &mut Ui,
    r: Rect,
    a: &Adapter,
    primary: bool,
    open: bool,
    t: f32,
    d: Option<&(Vec<Kv>, Vec<Kv>)>,
    two_col: bool,
    hist: Option<&(VecDeque<f32>, VecDeque<f32>)>,
    wlan: bool,
) -> (bool, Option<(String, String)>, bool) {
    let p = ui.painter().clone();
    let col = ovp::link_color(a.kind);
    let resp = ui.interact(r, Id::new(("net-if-card", a.index)), Sense::click());
    let base = Rect::from_min_size(r.min, vec2(r.width(), BASE_H));
    let traffic = Rect::from_min_max(pos2(r.left() + PAD + 120.0, base.top() + 130.0), pos2(r.right() - PAD, base.top() + 164.0));
    if open {
        glass::glow(&p, r, widgets::RADIUS, rgba(glass::BLUE, (34.0 * t) as u8), 26.0);
    }
    if a.up {
        let rx = hist.and_then(|h| h.0.back()).copied().unwrap_or(0.0);
        let link = (a.link_rx_bps.max(1) as f32 / 8.0).max(1.0);
        let load = if primary { 0.3 + (rx / link * 20.0).min(0.5) } else { 0.1 + (rx / link * 20.0).min(0.3) };
        glass::card_lit(&p, r, widgets::RADIUS, col, load, pos2(traffic.center().x, traffic.bottom()));
    } else {
        glass::card(&p, r, widgets::RADIUS);
    }
    if open {
        glass::rim_tinted(&p, r, widgets::RADIUS, 1.1 * t, Some((glass::BLUE, 0.6)));
    }
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let dim = |c: Color32| if a.up { c } else { c.gamma_multiply(0.8) };
    let x = r.left() + PAD;
    let right = r.right() - PAD;

    // Header: badge, name + description; chips and status on the right.
    let bc = pos2(x + 20.0, r.top() + 18.0 + 20.0);
    ovp::badge(&p, bc, 40.0, a.kind, a.up);
    let kind = a.kind.label();
    let kw = chip_w(&p, kind);
    let kr = widgets::chip(&p, pos2(right - kw, r.top() + 30.0), kind, if a.up { col } else { (130, 130, 146) }, false);
    let mut chips_l = kr.left();
    if primary {
        let pw = chip_w(&p, "Primary");
        let pr = widgets::chip(&p, pos2(chips_l - 6.0 - pw, r.top() + 30.0), "Primary", glass::BLUE, true);
        chips_l = pr.left();
    }
    let sy = r.top() + 54.0;
    glass::chevron(&p, pos2(right - 4.0, sy), 3.4, true, if resp.hovered() || open { TEXT } else { text3() });
    let (status, scol) = if a.up { ("Connected", glass::GREEN) } else { ("Disconnected", glass::ORANGE) };
    let sg = p.layout_no_wrap(status.to_owned(), glass::font(12.0), text2());
    let sx = right - 16.0 - sg.size().x;
    let sgh = sg.size().y;
    p.galley(pos2(sx, sy - sgh / 2.0), sg, text2());
    widgets::status_dot(&p, pos2(sx - 9.0, sy), scol, a.up);
    let tx = bc.x + 20.0 + 14.0;
    let g = glass::elided(&p, &a.name, (chips_l - 12.0 - tx).max(40.0), glass::font_sb(15.0), dim(TEXT));
    p.galley(pos2(tx, r.top() + 19.0), g, dim(TEXT));
    let g = glass::elided(&p, &ovp::clean_description(&a.description), (sx - 22.0 - tx).max(40.0), glass::font(12.0), text2());
    p.galley(pos2(tx, r.top() + 46.0), g, text2());
    p.line_segment([pos2(x, r.top() + 76.0), pos2(right, r.top() + 76.0)], Stroke::new(1.0, white(14)));

    // Addresses and link speed.
    let mut copied = None;
    let inner = right - x;
    let cols = [(x, inner * 0.37), (x + inner * 0.37, inner * 0.38), (x + inner * 0.75, inner * 0.25)];
    let ly = r.top() + 88.0;
    let ipv4 = a.first_ipv4();
    let mac = a.mac.as_ref().map(mac_str);
    let speed = a.link_rx_bps.max(a.link_tx_bps);
    let values: [(&str, Option<String>, Option<String>, &str); 3] = [
        ("IPv4", ipv4.map(|(ip, pre)| format!("{ip}/{pre}")), ipv4.map(|(ip, _)| ip.to_string()), "IP copied"),
        ("MAC address", mac.clone(), mac, "MAC address copied"),
        ("Link speed", (a.up && speed > 0).then(|| fmt::bits(speed)), None, ""),
    ];
    for (i, ((cx0, cwid), (label, val, copy, toast))) in cols.iter().zip(values).enumerate() {
        glass::caps(&p, pos2(*cx0, ly), label, text3());
        let vpos = pos2(*cx0, ly + 17.0);
        match (val, copy) {
            (Some(v), Some(c)) => {
                let (_, hit) = ovp::copyable(ui, Id::new(("net-if-v", a.index, i)), vpos, Align2::LEFT_TOP, &v, glass::font_sb(13.5), dim(TEXT), cwid - 12.0);
                if hit {
                    copied = Some((c, toast.to_owned()));
                }
            }
            (Some(v), None) => {
                let g = glass::elided(&p, &v, cwid - 12.0, glass::font_sb(13.5), dim(TEXT));
                p.galley(vpos, g, dim(TEXT));
            }
            _ => {
                p.text(vpos, Align2::LEFT_TOP, "\u{2014}", glass::font_sb(13.5), text3());
            }
        }
    }

    // Live traffic: rates on the left, a dual sparkline on the right.
    let mut want_scan = false;
    let ty = base.top() + 132.0;
    if a.up {
        let rate = |v: f64| fmt::rate(if v.is_finite() { v.max(0.0) } else { 0.0 });
        for (k, (arrow, c, v)) in [("\u{2193}", glass::BLUE, a.rx_ps), ("\u{2191}", glass::PURPLE, a.tx_ps)].into_iter().enumerate() {
            let yy = ty + k as f32 * 18.0;
            p.text(pos2(x, yy), Align2::LEFT_TOP, arrow, glass::font_sb(13.0), glass::lerp_color(rgba(c, 255), Color32::WHITE, 0.25));
            p.text(pos2(x + 14.0, yy), Align2::LEFT_TOP, rate(v), glass::font_sb(13.0), TEXT);
        }
        if let Some((rx, tx)) = hist {
            let rxv: Vec<f32> = rx.iter().copied().collect();
            let txv: Vec<f32> = tx.iter().copied().collect();
            let max = rxv.iter().chain(&txv).copied().fold(16.0 * 1024.0, f32::max) * 1.15;
            glass::sparkline(&p, traffic, &txv, max, NET_HIST, glass::PURPLE);
            glass::sparkline(&p, traffic, &rxv, max, NET_HIST, glass::BLUE);
        }
    } else {
        let msg = match a.kind {
            LinkKind::Ethernet => "No cable, or the adapter is disabled",
            LinkKind::WiFi => "Not connected to a network",
            LinkKind::Vpn => "VPN not connected",
            _ => "Not connected",
        };
        let g = glass::elided(&p, msg, r.width() - 2.0 * PAD - 150.0, glass::font(12.5), text3());
        p.galley(pos2(x, ty + 9.0), g, text3());
        if a.kind == LinkKind::WiFi && wlan {
            let br = Rect::from_min_size(pos2(right - 138.0, ty + 2.0), vec2(138.0, 28.0));
            if glass::pill_button(ui, Id::new(("net-if-nearby", a.index)), br, "Nearby networks", Tone::Glass, false).clicked() {
                want_scan = true;
            }
        }
    }

    // Expanded details, revealed as the card grows.
    if let (Some(d), true) = (d, t > 0.001) {
        let top = base.bottom() - 6.0;
        let clip = Rect::from_min_max(pos2(r.left(), top), r.max);
        let pc = p.with_clip_rect(clip);
        pc.line_segment([pos2(x, top + 4.0), pos2(right, top + 4.0)], Stroke::new(1.0, white(14)));
        let full = Rect::from_min_max(pos2(x, top + 10.0), pos2(right, top + 10.0 + details_h(d, two_col)));
        ui.scope_builder(UiBuilder::new().max_rect(full), |ui| {
            ui.set_clip_rect(ui.clip_rect().intersect(clip));
            ui.set_opacity(t.clamp(0.0, 1.0));
            let wide_h = d.0.len() as f32 * KV_H;
            let mut hit = ovp::kv_column(ui, Rect::from_min_size(full.min, vec2(full.width(), wide_h)), None, &d.0);
            let top2 = full.top() + wide_h;
            if two_col {
                let half = d.1.len().div_ceil(2);
                let cwid = (full.width() - 32.0) / 2.0;
                let h2 = half as f32 * KV_H;
                hit = ovp::kv_column(ui, Rect::from_min_size(pos2(full.left(), top2), vec2(cwid, h2)), None, &d.1[..half]).or(hit);
                hit = ovp::kv_column(ui, Rect::from_min_size(pos2(full.left() + cwid + 32.0, top2), vec2(cwid, h2)), None, &d.1[half..]).or(hit);
            } else {
                hit = ovp::kv_column(ui, Rect::from_min_size(pos2(full.left(), top2), vec2(full.width(), d.1.len() as f32 * KV_H)), None, &d.1).or(hit);
            }
            if hit.is_some() {
                copied = hit;
            }
        });
    }
    (resp.clicked(), copied, want_scan)
}

// ------------------------------------------------------------------ nearby Wi‑Fi

#[derive(Clone, Copy, PartialEq, Eq)]
enum Band {
    G24,
    G5,
    G6,
}

impl Band {
    fn of(n: &WifiNetwork) -> Band {
        if n.band_ghz >= 5.9 {
            Band::G6
        } else if n.band_ghz >= 4.0 {
            Band::G5
        } else if n.band_ghz > 0.0 || n.channel <= 14 {
            Band::G24
        } else {
            Band::G5
        }
    }

    fn label(self) -> &'static str {
        match self {
            Band::G24 => "2.4 GHz",
            Band::G5 => "5 GHz",
            Band::G6 => "6 GHz",
        }
    }

    fn color(self) -> Rgb {
        match self {
            Band::G24 => glass::ORANGE,
            Band::G5 => glass::TEAL,
            Band::G6 => glass::PURPLE,
        }
    }

    /// A per-network shade inside the band's color family, so overlapping curves stay distinguishable.
    fn shade(self, bssid: &Mac) -> Rgb {
        let alt = match self {
            Band::G24 => (255, 112, 67),
            Band::G5 => glass::BLUE,
            Band::G6 => (255, 55, 140),
        };
        let h = bssid.iter().fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(*b as u32));
        glass::lerp_rgb(self.color(), alt, (h % 5) as f32 / 8.0)
    }

    /// Position of a channel on this band's axis, in 20 MHz slots (2.4 GHz: in channel numbers).
    /// 5 GHz squeezes the unused gap between channels 64 and 100.
    fn slot(self, ch: u32) -> f32 {
        let c = ch as f32;
        match self {
            Band::G24 => c,
            Band::G5 => {
                if c <= 64.0 {
                    (c - 36.0) / 4.0
                } else if c < 100.0 {
                    7.0 + (c - 64.0) / 36.0
                } else if c <= 144.0 {
                    8.0 + (c - 100.0) / 4.0
                } else if c < 149.0 {
                    19.0 + (c - 144.0) / 5.0
                } else {
                    20.0 + (c - 149.0) / 4.0
                }
            }
            Band::G6 => (c - 1.0) / 4.0,
        }
    }

    /// Half the drawn width of one network's curve, in slots (2.4 GHz channels overlap their neighbours).
    fn half(self) -> f32 {
        if self == Band::G24 { 2.0 } else { 1.0 }
    }

    fn domain(self, max_used: f32) -> (f32, f32) {
        match self {
            Band::G24 => (-1.2, max_used.max(13.0) + 2.2),
            Band::G5 => (-1.5, max_used.max(24.0) + 1.5),
            Band::G6 => (-1.5, max_used.max(23.0) + 1.5),
        }
    }

    /// (channel, emphasized) tick labels within `hi` slots.
    fn ticks(self, hi: f32) -> Vec<(u32, bool)> {
        match self {
            Band::G24 => (1..=14).filter(|c| (*c as f32) <= hi - 2.0).map(|c| (c, matches!(c, 1 | 6 | 11))).collect(),
            Band::G5 => [36, 44, 52, 60, 100, 108, 116, 124, 132, 140, 149, 157, 165, 173]
                .into_iter()
                .filter(|c| self.slot(*c) <= hi - 0.5)
                .map(|c| (c, matches!(c, 36 | 100 | 149)))
                .collect(),
            Band::G6 => (0..60).map(|k| 1 + 16 * k).take_while(|c| self.slot(*c) <= hi - 0.5).map(|c| (c, false)).collect(),
        }
    }
}

fn is_location_error(e: &str) -> bool {
    let l = e.to_lowercase();
    ["location", "denied", "privacy", "access"].iter().any(|k| l.contains(k))
}

const LOCATION_HELP: &str = "Windows treats the list of nearby networks as location data, so it only shares it with desktop apps \
when location is allowed. Turn on Settings \u{203a} Privacy & security \u{203a} Location \u{203a} Location services and \
\u{201c}Let desktop apps access your location\u{201d}, then scan again.";

fn error_text(e: &str) -> (&'static str, String) {
    if is_location_error(e) {
        ("Windows is keeping nearby networks private", LOCATION_HELP.to_owned())
    } else {
        ("Couldn't scan for Wi\u{2011}Fi networks", e.to_owned())
    }
}

fn error_h(p: &Painter, w: f32, e: &str) -> f32 {
    let (_, body) = error_text(e);
    let tw = w - 2.0 * PAD - 44.0;
    let bh = ovp::wrap(p, &body, tw, glass::font(12.5), text2(), 6).size().y;
    let dh = if is_location_error(e) { ovp::wrap(p, e, tw, glass::font(11.5), text3(), 2).size().y + 6.0 } else { 0.0 };
    18.0 + 22.0 + bh + dh + 14.0 + 30.0 + 18.0
}

fn wifi_height(p: &Painter, w: f32, wifi: &WifiScan) -> f32 {
    let mut h = 50.0;
    if let Some(e) = &wifi.error {
        h += error_h(p, w - 2.0 * PAD, e) + 14.0;
    }
    if !wifi.networks.is_empty() || (wifi.scanning && wifi.error.is_none()) {
        h += CHART_H + 14.0;
    }
    if !wifi.networks.is_empty() {
        h += 34.0 + wifi.networks.len() as f32 * ROW_H;
    } else if !wifi.scanning && wifi.error.is_none() {
        h += 64.0;
    }
    h + 10.0
}

fn ago(at: Instant) -> String {
    let s = at.elapsed().as_secs();
    match s {
        0..5 => "just now".into(),
        5..60 => format!("{s} s ago"),
        60..3_600 => format!("{} min ago", s / 60),
        _ => format!("{} h ago", s / 3_600),
    }
}

/// The Nearby Wi‑Fi panel: channel chart, network list, or a helpful error. Returns copied text, if any.
fn wifi_section(ui: &mut Ui, r: Rect, st: &mut InterfacesUi, cx: &mut Cx, wifi: &WifiScan) -> Option<(String, String)> {
    let p = ui.painter().clone();
    widgets::panel(&p, r);
    let tr = p.text(pos2(r.left() + PAD, r.top() + 16.0), Align2::LEFT_TOP, "Nearby Wi\u{2011}Fi", glass::font_sb(15.0), TEXT);
    let n = wifi.networks.len();
    let sub = if wifi.scanning {
        "Scanning\u{2026}".to_owned()
    } else {
        let mut bands: Vec<Band> = wifi.networks.iter().map(Band::of).collect();
        bands.sort_by_key(|b| *b as u8);
        bands.dedup();
        let names: Vec<&str> = bands.iter().map(|b| b.label()).collect();
        let when = wifi.at.map(|t| format!("scanned {}", ago(t))).unwrap_or_default();
        match n {
            0 => when,
            1 => format!("1 network \u{b7} {when}"),
            _ => format!("{n} networks \u{b7} {} \u{b7} {when}", names.join(", ")),
        }
    };
    let g = glass::elided(&p, &sub, r.right() - PAD - tr.right() - 20.0, glass::font(12.0), text3());
    p.galley(pos2(r.right() - PAD - g.size().x, tr.center().y - g.size().y / 2.0), g, text3());
    let inner = Rect::from_min_max(pos2(r.left() + PAD, r.top() + 50.0), pos2(r.right() - PAD, r.bottom() - 10.0));
    let mut y = inner.top();

    if let Some(e) = &wifi.error {
        let h = error_h(&p, inner.width(), e);
        error_box(ui, Rect::from_min_size(pos2(inner.left(), y), vec2(inner.width(), h)), e, cx, wifi.scanning);
        y += h + 14.0;
    }
    if !wifi.networks.is_empty() || (wifi.scanning && wifi.error.is_none()) {
        let cr = Rect::from_min_size(pos2(inner.left(), y), vec2(inner.width(), CHART_H));
        if wifi.networks.is_empty() {
            chart_frame(&p, cr, &[]);
            let t = st.scan_started.map_or(0.3, |s| 1.0 - (-s.elapsed().as_secs_f32() / 1.4).exp());
            let mid = cr.center();
            p.text(mid - vec2(0.0, 14.0), Align2::CENTER_CENTER, "Looking for networks\u{2026}", glass::font_sb(13.5), text2());
            widgets::progress(&p, Rect::from_center_size(mid + vec2(0.0, 12.0), vec2(160.0, 6.0)), t * 0.95, glass::TEAL);
            ui.ctx().request_repaint_after(Duration::from_millis(40));
        } else {
            let hi = st.wifi_hover.or(st.wifi_sel);
            chart(&p, cr, &wifi.networks, hi);
        }
        y += CHART_H + 14.0;
    }
    if !wifi.networks.is_empty() {
        let lr = Rect::from_min_max(pos2(r.left() + 4.0, y), pos2(r.right() - 4.0, y + 34.0 + n as f32 * ROW_H));
        return wifi_list(ui, lr, st, wifi);
    } else if !wifi.scanning && wifi.error.is_none() {
        widgets::empty_state(&p, Rect::from_min_size(pos2(inner.left(), y), vec2(inner.width(), 60.0)), "No networks in range", None);
    }
    None
}

fn error_box(ui: &mut Ui, r: Rect, e: &str, cx: &mut Cx, scanning: bool) {
    let p = ui.painter().clone();
    let tint = glass::ORANGE;
    glass::material(
        &p,
        r,
        16.0,
        &glass::Mat {
            fill: (12, 4),
            tint: Some((tint, 0.07)),
            edge_tint: Some((tint, 0.35)),
            band: 8.0,
            band_strength: 0.8,
            rim: 0.9,
            shadow: None,
            spot: 8,
            spill: None,
        },
    );
    let ic = pos2(r.left() + PAD + 14.0, r.top() + 18.0 + 12.0);
    glass::glow(&p, Rect::from_center_size(ic, vec2(24.0, 24.0)), 12.0, rgba(tint, 90), 16.0);
    p.circle_filled(ic, 12.0, rgba(tint, 230));
    p.text(ic + vec2(0.0, 0.5), Align2::CENTER_CENTER, "!", glass::font_sb(15.0), Color32::from_rgb(40, 24, 0));
    let x = r.left() + PAD + 44.0;
    let tw = r.width() - 2.0 * PAD - 44.0;
    let (title, body) = error_text(e);
    p.text(pos2(x, r.top() + 18.0), Align2::LEFT_TOP, title, glass::font_sb(14.0), TEXT);
    let g = ovp::wrap(&p, &body, tw, glass::font(12.5), text2(), 6);
    let mut y = r.top() + 40.0 + g.size().y;
    p.galley(pos2(x, r.top() + 40.0), g, text2());
    if is_location_error(e) {
        let g = ovp::wrap(&p, e, tw, glass::font(11.5), text3(), 2);
        let gh = g.size().y;
        p.galley(pos2(x, y + 6.0), g, text3());
        y += gh + 6.0;
    }
    let by = y + 14.0;
    let mut bx = x;
    if is_location_error(e) {
        let b = Rect::from_min_size(pos2(bx, by), vec2(196.0, 30.0));
        if glass::pill_button(ui, Id::new("net-if-loc"), b, "Open Location settings", Tone::Accent, true).clicked() {
            open_location_settings();
        }
        bx = b.right() + 8.0;
    }
    let b = Rect::from_min_size(pos2(bx, by), vec2(110.0, 30.0));
    let label = if scanning { "Scanning\u{2026}" } else { "Scan again" };
    if glass::pill_button(ui, Id::new("net-if-rescan"), b, label, Tone::Glass, false).clicked() && !scanning {
        cx.hub.wifi_scan();
    }
}

/// Chart scaffolding: band sections, dBm grid, channel ticks. Returns each band's plot rect and domain.
fn chart_frame(p: &Painter, r: Rect, nets: &[WifiNetwork]) -> Vec<(Band, Rect, (f32, f32))> {
    let mut bands = vec![Band::G24, Band::G5];
    if nets.iter().any(|n| Band::of(n) == Band::G6) {
        bands.push(Band::G6);
    }
    let axis_w = 30.0;
    let top = r.top() + 24.0;
    let bottom = r.bottom() - 20.0;
    let weights: Vec<f32> = bands.iter().map(|b| if *b == Band::G5 { 1.35 } else { 1.0 }).collect();
    let sep = 18.0;
    let avail = r.width() - axis_w - sep * (bands.len() - 1) as f32;
    let unit = avail / weights.iter().sum::<f32>();
    let y_of = |dbm: f32| bottom - ((dbm + 95.0) / 70.0).clamp(0.0, 1.0) * (bottom - top);
    for dbm in [-40.0f32, -60.0, -80.0] {
        let y = y_of(dbm);
        p.text(pos2(r.left() + axis_w - 8.0, y), Align2::RIGHT_CENTER, format!("\u{2212}{}", -dbm as i32), glass::font(10.0), text3());
    }
    p.text(pos2(r.left() + axis_w - 8.0, bottom), Align2::RIGHT_CENTER, "dBm", glass::font(9.5), text3());
    let mut x = r.left() + axis_w;
    let mut out = Vec::new();
    for (b, wgt) in bands.iter().zip(weights) {
        let s = Rect::from_min_max(pos2(x, top), pos2(x + unit * wgt, bottom));
        let max_used = nets.iter().filter(|n| Band::of(n) == *b).map(|n| b.slot(n.channel)).fold(0.0f32, f32::max);
        let dom = b.domain(max_used);
        // Band label with a legend dot.
        let lc = pos2(s.left() + 4.0, r.top() + 8.0);
        ovp::legend_dot(p, lc, b.color());
        glass::caps(p, pos2(s.left() + 13.0, r.top() + 2.0), b.label(), text2());
        for dbm in [-40.0f32, -60.0, -80.0] {
            let y = y_of(dbm);
            p.add(Shape::dashed_line(&[pos2(s.left(), y), pos2(s.right(), y)], Stroke::new(1.0, white(12)), 3.0, 5.0));
        }
        p.line_segment([pos2(s.left(), bottom), pos2(s.right(), bottom)], Stroke::new(1.0, white(34)));
        let sx = |slot: f32| s.left() + (slot - dom.0) / (dom.1 - dom.0) * s.width();
        // Channel labels: major channels first, then any others that still fit without touching.
        let mut ticks = b.ticks(dom.1);
        ticks.sort_by_key(|(c, major)| (!*major, *c));
        let mut taken: Vec<Rect> = Vec::new();
        for (ch, major) in ticks {
            let tx = sx(b.slot(ch));
            p.line_segment([pos2(tx, bottom), pos2(tx, bottom + 3.0)], Stroke::new(1.0, white(30)));
            let g = p.layout_no_wrap(ch.to_string(), glass::font(10.0), text3());
            let lr = Rect::from_center_size(pos2(tx, bottom + 4.0 + g.size().y / 2.0), g.size());
            if taken.iter().any(|o| o.expand2(vec2(5.0, 0.0)).intersects(lr)) {
                continue;
            }
            taken.push(lr);
            p.galley(lr.min, g, if major { text2() } else { text3() });
        }
        out.push((*b, s, dom));
        x = s.right() + sep;
    }
    out
}

/// Wi‑Fi analyzer chart: each network is a glowing dome over the channels it occupies, as tall as its signal.
fn chart(p: &Painter, r: Rect, nets: &[WifiNetwork], hi: Option<Mac>) {
    let sections = chart_frame(p, r, nets);
    let top = r.top() + 24.0;
    let bottom = r.bottom() - 20.0;
    let y_of = |dbm: f32| bottom - ((dbm + 95.0) / 70.0).clamp(0.04, 1.0) * (bottom - top);
    let mut order: Vec<&WifiNetwork> = nets.iter().collect();
    // Weak first so strong networks sit on top; the highlighted one last.
    order.sort_by_key(|n| (Some(n.bssid) == hi, n.connected, n.rssi));
    let mut labels: Vec<Rect> = Vec::new();
    let mut label_queue: Vec<(Rect, String, Color32)> = Vec::new();
    for n in &order {
        let b = Band::of(n);
        let Some((_, s, dom)) = sections.iter().find(|(sb, _, _)| *sb == b) else {
            continue;
        };
        let sx = |slot: f32| s.left() + (slot - dom.0) / (dom.1 - dom.0) * s.width();
        let c = b.slot(n.channel);
        let (x0, x1) = (sx(c - b.half()), sx(c + b.half()));
        let peak = y_of(n.rssi as f32);
        let focus = hi.is_none_or(|h| h == n.bssid);
        let strong = Some(n.bssid) == hi || n.connected;
        let k = if focus { 1.0 } else { 0.28 };
        let col = b.shade(&n.bssid);
        let pc = p.with_clip_rect(Rect::from_min_max(pos2(s.left() - 1.0, r.top()), pos2(s.right() + 1.0, bottom + 0.5)));
        let steps = 28;
        let pts: Vec<egui::Pos2> = (0..=steps)
            .map(|i| {
                let t = -1.0 + 2.0 * i as f32 / steps as f32;
                let h = (1.0 - t * t).max(0.0).powf(0.55);
                pos2(x0 + (x1 - x0) * (t + 1.0) / 2.0, bottom - (bottom - peak) * h)
            })
            .collect();
        let mut mesh = Mesh::default();
        for q in &pts {
            let lift = (bottom - q.y) / (bottom - top).max(1.0);
            mesh.colored_vertex(*q, rgba(col, ((26.0 + 50.0 * lift) * k) as u8));
            mesh.colored_vertex(pos2(q.x, bottom), rgba(col, 0));
        }
        for i in 0..steps as u32 {
            let (a, bb, cc, d) = (2 * i, 2 * i + 1, 2 * i + 2, 2 * i + 3);
            mesh.add_triangle(a, bb, cc);
            mesh.add_triangle(bb, d, cc);
        }
        pc.add(Shape::mesh(mesh));
        pc.add(Shape::line(pts.clone(), Stroke::new(if strong { 8.0 } else { 6.0 }, rgba(col, ((if strong { 46.0 } else { 26.0 }) * k) as u8))));
        let bright = glass::lerp_rgb(col, (255, 255, 255), if strong { 0.45 } else { 0.25 });
        pc.add(Shape::line(pts, Stroke::new(if strong { 2.2 } else { 1.5 }, rgba(bright, (255.0 * k.max(0.45)) as u8))));
        if strong || (focus && !n.ssid.is_empty()) {
            let name = if n.ssid.is_empty() { "Hidden".to_owned() } else { n.ssid.clone() };
            let g = p.layout_no_wrap(name.clone(), glass::font(10.5), TEXT);
            let lw = g.size().x.min(96.0);
            let cx = ((x0 + x1) / 2.0).clamp(s.left() + lw / 2.0, s.right() - lw / 2.0);
            let lr = Rect::from_min_size(pos2(cx - lw / 2.0, peak - 4.0 - g.size().y), vec2(lw, g.size().y));
            let lc = if strong { TEXT } else { glass::lerp_color(rgba(col, 255), Color32::WHITE, 0.55) };
            label_queue.push((lr, name, lc));
        }
    }
    // Labels: strongest claims its spot first; skip any that would collide.
    label_queue.reverse();
    for (lr, name, col) in label_queue {
        if lr.top() < r.top() + 14.0 || labels.iter().any(|o| o.expand(2.0).intersects(lr)) {
            continue;
        }
        labels.push(lr);
        let g = glass::elided(p, &name, lr.width(), glass::font(10.5), col);
        p.galley(lr.min, g, col);
    }
}

struct WCols {
    name: (f32, f32),
    bssid: Option<(f32, f32)>,
    ch: (f32, f32),
    band: (f32, f32),
    sec: Option<(f32, f32)>,
    sig: (f32, f32),
}

impl WCols {
    fn new(r: Rect) -> Self {
        let w = r.width();
        let mut right = r.right() - 16.0;
        let mut take = |width: f32, gap: f32| {
            let c = (right - width, right);
            right -= width + gap;
            c
        };
        let sig = take(96.0, 22.0);
        let sec = (w >= 640.0).then(|| take(140.0, 16.0));
        let band = take(62.0, 18.0);
        let ch = take(52.0, 24.0);
        let bssid = (w >= 880.0).then(|| take(134.0, 18.0));
        WCols { name: (r.left() + 14.0, right + 18.0), bssid, ch, band, sec, sig }
    }
}

fn wifi_list(ui: &mut Ui, r: Rect, st: &mut InterfacesUi, wifi: &WifiScan) -> Option<(String, String)> {
    let cols = WCols::new(r);
    let header = Rect::from_min_size(r.min, vec2(r.width(), 28.0));
    let sorts = [(WifiSort::Name, "Network", cols.name, false), (WifiSort::Channel, "Channel", cols.ch, true), (WifiSort::Signal, "Signal", cols.sig, true)];
    for (key, label, (x0, x1), right) in sorts {
        let hr = Rect::from_min_max(pos2(x0, header.top()), pos2(x1, header.bottom()));
        if widgets::header_cell(ui, Id::new(("net-wifi-h", label)), hr, label, right, st.sort == key, st.desc) {
            if st.sort == key {
                st.desc = !st.desc;
            } else {
                st.sort = key;
                st.desc = key == WifiSort::Signal;
            }
        }
    }
    let p = ui.painter().clone();
    let plain = |label: &str, x: f32| {
        p.text(pos2(x, header.center().y), Align2::LEFT_CENTER, label, glass::font_sb(12.0), text2());
    };
    if let Some((x0, _)) = cols.bssid {
        plain("BSSID", x0);
    }
    plain("Band", cols.band.0);
    if let Some((x0, _)) = cols.sec {
        plain("Security", x0);
    }
    widgets::hline(&p, r.left() + 12.0, r.right() - 12.0, header.bottom() + 3.0);

    let mut nets: Vec<&WifiNetwork> = wifi.networks.iter().collect();
    nets.sort_by(|a, b| {
        let o = match st.sort {
            WifiSort::Name => (a.ssid.is_empty(), a.ssid.to_lowercase()).cmp(&(b.ssid.is_empty(), b.ssid.to_lowercase())).reverse(),
            WifiSort::Channel => (Band::of(a) as u8, a.channel).cmp(&(Band::of(b) as u8, b.channel)),
            WifiSort::Signal => a.rssi.cmp(&b.rssi),
        };
        let o = if st.desc { o.reverse() } else { o };
        b.connected.cmp(&a.connected).then(o).then_with(|| a.bssid.cmp(&b.bssid))
    });
    let top = header.bottom() + 6.0;
    let sel = st.wifi_sel.and_then(|s| nets.iter().position(|n| n.bssid == s));
    let spring_id = Id::new("net-wifi-sel");
    match sel {
        Some(si) => {
            let (y, vel) = glass::spring(ui.ctx(), spring_id, si as f32);
            widgets::selection_pill(&p, r.left(), r.width(), top + y * ROW_H, ROW_H, (vel.abs() * 0.9).min(10.0));
        }
        None => {
            glass::forget_spring(ui.ctx(), spring_id);
            st.wifi_sel = None;
        }
    }
    let mut hover = None;
    let mut copied = None;
    let mut clicked = None;
    for (i, n) in nets.iter().enumerate() {
        let row = Rect::from_min_size(pos2(r.left(), top + i as f32 * ROW_H), vec2(r.width(), ROW_H));
        if !ui.clip_rect().intersects(row) {
            continue;
        }
        let resp = ui.interact(row, Id::new(("net-wifi-row", n.bssid)), Sense::click());
        let is_sel = sel == Some(i);
        if resp.hovered() {
            hover = Some(n.bssid);
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            if !is_sel {
                widgets::row_hover(&p, row);
            }
        }
        if resp.clicked() {
            clicked = Some(n.bssid);
        }
        let cy = row.center().y;
        let b = Band::of(n);
        // Name (+ Connected badge).
        let name_w = cols.name.1 - cols.name.0 - 8.0;
        let (txt, col) = if n.ssid.is_empty() { ("Hidden network", text3()) } else { (n.ssid.as_str(), TEXT) };
        let reserve = if n.connected { 92.0 } else { 0.0 };
        let g = glass::elided(&p, txt, (name_w - reserve).max(40.0), glass::font(13.5), col);
        let gw = g.size().x;
        p.galley(pos2(cols.name.0, cy - g.size().y / 2.0), g, col);
        if n.connected {
            widgets::chip(&p, pos2(cols.name.0 + gw + 10.0, cy), "Connected", glass::GREEN, true);
        }
        if let Some((x0, x1)) = cols.bssid {
            let m = mac_str(&n.bssid);
            let (_, hit) = ovp::copyable(ui, Id::new(("net-wifi-bssid", n.bssid)), pos2(x0, cy), Align2::LEFT_CENTER, &m, glass::font(12.0), text3(), x1 - x0);
            if hit {
                copied = Some((m, "BSSID copied".to_owned()));
            }
        }
        p.text(pos2(cols.ch.1, cy), Align2::RIGHT_CENTER, n.channel.to_string(), glass::font(12.5), TEXT);
        widgets::chip(&p, pos2(cols.band.0, cy), b.label(), b.color(), false);
        if let Some((x0, x1)) = cols.sec {
            let open = n.security.eq_ignore_ascii_case("open") || n.security.is_empty();
            let s = if n.security.is_empty() { "Open" } else { n.security.as_str() };
            let c = if open { glass::lerp_color(rgba(glass::ORANGE, 255), Color32::WHITE, 0.3) } else { text2() };
            let g = glass::elided(&p, s, x1 - x0, glass::font(12.5), c);
            p.galley(pos2(x0, cy - g.size().y / 2.0), g, c);
        }
        let (_, qc) = ovp::quality_label(n.signal);
        ovp::signal_bars(&p, Rect::from_min_size(pos2(cols.sig.0, cy - 7.0), vec2(16.0, 14.0)), n.signal, qc);
        let dbm = format!("{} dBm", n.rssi.to_string().replace('-', "\u{2212}"));
        p.text(pos2(cols.sig.1, cy), Align2::RIGHT_CENTER, dbm, glass::font(12.5), TEXT);
    }
    if hover != st.wifi_hover {
        st.wifi_hover = hover;
        ui.ctx().request_repaint();
    }
    if let Some(b) = clicked {
        st.wifi_sel = if st.wifi_sel == Some(b) { None } else { Some(b) };
    }
    copied
}
