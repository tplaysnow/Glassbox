//! The GPU tab: a sub-tab bar ("Overview | Processes") plus two pages, like the Network and Storage tabs.
//! Each page module exposes `toolbar(ui, rect, state, cx)` for the right side of the toolbar row and
//! `body(ui, rect, state, cx)`. This module also holds what the Processes tab's GPU card shares with the
//! pages: memory and sensor wording, accent colors and a sparkline that copes with missing samples.

pub mod glyphs;
pub mod overview;
pub mod processes;

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use egui::epaint::{PathShape, PathStroke};
use egui::{pos2, vec2, Color32, FontId, Galley, Id, Mesh, Painter, Pos2, Rect, Shape, Stroke, Ui};

use crate::fmt;
use crate::glass::{self, rgba, Rgb};
use crate::gpu::{GPage, Gpu, GpuKind, GpuView, HIST};
use crate::netui::{Action, ProcRef};

/// The GPU accent (graphs, the Processes tab's card).
pub const ACCENT: Rgb = glass::PINK;

/// Everything a page needs for one frame.
pub struct Cx<'a> {
    pub view: &'a GpuView,
    /// Live processes by PID (only filled while the Processes page is shown).
    pub procs: &'a HashMap<u32, ProcRef>,
    /// Requests to the app: show a process on the Processes tab, toasts.
    pub actions: &'a mut Vec<Action>,
    /// Set by a page to switch sub-tabs after this frame.
    pub goto: Option<GPage>,
}

impl Cx<'_> {
    pub fn toast(&mut self, text: impl Into<String>, error: bool) {
        self.actions.push(Action::Toast(text.into(), error));
    }

    /// Paint a process's icon (or a monogram) into `r`.
    pub fn proc_icon(&self, p: &Painter, r: Rect, pid: u32) {
        match self.procs.get(&pid) {
            Some(ProcRef { icon: Some(tex), .. }) => {
                p.image(*tex, r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            }
            Some(pr) => glass::monogram(p, r, &pr.name),
            None => glass::monogram(p, r, "?"),
        }
    }
}

pub struct GpuUi {
    pub page: GPage,
    pub overview: overview::OverviewUi,
    pub procs: processes::ProcsUi,
}

impl Default for GpuUi {
    fn default() -> Self {
        // GLASSBOX_GPUPAGE=overview|processes opens a page directly (testing).
        let page = std::env::var("GLASSBOX_GPUPAGE")
            .ok()
            .and_then(|v| GPage::ALL.into_iter().find(|p| p.label().eq_ignore_ascii_case(v.trim())))
            .unwrap_or_default();
        Self { page, overview: Default::default(), procs: Default::default() }
    }
}

/// Toolbar row height and the gap below it, matching the other tabs.
pub const TOOLBAR_H: f32 = 34.0;
const TOOLBAR_GAP: f32 = 12.0;

/// Paint the whole GPU tab into `area` (everything below the title bar, inside the window padding).
pub fn show(ui: &mut Ui, area: Rect, gu: &mut GpuUi, cx: &mut Cx) {
    let toolbar = Rect::from_min_size(area.min, vec2(area.width(), TOOLBAR_H));
    let labels: Vec<&str> = GPage::ALL.iter().map(|p| p.label()).collect();
    let seg = Rect::from_min_size(pos2(toolbar.left(), toolbar.top() + 3.0), vec2(220.0, toolbar.height() - 6.0));
    let mut i = GPage::ALL.iter().position(|p| *p == gu.page).unwrap_or(0);
    if glass::segmented(ui, Id::new("gpu-page"), seg, &labels, &mut i) {
        gu.page = GPage::ALL[i];
    }
    let right = Rect::from_min_max(pos2(seg.right() + 16.0, toolbar.top()), toolbar.max);
    let body = Rect::from_min_max(pos2(area.left(), toolbar.bottom() + TOOLBAR_GAP), area.max);
    match gu.page {
        GPage::Overview => {
            overview::toolbar(ui, right, &mut gu.overview, cx);
            overview::body(ui, body, &mut gu.overview, cx);
        }
        GPage::Processes => {
            processes::toolbar(ui, right, &mut gu.procs, cx);
            processes::body(ui, body, &mut gu.procs, cx);
        }
    }
    if let Some(p) = cx.goto.take() {
        gu.page = p;
        ui.ctx().request_repaint();
    }
}

// ------------------------------------------------------------------ wording

/// "16 GB", "15.9 GB", "512 MB": a size without a trailing ".0".
pub fn size(b: u64) -> String {
    let (n, u) = fmt::bytes_parts(b);
    format!("{} {u}", trim0(&n))
}

fn trim0(n: &str) -> &str {
    n.strip_suffix(".00").or_else(|| n.strip_suffix(".0")).unwrap_or(n)
}

fn unit_bytes(unit: &str) -> f64 {
    match unit {
        "KB" => 1024.0,
        "MB" => 1024.0 * 1024.0,
        "GB" => 1024.0 * 1024.0 * 1024.0,
        "TB" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => 1.0,
    }
}

/// "5.4 of 16 GB": the used part in the total's unit; "60 MB of 16 GB" when it is too small for that.
pub fn used_of(used: u64, total: u64) -> String {
    let (tn, tu) = fmt::bytes_parts(total);
    let (un, uu) = fmt::bytes_parts(used);
    if uu == tu || used == 0 {
        return format!("{} of {} {tu}", trim0(&un), trim0(&tn));
    }
    let v = used as f64 / unit_bytes(tu);
    if (0.095..1024.0).contains(&v) {
        let s = if v >= 100.0 { format!("{v:.0}") } else { format!("{v:.1}") };
        format!("{} of {} {tu}", trim0(&s), trim0(&tn))
    } else {
        format!("{} {uu} of {} {tu}", trim0(&un), trim0(&tn))
    }
}

/// The memory line of a GPU: "5.4 of 16 GB" (used of total), or just the total or the used amount when only that
/// is known. `which` is "VRAM" or "shared" for discrete and integrated GPUs, so callers can say what it is.
pub fn memory_line(g: &Gpu) -> Option<(String, &'static str)> {
    let which = if is_shared(g) { "shared" } else { "VRAM" };
    match g.main_memory() {
        (Some(u), Some(t)) if t > 0 => Some((used_of(u, t), which)),
        (None, Some(t)) if t > 0 => Some((size(t), which)),
        (Some(u), _) => Some((format!("{} in use", size(u)), which)),
        _ => None,
    }
}

/// The GPU's main memory is the shared system memory (integrated GPUs, or no dedicated memory reported).
pub fn is_shared(g: &Gpu) -> bool {
    g.kind == GpuKind::Integrated || g.dedicated_total.is_none_or(|t| t == 0)
}

/// Main memory in use as a fraction 0..=1, when known.
pub fn memory_frac(g: &Gpu) -> Option<f32> {
    match g.main_memory() {
        (Some(u), Some(t)) if t > 0 => Some((u as f64 / t as f64).clamp(0.0, 1.0) as f32),
        _ => None,
    }
}

/// "58 °C".
pub fn temp(c: f32) -> String {
    if c.is_finite() { format!("{c:.0} \u{b0}C") } else { "\u{2014}".into() }
}

/// "37%"; a dash when not measured yet.
pub fn pct(v: f32) -> String {
    if v.is_finite() { format!("{:.0}%", v.clamp(0.0, 100.0)) } else { "\u{2014}".into() }
}

/// "2.61 GHz", "11.2 GHz", "405 MHz".
pub fn clock(mhz: u32) -> String {
    if mhz >= 1000 {
        let g = mhz as f32 / 1000.0;
        if g < 10.0 { format!("{g:.2} GHz") } else { format!("{g:.1} GHz") }
    } else {
        format!("{mhz} MHz")
    }
}

/// "PCIe 4.0 ×16".
pub fn pcie(link: (u8, u8)) -> String {
    match link {
        (0, l) => format!("PCIe \u{d7}{l}"),
        (g, 0) => format!("PCIe {g}.0"),
        (g, l) => format!("PCIe {g}.0 \u{d7}{l}"),
    }
}

/// The PCIe link now, and its maximum when the card is running below it (GPUs drop the link speed when idle).
pub fn pcie_line(now: Option<(u8, u8)>, max: Option<(u8, u8)>) -> Option<String> {
    match (now, max) {
        (Some(n), Some(m)) if n != m => Some(format!("{} \u{b7} max {}", pcie(n), pcie(m).trim_start_matches("PCIe "))),
        (Some(n), _) => Some(pcie(n)),
        (None, Some(m)) => Some(format!("{} max", pcie(m))),
        _ => None,
    }
}

/// "October 21, 2026" from "2026-10-21"; anything else as given.
pub fn date(iso: &str) -> String {
    const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
    let parts: Vec<&str> = iso.trim().split('-').collect();
    if let [y, m, d] = parts[..] {
        if let (Ok(y), Ok(m), Ok(d)) = (y.parse::<u32>(), m.parse::<usize>(), d.parse::<u32>()) {
            if (1..=12).contains(&m) && (1..=31).contains(&d) {
                return format!("{} {d}, {y}", MONTHS[m - 1]);
            }
        }
    }
    iso.trim().to_owned()
}

/// How hot a temperature feels for a GPU, with its color.
pub fn temp_word(c: f32) -> &'static str {
    match c {
        c if !c.is_finite() => "",
        c if c < 50.0 => "Cool",
        c if c < 76.0 => "Normal",
        c if c < 86.0 => "Warm",
        _ => "Hot",
    }
}

/// Temperature ramp: teal when cool, green in the normal range, then yellow, orange and red as it heats up.
pub fn temp_color(c: f32) -> Rgb {
    const STOPS: [(f32, Rgb); 5] = [(35.0, (90, 200, 250)), (55.0, (48, 209, 88)), (72.0, (255, 204, 0)), (82.0, (255, 159, 10)), (92.0, (255, 69, 58))];
    let c = if c.is_finite() { c } else { STOPS[0].0 };
    if c <= STOPS[0].0 {
        return STOPS[0].1;
    }
    for w in STOPS.windows(2) {
        let ((a, ca), (b, cb)) = (w[0], w[1]);
        if c <= b {
            return glass::lerp_rgb(ca, cb, (c - a) / (b - a));
        }
    }
    STOPS[STOPS.len() - 1].1
}

/// Accent color of an engine type, shared by the Overview's engine graphs and the Processes page.
pub fn engine_color(name: &str) -> Rgb {
    let n = name.to_ascii_lowercase();
    if n.starts_with("3d") || n == "graphics" {
        ACCENT
    } else if n.contains("copy") {
        glass::TEAL
    } else if n.contains("decode") {
        glass::PURPLE
    } else if n.contains("encode") {
        glass::ORANGE
    } else if n.contains("compute") || n.contains("cuda") {
        glass::BLUE
    } else if n.contains("video") {
        (94, 92, 230)
    } else {
        glass::GREEN
    }
}

/// The busiest engine right now (name, util), ignoring engines that haven't been measured.
pub fn busiest(g: &Gpu) -> Option<(&str, f32)> {
    g.engines.iter().filter(|e| e.util.is_finite()).max_by(|a, b| a.util.total_cmp(&b.util)).map(|e| (e.name.as_str(), e.util))
}

/// The first of `variants` (longest wording first) that fits in `w`; the last one, elided, when none does.
pub fn fit<S: AsRef<str>>(p: &Painter, variants: &[S], w: f32, font: FontId, color: Color32) -> Arc<Galley> {
    for v in variants {
        let g = p.layout_no_wrap(v.as_ref().to_owned(), font.clone(), color);
        if g.size().x <= w {
            return g;
        }
    }
    glass::elided(p, variants.last().map_or("", |s| s.as_ref()), w, font, color)
}

/// Shortens `head` (with "…") so that `head + tail` fits in `max_w`; the tail always stays whole.
pub fn elide_head(p: &Painter, head: &str, tail: &str, max_w: f32, font: &FontId) -> String {
    let w = |s: &str| p.layout_no_wrap(s.to_owned(), font.clone(), Color32::WHITE).size().x;
    let full = format!("{head}{tail}");
    if w(&full) <= max_w {
        return full;
    }
    let chars: Vec<char> = head.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let s: String = chars[..mid].iter().collect();
        if w(&format!("{}\u{2026}{tail}", s.trim_end())) <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let s: String = chars[..lo].iter().collect();
    if lo == 0 { tail.trim_start_matches(" \u{b7} ").to_owned() } else { format!("{}\u{2026}{tail}", s.trim_end()) }
}

// ------------------------------------------------------------------ graphs

/// A sparkline for histories with gaps (NaN = no sample yet, or the sensor didn't answer): each run of samples is
/// drawn on its own and the newest run gets the glowing head. Values map to 0..=`max`.
pub fn spark(p: &Painter, rect: Rect, vals: &[f32], max: f32, color: Rgb) {
    let max = max.max(1e-6);
    spark_with(p, rect, vals, &|v| v / max, Tint::Flat(color));
}

/// Like [`spark`], but each point takes the color of its value (`color` maps a value to a color), between `lo`
/// and `hi`. For temperatures.
pub fn spark_heat(p: &Painter, rect: Rect, vals: &[f32], lo: f32, hi: f32, color: fn(f32) -> Rgb) {
    let span = (hi - lo).max(1e-6);
    spark_with(p, rect, vals, &|v| (v - lo) / span, Tint::ByValue { color, lo, span, bottom: rect.bottom(), h: rect.height() });
}

#[derive(Clone, Copy)]
enum Tint {
    Flat(Rgb),
    /// Color by value; the stroke recovers the value from a point's height (bottom/h describe the graph).
    ByValue { color: fn(f32) -> Rgb, lo: f32, span: f32, bottom: f32, h: f32 },
}

impl Tint {
    fn of(&self, v: f32) -> Rgb {
        match *self {
            Tint::Flat(c) => c,
            Tint::ByValue { color, .. } => color(v),
        }
    }

    /// A stroke whose color follows the value at each point.
    fn stroke(&self, width: f32, alpha: u8, lighten: f32) -> PathStroke {
        match *self {
            Tint::Flat(c) => PathStroke::new(width, rgba(glass::lerp_rgb(c, (255, 255, 255), lighten), alpha)),
            Tint::ByValue { color, lo, span, bottom, h } => PathStroke::new_uv(width, move |_bb: Rect, p: Pos2| {
                let v = lo + (bottom - p.y) / h.max(1e-6) * span;
                rgba(glass::lerp_rgb(color(v), (255, 255, 255), lighten), alpha)
            }),
        }
    }
}

/// Index ranges of the runs of finite values in `vals`.
pub fn runs(vals: &[f32]) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < vals.len() {
        if !vals[i].is_finite() {
            i += 1;
            continue;
        }
        let s = i;
        while i < vals.len() && vals[i].is_finite() {
            i += 1;
        }
        out.push(s..i);
    }
    out
}

fn spark_with(p: &Painter, rect: Rect, vals: &[f32], frac: &dyn Fn(f32) -> f32, tint: Tint) {
    let n = vals.len();
    if n == 0 || !rect.is_positive() {
        return;
    }
    let cap = HIST.max(n);
    let dx = rect.width() / (cap - 1) as f32;
    let x_of = |i: usize| rect.right() - (n - 1 - i) as f32 * dx;
    let y_of = |v: f32| rect.bottom() - frac(v).clamp(0.0, 1.0) * rect.height();
    let k = glass::glow_k();
    for r in runs(vals) {
        let newest = r.end == n;
        let pts: Vec<Pos2> = r.clone().map(|i| pos2(x_of(i), y_of(vals[i]))).collect();
        if pts.len() == 1 {
            let c = tint.of(vals[r.start]);
            p.circle_filled(pts[0], 1.8, rgba(glass::lerp_rgb(c, (255, 255, 255), 0.35), 255));
        } else {
            // Luminous fill under the line.
            let mut mesh = Mesh::default();
            for (q, &v) in pts.iter().zip(&vals[r.clone()]) {
                let lift = (rect.bottom() - q.y) / rect.height();
                let c = tint.of(v);
                mesh.colored_vertex(*q, glass::boost(rgba(c, (60.0 + 90.0 * lift) as u8), 0.55 + 0.45 * k));
                mesh.colored_vertex(pos2(q.x, rect.bottom()), rgba(c, 0));
            }
            for i in 0..(pts.len() as u32 - 1) {
                let (a, b, c, d) = (2 * i, 2 * i + 1, 2 * i + 2, 2 * i + 3);
                mesh.add_triangle(a, b, c);
                mesh.add_triangle(b, d, c);
            }
            p.add(Shape::mesh(mesh));
            // Bloom under the crisp line.
            if k > 0.01 {
                for (w, a) in [(10.0, 22.0), (5.0, 52.0)] {
                    let a = (a * k).min(255.0) as u8;
                    p.add(Shape::Path(PathShape { points: pts.clone(), closed: false, fill: Color32::TRANSPARENT, stroke: tint.stroke(w, a, 0.0) }));
                }
            }
            p.add(Shape::Path(PathShape { points: pts.clone(), closed: false, fill: Color32::TRANSPARENT, stroke: tint.stroke(1.8, 255, 0.35) }));
        }
        if newest {
            let last = *pts.last().expect("a run has a point");
            let c = tint.of(vals[n - 1]);
            glass::glow(p, Rect::from_center_size(last, vec2(12.0, 12.0)), 6.0, rgba(c, 150), 14.0);
            p.circle_filled(last, 2.8, glass::lerp_color(rgba(c, 255), Color32::WHITE, 0.55));
        }
    }
}

/// A recessed glass well behind a graph, with faint guide lines at 25 / 50 / 75 %.
pub fn graph_well(p: &Painter, r: Rect, radius: f32) {
    glass::gradient_rrect(p, r, radius, Color32::from_black_alpha(40), Color32::from_black_alpha(16));
    glass::gradient_rrect(p, r, radius, glass::white(6), glass::white(2));
    for k in [0.25f32, 0.5, 0.75] {
        let y = r.bottom() - r.height() * k;
        p.line_segment([pos2(r.left() + 6.0, y), pos2(r.right() - 6.0, y)], Stroke::new(1.0, glass::white(9)));
    }
    glass::rim(p, r, radius, 0.55);
}

// ------------------------------------------------------------------ test scenarios

/// GLASSBOX_GPU_SCENARIO (testing only, with GLASSBOX_GPU_DEMO=1): reshapes the demo data into the edge cases the
/// real backend can produce. one | three | long | error | reading | nogpu | nan | idle | measuring | noprocs.
pub fn scenario(v: GpuView) -> GpuView {
    static S: OnceLock<Option<String>> = OnceLock::new();
    match S.get_or_init(|| std::env::var("GLASSBOX_GPU_SCENARIO").ok().map(|s| s.trim().to_ascii_lowercase())) {
        Some(s) => reshape(v, s),
        None => v,
    }
}

/// GLASSBOX_GPU_PIDS=1 (testing only): gives the demo's made-up processes the PIDs of real running ones (from
/// `pids`, called only when the hook is on), so names, icons and "Show in Processes" can be tried with demo data.
pub fn adopt_pids(mut v: GpuView, pids: impl FnOnce() -> Vec<u32>) -> GpuView {
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("GLASSBOX_GPU_PIDS").is_some()) || v.procs.is_empty() {
        return v;
    }
    let real = pids();
    let mut seen: Vec<u32> = Vec::new();
    let procs = v
        .procs
        .iter()
        .map(|p| {
            let i = seen.iter().position(|x| *x == p.pid).unwrap_or_else(|| {
                seen.push(p.pid);
                seen.len() - 1
            });
            let mut q = p.clone();
            q.pid = real.get(i).copied().unwrap_or(p.pid);
            q
        })
        .collect();
    v.procs = Arc::new(procs);
    v
}

fn reshape(mut v: GpuView, s: &str) -> GpuView {
    use crate::gpu::{GpuProc, Vendor};
    use std::sync::Arc;
    let mut gpus: Vec<Gpu> = v.gpus.as_ref().clone();
    let mut procs: Vec<GpuProc> = v.procs.as_ref().clone();
    match s {
        "error" => {
            return GpuView {
                error: Some("Windows didn\u{2019}t list any graphics adapters (D3DKMTEnumAdapters2 failed).".into()),
                updated: v.updated,
                ..Default::default()
            };
        }
        "reading" => return GpuView::default(),
        "noprocs" => {
            v.procs = Arc::new(Vec::new());
            v.procs_ready = false;
            v.procs_error = Some("Windows isn\u{2019}t reporting GPU use per app: its GPU performance counters can\u{2019}t be read.".into());
            return v;
        }
        "nogpu" => return GpuView { updated: v.updated, ..Default::default() },
        "one" => {
            gpus.truncate(1);
            procs.retain(|p| p.gpu == gpus[0].key);
        }
        "long" | "three" => {
            if let Some(g) = gpus.first_mut() {
                if s == "long" {
                    g.name = "NVIDIA GeForce RTX 4080 SUPER Founders Edition Laptop GPU with Max-Q Technologies".into();
                }
            }
            if s == "three" && !gpus.is_empty() {
                let mut amd = gpus[0].clone();
                amd.key = 0xA3D0;
                amd.name = "AMD Radeon RX 7900 XTX".into();
                amd.vendor = Vendor::Amd;
                amd.vendor_driver = Some("Adrenalin 24.12.1".into());
                amd.dedicated_total = Some(24 << 30);
                amd.dedicated_used = Some(9 << 30);
                amd.sensors.power_w = None;
                amd.sensors.power_limit_w = None;
                amd.sensors.power_pct = Some(41.0);
                amd.sensors.fan_pct = None;
                amd.sensors.fan_rpm = Some(1380);
                amd.sensors.throttle.clear();
                amd.sensors_from = Some("Windows");
                amd.power_hist = amd.power_hist.iter().map(|w| w / 4.0).collect();
                gpus.insert(1, amd);
                // A process that uses two GPUs appears once per GPU.
                if let Some(first) = procs.first().cloned() {
                    procs.push(GpuProc { gpu: 0xA3D0, util: 8.0, engine: "Compute".into(), dedicated: 1300 << 20, ..first });
                }
            }
        }
        "nan" => {
            if let Some(g) = gpus.first_mut() {
                g.util = f32::NAN;
                for (i, x) in g.util_hist.iter_mut().enumerate() {
                    if i < 70 || i == 80 {
                        *x = f32::NAN;
                    }
                }
                for e in &mut g.engines {
                    e.hist.iter_mut().take(70).for_each(|x| *x = f32::NAN);
                }
                g.dedicated_used = None;
                g.sensors.temp_c = None;
                g.temp_hist = vec![f32::NAN; HIST];
                g.sensors.power_w = None;
                g.sensors.power_limit_w = None;
                g.sensors.power_pct = Some(23.0);
                // Without watts the history is in percent of max power.
                g.power_hist.iter_mut().for_each(|x| *x /= 3.2);
                g.sensors.fan_pct = None;
                g.sensors.pcie = None;
                g.sensors.throttle.clear();
                g.driver_date = None;
                g.vendor_driver = None;
            }
            v.procs_ready = false;
        }
        "idle" => procs.clear(),
        "measuring" => {
            procs.clear();
            v.procs_ready = false;
        }
        _ => {}
    }
    v.gpus = Arc::new(gpus);
    v.procs = Arc::new(procs);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1 << 20;
    const GB: u64 = 1 << 30;

    #[test]
    fn memory_wording() {
        assert_eq!(size(16 * GB), "16 GB");
        assert_eq!(size(128 * MB), "128 MB");
        assert_eq!(size(GB * 159 / 10), "15.9 GB");
        assert_eq!(used_of(5 * GB + 400 * MB, 16 * GB), "5.4 of 16 GB");
        assert_eq!(used_of(16 * GB, 16 * GB), "16 of 16 GB");
        assert_eq!(used_of(420 * MB, 16 * GB), "0.4 of 16 GB");
        assert_eq!(used_of(60 * MB, 16 * GB), "60 MB of 16 GB");
        assert_eq!(used_of(0, 128 * MB), "0 of 128 MB");
        assert_eq!(used_of(100 * MB, 128 * MB), "100 of 128 MB");
        assert_eq!(used_of(900 * MB, 24 * GB), "0.9 of 24 GB");
    }

    #[test]
    fn memory_line_picks_the_memory_that_matters() {
        let v = GpuView::demo(0.0);
        let (big, small) = (&v.gpus[0], &v.gpus[1]);
        assert_eq!(memory_line(big), Some(("5.4 of 16 GB".to_owned(), "VRAM")));
        assert_eq!(memory_line(small), Some(("0.4 of 16 GB".to_owned(), "shared")));
        let mut g = big.clone();
        g.dedicated_used = None;
        assert_eq!(memory_line(&g), Some(("16 GB".to_owned(), "VRAM")));
        g.dedicated_total = None;
        g.shared_used = None;
        g.shared_total = None;
        assert_eq!(memory_line(&g), None);
        assert!(memory_frac(big).is_some_and(|f| (f - 0.3375).abs() < 0.01));
    }

    #[test]
    fn sensor_wording() {
        assert_eq!(temp(57.6), "58 \u{b0}C");
        assert_eq!(temp(f32::NAN), "\u{2014}");
        assert_eq!(pct(37.4), "37%");
        assert_eq!(pct(140.0), "100%");
        assert_eq!(pct(f32::NAN), "\u{2014}");
        assert_eq!(clock(2610), "2.61 GHz");
        assert_eq!(clock(11201), "11.2 GHz");
        assert_eq!(clock(405), "405 MHz");
        assert_eq!(pcie((4, 16)), "PCIe 4.0 \u{d7}16");
        assert_eq!(pcie_line(Some((4, 16)), Some((4, 16))).as_deref(), Some("PCIe 4.0 \u{d7}16"));
        assert_eq!(pcie_line(Some((1, 16)), Some((4, 16))).as_deref(), Some("PCIe 1.0 \u{d7}16 \u{b7} max 4.0 \u{d7}16"));
        assert_eq!(pcie_line(None, None), None);
        assert_eq!(date("2026-10-21"), "October 21, 2026");
        assert_eq!(date("10/21/2026"), "10/21/2026");
        assert_eq!(date("2026-13-01"), "2026-13-01");
        assert_eq!(temp_word(45.0), "Cool");
        assert_eq!(temp_word(70.0), "Normal");
        assert_eq!(temp_word(90.0), "Hot");
    }

    #[test]
    fn temperature_ramp_is_continuous() {
        assert_eq!(temp_color(-10.0), (90, 200, 250));
        assert_eq!(temp_color(f32::NAN), (90, 200, 250));
        assert_eq!(temp_color(120.0), glass::RED);
        let mut prev = temp_color(30.0);
        for t in 31..100 {
            let c = temp_color(t as f32);
            let d = |a: u8, b: u8| (a as i32 - b as i32).abs();
            assert!(d(c.0, prev.0) <= 30 && d(c.1, prev.1) <= 30 && d(c.2, prev.2) <= 40, "jump at {t} °C");
            prev = c;
        }
    }

    #[test]
    fn runs_skip_missing_samples() {
        let n = f32::NAN;
        assert_eq!(runs(&[]), Vec::<std::ops::Range<usize>>::new());
        assert_eq!(runs(&[n, n]), Vec::<std::ops::Range<usize>>::new());
        assert_eq!(runs(&[1.0, 2.0]), vec![0..2]);
        assert_eq!(runs(&[n, 1.0, 2.0, n, 3.0, f32::INFINITY, 4.0]), vec![1..3, 4..5, 6..7]);
    }

    #[test]
    fn scenarios_keep_the_model_consistent() {
        let three = reshape(GpuView::demo(1.0), "three");
        assert_eq!(three.gpus.len(), 3);
        assert!(three.procs.iter().all(|p| three.gpu(p.gpu).is_some()));
        let pid = three.procs[0].pid;
        assert_eq!(three.procs.iter().filter(|p| p.pid == pid).count(), 2, "one process on two GPUs");
        let one = reshape(GpuView::demo(1.0), "one");
        assert_eq!(one.gpus.len(), 1);
        assert!(one.procs.iter().all(|p| p.gpu == one.gpus[0].key));
        let err = reshape(GpuView::demo(1.0), "error");
        assert!(err.gpus.is_empty() && err.error.is_some());
        let nan = reshape(GpuView::demo(1.0), "nan");
        assert!(nan.gpus[0].util.is_nan() && !nan.procs_ready);
    }
}
