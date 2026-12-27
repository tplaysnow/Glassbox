//! Storage ▸ Overview: the whole storage picture and per-drive tools.
//!
//! Hero card (total capacity, a liquid-glass capacity bar with one segment per drive, live activity),
//! a responsive grid of drive cards with liquid gauges, and a sliding detail panel with a ring gauge,
//! properties and drive actions. Also hosts small painting helpers shared with the Disks page.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{
    pos2, vec2, Align2, Color32, Context, CursorIcon, Event, FontId, Galley, Id, Key, LayerId, Margin, Mesh, Order, Painter,
    PointerButton, Pos2, Rect, Response, RichText, ScrollArea, Sense, Shape, Stroke, TextEdit, Ui, UiBuilder,
};

use super::{disks, glyphs, Cx};
use crate::fmt;
use crate::glass::{self, rgba, text2, text3, white, Rgb, Tone, TEXT};
use crate::netui::widgets;
use crate::storage::model::{Bus, Disk, DriveKind, Drives, Media, PartKind, Volume};
use crate::storage::{actions, SPage};

const GAP: f32 = 12.0;
const PAD: f32 = 18.0;
const CARD_H: f32 = 186.0;
const CARD_H_MAX: f32 = 236.0;
const CARD_MIN_W: f32 = 250.0;
const CONFIRM_SECS: f32 = 4.0;
/// A confirming click sooner than this after arming is ignored (not re-armed), so a double-click on
/// "Format…" can't arm and confirm before "Confirm format" has even been read.
/// A confirming click must come at least this long after arming, so a double-click (the user's own
/// Windows double-click time, clamped to 0.45–1 s) can never arm and confirm in one go.
fn confirm_min() -> Duration {
    Duration::from_secs_f32(crate::win::double_click_secs().clamp(0.45, 1.0))
}
/// How long the liquid keeps rippling after the pointer arrives on a card.
const SLOSH_SECS: f32 = 2.2;
/// Colors of the live read / write readouts (shared with the Disks page).
pub(super) const READ: Rgb = glass::TEAL;
pub(super) const WRITE: Rgb = glass::ORANGE;

/// A drive letter another page asked us to select (0 = none).
static PENDING: AtomicU32 = AtomicU32::new(0);

/// Select this drive the next time the Overview page is shown (pair with `cx.goto = Some(SPage::Overview)`).
pub fn show_volume(letter: char) {
    PENDING.store(letter.to_ascii_uppercase() as u32, Ordering::Relaxed);
}

#[derive(Default)]
pub struct OverviewUi {
    /// Root of the selected drive ("D:\\").
    sel: Option<String>,
    /// What the detail panel shows; kept while the panel slides closed.
    shown: Option<String>,
    /// Some(text) while renaming the shown drive.
    rename: Option<String>,
    rename_focus: bool,
    /// Format… armed for this root (two-click confirm).
    confirm_format: Option<(String, Instant)>,
    /// First time the page was painted (gauges fill up once).
    opened: Option<Instant>,
    env_done: bool,
    /// Grid geometry of the last frame, for keyboard navigation.
    cols: usize,
    order: Vec<String>,
    scroll_to: Option<usize>,
    scroll_state: (f32, f32),
}

impl OverviewUi {
    /// Root of the selected drive ("D:\\").
    pub fn picked(&self) -> Option<&str> {
        self.sel.as_deref()
    }
}

pub fn toolbar(ui: &mut Ui, rect: Rect, _st: &mut OverviewUi, cx: &mut Cx) {
    let p = ui.painter().clone();
    let bw = 150.0;
    let br = Rect::from_min_size(pos2(rect.right() - bw, rect.top() + 2.0), vec2(bw, rect.height() - 4.0));
    if glass::pill_button(ui, Id::new("stor-ov-settings"), br, "Storage settings", Tone::Glass, false).clicked() {
        actions::storage_settings();
    }
    let d = &cx.view.drives;
    let label = if d.volumes.is_empty() {
        if d.updated.is_none() { "Reading drives\u{2026}".to_owned() } else { String::new() }
    } else {
        let n = fixed(d).len();
        format!("{n} drive{} \u{b7} {} free", if n == 1 { "" } else { "s" }, size(fixed(d).iter().map(|v| v.free).sum()))
    };
    if !label.is_empty() && br.left() - rect.left() > 170.0 {
        let g = glass::elided(&p, &label, br.left() - rect.left() - 30.0, glass::font(12.5), text2());
        p.galley(pos2(br.left() - 14.0 - g.size().x, rect.center().y - g.size().y / 2.0), g, text2());
    }
}

pub fn body(ui: &mut Ui, rect: Rect, st: &mut OverviewUi, cx: &mut Cx) {
    if !st.env_done {
        st.env_done = true;
        // GLASSBOX_STORSEL=D preselects a drive (testing).
        if let Some(l) = std::env::var("GLASSBOX_STORSEL").ok().and_then(|v| v.trim().chars().next()) {
            show_volume(l);
        }
    }
    if glyph_sheet() {
        widgets::panel(ui.painter(), rect);
        glyphs::contact_sheet(ui.painter(), rect.shrink2(vec2(18.0, 20.0)));
        return;
    }
    let d = cx.view.drives.clone();
    let pend = PENDING.swap(0, Ordering::Relaxed);
    if let Some(l) = char::from_u32(pend).filter(|_| pend != 0) {
        match d.volumes.iter().find(|v| v.letter == Some(l)) {
            Some(v) => {
                st.sel = Some(v.root.clone());
                st.scroll_to = d.volumes.iter().position(|x| x.root == v.root);
            }
            // Not listed yet: try again next frame.
            None if d.updated.is_none() => PENDING.store(pend, Ordering::Relaxed),
            None => {}
        }
    }
    if d.volumes.is_empty() {
        empty(ui, rect, &d);
        return;
    }
    if let Some(s) = &st.sel {
        if !d.volumes.iter().any(|v| same(&v.root, s)) {
            st.sel = None;
        }
    }
    if st.sel.is_some() && st.shown != st.sel {
        st.shown = st.sel.clone();
        st.rename = None;
        st.confirm_format = None;
    }
    let opened = *st.opened.get_or_insert_with(Instant::now);
    let intro = ease_out((opened.elapsed().as_secs_f32() / 0.9).min(1.0));
    if intro < 1.0 {
        ui.ctx().request_repaint();
    }
    keys(ui, st, &d);

    let full_w = widgets::DETAIL_W.min(rect.width() * 0.45);
    let target = if st.sel.is_some() { full_w } else { 0.0 };
    let dw = ui.ctx().animate_value_with_time(Id::new("stor-ov-detail-w"), target, 0.2);
    let gap = GAP * (dw / widgets::DETAIL_W).min(1.0);
    let main = Rect::from_min_max(rect.min, pos2(rect.right() - dw - gap, rect.bottom()));
    let hero_h = if rect.height() < 470.0 { 150.0 } else { 172.0 };
    let hero_r = Rect::from_min_size(main.min, vec2(main.width(), hero_h));
    hero(ui, hero_r, st, cx, &d, intro);
    let grid_r = Rect::from_min_max(pos2(main.left(), hero_r.bottom() + GAP - 4.0), main.max);
    grid(ui, grid_r, st, &d, intro, dw > 1.0);

    if dw > 1.0 {
        let visible = Rect::from_min_max(pos2(rect.right() - dw, rect.top()), rect.max);
        widgets::panel(ui.painter(), visible);
        let full = Rect::from_min_size(visible.min, vec2(full_w, rect.height()));
        ui.scope_builder(UiBuilder::new().max_rect(full), |ui| {
            ui.set_clip_rect(visible);
            detail(ui, full, st, cx, &d);
        });
    } else if st.sel.is_none() {
        st.shown = None;
        st.rename = None;
        st.confirm_format = None;
    }
}

// ---------------------------------------------------------------- states

fn empty(ui: &mut Ui, rect: Rect, d: &Drives) {
    let p = ui.painter().clone();
    let hero_h = if rect.height() < 470.0 { 150.0 } else { 172.0 };
    let hero_r = Rect::from_min_size(rect.min, vec2(rect.width(), hero_h));
    glass::card(&p, hero_r, widgets::RADIUS);
    let x = hero_r.left() + PAD;
    let (title, detail, tint) = match (&d.error, d.updated) {
        (Some(e), _) => ("Couldn\u{2019}t read your drives", e.as_str(), glass::RED),
        (None, None) => ("Reading drives\u{2026}", "Looking for volumes, file systems and free space.", glass::BLUE),
        (None, Some(_)) => ("No drives found", "Windows didn\u{2019}t report any mounted volumes.", glass::ORANGE),
    };
    let lr = glass::caps(&p, pos2(x + 13.0, hero_r.top() + 16.0), "All drives", text2());
    dot(&p, pos2(x + 4.0, lr.center().y), tint);
    p.text(pos2(x - 1.0, hero_r.top() + 38.0), Align2::LEFT_TOP, title, glass::font_sb(22.0), TEXT);
    let g = para(&p, detail, hero_r.width() - 2.0 * PAD, glass::font(12.5), text2(), 2);
    p.galley(pos2(x, hero_r.top() + 72.0), g, text2());
    let bar = Rect::from_min_size(pos2(x, hero_r.bottom() - PAD - 40.0), vec2(hero_r.width() - 2.0 * PAD, 24.0));
    glass::gradient_rrect(&p, bar, 8.0, white(10), white(4));
    glass::rim(&p, bar, 8.0, 0.6);
    // Placeholder cards with empty tubes while loading, so the page doesn't jump when the drives arrive.
    if d.updated.is_some() || d.error.is_some() {
        return;
    }
    let grid = Rect::from_min_max(pos2(rect.left(), hero_r.bottom() + GAP - 4.0 + 4.0), rect.max);
    let cols = grid_cols(grid.width());
    let w = (grid.width() - GAP * (cols - 1) as f32) / cols as f32;
    for i in 0..cols {
        let r = Rect::from_min_size(pos2(grid.left() + i as f32 * (w + GAP), grid.top()), vec2(w, CARD_H.min(grid.height())));
        if r.height() < 60.0 {
            break;
        }
        glass::card(&p, r, widgets::RADIUS);
        let tube = Rect::from_min_size(pos2(r.left() + PAD, r.top() + PAD), vec2(30.0, r.height() - 2.0 * PAD));
        liquid_tube(&p, ui.ctx(), tube, 0.0, glass::BLUE, 0.0);
        let tx = tube.right() + 16.0;
        for (k, (dy, ww)) in [(4.0f32, 0.7f32), (26.0, 0.45), (62.0, 0.5), (100.0, 0.6)].iter().enumerate() {
            let lw = (r.right() - PAD - tx) * ww;
            let h = if k == 2 { 20.0 } else { 10.0 };
            p.rect_filled(Rect::from_min_size(pos2(tx, r.top() + PAD + dy), vec2(lw, h)), h / 2.0, white(10));
        }
    }
}

// ---------------------------------------------------------------- hero

fn hero(ui: &mut Ui, r: Rect, st: &mut OverviewUi, cx: &mut Cx, d: &Drives, intro: f32) {
    let p = ui.painter().clone();
    let vols = fixed(d);
    let total: u64 = vols.iter().map(|v| v.total).sum();
    let free: u64 = vols.iter().map(|v| v.free).sum();
    let used = total.saturating_sub(free);
    let frac = if total > 0 { used as f32 / total as f32 } else { 0.0 };
    let compact = r.height() < 160.0;
    let bar_h = if compact { 22.0 } else { 26.0 };
    let bar = Rect::from_min_size(pos2(r.left() + PAD, r.bottom() - PAD - 15.0 - bar_h), vec2(r.width() - 2.0 * PAD, bar_h));

    // Live activity for the whole machine.
    let rh: Vec<f32> = d.read_hist.iter().map(|v| finite(*v)).collect();
    let wh: Vec<f32> = d.write_hist.iter().map(|v| finite(*v)).collect();
    let (r_now, w_now) = (rh.last().copied().unwrap_or(0.0), wh.last().copied().unwrap_or(0.0));
    let act_max = rh.iter().chain(wh.iter()).copied().fold(1024.0 * 1024.0, f32::max) * 1.15;
    let act_load = ((r_now + w_now) / act_max).clamp(0.0, 1.0);
    glass::card_lit(&p, r, widgets::RADIUS, glass::BLUE, 0.22 + 0.5 * act_load, pos2(bar.center().x, bar.top()));

    // Totals.
    let x = r.left() + PAD;
    let lr = glass::caps(&p, pos2(x + 13.0, r.top() + 16.0), "All drives", text2());
    dot(&p, pos2(x + 4.0, lr.center().y), glass::BLUE);
    let (num, unit) = size_parts(total);
    let vr = glass::big_value(&p, pos2(x - 1.0, r.top() + 32.0), &num, unit, if compact { 26.0 } else { 30.0 });
    let n = vols.len();
    let sub = if n == 0 { "No local drives with media".to_owned() } else { format!("{} free across {n} drive{}", size(free), if n == 1 { "" } else { "s" }) };
    let sg = p.layout_no_wrap(sub, glass::font(12.5), text2());
    let mut text_end = vr.right().max(x + sg.size().x);
    p.galley(pos2(x, vr.bottom() + 3.0), sg, text2());
    if !compact {
        let s2 = format!("{} used \u{b7} {:.0}%", size(used), frac * 100.0);
        let g = p.layout_no_wrap(s2, glass::font(11.5), text3());
        text_end = text_end.max(x + g.size().x);
        p.galley(pos2(x, vr.bottom() + 21.0), g, text3());
    }

    // Analyze space.
    let pill_w = 140.0;
    let pill = Rect::from_min_size(pos2(r.right() - PAD - pill_w, r.top() + 18.0), vec2(pill_w, 32.0));
    if glass::pill_button(ui, Id::new("stor-ov-analyze"), pill, "Analyze space", Tone::Accent, false).clicked() {
        let root = d.volumes.iter().find(|v| v.is_system).or(vols.first().copied()).map_or_else(|| "C:\\".to_owned(), |v| v.root.clone());
        analyze(cx, &root);
    }

    // Activity readout between the totals and the pill.
    let act_right = pill.left() - 22.0;
    let avail = act_right - (text_end + 28.0);
    if avail > 150.0 {
        let vals_w = 150.0;
        let vx = act_right - vals_w;
        let top = r.top() + 20.0;
        glass::caps(&p, pos2(vx, top - 2.0), "Activity", text3());
        for (i, (label, v, col)) in [("Read", r_now, READ), ("Write", w_now, WRITE)].into_iter().enumerate() {
            let y = top + 26.0 + i as f32 * 20.0;
            dot_small(&p, pos2(vx + 4.0, y), col);
            p.text(pos2(vx + 14.0, y), Align2::LEFT_CENTER, label, glass::font(12.5), text2());
            p.text(pos2(act_right, y), Align2::RIGHT_CENTER, fmt::rate(v as f64), glass::font_sb(12.5), TEXT);
        }
        let spark_w = (avail - vals_w - 24.0).min(if r.width() > 1300.0 { 380.0 } else { 260.0 });
        if spark_w > 70.0 {
            let sr = Rect::from_min_size(pos2(vx - 24.0 - spark_w, top + 4.0), vec2(spark_w, 50.0));
            glass::sparkline(&p, sr, &wh, act_max, crate::storage::model::STOR_HIST, WRITE);
            glass::sparkline(&p, sr, &rh, act_max, crate::storage::model::STOR_HIST, READ);
        }
    }

    capacity_bar(ui, &p, bar, &vols, st, intro);
}

/// One liquid-glass segment per drive (width ∝ capacity), each filled to its used fraction.
fn capacity_bar(ui: &mut Ui, p: &Painter, bar: Rect, vols: &[&Volume], st: &mut OverviewUi, intro: f32) {
    if vols.is_empty() {
        return;
    }
    let gap = 4.0;
    let lens: Vec<f64> = vols.iter().map(|v| v.total as f64).collect();
    let widths = spread(&lens, bar.width(), gap, 12.0);
    let mut x = bar.left();
    let rad = (bar.height() * 0.36).round();
    for (v, w) in vols.iter().zip(widths) {
        let seg = Rect::from_min_size(pos2(x, bar.top()), vec2(w, bar.height()));
        x += w + gap;
        let resp = ui.interact(seg.expand2(vec2(gap / 2.0, 4.0)), Id::new(("stor-ov-seg", &v.root)), Sense::click());
        let hot = resp.hovered();
        let selected = st.sel.as_deref().is_some_and(|s| same(s, &v.root));
        let fill = v.fill();
        let col = glyphs::fill_color(fill);
        let rr = rad.min(seg.width() / 2.0);
        if selected {
            glass::glow(p, seg.expand(2.0), rr + 2.0, rgba(glass::BLUE, 90), 14.0);
        }
        // Clear glass track.
        glass::gradient_rrect(p, seg, rr, Color32::from_black_alpha(46), Color32::from_black_alpha(22));
        glass::gradient_rrect(p, seg, rr, white(if hot { 16 } else { 9 }), white(3));
        // Used portion: glowing liquid.
        let uw = seg.width() * fill * intro;
        if uw > 0.5 {
            let f = Rect::from_min_size(seg.min, vec2(uw, seg.height()));
            glass::glow(p, f, rr, rgba(col, if hot { 120 } else { 80 }), 14.0);
            glass::gradient_rrect(p, f, rr, rgba(glass::lerp_rgb(col, (255, 255, 255), 0.28), 240), rgba(col, 175));
            let hl = Rect::from_min_max(f.min + vec2(2.0, 1.5), pos2(f.right() - 2.0, f.top() + f.height() * 0.45));
            if hl.width() > 4.0 {
                glass::gradient_rrect(p, hl, rr * 0.7, white(80), white(0));
            }
        }
        glass::lens_band(p, seg, rr, 4.0, 0.9, Some((col, 0.2)));
        glass::rim_tinted(p, seg, rr, if hot || selected { 1.3 } else { 0.85 }, Some((if selected { glass::BLUE } else { col }, 0.3)));

        // Label under the segment, when it fits.
        let ly = seg.bottom() + 4.0;
        let name = v.short_name();
        let ng = p.layout_no_wrap(name, glass::font_sb(11.5), if selected { rgba(glass::TEAL, 255) } else { TEXT });
        let fg = p.layout_no_wrap(format!("{} free", size(v.free)), glass::font(11.0), text3());
        if ng.size().x + 8.0 + fg.size().x <= seg.width() - 2.0 {
            p.galley(pos2(seg.left() + 2.0, ly), ng.clone(), TEXT);
            p.galley(pos2(seg.left() + 2.0 + ng.size().x + 6.0, ly + 0.5), fg, text3());
        } else if ng.size().x <= seg.width() {
            p.galley(pos2(seg.left() + 2.0, ly), ng, TEXT);
        }
        if hot {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            tip(
                ui,
                &format!(
                    "{}\n{} of {} used \u{b7} {} free ({:.0}% full)",
                    v.display_name(),
                    size(v.used()),
                    size(v.total),
                    size(v.free),
                    fill * 100.0
                ),
            );
        }
        if resp.clicked() {
            st.sel = Some(v.root.clone());
        }
    }
}

// ---------------------------------------------------------------- grid of drive cards

fn grid_cols(w: f32) -> usize {
    let max_cols = (((w + GAP) / (400.0 + GAP)).floor() as usize).max(4);
    (((w + GAP) / (CARD_MIN_W + GAP)).floor() as usize).clamp(1, max_cols)
}

fn grid(ui: &mut Ui, r: Rect, st: &mut OverviewUi, d: &Drives, intro: f32, detail_open: bool) {
    let n = d.volumes.len();
    let cols = grid_cols(r.width());
    st.cols = cols;
    st.order = d.volumes.iter().map(|v| v.root.clone()).collect();
    let card_w = (r.width() - GAP * (cols - 1) as f32) / cols as f32;
    let rows = n.div_ceil(cols);
    let top_inset = 4.0;
    // Cards grow (taller tubes) when every row fits on screen with room to spare.
    let fit_h = (r.height() - top_inset - 2.0 - rows.saturating_sub(1) as f32 * GAP) / rows.max(1) as f32;
    let card_h = if fit_h > CARD_H { fit_h.min(CARD_H_MAX) } else { CARD_H };
    let content_h = top_inset + rows as f32 * card_h + rows.saturating_sub(1) as f32 * GAP;
    // The scroll area reaches into the window padding so card shadows aren't clipped.
    let (ext_l, ext_r, ext_b) = (16.0, if detail_open { 6.0 } else { 16.0 }, 14.0);
    let outer = Rect::from_min_max(pos2(r.left() - ext_l, r.top()), pos2(r.right() + ext_r, r.bottom() + ext_b));
    let mut area = ScrollArea::vertical().id_salt("stor-ov-grid").auto_shrink([false, false]);
    if let Some(i) = st.scroll_to.take() {
        let (offset, view_h) = st.scroll_state;
        let top = top_inset + (i / cols.max(1)) as f32 * (card_h + GAP);
        if top < offset {
            area = area.vertical_scroll_offset(top - top_inset);
        } else if view_h > card_h && top + card_h + ext_b > offset + view_h {
            area = area.vertical_scroll_offset(top + card_h + ext_b - view_h);
        }
    }
    let out = ui
        .scope_builder(UiBuilder::new().max_rect(outer), |ui| {
            area.show(ui, |ui| {
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                let (area_r, _) = ui.allocate_exact_size(vec2(ui.available_width(), content_h + ext_b), Sense::hover());
                let origin = pos2(area_r.left() + ext_l, area_r.top() + top_inset);
                for (i, v) in d.volumes.iter().enumerate() {
                    let (row, col) = (i / cols, i % cols);
                    let cr = Rect::from_min_size(origin + vec2(col as f32 * (card_w + GAP), row as f32 * (card_h + GAP)), vec2(card_w, card_h));
                    drive_card(ui, cr, v, d, st, intro);
                }
            })
        })
        .inner;
    st.scroll_state = (out.state.offset.y, out.inner_rect.height());
}

fn drive_card(ui: &mut Ui, r: Rect, v: &Volume, d: &Drives, st: &mut OverviewUi, intro: f32) {
    let id = Id::new(("stor-ov-card", &v.root));
    let resp = ui.interact(r, id, Sense::click());
    let hovered = resp.hovered();
    let (lift, _) = glass::spring(ui.ctx(), id.with("lift"), if hovered { 1.0 } else { 0.0 });
    let lift = lift.clamp(-0.2, 1.3);
    let r = r.translate(vec2(0.0, -3.0 * lift));
    let selected = st.sel.as_deref().is_some_and(|s| same(s, &v.root));
    let has_media = v.total > 0;
    let fill = v.fill();
    let col = if has_media { glyphs::fill_color(fill) } else { (142, 142, 147) };
    let p = ui.painter().clone();
    let tube = Rect::from_min_size(pos2(r.left() + PAD, r.top() + PAD), vec2(30.0, r.height() - 2.0 * PAD));

    if selected {
        glass::glow(&p, r, widgets::RADIUS, rgba(glass::BLUE, 70), 28.0);
    }
    let lift_c = lift.clamp(0.0, 1.0);
    glass::material(
        &p,
        r,
        widgets::RADIUS,
        &glass::Mat {
            tint: selected.then_some((glass::BLUE, 0.07)),
            edge_tint: Some(if selected { (glass::BLUE, 0.6) } else { (col, 0.16 + 0.24 * lift_c) }),
            band_strength: 1.0 + 0.4 * lift_c + if selected { 0.35 } else { 0.0 },
            rim: 1.0 + 0.35 * lift_c,
            shadow: Some(((36.0 + 14.0 * lift_c) as u8, (12.0 + 5.0 * lift_c) as i8, (46.0 + 26.0 * lift_c) as u8)),
            spot: (10.0 + 24.0 * lift_c) as u8,
            spill: Some((pos2(tube.center().x, tube.bottom() - tube.height() * fill * 0.5), rgba(col, (16.0 + 40.0 * fill) as u8), r.width() * 0.9)),
            ..Default::default()
        },
    );
    liquid_tube(&p, ui.ctx(), tube, if has_media { fill * intro } else { 0.0 }, col, slosh(ui.ctx(), id, hovered) * lift_c);

    // Text column.
    let x0 = tube.right() + 16.0;
    let x1 = r.right() - PAD;
    let badge = Rect::from_min_size(pos2(x1 - 30.0, r.top() + PAD - 2.0 + ((r.height() - CARD_H) / 2.0).max(0.0)), vec2(30.0, 30.0));
    let disk = vol_disk(d, v);
    let (media, bus) = disk.map_or((Media::Unknown, Bus::Unknown), |k| (k.media, k.bus));
    glyphs::drive_badge(&p, badge, v.kind, media, bus);
    // Taller cards keep the text block vertically centered next to the longer tube.
    let oy = ((r.height() - CARD_H) / 2.0).max(0.0);
    let top = r.top() + PAD - 2.0 + oy;
    let g = glass::elided(&p, &v.display_name(), badge.left() - 8.0 - x0, glass::font_sb(14.5), TEXT);
    p.galley(pos2(x0, top), g, TEXT);
    let g = glass::elided(&p, &kind_line(v, disk), badge.left() - 8.0 - x0, glass::font(12.0), text2());
    p.galley(pos2(x0, top + 21.0), g, text2());

    let tw = x1 - x0;
    if has_media {
        let (num, unit) = size_parts(v.used());
        glass::big_value(&p, pos2(x0 - 1.0, top + 44.0), &num, unit, 24.0);
        let g = glass::elided(&p, &format!("of {} used", size(v.total)), tw, glass::font(12.5), text2());
        p.galley(pos2(x0, top + 77.0), g, text2());
        let free_col = if fill >= 0.9 { glass::lerp_color(rgba(glass::RED, 255), Color32::WHITE, 0.45) } else { TEXT };
        let g = glass::elided(&p, &format!("{} free", size(v.free)), tw, glass::font_sb(12.5), free_col);
        p.galley(pos2(x0, top + 95.0), g, free_col);
    } else {
        p.text(pos2(x0, top + 50.0), Align2::LEFT_TOP, match v.kind {
            DriveKind::Optical => "No disc",
            DriveKind::Removable => "No media",
            _ => "Not ready",
        }, glass::font_sb(20.0), text2());
        let g = glass::elided(&p, "Insert media to see its space", tw, glass::font(12.0), text3());
        p.galley(pos2(x0, top + 80.0), g, text3());
    }

    // Live read / write.
    let ry = top + 122.0;
    if v.read_ps + v.write_ps >= 1.0 {
        let mut x = x0;
        for (label, val, c) in [("R", v.read_ps, READ), ("W", v.write_ps, WRITE)] {
            dot_small(&p, pos2(x + 3.0, ry), c);
            let s = format!("{label} {}", fmt::rate(val));
            let g = p.layout_no_wrap(s, glass::font(11.5), text2());
            let gw = g.size().x;
            if x + 10.0 + gw > x1 {
                break;
            }
            p.galley(pos2(x + 10.0, ry - g.size().y / 2.0), g, text2());
            x += 10.0 + gw + 12.0;
        }
    } else if has_media {
        p.text(pos2(x0, ry), Align2::LEFT_CENTER, "Idle", glass::font(11.5), text3());
    }

    // Chips.
    let mut chips: Vec<(&str, Rgb, bool)> = Vec::new();
    if has_media && fill >= 0.9 {
        chips.push(("Almost full", glass::RED, true));
    }
    if v.is_system {
        chips.push(("System", glass::BLUE, false));
    }
    if v.read_only {
        chips.push(("Read-only", glass::ORANGE, false));
    }
    match v.kind {
        DriveKind::Removable => chips.push(("Removable", glass::GREEN, false)),
        DriveKind::Network => chips.push(("Network", glass::TEAL, false)),
        _ => {}
    }
    let cy = r.bottom() - PAD - 8.0 - oy;
    let mut x = x0;
    for (t, c, glow) in chips {
        let w = p.layout_no_wrap(t.to_owned(), glass::font_sb(11.0), TEXT).size().x + 16.0;
        if x + w > x1 + 2.0 {
            break;
        }
        widgets::chip(&p, pos2(x, cy), t, c, glow);
        x += w + 6.0;
    }

    if hovered {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    // Like the process table: a click selects (× or Esc closes); a double-click also opens the drive.
    if resp.clicked() {
        st.sel = Some(v.root.clone());
    }
    if resp.double_clicked() && has_media {
        actions::open(&v.root);
    }
}

/// How strongly a card's liquid sloshes: it ripples when the pointer arrives and settles within
/// [`SLOSH_SECS`], so a pointer resting on a card doesn't keep the app repainting.
fn slosh(ctx: &Context, id: Id, hovered: bool) -> f32 {
    let key = id.with("slosh");
    if !hovered {
        ctx.data_mut(|m| m.remove::<f64>(key));
        return 0.0;
    }
    let now = ctx.input(|i| i.time);
    let start = ctx.data_mut(|m| *m.get_temp_mut_or_insert_with(key, || now));
    let k = ((now - start) as f32 / SLOSH_SECS).clamp(0.0, 1.0);
    (1.0 - k) * (1.0 - k)
}

/// A vertical glass tube holding glowing liquid up to `level` (0..=1), with a bright meniscus.
/// `wave` (0..=1) makes the surface ripple; it only requests repaints while it is > 0.
pub(super) fn liquid_tube(p: &Painter, ctx: &Context, r: Rect, level: f32, col: Rgb, wave: f32) {
    let rad = r.width() / 2.0;
    // Recessed glass body.
    glass::gradient_rrect(p, r, rad, Color32::from_black_alpha(50), Color32::from_black_alpha(22));
    glass::gradient_rrect(p, r, rad, white(9), white(3));
    let level = if level.is_finite() { level.clamp(0.0, 1.0) } else { 0.0 };
    let inner = r.shrink(3.0);
    let irad = inner.width() / 2.0;
    if level > 0.002 && inner.height() > 2.0 * irad {
        let surface = inner.bottom() - inner.height() * level;
        let t = ctx.input(|i| i.time) as f32;
        let amp = if level < 0.985 { 1.7 * wave } else { 0.0 };
        let lr = Rect::from_min_max(pos2(inner.left(), surface.max(inner.top())), inner.max);
        glass::glow(p, lr, irad, rgba(col, 95), 18.0);
        let top_c = rgba(glass::lerp_rgb(col, (255, 255, 255), 0.32), 245);
        let bot_c = rgba(glass::lerp_rgb(col, (0, 0, 0), 0.12), 225);
        let shade_top = rgba(glass::lerp_rgb(col, (0, 0, 0), 0.38), 235);
        let shade_bot = rgba(glass::lerp_rgb(col, (0, 0, 0), 0.5), 220);
        let n = 20;
        let mut mesh = Mesh::default();
        let mut surf = Vec::with_capacity(n + 1);
        for i in 0..=n {
            let k = i as f32 / n as f32;
            let x = inner.left() + inner.width() * k;
            let dx = x - inner.center().x;
            let cap = (irad * irad - dx * dx).max(0.0).sqrt();
            let wall_top = inner.top() + irad - cap;
            let wall_bot = inner.bottom() - irad + cap;
            let ys = (surface + amp * (t * 2.8 + k * 5.2).sin()).clamp(wall_top, wall_bot);
            // Cylinder shading: brightest a little left of center, darker toward the walls.
            let shade = (((k - 0.4).abs() / 0.6).powi(2) * 0.85).min(1.0);
            mesh.colored_vertex(pos2(x, ys), glass::lerp_color(top_c, shade_top, shade));
            mesh.colored_vertex(pos2(x, wall_bot), glass::lerp_color(bot_c, shade_bot, shade));
            if ys < wall_bot - 0.6 {
                surf.push(pos2(x, ys));
            }
        }
        for i in 0..n as u32 {
            let (a, b, c, d) = (2 * i, 2 * i + 1, 2 * i + 2, 2 * i + 3);
            mesh.add_triangle(a, b, c);
            mesh.add_triangle(b, d, c);
        }
        p.add(Shape::mesh(mesh));
        // Meniscus: a bright line of light along the surface.
        if surf.len() >= 2 {
            p.add(Shape::line(surf.clone(), Stroke::new(4.0, rgba(col, 70))));
            p.add(Shape::line(surf, Stroke::new(1.3, white(215))));
        }
        if amp > 0.01 {
            ctx.request_repaint();
        }
    }
    // Glass over the liquid: a vertical specular streak, the lensing band and the rim.
    let streak = Rect::from_min_max(pos2(r.left() + rad * 0.34, r.top() + rad * 0.7), pos2(r.left() + rad * 0.62, r.bottom() - rad * 0.7));
    if streak.is_positive() {
        glass::gradient_rrect(p, streak, streak.width() / 2.0, white(52), white(8));
    }
    glass::lens_band(p, r, rad, 5.0, 1.0, Some((col, 0.2)));
    glass::rim_tinted(p, r, rad, 1.1, Some((col, 0.25)));
}

// ---------------------------------------------------------------- detail panel

#[derive(Clone, Copy, PartialEq)]
enum Act {
    Open,
    Analyze,
    Properties,
    Optimize,
    Eject,
    DiskMgmt,
    Format,
}

fn detail(ui: &mut Ui, rect: Rect, st: &mut OverviewUi, cx: &mut Cx, d: &Drives) {
    let Some(root) = st.shown.clone() else {
        return;
    };
    let Some(v) = d.volumes.iter().find(|v| same(&v.root, &root)) else {
        return;
    };
    let disk = vol_disk(d, v);
    let (media, bus) = disk.map_or((Media::Unknown, Bus::Unknown), |k| (k.media, k.bus));
    let inner = rect.shrink2(vec2(18.0, 16.0));
    let painter = ui.painter_at(rect);

    // Header: badge, name (click to rename), kind; close.
    let badge = Rect::from_min_size(inner.min + vec2(0.0, 2.0), vec2(40.0, 40.0));
    glyphs::drive_badge(&painter, badge, v.kind, media, bus);
    let tx = badge.right() + 12.0;
    let close_r = Rect::from_center_size(pos2(inner.right() - 8.0, inner.top() + 10.0), vec2(24.0, 24.0));
    let close = ui.interact(close_r, Id::new("stor-ov-close"), Sense::click());
    glass::close_glyph(&painter, close_r.center(), close.hovered());
    if close.clicked() {
        st.sel = None;
        return;
    }
    let name_w = close_r.left() - 8.0 - tx;
    let can_rename = v.letter.is_some() && v.total > 0 && !v.read_only && v.kind != DriveKind::Network;
    if st.rename.is_some() {
        rename_field(ui, &painter, Rect::from_min_size(pos2(tx - 8.0, badge.top() - 4.0), vec2(name_w + 8.0, 28.0)), v, st, cx);
        let hint = if !cx.is_admin && v.kind == DriveKind::Fixed {
            "Enter to rename \u{b7} Esc to cancel \u{b7} may need admin"
        } else {
            "Enter to rename \u{b7} Esc to cancel"
        };
        let g = glass::elided(&painter, hint, inner.right() - tx, glass::font(11.5), text3());
        painter.galley(pos2(tx, badge.top() + 33.0 - g.size().y / 2.0), g, text3());
    } else {
        let g = glass::elided(&painter, &v.display_name(), name_w - if can_rename { 22.0 } else { 0.0 }, glass::font_sb(17.0), TEXT);
        let nr = Rect::from_min_size(pos2(tx, badge.top() - 1.0), g.size());
        let resp = ui.interact(nr.expand2(vec2(4.0, 2.0)).union(Rect::from_min_size(nr.right_top(), vec2(22.0, nr.height()))), Id::new("stor-ov-name"), if can_rename { Sense::click() } else { Sense::hover() });
        if can_rename && resp.hovered() {
            painter.rect_filled(nr.expand2(vec2(5.0, 1.0)).union(Rect::from_min_size(nr.right_top(), vec2(24.0, nr.height()))), 7.0, white(12));
            glyphs::pencil(&painter, pos2(nr.right() + 12.0, nr.center().y), 13.0, text2());
            ui.ctx().set_cursor_icon(CursorIcon::Text);
        }
        painter.galley(nr.min, g, TEXT);
        if can_rename && resp.clicked() {
            st.rename = Some(v.label.clone());
            st.rename_focus = true;
        }
        let g = glass::elided(&painter, &kind_line(v, disk), inner.right() - tx - 4.0, glass::font(12.5), text2());
        painter.galley(pos2(tx, badge.top() + 23.0), g, text2());
    }

    // Actions (bottom).
    let can_eject = v.letter.is_some() && !v.is_system && (v.kind == DriveKind::Removable || bus == Bus::Usb);
    let can_format = v.letter.is_some()
        && !v.is_system
        && !v.has_pagefile
        && matches!(v.kind, DriveKind::Fixed | DriveKind::Removable)
        && !special_partition(d, v);
    let armed = st.confirm_format.as_ref().filter(|(r, t)| same(r, &v.root) && t.elapsed().as_secs_f32() < CONFIRM_SECS).map(|(_, t)| t.elapsed());
    let confirming = armed.is_some();
    if let Some((_, t)) = &st.confirm_format {
        let left = CONFIRM_SECS - t.elapsed().as_secs_f32();
        if left > 0.0 {
            ui.ctx().request_repaint_after(Duration::from_secs_f32(left + 0.05));
        }
    }
    let mut btns: Vec<(&str, Act)> = vec![("Open", Act::Open), ("Analyze", Act::Analyze), ("Properties", Act::Properties), ("Optimize", Act::Optimize)];
    if can_eject {
        btns.push(("Eject", Act::Eject));
    }
    btns.push(("Disk Management", Act::DiskMgmt));
    if can_format {
        btns.push((if confirming { "Confirm format" } else { "Format\u{2026}" }, Act::Format));
    }
    let btn_h = 32.0;
    let rows = btns.len().div_ceil(2);
    let note_h = if confirming { 40.0 } else { 0.0 };
    let buttons_top = inner.bottom() - (rows as f32 * btn_h + (rows - 1) as f32 * 8.0);
    let body = Rect::from_min_max(pos2(inner.left(), badge.bottom() + 16.0), pos2(inner.right() + 8.0, buttons_top - 12.0 - note_h));
    if body.height() > 20.0 {
        let compact = body.height() < 330.0;
        ui.scope_builder(UiBuilder::new().max_rect(body), |ui| {
            ui.set_clip_rect(body.intersect(rect));
            ScrollArea::vertical()
                .id_salt(("stor-ov-detail", &v.root))
                .auto_shrink([false, false])
                .show(ui, |ui| detail_body(ui, v, disk, d, cx, compact));
        });
    }
    if confirming {
        let g = para(&painter, "Opens Windows\u{2019} Format dialog. Nothing is erased until you start it there.", inner.width(), glass::font(11.5), rgba((255, 176, 168), 235), 2);
        painter.galley(pos2(inner.left(), buttons_top - 8.0 - note_h + (note_h - g.size().y) / 2.0), g, TEXT);
    }
    let half = (inner.width() - 8.0) / 2.0;
    for (k, (label, act)) in btns.iter().enumerate() {
        let (row, col) = (k / 2, k % 2);
        let last_alone = k + 1 == btns.len() && col == 0;
        let y = buttons_top + row as f32 * (btn_h + 8.0);
        let br = if last_alone {
            Rect::from_min_size(pos2(inner.left(), y), vec2(inner.width(), btn_h))
        } else {
            Rect::from_min_size(pos2(inner.left() + col as f32 * (half + 8.0), y), vec2(half, btn_h))
        };
        let (tone, emph) = if *act == Act::Format { (Tone::Danger, confirming) } else { (Tone::Glass, false) };
        let resp = glass::pill_button(ui, Id::new(("stor-ov-act", k)), br, label, tone, emph);
        if *act == Act::Format {
            if deliberate(&resp) {
                match confirm_step(armed) {
                    Step::Arm => st.confirm_format = Some((v.root.clone(), Instant::now())),
                    Step::Wait => {}
                    Step::Go => {
                        st.confirm_format = None;
                        if let Some(l) = v.letter {
                            cx.hub.format_dialog(cx.hwnd, l);
                        }
                    }
                }
            }
        } else if resp.clicked() {
            run(*act, v, cx);
        }
    }
}

/// What a deliberate click on the two-click Format confirm does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// Not armed (or the arm expired): arm it.
    Arm,
    /// Armed less than [`confirm_min`] ago: ignore the click, and don't re-arm.
    Wait,
    /// Armed long enough ago: act.
    Go,
}

/// `armed`: how long ago the control was armed, if its arm is live.
fn confirm_step(armed: Option<Duration>) -> Step {
    match armed {
        None => Step::Arm,
        Some(age) if age < confirm_min() => Step::Wait,
        Some(_) => Step::Go,
    }
}

/// A click that may arm or confirm: a single primary click, or a fresh Space/Enter on the focused control.
/// The extra clicks of a double or triple click (egui reports every release as `clicked`) and key
/// auto-repeat never count.
fn deliberate(resp: &Response) -> bool {
    if !resp.clicked() {
        return false;
    }
    if resp.clicked_by(PointerButton::Primary) {
        return !(resp.double_clicked() || resp.triple_clicked());
    }
    !resp.ctx.input(|i| {
        i.events.iter().any(|e| matches!(e, Event::Key { key: Key::Space | Key::Enter, pressed: true, repeat: true, .. }))
    })
}

fn run(act: Act, v: &Volume, cx: &mut Cx) {
    match act {
        Act::Open => actions::open(&v.root),
        Act::Analyze => analyze(cx, &v.root),
        Act::Properties => actions::properties(cx.hwnd, &v.root),
        Act::Optimize => actions::optimize(),
        Act::Eject => {
            if let Some(l) = v.letter {
                cx.hub.eject(l);
            }
        }
        Act::DiskMgmt => actions::disk_management(),
        Act::Format => {}
    }
}

fn analyze(cx: &mut Cx, root: &str) {
    if cx.hub.is_analyzing() {
        let busy_with = cx.view.space.target.clone().unwrap_or_default();
        if !same(&busy_with, root) {
            cx.toast(format!("Already analyzing {}", busy_with.trim_end_matches('\\')), false);
        }
    } else {
        cx.hub.analyze(root.to_owned());
    }
    cx.goto = Some(SPage::Space);
}

fn rename_field(ui: &mut Ui, p: &Painter, fr: Rect, v: &Volume, st: &mut OverviewUi, cx: &mut Cx) {
    let fid = Id::new("stor-ov-rename");
    glass::glow(p, fr.expand(1.0), fr.height() / 2.0 + 1.0, rgba(glass::BLUE, 90), 16.0);
    glass::capsule(p, fr, 0.7, Some((glass::BLUE, 0.16)));
    let te = Rect::from_min_max(pos2(fr.left() + 12.0, fr.center().y - 10.0), pos2(fr.right() - 12.0, fr.center().y + 10.0));
    let limit = match v.fs.to_ascii_uppercase().as_str() {
        "FAT" | "FAT32" => 11,
        "EXFAT" => 15,
        _ => 32,
    };
    let Some(text) = st.rename.as_mut() else {
        return;
    };
    let resp = ui.put(
        te,
        TextEdit::singleline(text)
            .id(fid)
            .frame(false)
            .margin(Margin::ZERO)
            .font(glass::font_sb(14.5))
            .text_color(TEXT)
            .desired_width(te.width())
            .char_limit(limit)
            .hint_text(RichText::new(if v.is_system { "Windows" } else { "Drive name" }).color(text3())),
    );
    if st.rename_focus {
        // Focus with the whole current name selected, like renaming in Explorer.
        resp.request_focus();
        if let Some(mut state) = egui::text_edit::TextEditState::load(ui.ctx(), fid) {
            let n = text.chars().count();
            state.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(n))));
            state.store(ui.ctx(), fid);
        }
        st.rename_focus = false;
        return;
    }
    if resp.lost_focus() {
        let enter = ui.input(|i| i.key_pressed(Key::Enter));
        let new = text.trim().to_owned();
        st.rename = None;
        if enter && new != v.label {
            cx.hub.set_label(v.root.clone(), new);
        }
    }
}

fn detail_body(ui: &mut Ui, v: &Volume, disk: Option<&Disk>, d: &Drives, cx: &mut Cx, compact: bool) {
    let w = ui.available_width() - 8.0;
    let painter = ui.painter().clone();
    let has_media = v.total > 0;

    if has_media {
        // Ring gauge with the used percentage.
        let fill = v.fill();
        let col = glyphs::fill_color(fill);
        let (rad, block) = if compact { (46.0, 166.0) } else { (60.0, 196.0) };
        let (r, _) = ui.allocate_exact_size(vec2(w, block), Sense::hover());
        let c = pos2(r.center().x, r.top() + rad + 14.0);
        ring(&painter, c, rad, if compact { 11.0 } else { 13.0 }, fill, col);
        let pct = format!("{:.0}", (fill * 100.0).floor().min(100.0));
        let vg = painter.layout_no_wrap(pct, glass::font_sb(if compact { 26.0 } else { 32.0 }), TEXT);
        let ug = painter.layout_no_wrap("%".to_owned(), glass::font_sb(if compact { 13.0 } else { 16.0 }), text2());
        let tw = vg.size().x + 2.0 + ug.size().x;
        let vx = c.x - tw / 2.0;
        let vy = c.y - vg.size().y / 2.0 - 7.0;
        let vh = vg.size().y;
        let vw = vg.size().x;
        painter.galley(pos2(vx, vy), vg, TEXT);
        painter.galley(pos2(vx + vw + 2.0, vy + vh - ug.size().y - 4.0), ug, text2());
        painter.text(pos2(c.x, vy + vh + 4.0), Align2::CENTER_TOP, "used", glass::font(11.5), text2());
        // Used | Free.
        let sy = r.bottom() - 42.0;
        for (k, (label, val)) in [("Used", v.used()), ("Free", v.free)].into_iter().enumerate() {
            let cx_ = r.left() + w * (0.25 + 0.5 * k as f32);
            let lg = painter.layout_no_wrap(label.to_uppercase(), glass::font_sb(10.5), text2());
            painter.galley(pos2(cx_ - lg.size().x / 2.0, sy), lg, text2());
            let (n, u) = size_parts(val);
            let g = painter.layout_no_wrap(format!("{n} {u}"), glass::font_sb(16.0), if k == 1 && fill >= 0.9 { rgba((255, 160, 150), 255) } else { TEXT });
            painter.galley(pos2(cx_ - g.size().x / 2.0, sy + 15.0), g, TEXT);
        }
        painter.line_segment([pos2(r.center().x, sy + 2.0), pos2(r.center().x, sy + 32.0)], Stroke::new(1.0, white(18)));
        if fill >= 0.9 {
            ui.add_space(4.0);
            let g = para(
                &painter,
                "This drive is almost full. Windows and apps slow down when free space runs low \u{2014} Analyze shows what\u{2019}s using it.",
                w,
                glass::font(12.0),
                rgba((255, 176, 168), 235),
                4,
            );
            let (r, _) = ui.allocate_exact_size(vec2(w, g.size().y + 4.0), Sense::hover());
            painter.galley(r.min, g, TEXT);
        }
        ui.add_space(6.0);
        widgets::divider(ui, w);
    }

    let mut copied = None;
    let mut kv = |ui: &mut Ui, k: &str, val: &str, copy: bool| {
        if widgets::kv(ui, w, k, val, copy).1 {
            ui.ctx().copy_text(val.to_owned());
            copied = Some(format!("{k} copied"));
        }
    };
    if has_media {
        let fs = if v.fs.is_empty() { "Unknown".to_owned() } else if v.compressed { format!("{} \u{b7} compressed", v.fs) } else { v.fs.clone() };
        kv(ui, "File system", &fs, false);
        kv(ui, "Capacity", &size(v.total), false);
        kv(ui, "Used", &format!("{} ({:.0}%)", size(v.used()), v.fill() * 100.0), false);
        kv(ui, "Free", &size(v.free), false);
        if v.cluster > 0 {
            kv(ui, "Cluster size", &fmt::bytes(v.cluster as u64), false);
        }
        if v.serial != 0 {
            kv(ui, "Serial", &format!("{:04X}-{:04X}", v.serial >> 16, v.serial & 0xFFFF), true);
        }
    }
    let ty = match (v.kind, disk) {
        (DriveKind::Fixed, Some(k)) => k.kind_label(),
        (kind, Some(k)) => format!("{} \u{b7} {}", kind.label(), k.kind_label()),
        (kind, None) => kind.label().to_owned(),
    };
    kv(ui, "Type", &ty, false);
    for (i, n) in v.disks.iter().enumerate() {
        let label = match d.disk(*n) {
            Some(k) if !k.model.trim().is_empty() => format!("Disk {n} \u{b7} {}", k.model.trim()),
            _ => format!("Disk {n}"),
        };
        if widgets::kv_link(ui, w, if i == 0 { "Physical disk" } else { "" }, &label) {
            disks::show_disk(*n);
            cx.goto = Some(SPage::Disks);
        }
    }
    kv(ui, "Page file", if v.has_pagefile { "Yes" } else { "No" }, false);
    if v.is_system {
        kv(ui, "Role", "Windows is installed here", false);
    }
    if v.read_only {
        kv(ui, "Access", "Read-only", false);
    }
    kv(ui, "Mounted at", &v.root, true);
    if !v.guid_path.is_empty() {
        kv(ui, "Volume ID", &v.guid_path, true);
    }

    if has_media {
        widgets::divider(ui, w);
        widgets::section(ui, w, "Activity");
        kv(ui, "Read", &fmt::rate(v.read_ps), false);
        kv(ui, "Write", &fmt::rate(v.write_ps), false);
        kv(ui, "Active time", &fmt::percent(finite(v.active)), false);
    }
    ui.add_space(8.0);
    if let Some(m) = copied {
        cx.toast(m, false);
    }
}

// ---------------------------------------------------------------- keyboard

fn keys(ui: &mut Ui, st: &mut OverviewUi, d: &Drives) {
    let ctx = ui.ctx().clone();
    if ctx.wants_keyboard_input() || st.rename.is_some() {
        return;
    }
    let (esc, up, down, left, right, enter, f2) = ctx.input(|i| {
        (
            i.key_pressed(Key::Escape),
            i.key_pressed(Key::ArrowUp),
            i.key_pressed(Key::ArrowDown),
            i.key_pressed(Key::ArrowLeft),
            i.key_pressed(Key::ArrowRight),
            i.key_pressed(Key::Enter),
            i.key_pressed(Key::F2),
        )
    });
    if esc {
        if st.confirm_format.is_some() {
            st.confirm_format = None;
        } else {
            st.sel = None;
        }
    }
    let n = d.volumes.len();
    if n == 0 {
        return;
    }
    let cols = st.cols.max(1);
    let cur = st.sel.as_ref().and_then(|s| d.volumes.iter().position(|v| same(&v.root, s)));
    if up || down || left || right {
        let next = match cur {
            None => 0,
            Some(c) if left => c.saturating_sub(1),
            Some(c) if right => (c + 1).min(n - 1),
            Some(c) if up => if c >= cols { c - cols } else { c },
            Some(c) => if c + cols < n { c + cols } else { c },
        };
        st.sel = Some(d.volumes[next].root.clone());
        st.scroll_to = Some(next);
    }
    if let Some(c) = cur {
        let v = &d.volumes[c];
        if enter && v.total > 0 {
            actions::open(&v.root);
        }
        if f2 && v.letter.is_some() && v.total > 0 && !v.read_only && v.kind != DriveKind::Network {
            st.rename = Some(v.label.clone());
            st.rename_focus = true;
        }
    }
}

// ---------------------------------------------------------------- shared helpers (also used by the Disks page)

/// The ring gauge: a recessed glass track with a glowing arc that brightens toward its head.
pub(super) fn ring(p: &Painter, c: Pos2, radius: f32, width: f32, frac: f32, col: Rgb) {
    let frac = if frac.is_finite() { frac.clamp(0.0, 1.0) } else { 0.0 };
    p.circle_stroke(c, radius, Stroke::new(width, Color32::from_black_alpha(60)));
    p.circle_stroke(c, radius, Stroke::new(width, white(9)));
    p.circle_stroke(c, radius + width / 2.0, Stroke::new(1.0, white(30)));
    p.circle_stroke(c, radius - width / 2.0, Stroke::new(1.0, white(12)));
    if frac > 0.002 {
        let a0 = -std::f32::consts::FRAC_PI_2;
        let n = ((frac * 160.0).ceil() as usize).max(3);
        let at = |k: f32, r: f32| {
            let a = a0 + k * frac * std::f32::consts::TAU;
            c + vec2(a.cos(), a.sin()) * r
        };
        let mid: Vec<Pos2> = (0..=n).map(|i| at(i as f32 / n as f32, radius)).collect();
        // Bloom under the arc.
        p.add(Shape::line(mid.clone(), Stroke::new(width + 16.0, glass::boost(rgba(col, 14), 1.0))));
        p.add(Shape::line(mid.clone(), Stroke::new(width + 7.0, rgba(col, 38))));
        let dim = rgba(glass::lerp_rgb(col, (0, 0, 0), 0.1), 190);
        let bright = rgba(glass::lerp_rgb(col, (255, 255, 255), 0.3), 255);
        let mut mesh = Mesh::default();
        for i in 0..=n {
            let k = i as f32 / n as f32;
            let colr = glass::lerp_color(dim, bright, k);
            mesh.colored_vertex(at(k, radius - width / 2.0), colr);
            mesh.colored_vertex(at(k, radius + width / 2.0), colr);
        }
        for i in 0..n as u32 {
            let (a, b, cc, dd) = (2 * i, 2 * i + 1, 2 * i + 2, 2 * i + 3);
            mesh.add_triangle(a, b, cc);
            mesh.add_triangle(b, dd, cc);
        }
        p.circle_filled(mid[0], width / 2.0, dim);
        p.add(Shape::mesh(mesh));
        let head = mid[mid.len() - 1];
        glass::glow(p, Rect::from_center_size(head, vec2(width, width) * 1.3), width * 0.65, rgba(col, 170), 14.0);
        p.circle_filled(head, width / 2.0, bright);
        p.circle_filled(head, width * 0.22, white(220));
        // Specular line along the outer edge of the liquid arc.
        let spec: Vec<Pos2> = (0..=n).map(|i| at(i as f32 / n as f32, radius + width * 0.28)).collect();
        p.add(Shape::line(spec, Stroke::new(1.0, white(70))));
    }
    // Glass highlight across the top-left of the track.
    let hl: Vec<Pos2> = (0..=16)
        .map(|i| {
            let a = (200.0 + 55.0 * i as f32 / 16.0f32).to_radians();
            c + vec2(a.cos(), a.sin()) * (radius + width * 0.32)
        })
        .collect();
    p.add(Shape::line(hl, Stroke::new(1.4, white(60))));
}

/// Floating glass caption near the pointer (painted above everything).
pub(super) fn tip(ui: &Ui, text: &str) {
    let Some(at) = ui.ctx().pointer_hover_pos() else {
        return;
    };
    let p = ui.ctx().layer_painter(LayerId::new(Order::Tooltip, Id::new("stor-tip")));
    let g = para(&p, text, 320.0, glass::font(12.0), TEXT, 6);
    let size = g.size() + vec2(22.0, 14.0);
    let screen = ui.ctx().content_rect();
    let mut r = Rect::from_min_size(at + vec2(14.0, 20.0), size);
    if r.right() > screen.right() - 8.0 {
        r = r.translate(vec2(screen.right() - 8.0 - r.right(), 0.0));
    }
    if r.bottom() > screen.bottom() - 8.0 {
        r = r.translate(vec2(0.0, -(size.y + 32.0)));
    }
    glass::shadow(&p, r, 11.0, 20, 5, 90);
    glass::gradient_rrect(&p, r, 11.0, Color32::from_rgba_unmultiplied(46, 46, 62, 238), Color32::from_rgba_unmultiplied(28, 28, 40, 244));
    glass::lens_band(&p, r, 11.0, 5.0, 0.9, None);
    glass::rim(&p, r, 11.0, 0.9);
    p.galley(r.min + vec2(11.0, 7.0), g, TEXT);
}

/// Word-wrapped paragraph (breaks between words, unlike `glass::wrapped`).
pub(super) fn para(p: &Painter, text: &str, w: f32, font: FontId, color: Color32, rows: usize) -> Arc<Galley> {
    let mut job = LayoutJob::single_section(text.to_owned(), TextFormat { font_id: font, color, ..Default::default() });
    job.wrap = TextWrapping {
        max_width: w.max(8.0),
        max_rows: rows,
        break_anywhere: false,
        overflow_character: Some('\u{2026}'),
    };
    p.layout_job(job)
}

/// Centered empty/loading message: a title and a word-wrapped, centered explanation.
pub(super) fn message(p: &Painter, c: Pos2, w: f32, title: &str, detail: &str) {
    p.text(c - vec2(0.0, 10.0), Align2::CENTER_CENTER, title, glass::font_sb(14.5), text2());
    let mut job = LayoutJob::single_section(detail.to_owned(), TextFormat { font_id: glass::font(12.5), color: text3(), ..Default::default() });
    job.wrap = TextWrapping {
        max_width: w.clamp(120.0, 440.0),
        max_rows: 4,
        break_anywhere: false,
        overflow_character: Some('\u{2026}'),
    };
    job.halign = egui::Align::Center;
    let g = p.layout_job(job);
    p.galley(pos2(c.x, c.y + 4.0), g, text3());
}

/// "6.65 TB", "931 GB", "512 MB" (binary units, like Explorer).
pub(super) fn size(b: u64) -> String {
    let (n, u) = size_parts(b);
    format!("{n} {u}")
}

pub(super) fn size_parts(b: u64) -> (String, &'static str) {
    const TB: f64 = 1024.0 * 1024.0 * 1024.0 * 1024.0;
    let t = b as f64 / TB;
    if t >= 0.995 {
        (if t < 10.0 { format!("{t:.2}") } else if t < 100.0 { format!("{t:.1}") } else { format!("{t:.0}") }, "TB")
    } else {
        fmt::bytes_parts(b)
    }
}

/// Marketing (decimal) size of a physical disk: "1 TB", "2 TB", "500 GB", "512 GB".
pub(super) fn marketing(b: u64) -> String {
    let gb = b as f64 / 1e9;
    if gb >= 999.0 {
        let tb = gb / 1000.0;
        if (tb - tb.round()).abs() < 0.06 { format!("{:.0} TB", tb.round()) } else { format!("{tb:.1} TB") }
    } else if gb >= 1.0 {
        format!("{:.0} GB", gb.round())
    } else {
        fmt::bytes(b)
    }
}

/// 4210 -> "4,210".
pub(super) fn count(n: u64) -> String {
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

pub(super) fn finite(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

pub(super) fn dot_small(p: &Painter, c: Pos2, col: Rgb) {
    glass::glow(p, Rect::from_center_size(c, vec2(7.0, 7.0)), 3.5, rgba(col, 140), 8.0);
    p.circle_filled(c, 2.8, glass::lerp_color(rgba(col, 255), Color32::WHITE, 0.2));
}

/// The volume's (first) physical disk.
pub(super) fn vol_disk<'a>(d: &'a Drives, v: &Volume) -> Option<&'a Disk> {
    v.disks.first().and_then(|n| d.disk(*n))
}

fn dot(p: &Painter, c: Pos2, col: Rgb) {
    glass::glow(p, Rect::from_center_size(c, vec2(8.0, 8.0)), 4.0, rgba(col, 170), 10.0);
    p.circle_filled(c, 3.5, glass::lerp_color(rgba(col, 255), Color32::WHITE, 0.25));
}

/// Widths for segments proportional to `lens` filling `total` (minus gaps), each at least `min`.
pub(super) fn spread(lens: &[f64], total: f32, gap: f32, min: f32) -> Vec<f32> {
    let n = lens.len();
    if n == 0 {
        return Vec::new();
    }
    let avail = (total - gap * (n - 1) as f32).max(n as f32);
    let min = min.min(avail / n as f32);
    let sum: f64 = lens.iter().map(|l| l.max(0.0)).sum::<f64>().max(1.0);
    let mut w: Vec<f32> = lens.iter().map(|l| (l.max(0.0) / sum) as f32 * avail).collect();
    for _ in 0..4 {
        let deficit: f32 = w.iter().filter(|x| **x < min).map(|x| min - *x).sum();
        if deficit <= 0.01 {
            break;
        }
        let spare: f32 = w.iter().filter(|x| **x > min).map(|x| *x - min).sum();
        if spare <= 0.0 {
            break;
        }
        let k = (deficit / spare).min(1.0);
        for x in &mut w {
            if *x < min {
                *x = min;
            } else {
                *x -= (*x - min) * k;
            }
        }
    }
    w
}

fn fixed(d: &Drives) -> Vec<&Volume> {
    let v: Vec<&Volume> = d.volumes.iter().filter(|v| v.kind == DriveKind::Fixed && v.total > 0).collect();
    if v.is_empty() { d.volumes.iter().filter(|v| v.total > 0).collect() } else { v }
}

/// "SATA HDD · NTFS".
fn kind_line(v: &Volume, disk: Option<&Disk>) -> String {
    let kind = match (v.kind, disk) {
        (DriveKind::Fixed, Some(k)) => k.kind_label(),
        (DriveKind::Removable, Some(k)) if k.bus == Bus::Usb => "USB drive".to_owned(),
        (kind, _) => kind.label().to_owned(),
    };
    if v.fs.is_empty() { kind } else { format!("{kind} \u{b7} {}", v.fs) }
}

/// A letter was assigned to an EFI or recovery partition: formatting it would break booting or recovery.
/// (Data volumes that merely share a disk with Windows are fine to format; `is_system` covers Windows itself.)
fn special_partition(d: &Drives, v: &Volume) -> bool {
    let Some(letter) = v.letter else {
        return false;
    };
    d.disks.iter().any(|k| {
        k.partitions.iter().any(|p| p.letter == Some(letter) && matches!(p.kind, PartKind::Efi | PartKind::Recovery))
    })
}

fn same(a: &str, b: &str) -> bool {
    a.trim_end_matches('\\').eq_ignore_ascii_case(b.trim_end_matches('\\'))
}

fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

fn glyph_sheet() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("GLASSBOX_GLYPHS").is_some())
}

/// Headless egui for the Storage pages' unit tests: real input events, hit-testing and layers.
#[cfg(test)]
pub(super) mod headless {
    use std::num::NonZeroUsize;

    use egui::{pos2, vec2, Area, CentralPanel, Context, Event, FontDefinitions, FontFamily, Id, Key, Modifiers, Order, PointerButton, Pos2, RawInput, Rect, Sense, Ui};

    use crate::glass;

    pub struct Headless {
        pub ctx: Context,
        t: f64,
        /// A Foreground area (like the Appearance popover) drawn over this rect every frame.
        pub cover: Option<Rect>,
    }

    impl Headless {
        pub fn new() -> Self {
            let ctx = Context::default();
            let mut fonts = FontDefinitions::default();
            let prop = fonts.families[&FontFamily::Proportional].clone();
            fonts.families.insert(glass::semibold(), prop);
            ctx.set_fonts(fonts);
            // One pass per frame, so the code under test sees each input exactly once.
            ctx.options_mut(|o| o.max_passes = NonZeroUsize::MIN);
            Self { ctx, t: 1.0, cover: None }
        }

        /// One frame `dt` seconds after the last; `f` runs in a full-window Ui.
        pub fn frame<R>(&mut self, dt: f64, events: Vec<Event>, f: &mut impl FnMut(&mut Ui) -> R) -> R {
            self.t += dt;
            let input = RawInput {
                time: Some(self.t),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))),
                events,
                ..Default::default()
            };
            let cover = self.cover;
            let mut out = None;
            let _ = self.ctx.run(input, |ctx| {
                CentralPanel::default().show(ctx, |ui| out = Some(f(ui)));
                if let Some(r) = cover {
                    Area::new(Id::new("test-cover")).order(Order::Foreground).fixed_pos(r.min).show(ctx, |ui| {
                        ui.allocate_exact_size(r.size(), Sense::hover());
                    });
                }
            });
            out.expect("the frame ran")
        }

        /// The pointer rests at `at` for a few frames (so hit-testing knows every layer).
        pub fn hover<R>(&mut self, at: Pos2, f: &mut impl FnMut(&mut Ui) -> R) -> R {
            self.frame(0.1, vec![Event::PointerMoved(at)], f);
            self.frame(0.1, vec![Event::PointerMoved(at + vec2(0.5, 0.0))], f);
            self.frame(0.1, vec![Event::PointerMoved(at)], f)
        }

        /// A primary click at `at`: pressed, then released 50 ms later. True if `f` said so in either frame.
        pub fn click(&mut self, dt: f64, at: Pos2, f: &mut impl FnMut(&mut Ui) -> bool) -> bool {
            let b = |pressed| Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            let a = self.frame(dt, vec![Event::PointerMoved(at), b(true)], f);
            a | self.frame(0.05, vec![b(false)], f)
        }

        /// `key` goes down or up. egui flags a press while the key is already down as an auto-repeat.
        pub fn key<R>(&mut self, dt: f64, key: Key, pressed: bool, f: &mut impl FnMut(&mut Ui) -> R) -> R {
            let e = Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE };
            self.frame(dt, vec![e], f)
        }
    }

    /// A button-sized rect for click tests.
    pub const BTN: Rect = Rect { min: pos2(50.0, 50.0), max: pos2(250.0, 84.0) };
}

#[cfg(test)]
mod tests {
    use super::headless::{Headless, BTN};
    use super::*;

    #[test]
    fn format_confirm_waits_after_arming() {
        let ms = Duration::from_millis;
        assert_eq!(confirm_step(None), Step::Arm);
        assert_eq!(confirm_step(Some(ms(0))), Step::Wait);
        assert_eq!(confirm_step(Some(confirm_min() - ms(1))), Step::Wait);
        assert_eq!(confirm_step(Some(confirm_min())), Step::Go);
        assert_eq!(confirm_step(Some(ms(3900))), Step::Go);
    }

    #[test]
    fn format_confirm_ignores_double_clicks_and_key_repeat() {
        let mut h = Headless::new();
        let id = Id::new("stor-ov-act-test");
        let mut probe = |ui: &mut Ui| deliberate(&ui.interact(BTN, id, Sense::click()));
        h.frame(0.0, vec![], &mut probe);
        let at = BTN.center();
        assert!(h.click(1.0, at, &mut probe), "a single click counts");
        assert!(!h.click(0.1, at, &mut probe), "the second click of a double-click doesn't");
        assert!(!h.click(0.1, at, &mut probe), "nor the third of a triple-click");
        assert!(h.click(1.0, at, &mut probe), "a later single click counts again");
        // Keyboard: Enter on the focused button is a click; its auto-repeat is not.
        h.frame(0.5, vec![], &mut |ui: &mut Ui| {
            ui.interact(BTN, id, Sense::click());
            ui.memory_mut(|m| m.request_focus(id));
        });
        assert!(h.key(0.5, Key::Enter, true, &mut probe), "a fresh Enter counts");
        assert!(!h.key(0.5, Key::Enter, true, &mut probe), "a held Enter's auto-repeat doesn't");
        assert!(!h.key(0.03, Key::Enter, true, &mut probe));
        h.key(0.1, Key::Enter, false, &mut probe);
        assert!(h.key(0.5, Key::Enter, true, &mut probe), "pressing it again counts");
    }
}
