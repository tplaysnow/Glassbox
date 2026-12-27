//! GPU ▸ Overview: one GPU at a glance.
//! Hero (identity and a live utilization graph) → stat cards (memory, temperature, power, clocks, or what an
//! integrated GPU has instead) → a small live graph per engine and the details list.

use std::fmt::Write as _;

use egui::{pos2, vec2, Align2, Color32, CursorIcon, Id, Painter, Pos2, Rect, ScrollArea, Sense, Stroke, Ui, UiBuilder};

use super::{busiest, clock, date, engine_color, glyphs, memory_frac, memory_line, pcie_line, pct, size, spark, spark_heat, temp, temp_color, temp_word, used_of, Cx, ACCENT};
use crate::fmt;
use crate::glass::{self, rgba, text2, text3, white, Rgb, Tone, TEXT};
use crate::gpu::{Gpu, GpuKind, GpuView};
use crate::netui::widgets;

const HERO_H: f32 = 152.0;
const CARD_H: f32 = 124.0;
const GAP: f32 = 12.0;
const PAD: f32 = 18.0;
const KV: f32 = 24.0;
const HEAD: f32 = 50.0;
const FOOT: f32 = 12.0;
const TILE_H: f32 = 66.0;
/// Tallest an engine tile grows when the panel has room to fill.
const TILE_FILL_MAX: f32 = 150.0;
const TILE_MIN_W: f32 = 150.0;
const TILE_GAP: f32 = 10.0;
/// Accents of the stat cards.
const MEMORY: Rgb = glass::PURPLE;
const POWER: Rgb = (255, 214, 10);
const CLOCKS: Rgb = glass::TEAL;
const OTHER_MEMORY: Rgb = (94, 92, 230);
const NEUTRAL: Rgb = (150, 150, 172);

#[derive(Default)]
pub struct OverviewUi {
    /// `Gpu::key` of the GPU shown; None = the first one.
    sel: Option<u64>,
    /// GLASSBOX_GPUSEL=<index> (testing): read once, applied as soon as GPUs are listed.
    env: Option<Option<usize>>,
}

impl OverviewUi {
    /// The GPU to show: the one picked, else the first (also when the picked one went away).
    fn selected<'v>(&mut self, view: &'v GpuView) -> Option<&'v Gpu> {
        let env = *self.env.get_or_insert_with(|| std::env::var("GLASSBOX_GPUSEL").ok().and_then(|v| v.trim().parse().ok()));
        if let (Some(i), false) = (env, view.gpus.is_empty()) {
            self.sel = view.gpus.get(i).map(|g| g.key);
            self.env = Some(None);
        }
        self.sel.and_then(|k| view.gpu(k)).or_else(|| view.primary())
    }
}

// ------------------------------------------------------------------ toolbar

/// Right side of the toolbar row: GPU chips (two or more GPUs), where the sensors come from, and Copy details.
pub fn toolbar(ui: &mut Ui, rect: Rect, st: &mut OverviewUi, cx: &mut Cx) {
    let view = cx.view;
    let Some(g) = st.selected(view) else {
        return;
    };
    let p = ui.painter().clone();
    let (y, h) = (rect.top() + 2.0, rect.height() - 4.0);
    let bw = 122.0;
    if rect.width() < bw + 8.0 {
        return;
    }
    let br = Rect::from_min_size(pos2(rect.right() - bw, y), vec2(bw, h));
    if glass::pill_button(ui, Id::new("gpu-ov-copy"), br, "Copy details", Tone::Glass, false).clicked() {
        ui.ctx().copy_text(summary(g));
        cx.toast("GPU details copied", false);
    }
    let mut left = rect.left();
    if view.gpus.len() >= 2 {
        let area = Rect::from_min_max(pos2(rect.left(), y), pos2(br.left() - 14.0, y + h));
        let (picked, end) = chips(ui, area, view, g.key);
        if let Some(k) = picked {
            st.sel = Some(k);
        }
        left = end + 14.0;
    }
    let label = match g.sensors_from {
        Some(src) => format!("Sensors from {src}"),
        None => "No sensor readings".to_owned(),
    };
    let room = br.left() - 14.0 - left;
    let lg = p.layout_no_wrap(label, glass::font(12.5), text2());
    if lg.size().x <= room {
        p.galley(pos2(br.left() - 14.0 - lg.size().x, rect.center().y - lg.size().y / 2.0), lg, text2());
    }
}

/// One chip per GPU (short name and a live utilization bar), as many as fit. Returns (clicked GPU, right edge).
fn chips(ui: &mut Ui, area: Rect, view: &GpuView, sel: u64) -> (Option<u64>, f32) {
    let p = ui.painter().clone();
    let gap = 6.0;
    let font = glass::font_sb(12.5);
    let names: Vec<String> = view.gpus.iter().map(|g| g.short_name()).collect();
    let natural: Vec<f32> = names.iter().map(|s| p.layout_no_wrap(s.clone(), font.clone(), TEXT).size().x).collect();
    let n = names.len() as f32;
    let total = |cap: f32, extra: f32| natural.iter().map(|w| w.min(cap) + extra).sum::<f32>() + gap * (n - 1.0);
    // Shrink the names first, then drop the bars, so every GPU keeps a chip.
    let (mut cap, mut extra) = (150.0f32, 24.0 + 8.0 + 34.0);
    while cap > 56.0 && total(cap, extra) > area.width() {
        cap -= 4.0;
    }
    if total(cap, extra) > area.width() {
        extra = 24.0;
        cap = 150.0;
        while cap > 36.0 && total(cap, extra) > area.width() {
            cap -= 4.0;
        }
    }
    let bars = extra > 24.0;
    let mut x = area.left();
    let mut picked = None;
    for (i, g) in view.gpus.iter().enumerate() {
        let w = natural[i].min(cap) + extra;
        if x + w > area.right() + 0.5 {
            break;
        }
        let r = Rect::from_min_size(pos2(x, area.top()), vec2(w, area.height()));
        x += w + gap;
        let id = Id::new(("gpu-chip", g.key));
        let resp = ui.interact(r, id, Sense::click());
        let selected = g.key == sel;
        let hot: f32 = if resp.is_pointer_button_down_on() { 1.0 } else if resp.hovered() { 0.6 } else { 0.0 };
        let (swell, _) = glass::spring(ui.ctx(), id.with("swell"), if selected { 1.0 } else { 0.0 });
        let s = swell.clamp(0.0, 1.0);
        if s > 0.01 {
            glass::glow(&p, r, r.height() / 2.0, rgba(glass::BLUE, (70.0 * s) as u8), 16.0);
        }
        glass::capsule(&p, r, hot.max(0.25 * s), (s > 0.01).then_some((glass::BLUE, 0.34 * s)));
        let g_name = glass::elided(&p, &names[i], cap, font.clone(), TEXT);
        let tx = r.left() + 12.0;
        let tw = g_name.size().x;
        p.galley(pos2(tx, r.center().y - g_name.size().y / 2.0), g_name, if selected || resp.hovered() { TEXT } else { white(220) });
        if bars {
            let track = Rect::from_min_max(pos2(tx + tw + 8.0, r.center().y - 2.5), pos2(r.right() - 12.0, r.center().y + 2.5));
            p.rect_filled(track, 2.5, white(26));
            if g.util.is_finite() {
                let f = Rect::from_min_size(track.min, vec2((track.width() * g.util.clamp(0.0, 100.0) / 100.0).max(3.0), track.height()));
                glass::glow(&p, f, 2.5, rgba(ACCENT, 110), 6.0);
                p.rect_filled(f, 2.5, rgba(glass::lerp_rgb(ACCENT, (255, 255, 255), 0.2), 255));
            }
        }
        if resp.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        let mut tip = format!("{}\n{} busy", g.name, pct(g.util));
        if let Some((m, which)) = memory_line(g) {
            let _ = write!(tip, " \u{b7} {m} {which}");
        }
        if resp.on_hover_text(tip).clicked() {
            picked = Some(g.key);
        }
    }
    (picked, x - gap)
}

// ------------------------------------------------------------------ body

pub fn body(ui: &mut Ui, rect: Rect, st: &mut OverviewUi, cx: &mut Cx) {
    let view = cx.view;
    let Some(g) = st.selected(view) else {
        empty(ui, rect, view);
        return;
    };
    let w = rect.width();
    let stats = stat_list(g);
    let one_row = w >= 940.0 || stats.len() <= 2;
    let card_cols = if one_row { stats.len() } else { 2 };
    let card_rows = stats.len().div_ceil(card_cols);
    let cards_h = card_rows as f32 * CARD_H + (card_rows - 1) as f32 * GAP;
    let top_h = HERO_H + GAP + cards_h + GAP;
    let stacked = w < 860.0;
    let lw = if stacked { w } else { ((w - GAP) * 0.46).round() };
    let rw = if stacked { w } else { w - GAP - lw };
    let tiles = tile_grid(lw - 2.0 * PAD, g.engines.len());
    let eng_h = HEAD + tiles.1 as f32 * TILE_H + (tiles.1.max(1) - 1) as f32 * TILE_GAP + FOOT;
    let (drv, hw) = detail_rows(g);
    let two_col = rw - 2.0 * PAD >= 520.0;
    let det_h = HEAD + if two_col { 22.0 + drv.len().max(hw.len()) as f32 * KV } else { 44.0 + 13.0 + (drv.len() + hw.len()) as f32 * KV } + FOOT;
    let plan = Plan { card_cols, cards_h, stacked, lw, two_col, eng_h, det_h, tiles };
    let lower = rect.height() - top_h;
    if !stacked && lower >= eng_h.max(det_h) {
        page(ui, rect, g, cx, &plan, (&drv, &hw), &stats, lower);
    } else {
        // Too short or too narrow: the whole page scrolls and the panels take their natural height, so no row
        // hides in a panel's own scroll area (whose scrollbar only shows on hover); the window edge cutting
        // through a panel shows there is more.
        let lower = if stacked { eng_h + GAP + det_h } else { eng_h.max(det_h) };
        ui.scope_builder(UiBuilder::new().max_rect(rect), |ui| {
            ScrollArea::vertical().id_salt("gpu-ov-page").auto_shrink([false, false]).show(ui, |ui| {
                let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), top_h + lower), Sense::hover());
                page(ui, r, g, cx, &plan, (&drv, &hw), &stats, lower);
            });
        });
    }
}

struct Plan {
    card_cols: usize,
    cards_h: f32,
    stacked: bool,
    lw: f32,
    two_col: bool,
    eng_h: f32,
    det_h: f32,
    /// Engine tiles: (columns, rows).
    tiles: (usize, usize),
}

#[allow(clippy::too_many_arguments)]
fn page(ui: &mut Ui, r: Rect, g: &Gpu, cx: &mut Cx, plan: &Plan, det: (&[Kv], &[Kv]), stats: &[Stat], lower: f32) {
    let hero_r = Rect::from_min_size(r.min, vec2(r.width(), HERO_H));
    hero(ui, hero_r, g);
    let cards_r = Rect::from_min_size(pos2(r.left(), hero_r.bottom() + GAP), vec2(r.width(), plan.cards_h));
    stat_cards(ui, cards_r, g, stats, plan.card_cols);
    let top = cards_r.bottom() + GAP;
    let (eng_r, det_r) = if plan.stacked {
        let e = Rect::from_min_size(pos2(r.left(), top), vec2(r.width(), plan.eng_h));
        (e, Rect::from_min_size(pos2(r.left(), e.bottom() + GAP), vec2(r.width(), plan.det_h)))
    } else {
        (
            Rect::from_min_size(pos2(r.left(), top), vec2(plan.lw, lower)),
            Rect::from_min_max(pos2(r.left() + plan.lw + GAP, top), pos2(r.right(), top + lower)),
        )
    };
    engines_panel(ui, eng_r, g, plan.tiles);
    details_panel(ui, det_r, cx, det, plan.two_col);
}

// ------------------------------------------------------------------ states

fn empty(ui: &mut Ui, rect: Rect, view: &GpuView) {
    let p = ui.painter().clone();
    let r = Rect::from_min_size(rect.min, vec2(rect.width(), HERO_H));
    let (title, detail, tint) = match (&view.error, view.updated) {
        (Some(e), _) => ("Couldn\u{2019}t read your GPUs", e.as_str(), glass::ORANGE),
        (None, None) => ("Reading GPU\u{2026}", "Looking for graphics adapters, their engines, memory and sensors.", glass::BLUE),
        (None, Some(_)) => ("No GPU found", "Windows didn\u{2019}t report a graphics adapter Glassbox can measure.", glass::ORANGE),
    };
    glass::card_lit(&p, r, widgets::RADIUS, tint, 0.12, pos2(r.left() + 78.0, r.center().y));
    let orb_d = (r.height() - 44.0).min(108.0);
    let orb_c = pos2(r.left() + 24.0 + orb_d / 2.0, r.center().y);
    orb(&p, orb_c, orb_d, GpuKind::Discrete, None);
    let x0 = orb_c.x + orb_d / 2.0 + 24.0;
    let tw = r.right() - PAD - x0;
    widgets::status_dot(&p, pos2(x0 + 4.0, r.top() + 30.0), tint, view.error.is_some());
    let status = if view.updated.is_none() && view.error.is_none() { "Starting" } else { "Not available" };
    p.text(pos2(x0 + 14.0, r.top() + 30.0), Align2::LEFT_CENTER, status, glass::font_sb(12.5), text2());
    let g = glass::elided(&p, title, tw, glass::font_sb(26.0), TEXT);
    p.galley(pos2(x0 - 1.0, r.top() + 42.0), g, TEXT);
    let g = glass::wrapped(&p, detail, tw, glass::font(13.0), text2(), 2);
    p.galley(pos2(x0, r.top() + 80.0), g, text2());
    // Placeholder cards while loading, so the page doesn't jump when the data arrives.
    if view.updated.is_none() && view.error.is_none() {
        let n = if rect.width() >= 940.0 { 4 } else { 2 };
        let cw = (rect.width() - GAP * (n - 1) as f32) / n as f32;
        for i in 0..n {
            let c = Rect::from_min_size(pos2(rect.left() + i as f32 * (cw + GAP), r.bottom() + GAP), vec2(cw, CARD_H));
            glass::card(&p, c, widgets::RADIUS);
            let x = c.left() + 18.0;
            for (dy, ww, hh) in [(16.0f32, 0.3f32, 10.0f32), (38.0, 0.36, 22.0), (76.0, 0.42, 10.0)] {
                p.rect_filled(Rect::from_min_size(pos2(x, c.top() + dy), vec2((c.width() - 36.0) * ww, hh)), hh / 2.0, white(10));
            }
        }
    }
}

// ------------------------------------------------------------------ hero

/// The glass orb at the heart of the hero, lit from inside by the GPU's load (None = not measured).
fn orb(p: &Painter, c: Pos2, d: f32, kind: GpuKind, util: Option<f32>) {
    let r = Rect::from_center_size(c, vec2(d, d));
    let load = util.map_or(0.0, |u| (u / 100.0).clamp(0.0, 1.0));
    let lit = util.is_some();
    let col = if lit { ACCENT } else { NEUTRAL };
    if lit {
        glass::glow(p, r.shrink(d * 0.08), d / 2.0, rgba(col, (50.0 + 60.0 * load) as u8), 38.0);
    }
    glass::material(
        p,
        r,
        d / 2.0,
        &glass::Mat {
            fill: (30, 8),
            tint: Some((col, if lit { 0.18 + 0.14 * load } else { 0.06 })),
            edge_tint: Some((col, if lit { 0.5 } else { 0.15 })),
            band: d * 0.14,
            band_strength: 1.5,
            rim: 1.35,
            shadow: Some((26, 10, 64)),
            spot: 26,
            spill: Some((c + vec2(0.0, d * 0.22), rgba(col, if lit { (60.0 + 80.0 * load) as u8 } else { 22 }), d * 0.75)),
        },
    );
    glass::blob(p, c + vec2(-d * 0.13, -d * 0.2), d * 0.2, white(if lit { 30 } else { 14 }));
    glyphs::gpu(p, c, d * 0.5, kind, if lit { white(245) } else { text2() });
}

/// "In use · 3D" / "Idle" / "Measuring…", with its dot color and whether the dot is lit.
fn activity(g: &Gpu) -> (String, Rgb, bool) {
    if !g.util.is_finite() {
        return ("Measuring\u{2026}".into(), NEUTRAL, false);
    }
    match busiest(g) {
        Some((name, u)) if g.util >= 2.0 && u >= 1.0 => (format!("In use \u{b7} {name}"), ACCENT, true),
        _ if g.util >= 2.0 => ("In use".into(), ACCENT, true),
        _ => ("Idle".into(), glass::GREEN, true),
    }
}

fn hero(ui: &mut Ui, r: Rect, g: &Gpu) {
    let p = ui.painter().clone();
    let util = g.util.is_finite().then_some(g.util.clamp(0.0, 100.0));
    let orb_d = (r.height() - 44.0).min(108.0);
    let orb_c = pos2(r.left() + 24.0 + orb_d / 2.0, r.center().y);
    glass::card_lit(&p, r, widgets::RADIUS, ACCENT, 0.25 + 0.5 * util.unwrap_or(0.0) / 100.0, orb_c);
    orb(&p, orb_c, orb_d, g.kind, util);
    let x0 = orb_c.x + orb_d / 2.0 + 24.0;

    // Live utilization on the right, when the name column keeps at least 260 px: the full block (numbers beside
    // a big graph), or a compact one (numbers over a small graph) in narrow windows.
    let full_w = (r.width() * 0.44).clamp(250.0, 620.0);
    let compact_w = (r.width() * 0.27).clamp(170.0, 220.0);
    let fits = |w: f32| r.right() - PAD - w - 44.0 - x0 >= 260.0;
    let graph = if fits(full_w) { Some((full_w, false)) } else if fits(compact_w) { Some((compact_w, true)) } else { None };
    let gl = r.right() - PAD - graph.map_or(0.0, |g| g.0);
    let tw = if graph.is_some() { gl - 44.0 - x0 } else { r.right() - PAD - x0 };

    let (status, scol, lit) = activity(g);
    let sy = r.top() + 30.0;
    widgets::status_dot(&p, pos2(x0 + 4.0, sy), scol, lit);
    let sc = if lit { glass::lerp_color(rgba(scol, 255), Color32::WHITE, 0.35) } else { text2() };
    let st = glass::elided(&p, &status, tw - 14.0, glass::font_sb(12.5), sc);
    p.galley(pos2(x0 + 14.0, sy - st.size().y / 2.0), st, sc);
    // The name shrinks a little before it is shortened, keeping its line's center.
    let full = p.layout_no_wrap(g.name.clone(), glass::font_sb(26.0), TEXT);
    let mid = r.top() + 42.0 + full.size().y / 2.0;
    let ng = if full.size().x <= tw {
        full
    } else {
        [24.0, 22.0]
            .into_iter()
            .map(|pt| p.layout_no_wrap(g.name.clone(), glass::font_sb(pt), TEXT))
            .find(|ng| ng.size().x <= tw)
            .unwrap_or_else(|| glass::elided(&p, &g.name, tw, glass::font_sb(22.0), TEXT))
    };
    let name_r = Rect::from_min_size(pos2(x0 - 1.0, mid - ng.size().y / 2.0), ng.size());
    if ng.text() != g.name {
        // Shortened: the full name on hover.
        ui.interact(name_r, Id::new("gpu-hero-name"), Sense::hover()).on_hover_text(&g.name);
    }
    p.galley(name_r.min, ng, TEXT);

    let mut parts: Vec<String> = vec![g.vendor.label().to_owned()];
    match (super::is_shared(g), g.main_memory().1) {
        (false, Some(t)) => parts.push(format!("{} VRAM", size(t))),
        (true, Some(t)) if t > 0 => parts.push(format!("up to {} shared", size(t))),
        _ => {}
    }
    if let Some(l) = pcie_line(g.sensors.pcie, g.sensors.pcie_max) {
        parts.push(l);
    }
    let line = glass::elided(&p, &parts.join("  \u{b7}  "), tw, glass::font(13.0), text2());
    p.galley(pos2(x0, r.top() + 80.0), line, text2());

    let mut chips: Vec<(String, Rgb, bool)> = vec![(g.kind.label().to_owned(), if g.kind == GpuKind::Integrated { glass::TEAL } else { ACCENT }, true)];
    if let Some(d) = g.vendor_driver.as_ref().or(g.driver_version.as_ref()) {
        chips.push((format!("Driver {d}"), NEUTRAL, false));
    }
    if let Some(w) = &g.wddm {
        chips.push((w.clone(), NEUTRAL, false));
    }
    let mut cx = x0;
    for (label, tint, glow) in chips {
        let cw = p.layout_no_wrap(label.clone(), glass::font_sb(11.0), TEXT).size().x + 16.0;
        if cx + cw > x0 + tw {
            break;
        }
        let cr = widgets::chip(&p, pos2(cx, r.top() + 117.0), &label, tint, glow);
        cx = cr.right() + 6.0;
    }

    if let Some((_, compact)) = graph {
        p.line_segment([pos2(gl - 22.0, r.top() + 26.0), pos2(gl - 22.0, r.bottom() - 26.0)], Stroke::new(1.0, white(16)));
        let gr = Rect::from_min_max(pos2(gl, r.top() + 18.0), pos2(r.right() - PAD, r.bottom() - 18.0));
        if compact {
            util_compact(&p, gr, g);
        } else {
            util_graph(&p, gr, g);
        }
    }
}

/// The narrow hero's utilization: caps and peak on one line, the value, and a small graph under them.
fn util_compact(p: &Painter, r: Rect, g: &Gpu) {
    let lr = glass::caps(p, pos2(r.left(), r.top() + 4.0), "Utilization", text2());
    let (n, u) = if g.util.is_finite() { (format!("{:.0}", g.util.clamp(0.0, 100.0)), "%") } else { ("\u{2014}".to_owned(), "") };
    glass::big_value(p, pos2(r.left() - 1.0, r.top() + 20.0), &n, u, 24.0);
    let peak = g.util_hist.iter().copied().filter(|v| v.is_finite()).fold(f32::NAN, f32::max);
    if peak.is_finite() {
        p.text(pos2(r.right(), lr.center().y), Align2::RIGHT_CENTER, format!("Peak {}", pct(peak)), glass::font(11.5), text3());
    }
    let well = Rect::from_min_max(pos2(r.left(), r.top() + 56.0), r.max);
    super::graph_well(p, well, 10.0);
    spark(p, well.shrink2(vec2(6.0, 6.0)), &g.util_hist, 100.0, ACCENT);
}

/// The hero's right side: utilization now (with its peak over the graph) and a big live graph.
fn util_graph(p: &Painter, r: Rect, g: &Gpu) {
    let vals_w = 112.0;
    glass::caps(p, pos2(r.left(), r.top() + 4.0), "Utilization", text2());
    let (n, u) = if g.util.is_finite() { (format!("{:.0}", g.util.clamp(0.0, 100.0)), "%") } else { ("\u{2014}".to_owned(), "") };
    glass::big_value(p, pos2(r.left() - 1.0, r.top() + 22.0), &n, u, 30.0);
    let peak = g.util_hist.iter().copied().filter(|v| v.is_finite()).fold(f32::NAN, f32::max);
    if peak.is_finite() {
        p.text(pos2(r.left(), r.top() + 68.0), Align2::LEFT_TOP, format!("Peak {}", pct(peak)), glass::font(12.5), text2());
    }
    let busy = busiest(g).filter(|(_, u)| *u >= 1.0).map(|(name, _)| format!("Busiest: {name}"));
    if let Some(b) = busy {
        let gb = glass::elided(p, &b, vals_w, glass::font(11.5), text3());
        p.galley(pos2(r.left(), r.top() + 86.0), gb, text3());
    }
    let well = Rect::from_min_max(pos2(r.left() + vals_w + 12.0, r.top()), r.max);
    if well.width() < 60.0 {
        return;
    }
    super::graph_well(p, well, 12.0);
    let inner = well.shrink2(vec2(8.0, 8.0));
    spark(p, inner, &g.util_hist, 100.0, ACCENT);
    p.text(pos2(well.right() - 8.0, well.top() + 6.0), Align2::RIGHT_TOP, "100%", glass::font(10.0), text3());
}

// ------------------------------------------------------------------ stat cards

/// The stat cards a GPU gets, in order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stat {
    Memory,
    Temp,
    Power,
    Clocks,
    /// The memory that isn't the main one: shared memory of a discrete GPU, or an integrated GPU's reserved memory.
    OtherMemory,
    /// Video decode / encode engines.
    Video,
    /// The driver reports no temperature, power or clocks.
    NoSensors,
}

fn has_temp(g: &Gpu) -> bool {
    g.sensors.temp_c.is_some() || g.temp_hist.iter().any(|v| v.is_finite())
}

fn has_power(g: &Gpu) -> bool {
    g.sensors.power_w.is_some() || g.sensors.power_pct.is_some()
}

fn other_memory(g: &Gpu) -> Option<(Option<u64>, u64, &'static str)> {
    if super::is_shared(g) {
        g.dedicated_total.filter(|t| *t > 0).map(|t| (g.dedicated_used, t, "Dedicated memory"))
    } else {
        g.shared_total.filter(|t| *t > 0).map(|t| (g.shared_used, t, "Shared memory"))
    }
}

fn video_engine(g: &Gpu) -> Option<&crate::gpu::Engine> {
    g.engines.iter().find(|e| e.name.to_ascii_lowercase().contains("decode")).or_else(|| g.engines.iter().find(|e| e.name.to_ascii_lowercase().contains("video")))
}

/// Memory first, then each sensor that is reported. A GPU without sensors (most integrated ones) gets its other
/// memory, its video engine and a calm "not reported" card instead, so the row still reads as complete.
fn stat_list(g: &Gpu) -> Vec<Stat> {
    let mut v = vec![Stat::Memory];
    let sensors = [(has_temp(g), Stat::Temp), (has_power(g), Stat::Power), (g.sensors.core_mhz.is_some(), Stat::Clocks)];
    let any = sensors.iter().any(|s| s.0);
    v.extend(sensors.iter().filter(|s| s.0).map(|s| s.1));
    let room = if any { 4 } else { 3 };
    if v.len() < room && other_memory(g).is_some() {
        v.push(Stat::OtherMemory);
    }
    if v.len() < room && video_engine(g).is_some() {
        v.push(Stat::Video);
    }
    if !any {
        v.push(Stat::NoSensors);
    }
    v
}

/// Text column of a stat card, laid out like the Processes tab's cards. `sub` and `sub2` are wordings, longest
/// first: the longest that fits is shown.
#[allow(clippy::too_many_arguments)]
fn text_block<S: AsRef<str>>(p: &Painter, r: Rect, label: &str, value: (&str, &str), sub: &[S], sub2: &[S], accent: Rgb, w: f32) {
    let x = r.left() + 18.0;
    let lr = glass::caps(p, pos2(x + 13.0, r.top() + 16.0), label, text2());
    let dot = pos2(x + 4.0, lr.center().y);
    glass::glow(p, Rect::from_center_size(dot, vec2(8.0, 8.0)), 4.0, rgba(accent, 170), 10.0);
    p.circle_filled(dot, 3.5, glass::lerp_color(rgba(accent, 255), Color32::WHITE, 0.25));
    glass::big_value(p, pos2(x - 1.0, r.top() + 34.0), value.0, value.1, 27.0);
    p.galley(pos2(x, r.top() + 74.0), super::fit(p, sub, w, glass::font(12.5), text2()), text2());
    if !sub2.is_empty() {
        p.galley(pos2(x, r.top() + 92.0), super::fit(p, sub2, w, glass::font(11.5), text3()), text3());
    }
}

fn stat_cards(ui: &mut Ui, r: Rect, g: &Gpu, stats: &[Stat], cols: usize) {
    let p = ui.painter().clone();
    let cw = (r.width() - GAP * (cols - 1) as f32) / cols as f32;
    for (i, s) in stats.iter().enumerate() {
        let c = Rect::from_min_size(pos2(r.left() + (i % cols) as f32 * (cw + GAP), r.top() + (i / cols) as f32 * (CARD_H + GAP)), vec2(cw, CARD_H));
        // Text on the left, chart on the right.
        let cut = c.left() + (c.width() * 0.5).max(150.0);
        let t = Rect::from_min_max(c.min, pos2(cut, c.max.y));
        let chart = Rect::from_min_max(pos2(cut + 4.0, c.top() + 18.0), pos2(c.right() - 16.0, c.bottom() - 16.0));
        let tw = t.width() - 30.0;
        let src = pos2(chart.center().x, chart.bottom() - 6.0);
        match s {
            Stat::Memory => {
                let frac = memory_frac(g);
                glass::card_lit(&p, c, widgets::RADIUS, MEMORY, frac.unwrap_or(0.0), src);
                let (used, total) = g.main_memory();
                let (n, u) = used.map_or(("\u{2014}".to_owned(), ""), fmt::bytes_parts);
                let sub = match (total, frac) {
                    (Some(t), Some(f)) => format!("of {} \u{b7} {:.0}%", size(t), f * 100.0),
                    (Some(t), None) => format!("{} total", size(t)),
                    _ => "Not reported".to_owned(),
                };
                let sub2: &[&str] = if super::is_shared(g) { &["Shared with the CPU", "Shared"] } else { &["Dedicated video memory", "Video memory", "VRAM"] };
                text_block(&p, t, "Memory", (&n, u), &[sub.as_str()], sub2, MEMORY, tw);
                memory_chart(&p, chart, &g.mem_hist, frac, MEMORY);
            }
            Stat::Temp => {
                let now = g.sensors.temp_c.or_else(|| g.temp_hist.iter().rev().copied().find(|v| v.is_finite()));
                let col = now.map_or(NEUTRAL, temp_color);
                glass::card_lit(&p, c, widgets::RADIUS, col, now.map_or(0.0, |t| ((t - 30.0) / 60.0).clamp(0.0, 1.0)), src);
                let (n, u) = now.map_or(("\u{2014}".to_owned(), ""), |t| (format!("{t:.0}"), "\u{b0}C"));
                let sub = now.map_or("Not reported".to_owned(), |t| temp_word(t).to_owned());
                let fan = match (g.sensors.fan_pct, g.sensors.fan_rpm) {
                    (Some(f), Some(rpm)) => vec![format!("Fan {f:.0}% \u{b7} {rpm} RPM"), format!("Fan {f:.0}%")],
                    (Some(f), None) => vec![format!("Fan {f:.0}%")],
                    (None, Some(rpm)) => vec![format!("Fan {rpm} RPM")],
                    (None, None) => vec![],
                };
                text_block(&p, t, "Temperature", (&n, u), &[sub], &fan, col, tw);
                spark_heat(&p, chart, &g.temp_hist, 20.0, 100.0, temp_color);
            }
            Stat::Power => {
                let s = &g.sensors;
                let (n, u, frac) = match (s.power_w, s.power_pct) {
                    (Some(w), _) => (format!("{w:.0}"), "W", s.power_limit_w.filter(|l| *l > 0.0).map(|l| w / l)),
                    (None, Some(pc)) => (format!("{pc:.0}"), "%", Some(pc / 100.0)),
                    _ => ("\u{2014}".to_owned(), "", None),
                };
                glass::card_lit(&p, c, widgets::RADIUS, POWER, frac.unwrap_or(0.3).clamp(0.0, 1.0), src);
                let sub = match (s.power_w, s.power_limit_w, s.power_pct) {
                    (Some(w), Some(l), _) if l > 0.0 => vec![format!("of {l:.0} W limit \u{b7} {:.0}%", w / l * 100.0), format!("of {l:.0} W limit"), format!("of {l:.0} W")],
                    (Some(_), _, _) => vec!["Board power".to_owned()],
                    (None, _, Some(_)) => vec!["of maximum power".to_owned(), "of maximum".to_owned()],
                    _ => vec!["Not reported".to_owned()],
                };
                text_block(&p, t, "Power", (&n, u), &sub, &throttle_line(g), POWER, tw);
                let max = match (s.power_w, s.power_limit_w) {
                    (Some(_), Some(l)) if l > 0.0 => l,
                    (Some(_), _) => g.power_hist.iter().copied().filter(|v| v.is_finite()).fold(10.0, f32::max) * 1.15,
                    _ => 100.0,
                };
                spark(&p, chart, &g.power_hist, max, POWER);
            }
            Stat::Clocks => {
                let s = &g.sensors;
                let core = s.core_mhz.unwrap_or(0);
                let frac = s.core_max_mhz.filter(|m| *m > 0).map(|m| core as f32 / m as f32);
                glass::card_lit(&p, c, widgets::RADIUS, CLOCKS, frac.unwrap_or(0.3).clamp(0.0, 1.0), src);
                let cs = clock(core);
                let (n, u) = cs.split_once(' ').unwrap_or((&cs, ""));
                let sub = s.core_max_mhz.map_or(vec!["Core clock".to_owned()], |m| vec![format!("of {} max", clock(m)), format!("of {}", clock(m))]);
                let sub2: Vec<String> = s.mem_mhz.map(|m| vec![format!("Memory {}", clock(m)), format!("Mem {}", clock(m))]).unwrap_or_default();
                text_block(&p, t, "Clocks", (n, u), &sub, &sub2, CLOCKS, tw);
                clock_bars(&p, chart, g);
            }
            Stat::OtherMemory => {
                let (used, total, label) = other_memory(g).unwrap_or((None, 0, "Memory"));
                let frac = used.map(|u| (u as f64 / total.max(1) as f64).clamp(0.0, 1.0) as f32);
                glass::card_lit(&p, c, widgets::RADIUS, OTHER_MEMORY, frac.unwrap_or(0.0), src);
                let (n, u) = used.map_or(("\u{2014}".to_owned(), ""), fmt::bytes_parts);
                let sub = format!("of {}", size(total));
                let sub2: &[&str] = if label == "Shared memory" { &["System memory it borrows", "Borrowed RAM"] } else { &["Reserved for graphics", "Reserved"] };
                text_block(&p, t, label, (&n, u), &[sub.as_str()], sub2, OTHER_MEMORY, tw);
                // No history for this memory: just the bar, on the same line as the Memory card's.
                memory_chart(&p, chart, &[], frac, OTHER_MEMORY);
            }
            Stat::Video => {
                let e = video_engine(g);
                let col = e.map_or(glass::PURPLE, |e| engine_color(&e.name));
                let now = e.map_or(f32::NAN, |e| e.util);
                glass::card_lit(&p, c, widgets::RADIUS, col, if now.is_finite() { (now / 100.0).clamp(0.0, 1.0) } else { 0.0 }, src);
                let (n, u) = if now.is_finite() { (format!("{:.0}", now.clamp(0.0, 100.0)), "%") } else { ("\u{2014}".to_owned(), "") };
                let enc = g.engines.iter().find(|e| e.name.to_ascii_lowercase().contains("encode"));
                let sub = match enc {
                    Some(en) => vec![format!("Decode {} \u{b7} Encode {}", pct(now), pct(en.util)), format!("Decode {}", pct(now))],
                    None => vec!["Video decode".to_owned()],
                };
                text_block(&p, t, "Video", (&n, u), &sub, &["Playback and streaming".to_owned(), "Video engine".to_owned()], col, tw);
                if let Some(e) = e {
                    spark(&p, chart, &e.hist, 100.0, col);
                }
            }
            Stat::NoSensors => {
                glass::card(&p, c, widgets::RADIUS);
                let x = c.left() + 18.0;
                let lr = glass::caps(&p, pos2(x + 13.0, c.top() + 16.0), "Sensors", text2());
                widgets::status_dot(&p, pos2(x + 4.0, lr.center().y), NEUTRAL, false);
                p.text(pos2(x - 1.0, c.top() + 38.0), Align2::LEFT_TOP, "Not reported", glass::font_sb(19.0), text2());
                let msg = "This GPU\u{2019}s driver doesn\u{2019}t share temperature, power or clock speeds with Windows.";
                let gw = (c.width() - 36.0 - if c.width() > 300.0 { 70.0 } else { 0.0 }).max(80.0);
                let g = glass::wrapped(&p, msg, gw, glass::font(12.0), text3(), 3);
                p.galley(pos2(x, c.top() + 70.0), g, text3());
                if c.width() > 300.0 {
                    crate::storui::glyphs::thermometer(&p, pos2(c.right() - 44.0, c.center().y), 34.0, white(40));
                }
            }
        }
    }
}

/// "Held back by power limit" (throttle reasons), or the performance state; longest wording first.
fn throttle_line(g: &Gpu) -> Vec<String> {
    let reasons: Vec<&str> = g.sensors.throttle.iter().map(|s| s.as_str()).filter(|s| !s.eq_ignore_ascii_case("idle") && !s.is_empty()).collect();
    if !reasons.is_empty() {
        return vec![format!("Held back by {}", reasons.join(", ").to_lowercase()), "Clocks held back".to_owned()];
    }
    match g.sensors.pstate {
        Some(0) => vec!["P0 \u{b7} full performance".to_owned(), "P0 \u{b7} full speed".to_owned()],
        Some(ps) => vec![format!("Power state P{ps}")],
        None => vec![],
    }
}

/// Memory in use over time, with a liquid bar of the share in use now along the bottom.
fn memory_chart(p: &Painter, r: Rect, hist: &[f32], frac: Option<f32>, col: Rgb) {
    let bar_h = 8.0;
    let spark_r = Rect::from_min_max(r.min, pos2(r.right(), r.bottom() - bar_h - 10.0));
    spark(p, spark_r, hist, 100.0, col);
    let bar = Rect::from_min_max(pos2(r.left(), r.bottom() - bar_h), r.max);
    widgets::progress(p, bar, frac.unwrap_or(0.0), col);
}

/// Core and memory clock as two liquid bars against their maximum.
fn clock_bars(p: &Painter, r: Rect, g: &Gpu) {
    let s = &g.sensors;
    let rows: [(&[&str], _, _); 2] = [(&["Core"], s.core_mhz, s.core_max_mhz), (&["Memory", "Mem"], s.mem_mhz, s.mem_max_mhz)];
    let shown: Vec<_> = rows.iter().filter(|r| r.1.is_some()).collect();
    let step = r.height() / shown.len().max(1) as f32;
    for (k, (labels, now, max)) in shown.into_iter().enumerate() {
        let y = r.top() + step * (k as f32 + 0.5);
        // The value stays whole on the right; the label takes what is left, shortened or left out when the
        // card is narrow (the text column already says which clock is which).
        let mut room = r.width();
        if let Some(n) = now {
            let vg = glass::elided(p, &clock(*n), r.width(), glass::font_sb(11.5), text2());
            room -= vg.size().x + 8.0;
            p.galley(pos2(r.right() - vg.size().x, y - 9.0 - vg.size().y), vg, text2());
        }
        if let Some(l) = labels.iter().map(|l| p.layout_no_wrap((*l).to_owned(), glass::font(11.5), text3())).find(|l| l.size().x <= room) {
            p.galley(pos2(r.left(), y - 9.0 - l.size().y), l, text3());
        }
        let bar = Rect::from_min_max(pos2(r.left(), y - 5.0), pos2(r.right(), y + 3.0));
        let frac = match (now, max) {
            (Some(n), Some(m)) if *m > 0 => *n as f32 / *m as f32,
            _ => 0.0,
        };
        widgets::progress(p, bar, frac, CLOCKS);
    }
}

// ------------------------------------------------------------------ engines

/// Columns and rows of the engine tiles for a content width.
fn tile_grid(w: f32, n: usize) -> (usize, usize) {
    if n == 0 {
        return (1, 1);
    }
    let cols = (((w + TILE_GAP) / (TILE_MIN_W + TILE_GAP)).floor() as usize).clamp(1, n.min(4));
    // Even out the rows: 5 engines in 3 columns read better as 3 + 2 than as 4 + 1.
    let rows = n.div_ceil(cols);
    (n.div_ceil(rows), rows)
}

/// Engine tiles filling a `w` x `h` panel: (columns, rows, tile height). Of the layouts that keep tiles at least
/// TILE_MIN_W wide and TILE_H tall, the one that fills the most height wins, then the one whose tiles are closest
/// to a 2.5 : 1 graph shape. None when none fits (the panel then scrolls at the natural size).
fn tile_fill(w: f32, h: f32, n: usize) -> Option<(usize, usize, f32)> {
    let mut best: Option<((f32, f32), (usize, usize, f32))> = None;
    for cols in 1..=n.min(4) {
        let rows = n.div_ceil(cols);
        let tw = (w - TILE_GAP * (cols - 1) as f32) / cols as f32;
        let th = ((h - TILE_GAP * (rows - 1) as f32) / rows as f32).min(TILE_FILL_MAX);
        if (cols > 1 && tw < TILE_MIN_W) || th < TILE_H {
            continue;
        }
        // Filled height in 2% steps, so near-equal fills fall through to the shape.
        let fill = ((rows as f32 * th + (rows - 1) as f32 * TILE_GAP) / h * 50.0).round();
        let shape = -(tw / th / 2.5).ln().abs();
        if best.is_none_or(|(b, _)| (fill, shape) > b) {
            best = Some(((fill, shape), (cols, rows, th)));
        }
    }
    best.map(|b| b.1)
}

/// Tile `i` of `n` in a `cols`-column grid of `cw` x `th` tiles; the last row's tiles share its full width.
fn tile_rect(content: Rect, i: usize, n: usize, cols: usize, th: f32) -> Rect {
    let (row, col) = (i / cols, i % cols);
    let in_row = if (row + 1) * cols > n { n - row * cols } else { cols };
    let tw = (content.width() - TILE_GAP * (in_row - 1) as f32) / in_row as f32;
    Rect::from_min_size(pos2(content.left() + col as f32 * (tw + TILE_GAP), content.top() + row as f32 * (th + TILE_GAP)), vec2(tw, th))
}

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

fn engines_panel(ui: &mut Ui, r: Rect, g: &Gpu, (cols, rows): (usize, usize)) {
    let p = ui.painter().clone();
    let sub = match busiest(g) {
        Some((name, u)) if u >= 1.0 => format!("Busiest: {name} {}", pct(u)),
        Some(_) => "All idle".to_owned(),
        None => String::new(),
    };
    let content = panel_frame(&p, r, "Engines", &sub);
    if g.engines.is_empty() {
        widgets::empty_state(&p, content, "No engine data", Some("Windows didn\u{2019}t report this GPU\u{2019}s engines."));
        return;
    }
    let n = g.engines.len();
    let natural = rows as f32 * TILE_H + (rows - 1) as f32 * TILE_GAP;
    // With spare height the tiles regroup and grow to fill the panel rather than leaving it half empty.
    let (cols, rows, tile_h) = if content.height() > natural { tile_fill(content.width(), content.height(), n).unwrap_or((cols, rows, TILE_H)) } else { (cols, rows, TILE_H) };
    let h = rows as f32 * tile_h + (rows - 1) as f32 * TILE_GAP;
    scrolled(ui, content, "gpu-ov-engines", h, |ui, cr| {
        let p = ui.painter();
        for (i, e) in g.engines.iter().enumerate() {
            let t = tile_rect(cr, i, n, cols, tile_h);
            let tw = t.width();
            let col = engine_color(&e.name);
            super::graph_well(p, t, 12.0);
            let ng = glass::elided(p, &e.name, tw - 64.0, glass::font_sb(12.5), TEXT);
            p.galley(pos2(t.left() + 11.0, t.top() + 8.0), ng, TEXT);
            let vc = if e.util.is_finite() && e.util >= 1.0 { glass::lerp_color(rgba(col, 255), Color32::WHITE, 0.4) } else { text2() };
            p.text(pos2(t.right() - 11.0, t.top() + 8.0), Align2::RIGHT_TOP, pct(e.util), glass::font_sb(12.5), vc);
            let sr = Rect::from_min_max(pos2(t.left() + 8.0, t.top() + 30.0), pos2(t.right() - 8.0, t.bottom() - 6.0));
            spark(p, sr, &e.hist, 100.0, col);
        }
    });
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

// ------------------------------------------------------------------ details

/// A key/value row; `copy` makes a click copy the value.
struct Kv {
    key: &'static str,
    val: String,
    copy: bool,
}

fn kv(key: &'static str, val: impl Into<String>) -> Kv {
    Kv { key, val: val.into(), copy: false }
}

/// ("Driver", "Hardware") rows. Values the driver doesn't report are left out, never guessed.
fn detail_rows(g: &Gpu) -> (Vec<Kv>, Vec<Kv>) {
    let s = &g.sensors;
    let mut drv = Vec::new();
    if let Some(v) = &g.driver_version {
        drv.push(Kv { key: "Driver version", val: v.clone(), copy: true });
    }
    if let Some(v) = &g.vendor_driver {
        drv.push(kv("Vendor driver", format!("{} {v}", g.vendor.label())));
    }
    if let Some(d) = &g.driver_date {
        drv.push(kv("Driver date", date(d)));
    }
    if let Some(w) = &g.wddm {
        drv.push(kv("Driver model", w.clone()));
    }
    if let Some(l) = &g.location {
        drv.push(Kv { key: "Location", val: l.clone(), copy: true });
    }
    drv.push(kv("Sensors", g.sensors_from.unwrap_or("None reported")));

    let mut hw = Vec::new();
    let mem = |u: Option<u64>, t: Option<u64>| match (u, t) {
        (Some(u), Some(t)) if t > 0 => Some(used_of(u, t)),
        (None, Some(t)) if t > 0 => Some(size(t)),
        _ => None,
    };
    if let Some(m) = mem(g.dedicated_used, g.dedicated_total) {
        hw.push(kv("Dedicated memory", m));
    }
    if let Some(m) = mem(g.shared_used, g.shared_total) {
        hw.push(kv("Shared memory", m));
    }
    let clocks = |now: Option<u32>, max: Option<u32>| match (now, max) {
        (Some(n), Some(m)) => Some(format!("{} \u{b7} max {}", clock(n), clock(m))),
        (Some(n), None) => Some(clock(n)),
        (None, Some(m)) => Some(format!("max {}", clock(m))),
        _ => None,
    };
    if let Some(c) = clocks(s.core_mhz, s.core_max_mhz) {
        hw.push(kv("Core clock", c));
    }
    if let Some(c) = clocks(s.mem_mhz, s.mem_max_mhz) {
        hw.push(kv("Memory clock", c));
    }
    if let Some(ps) = s.pstate {
        hw.push(kv("Performance state", if ps == 0 { "P0 (fastest)".to_owned() } else { format!("P{ps}") }));
    }
    if let Some(l) = pcie_line(s.pcie, s.pcie_max) {
        hw.push(kv("PCIe link", l));
    }
    match (s.fan_pct, s.fan_rpm) {
        (Some(f), Some(r)) => hw.push(kv("Fan", format!("{f:.0}% \u{b7} {r} RPM"))),
        (Some(f), None) => hw.push(kv("Fan", format!("{f:.0}%"))),
        (None, Some(r)) => hw.push(kv("Fan", format!("{r} RPM"))),
        _ => {}
    }
    match (s.power_w, s.power_pct) {
        (Some(w), _) => hw.push(kv("Power draw", format!("{w:.0} W"))),
        (None, Some(pc)) => hw.push(kv("Power", format!("{pc:.0}% of maximum"))),
        _ => {}
    }
    if let Some(l) = s.power_limit_w {
        hw.push(kv("Power limit", format!("{l:.0} W")));
    }
    if !s.throttle.is_empty() {
        hw.push(kv("Clocks held back by", s.throttle.join(", ")));
    }
    (drv, hw)
}

fn details_panel(ui: &mut Ui, r: Rect, cx: &mut Cx, (drv, hw): (&[Kv], &[Kv]), two_col: bool) {
    let p = ui.painter().clone();
    let sub = if drv.iter().chain(hw).any(|k| k.copy) { "Click a value to copy" } else { "" };
    let content = panel_frame(&p, r, "Details", sub);
    let h = if two_col { 22.0 + drv.len().max(hw.len()) as f32 * KV } else { 44.0 + 13.0 + (drv.len() + hw.len()) as f32 * KV };
    let mut copied = None;
    scrolled(ui, content, "gpu-ov-details", h, |ui, cr| {
        if two_col {
            let cw = (cr.width() - 40.0) / 2.0;
            let left = Rect::from_min_size(cr.min, vec2(cw, cr.height()));
            let right = Rect::from_min_size(pos2(cr.left() + cw + 40.0, cr.top()), vec2(cw, cr.height()));
            copied = kv_column(ui, left, "Driver", drv).or(copied.take());
            copied = kv_column(ui, right, "Hardware", hw).or(copied.take());
            let x = cr.left() + cw + 20.0;
            let bottom = cr.top() + 22.0 + drv.len().max(hw.len()) as f32 * KV - 4.0;
            ui.painter().line_segment([pos2(x, cr.top() + 4.0), pos2(x, bottom)], Stroke::new(1.0, white(14)));
        } else {
            let a_h = 22.0 + drv.len() as f32 * KV;
            copied = kv_column(ui, Rect::from_min_size(cr.min, vec2(cr.width(), a_h)), "Driver", drv);
            let y = cr.top() + a_h + 6.5;
            ui.painter().line_segment([pos2(cr.left(), y), pos2(cr.right(), y)], Stroke::new(1.0, white(18)));
            let rest = Rect::from_min_max(pos2(cr.left(), cr.top() + a_h + 13.0), cr.max);
            copied = kv_column(ui, rest, "Hardware", hw).or(copied.take());
        }
    });
    if let Some((t, msg)) = copied {
        ui.ctx().copy_text(t);
        cx.toast(msg, false);
    }
}

/// A column of key/value rows under a section label; returns (text, toast) when a copyable value was clicked.
fn kv_column(ui: &mut Ui, r: Rect, section: &str, rows: &[Kv]) -> Option<(String, String)> {
    let mut out = None;
    ui.scope_builder(UiBuilder::new().max_rect(r), |ui| {
        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
        widgets::section(ui, r.width(), section);
        ui.add_space(2.0);
        if rows.is_empty() {
            let (rr, _) = ui.allocate_exact_size(vec2(r.width(), KV), Sense::hover());
            ui.painter().text(pos2(rr.left(), rr.center().y), Align2::LEFT_CENTER, "Not reported", glass::font(12.5), text3());
        }
        for row in rows {
            if widgets::kv(ui, r.width(), row.key, &row.val, row.copy).1 {
                out = Some((row.val.clone(), format!("{} copied", row.key)));
            }
        }
    });
    out
}

/// Plain-text summary for "Copy details" (support tickets, forum posts). Only what the driver reports.
fn summary(g: &Gpu) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "GPU: {}", g.name);
    let _ = writeln!(s, "Type: {} ({})", g.kind.label(), g.vendor.label());
    let (drv, hw) = detail_rows(g);
    for row in drv.iter().chain(&hw) {
        let _ = writeln!(s, "{}: {}", row.key, plain(&row.val));
    }
    let _ = writeln!(s, "Utilization: {}", pct(g.util));
    if let Some(t) = g.sensors.temp_c {
        let _ = writeln!(s, "Temperature: {}", plain(&temp(t)));
    }
    if !g.engines.is_empty() {
        let e: Vec<String> = g.engines.iter().map(|e| format!("{} {}", e.name, pct(e.util))).collect();
        let _ = writeln!(s, "Engines: {}", e.join(", "));
    }
    s
}

/// Display text as plain ASCII-friendly text for the clipboard.
fn plain(v: &str) -> String {
    v.replace('\u{b7}', "-").replace('\u{d7}', "x").replace('\u{2014}', "-")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu::HIST;

    #[test]
    fn stat_cards_adapt_to_what_is_reported() {
        let v = GpuView::demo(2.0);
        let (big, small) = (&v.gpus[0], &v.gpus[1]);
        assert_eq!(stat_list(big), vec![Stat::Memory, Stat::Temp, Stat::Power, Stat::Clocks]);
        // An integrated GPU without sensors still gets a full row, ending with the explanation.
        assert_eq!(stat_list(small), vec![Stat::Memory, Stat::OtherMemory, Stat::Video, Stat::NoSensors]);
        // Only a temperature: the row is filled with the other memory and video.
        let mut g = big.clone();
        g.sensors = Default::default();
        g.sensors.temp_c = Some(50.0);
        g.power_hist = vec![f32::NAN; HIST];
        assert_eq!(stat_list(&g), vec![Stat::Memory, Stat::Temp, Stat::OtherMemory, Stat::Video]);
        // Nothing but memory.
        g.sensors.temp_c = None;
        g.temp_hist = vec![f32::NAN; HIST];
        g.engines.clear();
        g.shared_total = None;
        assert_eq!(stat_list(&g), vec![Stat::Memory, Stat::NoSensors]);
    }

    #[test]
    fn engine_tiles_balance_their_rows() {
        assert_eq!(tile_grid(500.0, 5), (3, 2));
        assert_eq!(tile_grid(700.0, 5), (3, 2), "4 + 1 reads worse than 3 + 2");
        assert_eq!(tile_grid(160.0, 5), (1, 5));
        assert_eq!(tile_grid(900.0, 3), (3, 1));
        assert_eq!(tile_grid(900.0, 0), (1, 1));
        assert_eq!(tile_grid(330.0, 4), (2, 2));
    }

    #[test]
    fn engine_tiles_fill_spare_height() {
        // Five engines in a tall half-width panel: two wide columns (the last tile spans the row).
        let (cols, rows, th) = tile_fill(496.0, 300.0, 5).unwrap();
        assert_eq!((cols, rows), (2, 3));
        assert!((rows as f32 * th + 2.0 * TILE_GAP - 300.0).abs() < 1.0);
        // Three engines fill the height in two rows instead of one short row.
        assert_eq!(tile_fill(496.0, 300.0, 3).map(|t| (t.0, t.1)), Some((2, 2)));
        // A short, wide panel keeps one row; tiles never pass the height cap.
        assert_eq!(tile_fill(900.0, 140.0, 3), Some((3, 1, 140.0)));
        assert_eq!(tile_fill(900.0, 400.0, 1), Some((1, 1, TILE_FILL_MAX)));
        // Nothing fits: too short for even one row.
        assert_eq!(tile_fill(496.0, 40.0, 5), None);
        // The last row's tiles share its width.
        let c = Rect::from_min_size(pos2(0.0, 0.0), vec2(500.0, 300.0));
        assert_eq!(tile_rect(c, 4, 5, 2, 90.0).width(), 500.0);
        assert_eq!(tile_rect(c, 3, 5, 2, 90.0).width(), 245.0);
        assert_eq!(tile_rect(c, 3, 5, 2, 90.0).left(), 255.0);
    }

    #[test]
    fn details_leave_out_what_is_unknown() {
        let v = GpuView::demo(0.0);
        let (drv, hw) = detail_rows(&v.gpus[1]);
        let keys: Vec<&str> = drv.iter().chain(&hw).map(|k| k.key).collect();
        assert!(keys.contains(&"Driver version") && keys.contains(&"Shared memory"));
        for k in ["Core clock", "Fan", "Power draw", "Power limit", "PCIe link", "Vendor driver", "Temperature"] {
            assert!(!keys.contains(&k), "{k} isn't reported for the integrated demo GPU");
        }
        assert_eq!(drv.iter().find(|k| k.key == "Sensors").map(|k| k.val.as_str()), Some("None reported"));
        let text = summary(&v.gpus[0]);
        assert!(text.starts_with("GPU: NVIDIA GeForce RTX 4080\n"), "{text}");
        assert!(text.contains("PCIe link: PCIe 4.0 x16\n"), "{text}");
        assert!(text.contains("Driver date: October 21, 2026\n"), "{text}");
        assert!(text.contains("Temperature: "), "{text}");
        assert!(!text.contains('\u{b7}'), "{text}");
    }

    #[test]
    fn activity_words() {
        let v = GpuView::demo(0.0);
        let mut g = v.gpus[0].clone();
        g.util = f32::NAN;
        assert_eq!(activity(&g).0, "Measuring\u{2026}");
        g.util = 0.5;
        g.engines.iter_mut().for_each(|e| e.util = 0.2);
        assert_eq!(activity(&g).0, "Idle");
        g.util = 40.0;
        g.engines[0].util = 40.0;
        assert_eq!(activity(&g).0, "In use \u{b7} 3D");
    }
}
