//! Network ▸ Devices: who's on your network (discovery, identification, ports, wake, rename).
//!
//! A light nmap for your own LAN: a sortable list and a radial map of every device the scan found, plus a
//! detail panel with live latency, identity, services, open ports and actions.
//!
//! Test hooks (read once): GLASSBOX_DEVVIEW=map, GLASSBOX_DEVSELECT=<ip|name>, GLASSBOX_DEVHOVER=<ip>,
//! GLASSBOX_DEVSEARCH=<text>, GLASSBOX_DEVRENAME=1 (opens rename on the selected device).

use std::cmp::Ordering;
use std::collections::HashMap;
use std::f32::consts::{PI, TAU};
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

use egui::text::{CCursor, CCursorRange};
use egui::{
    pos2, vec2, Align2, Color32, CursorIcon, FontId, Id, Key, Margin, Painter, Pos2, Rect, RichText, ScrollArea, Sense,
    Shape, Stroke, TextEdit, Ui, UiBuilder, Vec2,
};

use super::{glyphs, widgets, Cx};
use crate::fmt;
use crate::glass::{self, rgba, text2, text3, white, Rgb, Tone, TEXT};
use crate::net::model::{mac_str, Device, DeviceKind, DeviceTable, OpenPort, PortScan, ScanPhase, NET_HIST};
use crate::win;

/// List rows hold two lines (name + "vendor · kind"), so they are taller than the process table's.
const ROW: f32 = 46.0;
const SEARCH_ID: &str = "dev-search";
const RENAME_ID: &str = "dev-rename";
const AMBER: Rgb = (255, 179, 64);
/// Most nodes the map draws; beyond this it shows the online / matching ones and points to the list.
const MAP_MAX: usize = 120;

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    List,
    Map,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortKey {
    Name,
    Ip,
    Mac,
    Latency,
    Ports,
    Status,
}

struct Rename {
    key: String,
    text: String,
    /// Focus + select-all still to be applied (first frame).
    fresh: bool,
}

pub struct DevicesUi {
    search: String,
    view: View,
    sort: SortKey,
    desc: bool,
    /// Selected device key.
    selected: Option<String>,
    /// Device the detail panel shows; outlives `selected` while the panel slides out.
    shown: Option<String>,
    rename: Option<Rename>,
    /// Device indices after search + sort, rebuilt once per frame.
    order: Vec<usize>,
    order_pass: u64,
    /// Table the order was built from (address, length): indices are only valid for it.
    order_src: (usize, usize),
    scroll_to: Option<usize>,
    scroll_state: (f32, f32),
    /// Map: when each node first appeared (egui time), for the spring-in.
    appear: HashMap<String, f64>,
    pending_select: Option<String>,
    pending_rename: bool,
    force_hover: Option<String>,
}

impl Default for DevicesUi {
    fn default() -> Self {
        let env = |k: &str| std::env::var(k).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
        Self {
            search: env("GLASSBOX_DEVSEARCH").unwrap_or_default(),
            view: if env("GLASSBOX_DEVVIEW").is_some_and(|v| v.eq_ignore_ascii_case("map")) { View::Map } else { View::List },
            sort: SortKey::Status,
            desc: false,
            selected: None,
            shown: None,
            rename: None,
            order: Vec::new(),
            order_pass: u64::MAX,
            order_src: (0, 0),
            scroll_to: None,
            scroll_state: (0.0, 0.0),
            appear: HashMap::new(),
            pending_select: env("GLASSBOX_DEVSELECT"),
            pending_rename: env("GLASSBOX_DEVRENAME").is_some(),
            force_hover: env("GLASSBOX_DEVHOVER"),
        }
    }
}

// ------------------------------------------------------------------ toolbar

pub fn toolbar(ui: &mut Ui, rect: Rect, st: &mut DevicesUi, cx: &mut Cx) {
    let t = cx.view.devices.clone();
    refresh(ui, st, &t);
    handle_keys(ui, st, &t);

    let narrow = rect.width() < 470.0;
    let sw = if narrow { 132.0 } else { (rect.width() * 0.3).clamp(150.0, 250.0) };
    let sr = Rect::from_min_size(rect.min, vec2(sw, rect.height()));
    let hint = if sw < 200.0 { "Search devices" } else { "Search name, IP or MAC" };
    if widgets::search_field(ui, Id::new(SEARCH_ID), sr, &mut st.search, hint) {
        st.order_pass = u64::MAX;
        refresh(ui, st, &t);
    }
    let vw = if narrow { 100.0 } else { 116.0 };
    let vr = Rect::from_min_size(pos2(sr.right() + 10.0, rect.top() + 3.0), vec2(vw, rect.height() - 6.0));
    let mut v = if st.view == View::List { 0 } else { 1 };
    if glass::segmented(ui, Id::new("dev-view"), vr, &["List", "Map"], &mut v) {
        st.view = if v == 0 { View::List } else { View::Map };
    }

    let left = scan_control(ui, rect, vr.right() + 12.0, &t, cx);
    summary(ui, rect, vr.right() + 16.0, left - 16.0, &t);
}

/// "Scan network" pill, or while scanning a liquid progress capsule with the phase and a Cancel pill.
/// Right-aligned in `rect`, never left of `min_left`. Returns the control's left edge.
fn scan_control(ui: &mut Ui, rect: Rect, min_left: f32, t: &DeviceTable, cx: &mut Cx) -> f32 {
    let right = rect.right();
    let avail = right - min_left;
    let scanning = cx.hub.is_scanning() || t.scanning();
    if !scanning {
        let (label, w) = if avail >= 132.0 { ("Scan network", 126.0) } else { ("Scan", 72.0) };
        let r = Rect::from_min_size(pos2(right - w, rect.top() + 2.0), vec2(w, rect.height() - 4.0));
        if glass::pill_button(ui, Id::new("dev-scan"), r, label, Tone::Accent, false).clicked() {
            cx.hub.scan();
        }
        return r.left();
    }
    let full = avail >= 290.0;
    let cancel_w = if full { 78.0 } else { 30.0 };
    let prog_w = if full { (avail - cancel_w - 8.0).min(236.0) } else { (avail - cancel_w - 6.0).max(56.0) };
    let cr = Rect::from_min_size(pos2(right - cancel_w, rect.top() + 2.0), vec2(cancel_w, rect.height() - 4.0));
    let pr = Rect::from_min_size(pos2(cr.left() - (if full { 8.0 } else { 6.0 }) - prog_w, rect.top() + 3.0), vec2(prog_w, rect.height() - 6.0));
    let p = ui.painter().clone();
    widgets::progress(&p, pr, overall_progress(t), glass::BLUE);
    let label = if full || prog_w >= 150.0 { phase_text(t) } else { format!("{:.0}%", overall_progress(t) * 100.0) };
    let g = glass::elided(&p, &label, pr.width() - 20.0, glass::font_sb(12.0), TEXT);
    p.galley(pr.center() - g.size() / 2.0, g, TEXT);
    let resp = if full {
        glass::pill_button(ui, Id::new("dev-cancel"), cr, "Cancel", Tone::Glass, false)
    } else {
        let resp = ui.interact(cr, Id::new("dev-cancel"), Sense::click());
        glass::close_glyph(&p, cr.center(), resp.hovered());
        if resp.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        resp.on_hover_text("Cancel scan")
    };
    if resp.clicked() {
        cx.hub.cancel_scan();
    }
    pr.left()
}

/// Both phases as one 0..1 bar: discovery is most of the work.
fn overall_progress(t: &DeviceTable) -> f32 {
    let p = t.progress.clamp(0.0, 1.0);
    match t.phase {
        ScanPhase::Discovering => p * 0.75,
        ScanPhase::Identifying => 0.75 + p * 0.25,
        _ => 0.0,
    }
}

fn phase_text(t: &DeviceTable) -> String {
    match t.phase {
        ScanPhase::Discovering if t.hosts_total > 0 => {
            let done = (t.progress.clamp(0.0, 1.0) * t.hosts_total as f32).round() as u32;
            format!("Discovering\u{2026} {done}/{}", t.hosts_total)
        }
        ScanPhase::Discovering => "Discovering\u{2026}".into(),
        ScanPhase::Identifying if !t.devices.is_empty() => {
            let n = t.devices.len();
            let done = ((t.progress.clamp(0.0, 1.0) * n as f32).round() as usize).min(n);
            format!("Identifying\u{2026} {done}/{n}")
        }
        ScanPhase::Identifying => "Identifying\u{2026}".into(),
        _ => "Starting\u{2026}".into(),
    }
}

/// "23 online · 2 new · 192.168.1.0/22 · scanned 2 min ago", shortened to fit.
fn summary(ui: &mut Ui, rect: Rect, x0: f32, x1: f32, t: &DeviceTable) {
    let w = x1 - x0;
    if w < 60.0 {
        return;
    }
    let p = ui.painter();
    let font = glass::font(12.5);
    let cy = rect.center().y;
    if let (Some(e), false) = (&t.error, t.devices.is_empty() || t.scanning()) {
        let g = glass::elided(p, e, w, font, rgba(AMBER, 230));
        let r = Rect::from_min_size(pos2(x1 - g.size().x, cy - g.size().y / 2.0), g.size());
        p.galley(r.min, g, rgba(AMBER, 230));
        ui.interact(r, Id::new("dev-summary"), Sense::hover()).on_hover_text(e.as_str());
        return;
    }
    if t.devices.is_empty() {
        return;
    }
    let online = format!("{} online", t.online());
    let new = t.devices.iter().filter(|d| d.is_new).count();
    let new = (new > 0).then(|| format!("{new} new"));
    let subnet = t.subnet.map(|(n, pre)| format!("{n}/{pre}"));
    let when = t.finished.filter(|_| !t.scanning()).map(|f| format!("scanned {}", fmt::ago(f)));
    let join = |parts: &[Option<&String>]| parts.iter().flatten().map(|s| s.as_str()).collect::<Vec<_>>().join(" \u{00b7} ");
    let candidates = [
        join(&[Some(&online), new.as_ref(), subnet.as_ref(), when.as_ref()]),
        join(&[Some(&online), new.as_ref(), when.as_ref()]),
        join(&[Some(&online), new.as_ref()]),
        online.clone(),
    ];
    for c in candidates {
        let g = p.layout_no_wrap(c, font.clone(), text2());
        if g.size().x <= w {
            let r = Rect::from_min_size(pos2(x1 - g.size().x, cy - g.size().y / 2.0), g.size());
            p.galley(r.min, g, text2());
            if let Some(note) = &t.note {
                ui.interact(r, Id::new("dev-summary"), Sense::hover()).on_hover_text(note.as_str());
            }
            return;
        }
    }
}

impl DevicesUi {
    /// Select this device (its key, address or name) as soon as the table has it.
    pub fn pick(&mut self, which: &str) {
        self.search.clear();
        self.pending_select = Some(which.to_owned());
    }

    pub fn find(&mut self, text: &str) {
        self.search = text.to_owned();
    }

    pub fn search_text(&self) -> &str {
        self.search.trim()
    }

    /// Key of the selected device.
    pub fn picked(&self) -> Option<&str> {
        self.selected.as_deref()
    }
}

// ------------------------------------------------------------------ frame state & keys

/// Rebuild the filtered, sorted order once per frame; resolve pending selections.
fn refresh(ui: &Ui, st: &mut DevicesUi, t: &DeviceTable) {
    let pass = ui.ctx().cumulative_pass_nr();
    let src = (std::ptr::from_ref(t) as usize, t.devices.len());
    if st.order_pass == pass && st.order_src == src {
        return;
    }
    st.order_pass = pass;
    st.order_src = src;
    let q = st.search.trim().to_lowercase();
    let need_names = !q.is_empty() || st.sort == SortKey::Name;
    let names: Vec<String> = if need_names { t.devices.iter().map(|d| d.display_name().to_lowercase()).collect() } else { Vec::new() };
    st.order.clear();
    st.order.extend((0..t.devices.len()).filter(|&i| q.is_empty() || matches(&t.devices[i], &names[i], &q)));
    let (sort, desc) = (st.sort, st.desc);
    st.order.sort_by(|&a, &b| {
        let na = names.get(a).map_or("", |s| s.as_str());
        let nb = names.get(b).map_or("", |s| s.as_str());
        compare(sort, desc, &t.devices[a], &t.devices[b], na, nb)
    });

    if let Some(want) = st.pending_select.clone().filter(|_| !(st.pending_rename && t.scanning())) {
        let hit = t.devices.iter().find(|d| d.key == want || d.ip.to_string() == want || d.display_name().eq_ignore_ascii_case(&want));
        if let Some(d) = hit {
            st.selected = Some(d.key.clone());
            st.pending_select = None;
            st.scroll_to = st.order.iter().position(|&i| t.devices[i].key == d.key);
            if std::mem::take(&mut st.pending_rename) {
                st.rename = Some(Rename { key: d.key.clone(), text: d.display_name(), fresh: true });
            }
        }
    }
    if let Some(k) = &st.selected {
        if !t.devices.iter().any(|d| &d.key == k) {
            st.selected = None;
        }
    }
    if st.rename.as_ref().is_some_and(|r| st.selected.as_ref() != Some(&r.key)) {
        st.rename = None;
    }
}

pub(crate) fn matches(d: &Device, name: &str, q: &str) -> bool {
    let has = |s: &str| s.to_lowercase().contains(q);
    if name.contains(q) || d.ip.to_string().contains(q) || has(d.kind.label()) {
        return true;
    }
    if let Some(m) = &d.mac {
        let s = mac_str(m).to_lowercase();
        // Also match "aabbcc" and "aa-bb-cc" spellings.
        let bare: String = q.chars().filter(|c| !matches!(c, ':' | '-' | '.')).collect();
        if s.contains(q) || (bare.len() >= 4 && bare.chars().all(|c| c.is_ascii_hexdigit()) && s.replace(':', "").contains(&bare)) {
            return true;
        }
    }
    if d.randomized_mac && "private".contains(q) && q.len() >= 4 {
        return true;
    }
    let upnp = d.upnp.as_ref();
    [
        d.vendor,
        d.hostname.as_deref(),
        d.mdns.as_deref(),
        d.netbios.as_deref(),
        d.os_hint,
        upnp.and_then(|u| u.model.as_deref()),
        upnp.and_then(|u| u.manufacturer.as_deref()),
        upnp.and_then(|u| u.friendly_name.as_deref()),
    ]
    .into_iter()
    .flatten()
    .any(has)
}

fn compare(sort: SortKey, desc: bool, a: &Device, b: &Device, na: &str, nb: &str) -> Ordering {
    let flip = |o: Ordering| if desc { o.reverse() } else { o };
    let ip = u32::from(a.ip).cmp(&u32::from(b.ip));
    // Missing values (no MAC, offline latency) always sort last.
    let last = |x: Option<Ordering>, a_has: bool, b_has: bool| match (a_has, b_has) {
        (true, true) => flip(x.unwrap_or(Ordering::Equal)),
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (false, false) => Ordering::Equal,
    };
    let o = match sort {
        SortKey::Name => flip(na.cmp(nb)),
        SortKey::Ip => flip(ip),
        SortKey::Mac => last(a.mac.zip(b.mac).map(|(x, y)| x.cmp(&y)), a.mac.is_some(), b.mac.is_some()),
        SortKey::Latency => {
            let (la, lb) = (latency(a), latency(b));
            last(la.zip(lb).map(|(x, y)| x.total_cmp(&y)), la.is_some(), lb.is_some())
        }
        SortKey::Ports => flip(a.ports.len().cmp(&b.ports.len())),
        // Ascending = online first, then most recently seen.
        SortKey::Status => flip(b.online.cmp(&a.online).then(if a.online { Ordering::Equal } else { b.last_seen.cmp(&a.last_seen) })),
    };
    o.then(ip)
}

fn latency(d: &Device) -> Option<f32> {
    d.rtt_ms.filter(|v| d.online && v.is_finite())
}

fn handle_keys(ui: &Ui, st: &mut DevicesUi, t: &DeviceTable) {
    let ctx = ui.ctx().clone();
    let (search_id, rename_id) = (Id::new(SEARCH_ID), Id::new(RENAME_ID));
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
    // egui drops focus on Escape before widgets run, so look at last frame's focus.
    let (search_had, rename_had, search_has) =
        ctx.memory(|m| (m.had_focus_last_frame(search_id), m.had_focus_last_frame(rename_id), m.has_focus(search_id)));
    let typing = ctx.wants_keyboard_input();
    if find {
        ctx.memory_mut(|m| m.request_focus(search_id));
    }
    if esc {
        if rename_had || st.rename.is_some() {
            st.rename = None;
        } else if search_had && !st.search.is_empty() {
            st.search.clear();
            st.order_pass = u64::MAX;
        } else if st.selected.is_some() {
            st.selected = None;
        } else if !st.search.is_empty() {
            st.search.clear();
            st.order_pass = u64::MAX;
        }
    }
    let nav = (up || down) && (!typing || search_has) || (!typing && (home || end));
    if nav && st.rename.is_none() && !st.order.is_empty() {
        let n = st.order.len();
        let cur = st.selected.as_ref().and_then(|k| st.order.iter().position(|&i| t.devices.get(i).is_some_and(|d| &d.key == k)));
        let next = if home && !typing {
            0
        } else if end && !typing {
            n - 1
        } else {
            match (cur, up) {
                (None, _) => 0,
                (Some(c), true) => c.saturating_sub(1),
                (Some(c), false) => (c + 1).min(n - 1),
            }
        };
        st.selected = st.order.get(next).and_then(|&i| t.devices.get(i)).map(|d| d.key.clone());
        st.scroll_to = Some(next);
    }
}


// ------------------------------------------------------------------ body

pub fn body(ui: &mut Ui, rect: Rect, st: &mut DevicesUi, cx: &mut Cx) {
    let t = cx.view.devices.clone();
    refresh(ui, st, &t);
    let sel = st.selected.as_ref().and_then(|k| t.devices.iter().position(|d| &d.key == k));
    cx.hub.watch(sel.map(|i| (t.devices[i].key.as_str(), t.devices[i].ip)));
    if sel.is_some() {
        st.shown = st.selected.clone();
    }

    // Detail panel slides in from the right like the Processes tab's.
    let target = if sel.is_some() { widgets::DETAIL_W.min(rect.width() * 0.45) } else { 0.0 };
    let dw = ui.ctx().animate_value_with_time(Id::new("dev-detail-w"), target, 0.2);
    let gap = 12.0 * (dw / widgets::DETAIL_W).min(1.0);
    let main = Rect::from_min_max(rect.min, pos2(rect.right() - dw - gap, rect.bottom()));
    widgets::panel(ui.painter(), main);
    if t.devices.is_empty() {
        empty(ui, main, cx, &t);
    } else {
        match st.view {
            View::List => list(ui, main, st, &t, sel),
            View::Map => map(ui, main, st, cx, &t, sel),
        }
    }

    if dw > 1.0 {
        let visible = Rect::from_min_max(pos2(rect.right() - dw, rect.top()), rect.max);
        widgets::panel(ui.painter(), visible);
        let full = Rect::from_min_size(visible.min, vec2(target.max(dw), rect.height()));
        let shown = st.shown.as_ref().and_then(|k| t.devices.iter().position(|d| &d.key == k));
        if let Some(i) = shown {
            let d = &t.devices[i];
            ui.scope_builder(UiBuilder::new().max_rect(full), |ui| {
                ui.set_clip_rect(visible);
                detail(ui, full, st, cx, d, sel.is_some());
            });
        }
    } else if sel.is_none() {
        st.shown = None;
    }
}

/// No devices yet: first scan running, scan refused / failed, or nothing found.
fn empty(ui: &mut Ui, rect: Rect, cx: &mut Cx, t: &DeviceTable) {
    let p = ui.painter().clone();
    let scanning = cx.hub.is_scanning() || t.scanning();
    let c = rect.center() - vec2(0.0, 46.0);
    if scanning {
        // Radar pulses around the router orb while discovery runs.
        let time = ui.input(|i| i.time);
        for j in 0..3 {
            let ph = ((time / 2.6 + j as f64 / 3.0) % 1.0) as f32;
            let r = 40.0 + ph * 120.0;
            let a = ((1.0 - ph).powi(2) * 80.0) as u8;
            p.circle_stroke(c, r, Stroke::new(1.4, rgba(glass::TEAL, a)));
        }
        glass::glow(&p, Rect::from_center_size(c, vec2(84.0, 84.0)), 42.0, rgba(glass::TEAL, 50), 40.0);
        glyphs::device_badge(&p, c, 76.0, DeviceKind::Router, true);
        p.text(c + vec2(0.0, 74.0), Align2::CENTER_CENTER, "Looking for devices\u{2026}", glass::font_sb(16.0), TEXT);
        let bw = (rect.width() - 80.0).clamp(160.0, 300.0);
        let bar = Rect::from_center_size(c + vec2(0.0, 102.0), vec2(bw, 8.0));
        widgets::progress(&p, bar, overall_progress(t), glass::BLUE);
        let mut line = phase_text(t);
        if let Some((n, pre)) = t.subnet {
            line = format!("{line}  \u{00b7}  {n}/{pre}");
        }
        p.text(c + vec2(0.0, 126.0), Align2::CENTER_CENTER, line, glass::font(12.5), text2());
        if let Some(note) = &t.note {
            let g = words(&p, note, (rect.width() - 60.0).clamp(120.0, 420.0), glass::font(12.0), text3(), 2, true);
            p.galley(pos2(c.x - g.rect.center().x, c.y + 142.0), g, text3());
        }
        ui.ctx().request_repaint_after(Duration::from_millis(33));
        return;
    }
    let (title, detail, button) = match &t.error {
        Some(e) => ("Can't scan this network", e.as_str(), "Try again"),
        None => ("No devices yet", "Scan your network to see everything that's connected to it.", "Scan network"),
    };
    if t.error.is_some() {
        glyphs::link_badge(&p, c + vec2(0.0, 10.0), 64.0, crate::net::model::LinkKind::Other, AMBER, false);
    } else {
        glyphs::device_badge(&p, c + vec2(0.0, 10.0), 64.0, DeviceKind::Router, false);
    }
    p.text(c + vec2(0.0, 66.0), Align2::CENTER_CENTER, title, glass::font_sb(16.0), TEXT);
    let g = words(&p, detail, (rect.width() - 60.0).clamp(120.0, 440.0), glass::font(12.5), text2(), 4, true);
    let gh = g.size().y;
    p.galley(pos2(c.x - g.rect.center().x, c.y + 84.0), g, text2());
    let br = Rect::from_center_size(pos2(c.x, c.y + 84.0 + gh + 30.0), vec2(140.0, 32.0));
    if glass::pill_button(ui, Id::new("dev-empty-scan"), br, button, Tone::Accent, true).clicked() {
        cx.hub.scan();
    }
}

/// Word-wrapped text (glass::wrapped breaks mid-word). `center` aligns each line on the middle.
fn words(p: &Painter, text: &str, max_w: f32, font: FontId, color: Color32, max_rows: usize, center: bool) -> Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::single_section(text.to_owned(), egui::text::TextFormat { font_id: font, color, ..Default::default() });
    job.wrap = egui::text::TextWrapping {
        max_width: max_w.max(8.0),
        max_rows,
        break_anywhere: false,
        overflow_character: Some('\u{2026}'),
        ..Default::default()
    };
    if center {
        job.halign = egui::Align::Center;
    }
    p.layout_job(job)
}

// ------------------------------------------------------------------ list

/// Column spans (left, right) for the current table width; optional columns drop out as it narrows.
struct Cols {
    dev: (f32, f32),
    ip: (f32, f32),
    mac: Option<(f32, f32)>,
    lat: Option<(f32, f32)>,
    ports: Option<(f32, f32)>,
    status: Option<(f32, f32)>,
}

impl Cols {
    fn new(r: Rect) -> Self {
        let w = r.width();
        let mut right = r.right() - 18.0;
        let mut take = |width: f32, gap: f32| {
            let c = (right - width, right);
            right -= width + gap;
            c
        };
        let status = (w >= 470.0).then(|| take(112.0, 18.0));
        let ports = (w >= 900.0).then(|| take(136.0, 18.0));
        let lat = (w >= 600.0).then(|| take(64.0, 26.0));
        let mac = (w >= 740.0).then(|| take(128.0, 18.0));
        let ip = take(100.0, 18.0);
        Cols { dev: (r.left() + 14.0, right + 8.0), ip, mac, lat, ports, status }
    }
}

fn list(ui: &mut Ui, rect: Rect, st: &mut DevicesUi, t: &DeviceTable, sel: Option<usize>) {
    let cols = Cols::new(rect);
    let header = Rect::from_min_size(rect.min + vec2(0.0, 6.0), vec2(rect.width(), 28.0));
    list_header(ui, header, &cols, st);
    widgets::hline(ui.painter(), rect.left() + 12.0, rect.right() - 12.0, header.bottom() + 3.0);
    let body = Rect::from_min_max(pos2(rect.left(), header.bottom() + 6.0), pos2(rect.right(), rect.bottom() - 6.0));
    if st.order.is_empty() {
        let msg = format!("No devices match \u{201c}{}\u{201d}", st.search.trim());
        widgets::empty_state(ui.painter(), body, &msg, Some("Search by name, IP or MAC address, vendor or kind."));
        return;
    }

    let sel_pos = sel.and_then(|i| st.order.iter().position(|&j| j == i));
    let mut area = ScrollArea::vertical().id_salt("dev-list").auto_shrink([false, false]);
    if let Some(target) = st.scroll_to.take() {
        let (offset, view_h) = st.scroll_state;
        let top = target as f32 * ROW;
        if top < offset {
            area = area.vertical_scroll_offset(top);
        } else if view_h > ROW && top + ROW > offset + view_h {
            area = area.vertical_scroll_offset(top + ROW - view_h);
        }
    }
    let spring_id = Id::new("dev-sel-spring");
    if sel_pos.is_none() {
        glass::forget_spring(ui.ctx(), spring_id);
    }
    let order = &st.order;
    let mut clicked = None;
    let out = ui
        .scope_builder(UiBuilder::new().max_rect(body), |ui| {
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            area.show_rows(ui, ROW, order.len(), |ui, range| {
                let content_top = ui.cursor().top() - range.start as f32 * ROW;
                let full_w = ui.available_width();
                let left = ui.max_rect().left();
                if let Some(si) = sel_pos {
                    let (y, vel) = glass::spring(ui.ctx(), spring_id, si as f32);
                    let stretch = (vel.abs() * 0.9).min(10.0);
                    widgets::selection_pill(ui.painter(), left, full_w, content_top + y * ROW, ROW, stretch);
                }
                for i in range {
                    let d = &t.devices[order[i]];
                    let (r, resp) = ui.allocate_exact_size(vec2(full_w, ROW), Sense::click());
                    let is_sel = Some(i) == sel_pos;
                    if resp.hovered() && !is_sel {
                        widgets::row_hover(ui.painter(), r);
                    }
                    paint_row(ui.painter(), r, d, &cols, is_sel);
                    if resp.clicked() {
                        clicked = Some(d.key.clone());
                    }
                }
            })
        })
        .inner;
    st.scroll_state = (out.state.offset.y, out.inner_rect.height());
    if let Some(k) = clicked {
        st.selected = Some(k);
    }
}

fn list_header(ui: &mut Ui, r: Rect, cols: &Cols, st: &mut DevicesUi) {
    let mut specs: Vec<(SortKey, &str, (f32, f32), bool)> = vec![(SortKey::Name, "Device", cols.dev, false), (SortKey::Ip, "IP address", cols.ip, false)];
    if let Some(c) = cols.mac {
        specs.push((SortKey::Mac, "MAC address", c, false));
    }
    if let Some(c) = cols.lat {
        specs.push((SortKey::Latency, "Latency", c, true));
    }
    if let Some(c) = cols.ports {
        specs.push((SortKey::Ports, "Open ports", c, false));
    }
    if let Some(c) = cols.status {
        specs.push((SortKey::Status, "Status", c, false));
    }
    for (key, label, (x0, x1), right) in specs {
        let hr = Rect::from_min_max(pos2(x0, r.top()), pos2(x1, r.bottom()));
        let active = st.sort == key;
        if widgets::header_cell(ui, Id::new(("dev-hdr", label)), hr, label, right, active, st.desc) {
            if active {
                st.desc = !st.desc;
            } else {
                st.sort = key;
                st.desc = key == SortKey::Ports;
            }
            st.order_pass = u64::MAX;
        }
    }
}

fn paint_row(p: &Painter, r: Rect, d: &Device, cols: &Cols, selected: bool) {
    let cy = r.center().y;
    let on = d.online;
    let main = if on || selected { TEXT } else { text2() };
    let sub = if on || selected { text2() } else { text3() };

    // Device: badge, name + tags, and a quiet "vendor · kind" line.
    let bc = pos2(cols.dev.0 + 15.0, cy);
    glyphs::device_badge(p, bc, 30.0, d.kind, on);
    if cols.status.is_none() {
        // No status column: an online dot on the badge instead.
        let dc = bc + vec2(10.5, 10.5);
        p.circle_filled(dc, 4.6, Color32::from_rgb(28, 30, 44));
        widgets::status_dot(p, dc, glass::GREEN, on);
    }
    let x = cols.dev.0 + 42.0;
    let avail = cols.dev.1 - x;
    let tags = row_tags(d);
    let tag_ws: Vec<f32> = tags.iter().map(|(s, _, _)| tag_width(p, s)).collect();
    let tags_w: f32 = tag_ws.iter().map(|w| w + 5.0).sum();
    let show_tags = !tags.is_empty() && avail - tags_w >= 90.0;
    let name_w = if show_tags { avail - tags_w - 4.0 } else { avail };
    let g = glass::elided(p, &d.display_name(), name_w, glass::font(13.5), main);
    let name_end = x + g.size().x;
    p.galley(pos2(x, cy - 17.0), g, main);
    if show_tags {
        let mut tx = name_end + 8.0;
        for ((s, tint, glow), w) in tags.iter().zip(&tag_ws) {
            tag(p, tx, cy - 8.0, s, Some(*tint), *glow);
            tx += w + 5.0;
        }
    }
    let g = glass::elided(p, &secondary(d), avail, glass::font(11.5), text3());
    p.galley(pos2(x, cy + 2.0), g, text3());

    p.text(pos2(cols.ip.0, cy), Align2::LEFT_CENTER, d.ip.to_string(), glass::font(12.5), main);

    if let Some((m0, m1)) = cols.mac {
        match &d.mac {
            Some(_) if d.randomized_mac => {
                let g = glass::elided(p, "Private address", m1 - m0, glass::font(12.0), text3());
                p.galley(pos2(m0, cy - g.size().y / 2.0), g, text3());
            }
            Some(m) => {
                p.text(pos2(m0, cy), Align2::LEFT_CENTER, mac_str(m), FontId::monospace(11.5), sub);
            }
            None => {
                p.text(pos2(m0, cy), Align2::LEFT_CENTER, "\u{2014}", glass::font(12.5), text3());
            }
        }
    }

    if let Some((l0, l1)) = cols.lat {
        match latency(d) {
            Some(ms) => {
                // Slow links glow like the CPU column's heat pills.
                if ms >= 30.0 {
                    let col = if ms >= 150.0 { glass::RED } else { glass::ORANGE };
                    let k = ((ms - 30.0) / 200.0).clamp(0.0, 1.0);
                    let a = (40.0 + 70.0 * k) as u8;
                    let pill = Rect::from_min_max(pos2(l0 - 2.0, cy - 11.0), pos2(l1 + 9.0, cy + 11.0));
                    glass::glow(p, pill.shrink(1.0), 10.0, rgba(col, (a as f32 * 0.8) as u8), 16.0);
                    glass::gradient_rrect(p, pill, 11.0, rgba(col, a), rgba(col, (a as f32 * 0.55) as u8));
                }
                p.text(pos2(l1, cy), Align2::RIGHT_CENTER, fmt::ms(Some(ms)), glass::font(12.5), main);
            }
            None => {
                p.text(pos2(l1, cy), Align2::RIGHT_CENTER, "\u{2014}", glass::font(12.5), text3());
            }
        }
    }

    if let Some((c0, c1)) = cols.ports {
        ports_cell(p, c0, c1, cy, d);
    }

    if let Some((s0, s1)) = cols.status {
        let dc = pos2(s0 + 4.0, cy);
        widgets::status_dot(p, dc, glass::GREEN, on);
        let (txt, col) = if on { ("Online".to_owned(), text2()) } else { (seen_text(d), text3()) };
        let g = glass::elided(p, &txt, s1 - s0 - 14.0, glass::font(12.5), col);
        p.galley(pos2(s0 + 14.0, cy - g.size().y / 2.0), g, col);
    }
}

/// Up to a few service tags that fit, then "+N"; or the port-scan state.
fn ports_cell(p: &Painter, x0: f32, x1: f32, cy: f32, d: &Device) {
    if let PortScan::Running { done, total } = d.port_scan {
        let pct = if total > 0 { done as f32 / total as f32 * 100.0 } else { 0.0 };
        p.text(pos2(x0, cy), Align2::LEFT_CENTER, format!("Scanning {pct:.0}%"), glass::font(12.0), rgba(glass::TEAL, 230));
        return;
    }
    if d.ports.is_empty() {
        let txt = if matches!(d.port_scan, PortScan::Done { .. }) { "None open" } else { "\u{2014}" };
        p.text(pos2(x0, cy), Align2::LEFT_CENTER, txt, glass::font(12.5), text3());
        return;
    }
    let mut labels: Vec<String> = Vec::with_capacity(d.ports.len());
    for port in &d.ports {
        let l = port_tag(port);
        if !labels.contains(&l) {
            labels.push(l);
        }
    }
    let mut x = x0;
    let n = labels.len();
    for (i, label) in labels.iter().enumerate() {
        let w = tag_width(p, label);
        let rest = n - i - 1;
        let more_w = if rest > 0 { 30.0 } else { 0.0 };
        if x + w + more_w > x1 && i > 0 {
            p.text(pos2(x, cy), Align2::LEFT_CENTER, format!("+{}", n - i), glass::font_sb(11.5), text2());
            return;
        }
        tag(p, x, cy, label, None, false);
        x += w + 5.0;
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
}

fn seen_text(d: &Device) -> String {
    if d.last_seen == 0 {
        "Offline".into()
    } else {
        let a = fmt::ago(d.last_seen);
        if a == "just now" { "Seen just now".into() } else { format!("Seen {a}") }
    }
}

/// "Apple · Phone", "Synology DS920+ · Storage (NAS)"; This PC / router tags already say what they are.
fn secondary(d: &Device) -> String {
    let model = d.upnp.as_ref().and_then(|u| u.model.as_deref()).filter(|m| !m.trim().is_empty());
    let maker = match (d.vendor, model) {
        (Some(v), Some(m)) if !m.to_lowercase().contains(&v.to_lowercase()) => Some(format!("{v} {m}")),
        (Some(v), _) => Some(v.to_owned()),
        (None, Some(m)) => Some(m.to_owned()),
        (None, None) if d.randomized_mac => Some("Private address".to_owned()),
        (None, None) => None,
    };
    let what = if d.is_self {
        d.os_hint.unwrap_or("This PC")
    } else if d.is_gateway {
        "Gateway"
    } else {
        d.kind.label()
    };
    match maker {
        Some(m) => format!("{m} \u{00b7} {what}"),
        None => what.to_owned(),
    }
}

fn row_tags(d: &Device) -> Vec<(&'static str, Rgb, bool)> {
    let mut v = Vec::new();
    if d.is_new {
        v.push(("New", glass::ORANGE, true));
    }
    if d.is_self {
        v.push(("This PC", glass::BLUE, false));
    }
    if d.is_gateway || d.kind == DeviceKind::Router {
        v.push(("Router", glass::TEAL, false));
    }
    v
}

fn port_tag(p: &OpenPort) -> String {
    let svc = if p.service.is_empty() { crate::net::ports::name(p.port).unwrap_or("") } else { p.service };
    if svc.is_empty() {
        return p.port.to_string();
    }
    service_label(svc)
}

/// Display name for a `ports::name()` service id: brands in their own casing, protocols as acronyms.
fn service_label(svc: &str) -> String {
    let named = match svc {
        "airplay" => "AirPlay",
        "homekit" => "HomeKit",
        "iphone-sync" => "iPhone sync",
        "apple-remote" => "Apple Remote",
        "apple-push" => "Apple Push",
        "cast" => "Cast",
        "androidtv" | "androidtv-pair" => "Android TV",
        "upnp" | "upnp-host" => "UPnP",
        "sonos" => "Sonos",
        "plex" => "Plex",
        "plex-dlna" => "Plex DLNA",
        "roku" => "Roku",
        "spotify" => "Spotify",
        "steam" => "Steam",
        "xbox" => "Xbox",
        "minecraft" => "Minecraft",
        "battle.net" => "Battle.net",
        "home-assistant" => "Home Assistant",
        "node-red" => "Node-RED",
        "synology-drive" => "Synology Drive",
        "dsm-https" => "Synology DSM",
        "teamviewer" => "TeamViewer",
        "tailscale" => "Tailscale",
        "zerotier" => "ZeroTier",
        "wireguard" => "WireGuard",
        "openvpn" => "OpenVPN",
        "syncthing" => "Syncthing",
        "samsung-tv" => "Samsung TV",
        "tp-link" => "TP-Link",
        "ubiquiti" => "Ubiquiti",
        "tuya" => "Tuya",
        "yeelight" => "Yeelight",
        "dahua" => "Dahua",
        "onvif" => "ONVIF",
        "jetdirect" => "JetDirect",
        "bittorrent" => "BitTorrent",
        "transmission" => "Transmission",
        "deluge" => "Deluge",
        "dropbox" => "Dropbox",
        "docker" | "docker-tls" => "Docker",
        "kubernetes" => "Kubernetes",
        "elasticsearch" => "Elasticsearch",
        "influxdb" => "InfluxDB",
        "mongodb" => "MongoDB",
        "mysql" => "MySQL",
        "mssql" => "SQL Server",
        "postgres" => "PostgreSQL",
        "redis" => "Redis",
        "memcached" => "Memcached",
        "cockpit" => "Cockpit",
        "webmin" => "Webmin",
        "winbox" => "WinBox",
        "winrm" | "winrm-tls" => "WinRM",
        "ps-remote" => "PS Remoting",
        "ms-teams" => "Teams",
        "zoom" => "Zoom",
        "vmware" => "VMware",
        "netbios" | "netbios-ns" | "netbios-dgm" => "NetBIOS",
        "intel-amt" | "intel-amt-tls" => "Intel AMT",
        "http-alt" | "http-dev" => "HTTP",
        "https-alt" => "HTTPS",
        "rtsp-alt" => "RTSP",
        "vnc-http" => "VNC",
        "coap" => "CoAP",
        "tr-069" => "TR-069",
        "wmp-http" => "Media Player",
        "delivery-opt" => "Delivery Opt.",
        _ => "",
    };
    if !named.is_empty() {
        return named.to_owned();
    }
    // Protocol ids: short tokens are acronyms ("dns-tls" -> "DNS TLS"), longer ones words ("kerberos").
    svc.split('-')
        .map(|t| {
            let word = matches!(t, "telnet" | "syslog" | "rsync" | "proxy" | "cluster");
            if !t.is_empty() && t.len() <= 6 && !word { t.to_ascii_uppercase() } else { capitalize(t) }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn tag_width(p: &Painter, text: &str) -> f32 {
    p.layout_no_wrap(text.to_owned(), glass::font_sb(10.5), TEXT).size().x + 14.0
}

/// Small glass tag (17 px): tinted for status, neutral (None) for services.
fn tag(p: &Painter, left: f32, cy: f32, text: &str, tint: Option<Rgb>, glow: bool) -> Rect {
    let g = p.layout_no_wrap(text.to_owned(), glass::font_sb(10.5), TEXT);
    let r = Rect::from_min_size(pos2(left, cy - 8.5), vec2(g.size().x + 14.0, 17.0));
    let col = match tint {
        Some(t) => {
            if glow {
                glass::glow(p, r, 8.5, rgba(t, 80), 12.0);
            }
            glass::gradient_rrect(p, r, 8.5, rgba(t, 78), rgba(t, 44));
            glass::rim_tinted(p, r, 8.5, 0.75, Some((t, 0.45)));
            glass::lerp_color(rgba(t, 255), Color32::WHITE, 0.62)
        }
        None => {
            glass::gradient_rrect(p, r, 8.5, white(24), white(10));
            glass::rim(p, r, 8.5, 0.5);
            white(215)
        }
    };
    p.galley(pos2(r.left() + 7.0, r.center().y - g.size().y / 2.0), g, col);
    r
}

// ------------------------------------------------------------------ map

/// Node sizes for the radial map, largest first; the layout picks the first that fits.
struct Scale {
    badge: f32,
    label_w: f32,
    /// Vertical room a node needs on a ring (badge + label).
    h: f32,
    font: f32,
    labels: bool,
    orb: f32,
}

const SCALES: [Scale; 4] = [
    Scale { badge: 34.0, label_w: 96.0, h: 62.0, font: 11.5, labels: true, orb: 66.0 },
    Scale { badge: 28.0, label_w: 80.0, h: 54.0, font: 11.0, labels: true, orb: 58.0 },
    Scale { badge: 24.0, label_w: 66.0, h: 46.0, font: 10.5, labels: true, orb: 50.0 },
    Scale { badge: 20.0, label_w: 30.0, h: 30.0, font: 10.5, labels: false, orb: 44.0 },
];

struct Ring {
    rx: f32,
    ry: f32,
    n: usize,
    start: f32,
}

struct Layout {
    s: &'static Scale,
    c: Pos2,
    rings: Vec<Ring>,
}

/// Concentric elliptical rings around the router: as few rings and as large nodes as fit `n` devices,
/// with ring populations proportional to circumference so spacing is even.
fn layout(n: usize, area: Rect) -> Layout {
    for (si, s) in SCALES.iter().enumerate() {
        let last = si + 1 == SCALES.len();
        let lab = if s.labels { 18.0 } else { 0.0 };
        let c = area.center() - vec2(0.0, lab * 0.5);
        let ry_max = (area.height() * 0.5 - s.badge * 0.5 - lab * 0.5).max(16.0);
        let rx_max = (area.width() * 0.5 - s.label_w.max(s.badge) * 0.5).max(16.0);
        let ry_out = ry_max.min(rx_max / 0.8);
        let rx_out = rx_max.min(ry_out * 1.75);
        // The inner ring must clear the router orb and its two-line label.
        let ry_in = s.orb * 0.5 + 36.0 + s.badge * 0.5;
        let rx_in = s.orb * 0.5 + s.label_w * 0.5 + 26.0;
        let f0 = (ry_in / ry_out).max(rx_in / rx_out);
        if f0 > 1.0 && !last {
            continue;
        }
        let f0 = f0.min(1.0);
        for count in 1..=4usize {
            // Keep the inner ring well clear of the router so its labels don't crowd the middle.
            let f_in = f0.max([0.62, 0.52, 0.42, 0.36][count - 1]).min(1.0);
            let fs: Vec<f32> = (0..count)
                .map(|k| if count == 1 { f_in } else { f_in + (1.0 - f_in) * k as f32 / (count - 1) as f32 })
                .collect();
            // Rings must also be far enough apart for a node (badge + label) between them; adding rings
            // only shrinks the gap, so try a smaller scale instead.
            if count > 1 && !(last && count == 4) {
                let gap = (1.0 - f_in) / (count - 1) as f32;
                if gap * ry_out < s.h * 0.9 || gap * rx_out < s.label_w * 0.5 {
                    if last {
                        continue;
                    }
                    break;
                }
            }
            let caps: Vec<usize> = fs
                .iter()
                .map(|f| {
                    let (rx, ry) = (rx_out * f, ry_out * f);
                    (TAU / (s.label_w / rx).max(s.h / ry)).floor().max(1.0) as usize
                })
                .collect();
            let total: usize = caps.iter().sum();
            if total >= n || (last && count == 4) {
                let counts = distribute(n, &caps);
                let mut rings: Vec<Ring> = fs
                    .iter()
                    .zip(counts)
                    .map(|(f, n)| Ring { rx: rx_out * f, ry: ry_out * f, n, start: 0.0 })
                    .filter(|r| r.n > 0)
                    .collect();
                stagger(&mut rings);
                return Layout { s, c, rings };
            }
        }
    }
    Layout { s: &SCALES[3], c: area.center(), rings: Vec::new() }
}

fn distribute(n: usize, caps: &[usize]) -> Vec<usize> {
    let total: usize = caps.iter().sum::<usize>().max(1);
    let mut counts: Vec<usize> = caps.iter().map(|c| n * c / total).collect();
    let mut left = n.saturating_sub(counts.iter().sum());
    // Remainder goes outward first, respecting capacity; past capacity (huge networks) anywhere.
    while left > 0 {
        let mut placed = false;
        for k in (0..counts.len()).rev() {
            if left > 0 && counts[k] < caps[k] {
                counts[k] += 1;
                left -= 1;
                placed = true;
            }
        }
        if !placed {
            if let Some(c) = counts.last_mut() {
                *c += left;
            }
            break;
        }
    }
    counts
}

/// This PC (first node) sits on the left of the router; each outer ring is rotated so its nodes fall
/// between the inner ones and links don't run through other badges.
fn stagger(rings: &mut [Ring]) {
    let mut placed: Vec<f32> = Vec::new();
    for ring in rings.iter_mut() {
        let step = TAU / ring.n.max(1) as f32;
        ring.start = if placed.is_empty() {
            PI
        } else {
            let mut best = (PI, -1.0f32);
            for c in 0..16 {
                let off = PI + step * c as f32 / 16.0;
                let worst = (0..ring.n)
                    .map(|j| {
                        let a = off + step * j as f32;
                        placed.iter().map(|&b| ang_dist(a, b)).fold(PI, f32::min)
                    })
                    .fold(PI, f32::min);
                if worst > best.1 {
                    best = (off, worst);
                }
            }
            best.0
        };
        placed.extend((0..ring.n).map(|j| ring.start + step * j as f32));
    }
}

fn ang_dist(a: f32, b: f32) -> f32 {
    let d = (a - b).rem_euclid(TAU);
    d.min(TAU - d)
}

/// Group order around the rings: you first, then people's devices, then media, then infrastructure.
fn group(d: &Device) -> u8 {
    if d.is_self {
        return 0;
    }
    match d.kind {
        DeviceKind::ThisPc => 0,
        DeviceKind::Router => 1,
        DeviceKind::Computer => 2,
        DeviceKind::Phone => 3,
        DeviceKind::Tablet => 4,
        DeviceKind::Tv => 5,
        DeviceKind::Speaker => 6,
        DeviceKind::Console => 7,
        DeviceKind::Printer => 8,
        DeviceKind::Camera => 9,
        DeviceKind::Nas => 10,
        DeviceKind::Iot => 11,
        DeviceKind::Unknown => 12,
    }
}

fn ease_out_back(x: f32) -> f32 {
    let (c1, c3) = (1.70158f32, 2.70158f32);
    let x = x.clamp(0.0, 1.0) - 1.0;
    1.0 + c3 * x * x * x + c1 * x * x
}

/// Where a ray from `c` along `dir` leaves `r` (if it passes through it).
fn ray_exit(c: Pos2, dir: Vec2, r: Rect) -> Option<f32> {
    let inv = |d: f32| if d.abs() < 1e-6 { 1e9 } else { 1.0 / d };
    let (ix, iy) = (inv(dir.x), inv(dir.y));
    let (tx1, tx2) = ((r.left() - c.x) * ix, (r.right() - c.x) * ix);
    let (ty1, ty2) = ((r.top() - c.y) * iy, (r.bottom() - c.y) * iy);
    let tmin = tx1.min(tx2).max(ty1.min(ty2));
    let tmax = tx1.max(tx2).min(ty1.max(ty2));
    (tmax >= tmin.max(0.0)).then_some(tmax)
}

fn ellipse_pts(c: Pos2, rx: f32, ry: f32, n: usize) -> Vec<Pos2> {
    (0..n)
        .map(|i| {
            let a = i as f32 / n as f32 * TAU;
            c + vec2(rx * a.cos(), ry * a.sin())
        })
        .collect()
}

struct Node {
    i: usize,
    pos: Pos2,
    tile: Rect,
    label: Option<Arc<egui::Galley>>,
    hovered: bool,
    clicked: bool,
    grow: f32,
    appear: f32,
    dim: bool,
}

fn map(ui: &mut Ui, rect: Rect, st: &mut DevicesUi, cx: &mut Cx, t: &DeviceTable, sel: Option<usize>) {
    let ctx = ui.ctx().clone();
    let now = ctx.input(|i| i.time);
    let p = ui.painter_at(rect.shrink(1.0));
    let scanning = cx.hub.is_scanning() || t.scanning();
    let searching = !st.search.trim().is_empty();
    let matched: Vec<bool> = {
        let mut m = vec![!searching; t.devices.len()];
        for &i in &st.order {
            m[i] = true;
        }
        m
    };
    let bg = ui.interact(rect, Id::new("dev-map-bg"), Sense::click());

    let center = t.devices.iter().position(|d| d.is_gateway);
    let mut ids: Vec<usize> = (0..t.devices.len()).filter(|&i| Some(i) != center).collect();
    // Very busy networks: keep the map readable with the most relevant devices; the list shows all.
    let total = ids.len();
    if total > MAP_MAX {
        ids.sort_by_key(|&i| {
            let d = &t.devices[i];
            (!matched[i], !(d.online || sel == Some(i)), std::cmp::Reverse(d.last_seen))
        });
        ids.truncate(MAP_MAX);
    }
    ids.sort_by(|&a, &b| {
        let (da, db) = (&t.devices[a], &t.devices[b]);
        group(da).cmp(&group(db)).then(db.online.cmp(&da.online)).then(u32::from(da.ip).cmp(&u32::from(db.ip)))
    });
    // Many links converge on the router: thin them out as the map fills up.
    let density = (36.0 / ids.len().max(1) as f32).sqrt().clamp(0.55, 1.0);

    let area = Rect::from_min_max(pos2(rect.left() + 16.0, rect.top() + 30.0), pos2(rect.right() - 16.0, rect.bottom() - 34.0));
    let lay = layout(ids.len(), area);
    let s = lay.s;
    let c = lay.c;
    let lab_font = glass::font(s.font);

    // Spring-in for nodes that appear while the map is open (first open: a quick staggered reveal).
    let first_open = st.appear.is_empty();
    if st.appear.len() > t.devices.len() + 32 {
        st.appear.retain(|k, _| t.devices.iter().any(|d| &d.key == k));
    }

    // Targets, animated toward so nodes glide when the layout changes (devices found, panel resized).
    let mut nodes: Vec<Node> = Vec::with_capacity(ids.len());
    let mut it = ids.iter();
    let mut animating = false;
    for ring in &lay.rings {
        let step = TAU / ring.n.max(1) as f32;
        for j in 0..ring.n {
            let Some(&i) = it.next() else { break };
            let d = &t.devices[i];
            let a = ring.start + step * j as f32;
            let target = c + vec2(ring.rx * a.cos(), ring.ry * a.sin());
            let x = ctx.animate_value_with_time(Id::new(("dev-nx", &d.key)), target.x, 0.45);
            let y = ctx.animate_value_with_time(Id::new(("dev-ny", &d.key)), target.y, 0.45);
            let pos = pos2(x, y);
            let t0 = *st.appear.entry(d.key.clone()).or_insert(now + if first_open { nodes.len() as f64 * 0.018 } else { 0.0 });
            let appear = ((now - t0) / 0.5).clamp(0.0, 1.0) as f32;
            if appear < 1.0 {
                animating = true;
            }
            let label = s.labels.then(|| glass::elided(&p, &d.display_name(), s.label_w - 6.0, lab_font.clone(), TEXT));
            let lw = label.as_ref().map_or(0.0, |g| g.size().x);
            let tile = Rect::from_min_max(
                pos2(pos.x - (s.badge + 14.0).max(lw + 16.0) * 0.5, pos.y - s.badge * 0.5 - 6.0),
                pos2(pos.x + (s.badge + 14.0).max(lw + 16.0) * 0.5, pos.y + s.badge * 0.5 + if s.labels { 22.0 } else { 6.0 }),
            );
            nodes.push(Node { i, pos, tile, label, hovered: false, clicked: false, grow: 0.0, appear, dim: !matched[i] });
        }
    }

    // The router orb in the middle (or a placeholder when the gateway wasn't found).
    let orb_r = s.orb * 0.5;
    let (c_name, c_ip) = match center {
        Some(i) => (t.devices[i].display_name(), t.devices[i].ip.to_string()),
        None => ("Your network".to_owned(), t.subnet.map_or(String::new(), |(n, pre)| format!("{n}/{pre}"))),
    };
    let cg_name = glass::elided(&p, &c_name, 160.0, glass::font_sb(12.5), TEXT);
    let cg_ip = glass::elided(&p, &c_ip, 160.0, glass::font(11.0), text3());
    let c_label_w = cg_name.size().x.max(cg_ip.size().x);
    let c_label = Rect::from_center_size(pos2(c.x, c.y + orb_r + 21.0), vec2(c_label_w + 8.0, 34.0));
    let c_tile = Rect::from_min_max(
        pos2(c.x - (orb_r + 10.0).max(c_label_w * 0.5 + 12.0), c.y - orb_r - 8.0),
        pos2(c.x + (orb_r + 10.0).max(c_label_w * 0.5 + 12.0), c_label.bottom() + 4.0),
    );

    // Interaction first, so hover can light links and dim the rest before anything is painted.
    let mut hovered: Option<usize> = None;
    let center_resp = center.map(|i| ui.interact(c_tile, Id::new(("dev-node", &t.devices[i].key)), Sense::click()));
    for n in nodes.iter_mut() {
        let d = &t.devices[n.i];
        let resp = ui.interact(n.tile, Id::new(("dev-node", &d.key)), Sense::click());
        n.hovered = resp.hovered() || st.force_hover.as_deref().is_some_and(|h| h == d.ip.to_string());
        n.clicked = resp.clicked();
        if n.hovered {
            hovered = Some(n.i);
            ctx.set_cursor_icon(CursorIcon::PointingHand);
        }
    }
    let center_hover = center_resp.as_ref().is_some_and(|r| r.hovered());
    if center_hover {
        hovered = center;
        ctx.set_cursor_icon(CursorIcon::PointingHand);
    }
    for n in nodes.iter_mut() {
        n.grow = ctx.animate_bool_with_time(Id::new(("dev-ngrow", &t.devices[n.i].key)), n.hovered, 0.14);
    }
    let focus = ctx.animate_bool_with_time(Id::new("dev-map-focus"), hovered.is_some(), 0.18);

    // Orbit guides.
    for ring in &lay.rings {
        p.add(Shape::closed_line(ellipse_pts(c, ring.rx, ring.ry, 96), Stroke::new(1.0, white(10))));
    }
    // Discovery pulse from the router while scanning.
    if scanning {
        let (mx, my) = lay.rings.last().map_or((orb_r * 3.0, orb_r * 3.0), |r| (r.rx, r.ry));
        for j in 0..2 {
            let ph = ((now / 2.8 + j as f64 * 0.5) % 1.0) as f32;
            let k = orb_r / my.max(1.0);
            let f = k + (1.0 - k) * ph;
            let a = ((1.0 - ph).powi(2) * 70.0) as u8;
            p.add(Shape::closed_line(ellipse_pts(c, mx * f, my * f, 96), Stroke::new(1.5, rgba(glass::TEAL, a))));
        }
        ctx.request_repaint_after(Duration::from_millis(33));
    }

    // Links: glowing and brighter for online / fast devices, faint dashes for offline ones.
    for n in &nodes {
        let d = &t.devices[n.i];
        let delta = n.pos - c;
        let len = delta.length();
        if len < orb_r + s.badge {
            continue;
        }
        let dir = delta / len;
        let start = ray_exit(c, dir, c_label.expand(3.0)).unwrap_or(0.0).max(orb_r + 4.0);
        let end = len - s.badge * 0.5 * n.appear - 4.0;
        if end <= start {
            continue;
        }
        let (a, b) = (c + dir * start, c + dir * end);
        let lit = n.hovered || sel == Some(n.i) || (searching && !n.dim);
        let fade = (if n.dim { 0.14 } else { 1.0 }) * (if lit { 1.0 } else { (1.0 - 0.5 * focus) * density }) * n.appear;
        if d.online {
            let q = latency(d).map_or(0.6, |ms| 1.0 - ((ms - 5.0) / 145.0).clamp(0.0, 1.0) * 0.6);
            let col = glass::lerp_rgb(glyphs::kind_color(d.kind), (255, 255, 255), 0.35);
            let boost = if lit { 1.6 } else { 1.0 };
            let alpha = |base: f32| ((base * q * boost * fade).min(255.0)) as u8;
            p.line_segment([a, b], Stroke::new(if lit { 7.0 } else { 5.0 }, rgba(col, alpha(16.0))));
            let w = if d.is_self || lit { 1.8 } else { 1.25 };
            p.line_segment([a, b], Stroke::new(w, rgba(col, alpha(130.0))));
        } else {
            let al = ((if lit { 90.0 } else { 46.0 }) * fade) as u8;
            p.extend(Shape::dashed_line(&[a, b], Stroke::new(1.0, white(al)), 3.0, 4.0));
        }
    }

    // Selection lens: a springy blue glass tile behind the selected node, like the list's.
    let sel_tile = sel.and_then(|i| if Some(i) == center { Some(c_tile) } else { nodes.iter().find(|n| n.i == i).map(|n| n.tile) });
    let lens_ids = ["dev-lens-x", "dev-lens-y", "dev-lens-w", "dev-lens-h"].map(Id::new);
    match sel_tile {
        Some(tile) => {
            let (x, vx) = glass::spring(&ctx, lens_ids[0], tile.center().x);
            let (y, vy) = glass::spring(&ctx, lens_ids[1], tile.center().y);
            let (w, _) = glass::spring(&ctx, lens_ids[2], tile.width());
            let (h, _) = glass::spring(&ctx, lens_ids[3], tile.height());
            let stretch = ((vx * vx + vy * vy).sqrt() * 0.012).min(10.0);
            let r = Rect::from_center_size(pos2(x, y), vec2(w + stretch, h + stretch * 0.4));
            glass::glow(&p, r, 16.0, rgba(glass::BLUE, 64), 22.0);
            glass::material(
                &p,
                r,
                16.0,
                &glass::Mat {
                    fill: (30, 12),
                    tint: Some((glass::BLUE, 0.30)),
                    edge_tint: Some((glass::TEAL, 0.25)),
                    band: 7.0,
                    band_strength: 1.35,
                    rim: 1.25,
                    shadow: Some((14, 3, 36)),
                    spot: 24,
                    spill: None,
                },
            );
        }
        None => {
            for id in lens_ids {
                glass::forget_spring(&ctx, id);
            }
        }
    }

    // Router orb.
    {
        let online = center.is_none_or(|i| t.devices[i].online);
        let dim = center.is_some_and(|i| !matched[i]);
        let mut cp = p.clone();
        if dim {
            cp.multiply_opacity(0.55);
        }
        let hot = if center_hover { 1.0 } else { 0.0 };
        glass::glow(&cp, Rect::from_center_size(c, vec2(s.orb + 18.0, s.orb + 18.0)), orb_r + 9.0, rgba(glass::TEAL, if online { 46 } else { 12 }), 44.0);
        glyphs::device_badge_hot(&cp, c, s.orb, DeviceKind::Router, online && center.is_some(), hot);
        cp.galley(pos2(c.x - cg_name.size().x / 2.0, c_label.top() + 1.0), cg_name, TEXT);
        cp.galley(pos2(c.x - cg_ip.size().x / 2.0, c_label.top() + 18.0), cg_ip, text3());
    }

    // Nodes.
    for n in &nodes {
        let d = &t.devices[n.i];
        let mut np = p.clone();
        let lit = n.hovered || sel == Some(n.i);
        np.multiply_opacity((if n.dim { 0.2 } else { 1.0 }) * if lit { 1.0 } else { 1.0 - 0.35 * focus });
        let k = ease_out_back(n.appear) * (1.0 + 0.12 * n.grow);
        let bd = s.badge * k;
        if bd < 2.0 {
            continue;
        }
        if d.is_self {
            glass::glow(&np, Rect::from_center_size(n.pos, vec2(bd + 10.0, bd + 10.0)), bd * 0.5 + 5.0, rgba(glass::BLUE, 70), 18.0);
            np.circle_stroke(n.pos, bd * 0.5 + 4.0, Stroke::new(1.4, rgba(glass::BLUE, 170)));
        }
        glyphs::device_badge_hot(&np, n.pos, bd, d.kind, d.online, n.grow);
        if d.is_new {
            let dc = n.pos + vec2(bd * 0.36, -bd * 0.36);
            glass::glow(&np, Rect::from_center_size(dc, vec2(8.0, 8.0)), 4.0, rgba(glass::ORANGE, 170), 10.0);
            np.circle_filled(dc, 3.4, rgba(glass::ORANGE, 255));
        }
        if let Some(g) = &n.label {
            let col = if d.online || lit { TEXT } else { text2() };
            let col = col.gamma_multiply(n.appear);
            np.galley(pos2(n.pos.x - g.size().x / 2.0, n.pos.y + bd * 0.5 + 5.0), g.clone(), col);
        }
    }

    // Hover card with the full name, address and status.
    if let Some(h) = hovered {
        let tile = if Some(h) == center { Some(c_tile) } else { nodes.iter().find(|n| n.i == h).map(|n| n.tile) };
        if let Some(tile) = tile {
            hover_card(&p, rect, tile, &t.devices[h], focus);
        }
    }

    // Caption (top-left) and legend (bottom).
    if rect.width() >= 360.0 {
        if let Some((net, pre)) = t.subnet {
            let r = glass::caps(&p, pos2(rect.left() + 20.0, rect.top() + 16.0), &format!("{net}/{pre}"), text2());
            if let Some(iface) = &t.interface {
                p.text(pos2(r.right() + 8.0, r.center().y), Align2::LEFT_CENTER, iface, glass::font(11.5), text3());
            }
        }
    }
    legend(&p, rect, t, &ids);
    if searching && st.order.is_empty() {
        let msg = format!("No devices match \u{201c}{}\u{201d}", st.search.trim());
        p.text(pos2(rect.center().x, rect.top() + 22.0), Align2::CENTER_CENTER, msg, glass::font_sb(13.0), text2());
    } else if total > MAP_MAX {
        let msg = format!("Showing {MAP_MAX} of {total} devices \u{00b7} List shows all");
        p.text(pos2(rect.right() - 20.0, rect.top() + 22.0), Align2::RIGHT_CENTER, msg, glass::font(11.5), text3());
    }

    if animating {
        ctx.request_repaint();
    }
    // Selection.
    if let Some(n) = nodes.iter().find(|n| n.clicked) {
        st.selected = Some(t.devices[n.i].key.clone());
    } else if center_resp.as_ref().is_some_and(|r| r.clicked()) {
        st.selected = center.map(|i| t.devices[i].key.clone());
    } else if bg.clicked() {
        st.selected = None;
    }
}

fn hover_card(p: &Painter, bounds: Rect, tile: Rect, d: &Device, fade: f32) {
    let name = glass::elided(p, &d.display_name(), 260.0, glass::font_sb(13.0), TEXT);
    let mut line2 = format!("{} \u{00b7} {}", d.ip, d.kind.label());
    if let Some(v) = d.vendor {
        line2 = format!("{line2} \u{00b7} {v}");
    }
    let l2 = glass::elided(p, &line2, 260.0, glass::font(12.0), text2());
    let status = if d.online {
        match latency(d) {
            Some(ms) => format!("Online \u{00b7} {}", fmt::ms(Some(ms))),
            None => "Online".to_owned(),
        }
    } else {
        format!("Offline \u{00b7} {}", seen_text(d).to_lowercase())
    };
    let l3 = glass::elided(p, &status, 260.0, glass::font(11.5), text2());
    let w = name.size().x.max(l2.size().x).max(l3.size().x + 14.0) + 28.0;
    let h = 70.0;
    let mut r = Rect::from_min_size(pos2(tile.center().x - w / 2.0, tile.top() - h - 6.0), vec2(w, h));
    if r.top() < bounds.top() + 8.0 {
        r = Rect::from_min_size(pos2(r.left(), tile.bottom() + 6.0), vec2(w, h));
    }
    let dx = (bounds.left() + 8.0 - r.left()).max(0.0) + (bounds.right() - 8.0 - r.right()).min(0.0);
    let r = r.translate(vec2(dx, 0.0));
    let a = |v: f32| (v * fade) as u8;
    glass::shadow(p, r, 14.0, 28, 8, a(90.0));
    glass::gradient_rrect(p, r, 14.0, Color32::from_rgba_unmultiplied(40, 40, 58, a(236.0)), Color32::from_rgba_unmultiplied(26, 26, 38, a(242.0)));
    glass::lens_band(p, r, 14.0, 8.0, 1.1 * fade, Some((glyphs::kind_color(d.kind), 0.2)));
    glass::rim_tinted(p, r, 14.0, 1.1 * fade, Some((glyphs::kind_color(d.kind), 0.2)));
    let x = r.left() + 14.0;
    p.galley(pos2(x, r.top() + 10.0), name, TEXT.gamma_multiply(fade));
    p.galley(pos2(x, r.top() + 30.0), l2, text2().gamma_multiply(fade));
    let dc = pos2(x + 4.0, r.top() + 55.0);
    widgets::status_dot(p, dc, glass::GREEN, d.online);
    p.galley(pos2(x + 14.0, r.top() + 47.0), l3, text2().gamma_multiply(fade));
}

/// Kinds on the map with counts (bottom-left) and the link key (bottom-right), as space allows.
fn legend(p: &Painter, rect: Rect, t: &DeviceTable, ids: &[usize]) {
    let y = rect.bottom() - 20.0;
    let font = glass::font(11.5);
    let mut right = rect.right() - 20.0;
    if rect.width() >= 520.0 {
        let g = p.layout_no_wrap("Offline".to_owned(), font.clone(), text3());
        let x = right - g.size().x;
        p.galley(pos2(x, y - g.size().y / 2.0), g, text3());
        p.extend(Shape::dashed_line(&[pos2(x - 24.0, y), pos2(x - 6.0, y)], Stroke::new(1.0, white(80)), 3.0, 3.0));
        let g = p.layout_no_wrap("Online".to_owned(), font.clone(), text3());
        let x2 = x - 38.0 - g.size().x;
        p.galley(pos2(x2, y - g.size().y / 2.0), g, text3());
        p.line_segment([pos2(x2 - 24.0, y), pos2(x2 - 6.0, y)], Stroke::new(4.0, white(18)));
        p.line_segment([pos2(x2 - 24.0, y), pos2(x2 - 6.0, y)], Stroke::new(1.3, white(150)));
        right = x2 - 40.0;
    }
    let mut counts: Vec<(DeviceKind, usize, u8)> = Vec::new();
    for &i in ids {
        let d = &t.devices[i];
        if d.is_self {
            continue;
        }
        match counts.iter_mut().find(|(k, _, _)| *k == d.kind) {
            Some(e) => e.1 += 1,
            None => counts.push((d.kind, 1, group(d))),
        }
    }
    counts.sort_by_key(|e| e.2);
    let mut x = rect.left() + 20.0;
    for (kind, n, _) in counts {
        let label = p.layout_no_wrap(kind.label().to_owned(), font.clone(), text2());
        let num = p.layout_no_wrap(n.to_string(), font.clone(), text3());
        let w = 12.0 + label.size().x + 4.0 + num.size().x;
        if x + w > right {
            break;
        }
        let col = glyphs::kind_color(kind);
        glass::glow(p, Rect::from_center_size(pos2(x + 3.5, y), vec2(7.0, 7.0)), 3.5, rgba(col, 120), 8.0);
        p.circle_filled(pos2(x + 3.5, y), 3.5, rgba(col, 255));
        let lx = x + 12.0;
        let lw = label.size().x;
        p.galley(pos2(lx, y - label.size().y / 2.0), label, text2());
        p.galley(pos2(lx + lw + 4.0, y - num.size().y / 2.0), num, text3());
        x += w + 16.0;
    }
}

// ------------------------------------------------------------------ detail

fn detail(ui: &mut Ui, rect: Rect, st: &mut DevicesUi, cx: &mut Cx, d: &Device, active: bool) {
    let inner = rect.shrink2(vec2(18.0, 16.0));
    let p = ui.painter_at(rect);

    // Header: badge, name (click or pencil to rename), "kind · vendor", status tags.
    let bc = inner.min + vec2(24.0, 25.0);
    glyphs::device_badge(&p, bc, 48.0, d.kind, d.online);
    let tx = inner.left() + 62.0;
    let close_r = Rect::from_center_size(pos2(inner.right() - 8.0, inner.top() + 10.0), vec2(24.0, 24.0));
    let close = ui.interact(close_r, Id::new("dev-detail-close"), Sense::click());
    glass::close_glyph(&p, close_r.center(), close.hovered());
    if close.clicked() && active {
        st.selected = None;
        st.rename = None;
    }
    let renaming = st.rename.as_ref().is_some_and(|r| r.key == d.key);
    if renaming {
        rename_field(ui, Rect::from_min_max(pos2(tx - 8.0, inner.top() - 3.0), pos2(close_r.left() - 8.0, inner.top() + 25.0)), st, cx, d);
    } else {
        let name = d.display_name();
        let max_w = close_r.left() - 30.0 - tx;
        let g = glass::elided(&p, &name, max_w, glass::font_sb(17.0), TEXT);
        let nr = Rect::from_min_size(pos2(tx, inner.top() - 1.0), g.size());
        let pencil_c = pos2(nr.right() + 13.0, nr.center().y + 1.0);
        let hit = nr.union(Rect::from_center_size(pencil_c, vec2(22.0, 22.0)));
        let resp = ui.interact(hit, Id::new("dev-name"), Sense::click());
        p.galley(nr.min, g, TEXT);
        if resp.hovered() {
            p.rect_filled(Rect::from_center_size(pencil_c, vec2(22.0, 22.0)), 11.0, white(16));
            ui.ctx().set_cursor_icon(CursorIcon::Text);
        }
        pencil(&p, pencil_c, if resp.hovered() { TEXT } else { text3() });
        let resp = resp.on_hover_text("Rename");
        if resp.clicked() && active {
            st.rename = Some(Rename { key: d.key.clone(), text: d.custom_name.clone().unwrap_or(name), fresh: true });
        }
    }
    let kind = if d.is_self { "This PC" } else { d.kind.label() };
    let vendor = d.vendor.map(str::to_owned).or_else(|| d.randomized_mac.then(|| "Private address".to_owned()));
    let sub = match vendor {
        Some(v) => format!("{kind} \u{00b7} {v}"),
        None => kind.to_owned(),
    };
    let g = glass::elided(&p, &sub, inner.right() - tx - 4.0, glass::font(12.5), text2());
    p.galley(pos2(tx, inner.top() + 25.0), g, text2());
    let mut x = tx;
    let cy = inner.top() + 58.0;
    let status = if d.online { "Online".to_owned() } else { seen_text(d) };
    let r = widgets::chip(&p, pos2(x, cy), &status, if d.online { glass::GREEN } else { (140, 146, 166) }, d.online);
    x = r.right() + 6.0;
    for (label, tint, glow) in row_tags(d) {
        let w = p.layout_no_wrap(label.to_owned(), glass::font_sb(11.0), TEXT).size().x + 16.0;
        if x + w > inner.right() {
            break;
        }
        let r = widgets::chip(&p, pos2(x, cy), label, tint, glow);
        x = r.right() + 6.0;
    }

    // Actions pinned to the bottom.
    let btn_h = 32.0;
    let buttons_top = inner.bottom() - (btn_h * 2.0 + 8.0);
    let body = Rect::from_min_max(pos2(inner.left(), cy + 22.0), pos2(inner.right() + 8.0, buttons_top - 12.0));
    if body.height() > 20.0 {
        ui.scope_builder(UiBuilder::new().max_rect(body), |ui| {
            ui.set_clip_rect(body.intersect(rect));
            ScrollArea::vertical()
                .id_salt("dev-detail-scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| detail_body(ui, cx, d));
        });
    }
    let row1 = Rect::from_min_size(pos2(inner.left(), buttons_top), vec2(inner.width(), btn_h));
    let row2 = Rect::from_min_size(pos2(inner.left(), buttons_top + btn_h + 8.0), vec2(inner.width(), btn_h));
    let split = |r: Rect, two: bool| -> (Rect, Option<Rect>) {
        if !two {
            return (r, None);
        }
        let half = (r.width() - 8.0) / 2.0;
        (Rect::from_min_size(r.min, vec2(half, btn_h)), Some(Rect::from_min_size(r.min + vec2(half + 8.0, 0.0), vec2(half, btn_h))))
    };

    let url = web_url(d);
    let (scan_r, web_r) = split(row1, url.is_some());
    let running = matches!(d.port_scan, PortScan::Running { .. }) || cx.hub.ports_scanning(d.ip);
    if running {
        let frac = match d.port_scan {
            PortScan::Running { done, total } if total > 0 => done as f32 / total as f32,
            _ => 0.0,
        };
        let stop = ui.interact(scan_r, Id::new("dev-ports-stop"), egui::Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        widgets::progress(&p, scan_r, frac, if stop.hovered() { glass::ORANGE } else { glass::BLUE });
        let label = if stop.hovered() {
            "Stop scan".to_owned()
        } else if scan_r.width() > 200.0 {
            format!("Scanning ports\u{2026} {:.0}%", frac * 100.0)
        } else {
            format!("Scanning {:.0}%", frac * 100.0)
        };
        p.text(scan_r.center(), Align2::CENTER_CENTER, label, glass::font_sb(12.5), TEXT);
        if stop.clicked() && active {
            cx.hub.cancel_ports();
            cx.toast("Port scan stopped", false);
        }
    } else {
        let label = if matches!(d.port_scan, PortScan::Done { .. }) { "Rescan ports" } else { "Scan ports" };
        if glass::pill_button(ui, Id::new("dev-scan-ports"), scan_r, label, Tone::Accent, false).clicked() && active {
            cx.hub.scan_ports(d.ip);
        }
    }
    if let (Some(r), Some(url)) = (web_r, url) {
        if glass::pill_button(ui, Id::new("dev-open-web"), r, "Open in browser", Tone::Glass, false).on_hover_text(url.as_str()).clicked() && active {
            open_url(url.clone());
            cx.toast(format!("Opening {url}"), false);
        }
    }
    let can_wake = d.mac.is_some() && !d.online && !d.is_self;
    let (copy_r, wake_r) = split(row2, can_wake);
    if glass::pill_button(ui, Id::new("dev-copy-ip"), copy_r, "Copy IP", Tone::Glass, false).clicked() && active {
        ui.ctx().copy_text(d.ip.to_string());
        cx.toast("IP copied", false);
    }
    if let (Some(r), Some(mac)) = (wake_r, d.mac) {
        if glass::pill_button(ui, Id::new("dev-wake"), r, "Wake", Tone::Glass, false).on_hover_text("Send a Wake-on-LAN packet").clicked() && active {
            match cx.hub.wake(mac) {
                Ok(()) => cx.toast(format!("Wake signal sent to {}", d.display_name()), false),
                Err(e) => cx.toast(format!("Couldn't send wake signal: {e}"), true),
            }
        }
    }
}

/// Inline rename: a glass capsule with a text field. Enter or clicking away saves, Esc cancels, empty clears.
fn rename_field(ui: &mut Ui, r: Rect, st: &mut DevicesUi, cx: &mut Cx, d: &Device) {
    let Some(rn) = st.rename.as_mut() else { return };
    let id = Id::new(RENAME_ID);
    let p = ui.painter().clone();
    glass::glow(&p, r.expand(1.0), r.height() / 2.0 + 1.0, rgba(glass::BLUE, 95), 18.0);
    glass::capsule(&p, r, 0.7, Some((glass::BLUE, 0.16)));
    let auto = Device { custom_name: None, ..d.clone() }.display_name();
    let te = Rect::from_min_max(pos2(r.left() + 12.0, r.center().y - 10.0), pos2(r.right() - 12.0, r.center().y + 10.0));
    let resp = ui.put(
        te,
        TextEdit::singleline(&mut rn.text)
            .id(id)
            .frame(false)
            .margin(Margin::ZERO)
            .font(glass::font_sb(15.0))
            .text_color(TEXT)
            .desired_width(te.width())
            .hint_text(RichText::new(&auto).color(text3())),
    );
    if rn.fresh {
        rn.fresh = false;
        resp.request_focus();
        if let Some(mut s) = egui::text_edit::TextEditState::load(ui.ctx(), id) {
            let n = rn.text.chars().count();
            s.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(0), CCursor::new(n))));
            s.store(ui.ctx(), id);
        }
        return;
    }
    if resp.lost_focus() {
        // Esc never gets here: the key handler cancels the rename before the field is drawn.
        let name = rn.text.trim().to_owned();
        st.rename = None;
        if name.is_empty() {
            if d.custom_name.is_some() {
                cx.hub.rename(&d.key, None);
                cx.toast(format!("Name reset to {auto}"), false);
            }
        } else if d.custom_name.as_deref() != Some(name.as_str()) && !(d.custom_name.is_none() && name == auto) {
            cx.hub.rename(&d.key, Some(name.clone()));
            cx.toast(format!("Renamed to {name}"), false);
        }
    }
}

fn detail_body(ui: &mut Ui, cx: &mut Cx, d: &Device) {
    let w = ui.available_width() - 8.0;
    let p = ui.painter().clone();

    // Live latency (the hub pings the selected device about once a second).
    let (r, _) = ui.allocate_exact_size(vec2(w, 98.0), Sense::hover());
    glass::caps(&p, r.min, "Latency", text2());
    let timed_out = d.ping_hist.back().is_some_and(|v| !v.is_finite());
    let cur = match d.ping_hist.back() {
        Some(v) if v.is_finite() => Some(*v),
        Some(_) => None,
        None => latency(d),
    };
    if timed_out {
        p.text(r.min + vec2(0.0, 18.0), Align2::LEFT_TOP, "No reply", glass::font_sb(20.0), text2());
    } else {
        let txt = fmt::ms(cur);
        let (num, unit) = txt.split_once(' ').unwrap_or((txt.as_str(), ""));
        glass::big_value(&p, r.min + vec2(-1.0, 16.0), num, unit, 24.0);
    }
    let ok: Vec<f32> = d.ping_hist.iter().copied().filter(|v| v.is_finite()).collect();
    if !d.ping_hist.is_empty() {
        let lost = d.ping_hist.len() - ok.len();
        let loss = lost as f32 / d.ping_hist.len() as f32 * 100.0;
        if !ok.is_empty() {
            let avg = ok.iter().sum::<f32>() / ok.len() as f32;
            p.text(pos2(r.right(), r.top() + 26.0), Align2::RIGHT_CENTER, format!("avg {}", fmt::ms(Some(avg))), glass::font_sb(12.5), TEXT);
        }
        let col = if lost == 0 {
            text2()
        } else if loss < 10.0 {
            rgba(AMBER, 255)
        } else {
            rgba(glass::RED, 255)
        };
        p.text(pos2(r.right(), r.top() + 44.0), Align2::RIGHT_CENTER, format!("{loss:.0}% loss"), glass::font(12.0), col);
    }
    let sr = Rect::from_min_max(pos2(r.left(), r.top() + 58.0), pos2(r.right(), r.bottom() - 2.0));
    if ok.is_empty() {
        let msg = if d.ping_hist.is_empty() { "Measuring\u{2026}" } else { "Not responding to ping" };
        p.text(pos2(sr.left(), sr.center().y), Align2::LEFT_CENTER, msg, glass::font(12.0), text3());
    } else {
        latency_spark(&p, sr, d);
    }
    ui.add_space(8.0);
    widgets::divider(ui, w);

    // Identity.
    let mut copied: Option<&'static str> = None;
    if widgets::kv(ui, w, "IP address", &d.ip.to_string(), true).1 {
        ui.ctx().copy_text(d.ip.to_string());
        copied = Some("IP copied");
    }
    match &d.mac {
        Some(m) => {
            if widgets::kv(ui, w, "MAC address", &mac_str(m), true).1 {
                ui.ctx().copy_text(mac_str(m));
                copied = Some("MAC address copied");
            }
            if d.randomized_mac {
                let (nr, _) = ui.allocate_exact_size(vec2(w, 16.0), Sense::hover());
                p.text(pos2(nr.right(), nr.top() + 6.0), Align2::RIGHT_CENTER, "Private (randomized) address", glass::font(11.5), text3());
                ui.add_space(4.0);
            }
        }
        None => {
            widgets::kv(ui, w, "MAC address", "Unknown", false);
        }
    }
    let upnp = d.upnp.as_ref();
    let rows: [(&str, Option<String>); 8] = [
        ("Vendor", d.vendor.map(str::to_owned).or_else(|| d.randomized_mac.then(|| "Hidden by private address".to_owned()))),
        ("Hostname", d.hostname.clone()),
        ("Bonjour name", d.mdns.clone()),
        ("NetBIOS name", d.netbios.clone()),
        ("Model", upnp.and_then(|u| u.model.clone())),
        ("Manufacturer", upnp.and_then(|u| u.manufacturer.clone()).filter(|m| d.vendor.is_none_or(|v| !m.to_lowercase().starts_with(&v.to_lowercase())))),
        ("UPnP type", upnp.and_then(|u| u.device_type.as_deref()).and_then(upnp_type)),
        (
            "OS guess",
            match (d.os_hint, d.ttl) {
                (Some(o), Some(ttl)) => Some(format!("{o} (TTL {ttl})")),
                (Some(o), None) => Some(o.to_owned()),
                (None, Some(ttl)) => Some(format!("TTL {ttl}")),
                (None, None) => None,
            },
        ),
    ];
    for (k, v) in rows {
        if let Some(v) = v.filter(|v| !v.trim().is_empty()) {
            widgets::kv(ui, w, k, &v, false);
        }
    }
    if d.first_seen > 0 {
        widgets::kv(ui, w, "First seen", &win::format_start(d.first_seen), false);
    }
    let last = if d.online {
        "Now".to_owned()
    } else if d.last_seen > 0 {
        capitalize(&fmt::ago(d.last_seen))
    } else {
        "Unknown".to_owned()
    };
    widgets::kv(ui, w, "Last seen", &last, false);

    // Advertised services.
    let services = service_names(&d.services);
    if !services.is_empty() {
        widgets::divider(ui, w);
        widgets::section(ui, w, "Services");
        chip_flow(ui, w, &services);
        ui.add_space(6.0);
    }

    // Open ports.
    widgets::divider(ui, w);
    let (hr, _) = ui.allocate_exact_size(vec2(w, 20.0), Sense::hover());
    glass::caps(&p, hr.min + vec2(0.0, 2.0), "Open ports", text2());
    let state = match d.port_scan {
        PortScan::Done { at } => format!("Scanned {}", fmt::ago(at)),
        PortScan::Running { done, total } if total > 0 => format!("Scanning\u{2026} {:.0}%", done as f32 / total as f32 * 100.0),
        PortScan::Running { .. } => "Scanning\u{2026}".to_owned(),
        PortScan::NotScanned if !d.ports.is_empty() => "Quick check".to_owned(),
        PortScan::NotScanned => String::new(),
    };
    p.text(pos2(hr.right(), hr.top() + 8.0), Align2::RIGHT_CENTER, state, glass::font(11.5), text3());
    if d.ports.is_empty() {
        let msg = match d.port_scan {
            PortScan::Done { .. } => "No open ports found.".to_owned(),
            PortScan::Running { .. } => "Looking for open ports\u{2026}".to_owned(),
            PortScan::NotScanned => format!("Not scanned yet. Scan ports checks {} common services.", crate::net::ports::SCAN_LIST.len()),
        };
        let g = words(&p, &msg, w, glass::font(12.0), text3(), 3, false);
        let (r, _) = ui.allocate_exact_size(vec2(w, g.size().y + 6.0), Sense::hover());
        p.galley(r.min + vec2(0.0, 2.0), g, text3());
    } else {
        for port in &d.ports {
            if port_row(ui, w, d.ip, port) {
                ui.ctx().copy_text(format!("{}:{}", d.ip, port.port));
                copied = Some("Address copied");
            }
        }
    }
    ui.add_space(6.0);
    if let Some(msg) = copied {
        cx.toast(msg, false);
    }
}

/// One open port: number, service, and the banner it volunteered. Click copies "ip:port".
fn port_row(ui: &mut Ui, w: f32, ip: Ipv4Addr, port: &OpenPort) -> bool {
    let (r, resp) = ui.allocate_exact_size(vec2(w, 26.0), Sense::click());
    let p = ui.painter();
    if resp.hovered() {
        p.rect_filled(r.expand2(vec2(4.0, 0.0)), 8.0, white(10));
        ui.ctx().set_cursor_icon(CursorIcon::Copy);
    }
    let cy = r.center().y;
    p.text(pos2(r.left() + 42.0, cy), Align2::RIGHT_CENTER, port.port.to_string(), glass::font_sb(12.5), TEXT);
    let svc = if port.service.is_empty() { crate::net::ports::name(port.port).unwrap_or("unknown") } else { port.service };
    let g = glass::elided(p, svc, 72.0, glass::font(12.5), text2());
    p.galley(pos2(r.left() + 54.0, cy - g.size().y / 2.0), g, text2());
    if let Some(b) = port.banner.as_deref().filter(|b| !b.trim().is_empty()) {
        let bx = r.left() + 132.0;
        let g = glass::elided(p, b.trim(), r.right() - bx, glass::font(11.5), text3());
        p.galley(pos2(bx, cy - g.size().y / 2.0), g, text3());
    }
    let tip = match &port.banner {
        Some(b) => format!("{ip}:{} \u{00b7} {b}", port.port),
        None => format!("{ip}:{}", port.port),
    };
    resp.on_hover_text(tip).clicked()
}

/// Glass chips that wrap onto new lines.
fn chip_flow(ui: &mut Ui, w: f32, items: &[String]) {
    let p = ui.painter().clone();
    let widths: Vec<f32> = items.iter().map(|s| p.layout_no_wrap(s.clone(), glass::font_sb(11.0), TEXT).size().x + 16.0).collect();
    let mut lines = 1;
    let mut x = 0.0;
    for &cw in &widths {
        if x > 0.0 && x + cw > w {
            lines += 1;
            x = 0.0;
        }
        x += cw + 6.0;
    }
    let (r, _) = ui.allocate_exact_size(vec2(w, lines as f32 * 26.0), Sense::hover());
    let (mut x, mut y) = (r.left(), r.top() + 12.0);
    for (s, cw) in items.iter().zip(widths) {
        if x > r.left() && x + cw > r.right() {
            x = r.left();
            y += 26.0;
        }
        widgets::chip(&p, pos2(x, y), s, (130, 142, 175), false);
        x += cw + 6.0;
    }
}

/// Latency history as one line: interior timeouts are bridged (NaN never reaches the sparkline) and marked
/// with red ticks, so the glowing head stays on the latest real reply.
fn latency_spark(p: &Painter, r: Rect, d: &Device) {
    let vals: Vec<f32> = d.ping_hist.iter().copied().collect();
    let n = vals.len();
    let (Some(first), Some(last)) = (vals.iter().position(|v| v.is_finite()), vals.iter().rposition(|v| v.is_finite())) else {
        return;
    };
    if !r.is_positive() {
        return;
    }
    let max = vals.iter().copied().filter(|v| v.is_finite()).fold(2.0f32, f32::max) * 1.25;
    let dx = r.width() / (NET_HIST.max(2) - 1) as f32;
    let x_of = |i: usize| r.right() - (n - 1 - i) as f32 * dx;
    for (i, v) in vals.iter().enumerate() {
        if !v.is_finite() {
            let x = x_of(i);
            p.line_segment([pos2(x, r.bottom() - 6.0), pos2(x, r.bottom())], Stroke::new(1.6, rgba(glass::RED, 210)));
        }
    }
    if last == first {
        let y = r.bottom() - (vals[last] / max).clamp(0.0, 1.0) * r.height();
        glass::glow(p, Rect::from_center_size(pos2(x_of(last), y), vec2(10.0, 10.0)), 5.0, rgba(glass::TEAL, 140), 12.0);
        p.circle_filled(pos2(x_of(last), y), 2.6, rgba(glass::TEAL, 255));
        return;
    }
    // Bridge interior gaps linearly between the replies on either side.
    let mut line: Vec<f32> = vals[first..=last].to_vec();
    let mut prev = 0usize;
    for i in 1..line.len() {
        if line[i].is_finite() {
            if i - prev > 1 {
                let (a, b) = (line[prev], line[i]);
                for k in prev + 1..i {
                    line[k] = a + (b - a) * (k - prev) as f32 / (i - prev) as f32;
                }
            }
            prev = i;
        }
    }
    let sub = Rect::from_min_max(pos2(x_of(first), r.top()), pos2(x_of(last), r.bottom()));
    glass::sparkline(p, sub, &line, max, line.len(), glass::TEAL);
}

/// Friendly names for advertised mDNS / SSDP services, deduplicated; plumbing-only records are dropped.
pub(crate) fn service_names(raw: &[String]) -> Vec<String> {
    const KNOWN: &[(&str, &str)] = &[
        ("_airplay._tcp", "AirPlay"),
        ("_raop._tcp", "AirPlay audio"),
        ("_googlecast._tcp", "Google Cast"),
        ("_ipp._tcp", "Printing (IPP)"),
        ("_ipps._tcp", "Printing (IPPS)"),
        ("_printer._tcp", "Printing (LPD)"),
        ("_pdl-datastream._tcp", "Printing (raw)"),
        ("_uscan._tcp", "Scanning"),
        ("_scanner._tcp", "Scanning"),
        ("_smb._tcp", "File sharing"),
        ("_afpovertcp._tcp", "File sharing (AFP)"),
        ("_nfs._tcp", "NFS"),
        ("_adisk._tcp", "Time Machine"),
        ("_ssh._tcp", "SSH"),
        ("_sftp-ssh._tcp", "SFTP"),
        ("_rfb._tcp", "Screen sharing"),
        ("_http._tcp", "Web page"),
        ("_https._tcp", "Web page"),
        ("_companion-link._tcp", "Apple Continuity"),
        ("_apple-mobdev2._tcp", "Apple device sync"),
        ("_rdlink._tcp", "Apple remote"),
        ("_hap._tcp", "HomeKit"),
        ("_homekit._tcp", "HomeKit"),
        ("_matter._tcp", "Matter"),
        ("_matterc._udp", "Matter"),
        ("_spotify-connect._tcp", "Spotify Connect"),
        ("_sonos._tcp", "Sonos"),
        ("_amzn-wplay._tcp", "Fire TV"),
        ("_androidtvremote2._tcp", "Android TV"),
        ("_mqtt._tcp", "MQTT"),
        ("_daap._tcp", "Music sharing"),
        ("_workstation._tcp", "Workstation"),
        ("_sleep-proxy._udp", "Sleep proxy"),
        ("_device-info._tcp", ""),
    ];
    let mut out: Vec<String> = Vec::new();
    for s in raw {
        let key = s.trim().trim_end_matches('.').trim_end_matches(".local").to_lowercase();
        let name = if let Some((_, n)) = KNOWN.iter().find(|(k, _)| *k == key) {
            n.to_string()
        } else if key.starts_with("urn:") {
            upnp_type(s).unwrap_or_default()
        } else {
            key.trim_start_matches('_').trim_end_matches("._tcp").trim_end_matches("._udp").to_owned()
        };
        if !name.is_empty() && !out.iter().any(|o| o.eq_ignore_ascii_case(&name)) {
            out.push(name);
        }
    }
    out
}

/// "urn:schemas-upnp-org:device:MediaRenderer:1" -> "Media renderer".
fn upnp_type(urn: &str) -> Option<String> {
    let parts: Vec<&str> = urn.split(':').collect();
    let at = parts.iter().position(|p| *p == "device" || *p == "service")?;
    let name = *parts.get(at + 1)?;
    let friendly = match name {
        "MediaRenderer" => "Media renderer",
        "MediaServer" => "Media server",
        "InternetGatewayDevice" => "Internet gateway",
        "WANDevice" | "WANConnectionDevice" => "Internet gateway",
        "ZonePlayer" => "Sonos player",
        "dial" => "DIAL casting",
        "Basic" => return None,
        other => other,
    };
    Some(friendly.to_owned())
}

/// The device's web interface, if it has one open: https on 443/8443 first, then http. LAN addresses only.
pub(crate) fn web_url(d: &Device) -> Option<String> {
    if !(d.ip.is_private() || d.ip.is_link_local()) {
        return None;
    }
    d.ports
        .iter()
        .filter_map(|p| {
            let https = matches!(p.port, 443 | 8443) || p.service == "https";
            let http = matches!(p.port, 80 | 8080) || p.service == "http";
            if !(https || http) {
                return None;
            }
            let scheme = if https { "https" } else { "http" };
            let rank = match p.port {
                443 => 0,
                80 => 1,
                8443 => 2,
                8080 => 3,
                _ => 4,
            };
            let default = (https && p.port == 443) || (!https && p.port == 80);
            let url = if default { format!("{scheme}://{}/", d.ip) } else { format!("{scheme}://{}:{}/", d.ip, p.port) };
            Some((rank, url))
        })
        .min_by_key(|(r, _)| *r)
        .map(|(_, u)| u)
}

/// Open a URL in the default browser. ShellExecute can stall on shell extensions, so it runs off the UI thread.
pub(crate) fn open_url(url: String) {
    let _ = std::thread::Builder::new().name("glassbox-open".into()).spawn(move || {
        use windows_sys::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
        let (verb, file) = (wide("open"), wide(&url));
        unsafe {
            let hr = CoInitializeEx(std::ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32);
            ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), file.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL);
            if hr >= 0 {
                CoUninitialize();
            }
        }
    });
}

/// Small pencil: the rename affordance next to the device name.
fn pencil(p: &Painter, c: Pos2, col: Color32) {
    let d = vec2(0.7071, -0.7071);
    let n = vec2(0.7071, 0.7071);
    let tip = c + vec2(-4.6, 4.6);
    let a = tip + d * 2.6;
    let b = c + vec2(4.0, -4.0);
    let w = 1.7;
    p.add(Shape::convex_polygon(vec![a + n * w, b + n * w, b - n * w, a - n * w], col, Stroke::NONE));
    p.add(Shape::convex_polygon(vec![tip, a + n * w, a - n * w], col, Stroke::NONE));
    p.line_segment([b + n * w * 1.2 - d * 1.8, b - n * w * 1.2 - d * 1.8], Stroke::new(1.0, Color32::from_black_alpha(140)));
}
