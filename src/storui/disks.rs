//! Storage ▸ Disks: physical drives, partitions, health and live activity.
//!
//! One glass row per physical disk (model, kind, health, temperature, live activity and a partition map)
//! inside a panel with the springy selection lens of the Processes table, plus a detail panel with
//! device facts, NVMe/SMART health and the partition table.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use egui::{pos2, vec2, Align2, Color32, CursorIcon, Id, Key, Painter, Rect, ScrollArea, Sense, Stroke, Ui, UiBuilder};

use super::overview::{self, count, dot_small, finite, marketing, para, ring, size, spread, tip, READ, WRITE};
use super::{glyphs, Cx};
use crate::fmt;
use crate::glass::{self, rgba, text2, text3, white, Rgb, Tone, TEXT};
use crate::netui::widgets;
use crate::storage::model::{Disk, Drives, HealthStatus, Media, PartKind, PartStyle, STOR_HIST};
use crate::storage::{actions, SPage};

const ROW_H: f32 = 118.0;
const PAD: f32 = 16.0;

/// A disk number another page asked us to select (u32::MAX = none).
static PENDING: AtomicU32 = AtomicU32::new(u32::MAX);

/// Select this disk the next time the Disks page is shown (pair with `cx.goto = Some(SPage::Disks)`).
pub fn show_disk(number: u32) {
    PENDING.store(number, Ordering::Relaxed);
}

#[derive(Default)]
pub struct DisksUi {
    /// Selected disk (PhysicalDriveN).
    pub select: Option<u32>,
    /// What the detail panel shows; kept while it slides closed.
    shown: Option<u32>,
    /// When "Refresh" was clicked (shows progress until fresh data arrives).
    refresh_at: Option<Instant>,
    scroll_to: Option<usize>,
    scroll_state: (f32, f32),
    env_done: bool,
}

pub fn toolbar(ui: &mut Ui, rect: Rect, st: &mut DisksUi, cx: &mut Cx) {
    let p = ui.painter().clone();
    let d = &cx.view.drives;
    let h = rect.height() - 4.0;
    let y = rect.top() + 2.0;
    let refreshing = st.refresh_at.is_some_and(|t| t.elapsed() < Duration::from_secs(10) && d.disks_updated.is_none_or(|u| u < t));
    if refreshing {
        ui.ctx().request_repaint_after(Duration::from_millis(250));
    } else {
        st.refresh_at = None;
    }
    let specs: [(&str, f32); 3] = [("Disk Management", 150.0), ("Optimize drives", 140.0), (if refreshing { "Refreshing\u{2026}" } else { "Refresh" }, 112.0)];
    let mut right = rect.right();
    for (i, (label, w)) in specs.into_iter().enumerate() {
        if right - w < rect.left() {
            break;
        }
        let br = Rect::from_min_size(pos2(right - w, y), vec2(w, h));
        right = br.left() - 10.0;
        // Skip "Optimize drives" when space is tight; the Overview detail panel has it too.
        if i == 1 && rect.width() < 440.0 {
            right = br.right();
            continue;
        }
        if glass::pill_button(ui, Id::new(("stor-disks-tb", i)), br, label, Tone::Glass, false).clicked() {
            match i {
                0 => actions::disk_management(),
                1 => actions::optimize(),
                _ => {
                    if !refreshing {
                        cx.hub.refresh_disks();
                        st.refresh_at = Some(Instant::now());
                    }
                }
            }
        }
    }
    if !d.disks.is_empty() && right - rect.left() > 150.0 {
        let total: u64 = d.disks.iter().map(|k| k.size).sum();
        let n = d.disks.len();
        let label = format!("{n} disk{} \u{b7} {}", if n == 1 { "" } else { "s" }, marketing(total));
        let g = glass::elided(&p, &label, right - rect.left() - 20.0, glass::font(12.5), text2());
        p.galley(pos2(right + 10.0 - 14.0 - g.size().x, rect.center().y - g.size().y / 2.0), g, text2());
    }
}

pub fn body(ui: &mut Ui, rect: Rect, st: &mut DisksUi, cx: &mut Cx) {
    if !st.env_done {
        st.env_done = true;
        // GLASSBOX_DISKSEL=6 preselects a disk (testing).
        if let Some(n) = std::env::var("GLASSBOX_DISKSEL").ok().and_then(|v| v.trim().parse::<u32>().ok()) {
            show_disk(n);
        }
    }
    let d = cx.view.drives.clone();
    let pend = PENDING.swap(u32::MAX, Ordering::Relaxed);
    if pend != u32::MAX {
        match d.disks.iter().position(|k| k.number == pend) {
            Some(i) => {
                st.select = Some(pend);
                st.scroll_to = Some(i);
            }
            None if d.disks_updated.is_none() => PENDING.store(pend, Ordering::Relaxed),
            None => {}
        }
    }
    if d.disks.is_empty() {
        empty(ui, rect, &d);
        return;
    }
    if let Some(s) = st.select {
        if d.disk(s).is_none() {
            st.select = None;
        }
    }
    if st.select.is_some() {
        st.shown = st.select;
    }
    keys(ui, st, &d);

    let full_w = widgets::DETAIL_W.min(rect.width() * 0.45);
    let target = if st.select.is_some() { full_w } else { 0.0 };
    let dw = ui.ctx().animate_value_with_time(Id::new("stor-disks-detail-w"), target, 0.2);
    let gap = 12.0 * (dw / widgets::DETAIL_W).min(1.0);
    let list_r = Rect::from_min_max(rect.min, pos2(rect.right() - dw - gap, rect.bottom()));
    widgets::panel(ui.painter(), list_r);
    list(ui, list_r, st, &d);
    if dw > 1.0 {
        let visible = Rect::from_min_max(pos2(rect.right() - dw, rect.top()), rect.max);
        widgets::panel(ui.painter(), visible);
        let full = Rect::from_min_size(visible.min, vec2(full_w, rect.height()));
        ui.scope_builder(UiBuilder::new().max_rect(full), |ui| {
            ui.set_clip_rect(visible);
            detail(ui, full, st, cx, &d);
        });
    } else if st.select.is_none() {
        st.shown = None;
    }
}

fn empty(ui: &mut Ui, rect: Rect, d: &Drives) {
    let p = ui.painter().clone();
    widgets::panel(&p, rect);
    let c = rect.center();
    let (title, detail) = if d.disks_updated.is_none() {
        ("Reading physical disks\u{2026}", "Models, partitions and health appear in a moment.")
    } else {
        ("No physical disks found", "Windows didn\u{2019}t report any disks this app can read. Running as administrator may show more.")
    };
    glyphs::drive(&p, c - vec2(0.0, 46.0), 40.0, crate::storage::model::DriveKind::Fixed, Media::Hdd, crate::storage::model::Bus::Sata, text3());
    overview::message(&p, c + vec2(0.0, 10.0), rect.width() - 80.0, title, detail);
}

// ---------------------------------------------------------------- list

fn list(ui: &mut Ui, rect: Rect, st: &mut DisksUi, d: &Drives) {
    let body = Rect::from_min_max(pos2(rect.left(), rect.top() + 6.0), pos2(rect.right(), rect.bottom() - 6.0));
    let n = d.disks.len();
    let sel_index = st.select.and_then(|s| d.disks.iter().position(|k| k.number == s));
    let sel_spring = Id::new("stor-disks-sel");
    if sel_index.is_none() {
        glass::forget_spring(ui.ctx(), sel_spring);
    }
    let mut area = ScrollArea::vertical().id_salt("stor-disks").auto_shrink([false, false]);
    if let Some(target) = st.scroll_to.take() {
        let (offset, view_h) = st.scroll_state;
        let top = target as f32 * ROW_H;
        if top < offset {
            area = area.vertical_scroll_offset(top);
        } else if view_h > ROW_H && top + ROW_H > offset + view_h {
            area = area.vertical_scroll_offset(top + ROW_H - view_h);
        }
    }
    let mut clicked = None;
    let out = ui
        .scope_builder(UiBuilder::new().max_rect(body), |ui| {
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            area.show_rows(ui, ROW_H, n, |ui, range| {
                let content_top = ui.cursor().top() - range.start as f32 * ROW_H;
                let full_w = ui.available_width();
                let left = ui.max_rect().left();
                if let Some(si) = sel_index {
                    let (y, vel) = glass::spring(ui.ctx(), sel_spring, si as f32);
                    let stretch = (vel.abs() * 0.9).min(12.0);
                    widgets::selection_pill(ui.painter(), left, full_w, content_top + y * ROW_H, ROW_H, stretch);
                }
                for i in range {
                    let disk = &d.disks[i];
                    let (r, resp) = ui.allocate_exact_size(vec2(full_w, ROW_H), Sense::click());
                    let selected = Some(i) == sel_index;
                    if resp.hovered() && !selected {
                        widgets::row_hover(ui.painter(), r);
                    }
                    if i + 1 < n && !selected && Some(i + 1) != sel_index {
                        widgets::hline(ui.painter(), r.left() + PAD, r.right() - PAD, r.bottom());
                    }
                    paint_row(ui, r, disk, d, selected);
                    if resp.hovered() {
                        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                    }
                    if resp.clicked() {
                        clicked = Some(disk.number);
                    }
                }
            })
        })
        .inner;
    st.scroll_state = (out.state.offset.y, out.inner_rect.height());
    if let Some(nr) = clicked {
        st.select = Some(nr);
    }
}

fn paint_row(ui: &mut Ui, r: Rect, disk: &Disk, d: &Drives, selected: bool) {
    let p = ui.painter().clone();
    let badge = Rect::from_min_size(pos2(r.left() + PAD, r.top() + 14.0), vec2(42.0, 42.0));
    glyphs::drive_badge(&p, badge, crate::storage::model::DriveKind::Fixed, disk.media, disk.bus);
    let tx = badge.right() + 14.0;

    // Live activity block on the right.
    let w = r.width();
    let act_w = if w >= 900.0 { 330.0 } else if w >= 640.0 { 200.0 } else if w >= 470.0 { 52.0 } else { 0.0 };
    let act = Rect::from_min_max(pos2(r.right() - PAD - act_w, r.top() + 12.0), pos2(r.right() - PAD, r.top() + 58.0));
    if act_w > 0.0 {
        activity(&p, act, disk);
    }

    // Health + temperature, right-aligned before the activity block.
    let mut info_right = if act_w > 0.0 { act.left() - 22.0 } else { r.right() - PAD };
    let (htxt, hcol, hglow) = health_chip(disk);
    let hw = p.layout_no_wrap(htxt.to_owned(), glass::font_sb(11.0), TEXT).size().x + 16.0;
    let title_min = 150.0;
    let chips_fit = info_right - hw - tx >= title_min;
    if chips_fit {
        let cr = widgets::chip(&p, pos2(info_right - hw, r.top() + 24.0), htxt, hcol, hglow);
        if disk.health.needs_admin && disk.health.status == HealthStatus::Unknown && ui.rect_contains_pointer(cr) {
            tip(ui, "Windows only shares drive health (SMART / NVMe health log) with apps running as administrator.");
        }
        if let Some(t) = disk.temperature_c.filter(|t| t.is_finite()) {
            let tc = temp_color(disk, t);
            let s = format!("{t:.0} \u{b0}C");
            let g = p.layout_no_wrap(s, glass::font_sb(12.5), TEXT);
            let gx = info_right - g.size().x;
            let gy = r.top() + 45.0 - g.size().y / 2.0;
            glyphs::thermometer(&p, pos2(gx - 9.0, r.top() + 45.0), 14.0, rgba(tc, 255));
            p.galley(pos2(gx, gy), g, TEXT);
        }
        info_right = cr.left() - 14.0;
    } else {
        // Too narrow for chips: a status dot next to the title carries the health color.
        info_right -= 4.0;
    }

    // Title + subtitle.
    let model = if disk.model.trim().is_empty() { format!("Disk {}", disk.number) } else { disk.model.trim().to_owned() };
    let mut tmax = info_right - tx;
    if !chips_fit {
        tmax -= 14.0;
    }
    let g = glass::elided(&p, &model, tmax, glass::font_sb(14.5), TEXT);
    let title_end = tx + g.size().x;
    p.galley(pos2(tx, r.top() + 15.0), g, TEXT);
    if !chips_fit {
        widgets::status_dot(&p, pos2(title_end + 9.0, r.top() + 24.0), hcol, true);
    }
    let sub = format!("{} \u{b7} {} \u{b7} Disk {}", disk.kind_label(), marketing(disk.size), disk.number);
    let g = glass::elided(&p, &sub, info_right - tx, glass::font(12.5), text2());
    p.galley(pos2(tx, r.top() + 36.0), g, text2());

    // Partition map.
    let bar = Rect::from_min_max(pos2(r.left() + PAD, r.top() + 70.0), pos2(r.right() - PAD, r.top() + 70.0 + 30.0));
    partition_map(ui, &p, bar, disk, d, selected);
}

fn activity(p: &Painter, act: Rect, disk: &Disk) {
    let active = finite(disk.active).min(100.0);
    let rc = pos2(act.right() - 21.0, act.center().y);
    let col = glass::heat(active);
    ring(p, rc, 17.0, 4.5, active / 100.0, col);
    p.text(rc, Align2::CENTER_CENTER, format!("{active:.0}%"), glass::font_sb(10.5), TEXT);
    if act.width() < 150.0 {
        return;
    }
    // Rates + latency.
    let vals_w = 116.0;
    let vx = rc.x - 21.0 - 14.0 - vals_w;
    let lines = [
        ("R", fmt::rate(disk.read_ps), Some(READ)),
        ("W", fmt::rate(disk.write_ps), Some(WRITE)),
        ("", format!("{} latency", fmt::ms(Some(finite(disk.latency_ms)))), None),
    ];
    for (i, (k, v, c)) in lines.iter().enumerate() {
        let y = act.top() + 7.0 + i as f32 * 16.0;
        match c {
            Some(c) => {
                dot_small(p, pos2(vx + 3.0, y), *c);
                p.text(pos2(vx + 11.0, y), Align2::LEFT_CENTER, *k, glass::font(11.5), text3());
                p.text(pos2(vx + vals_w, y), Align2::RIGHT_CENTER, v, glass::font_sb(12.0), TEXT);
            }
            None => {
                p.text(pos2(vx + vals_w, y), Align2::RIGHT_CENTER, v, glass::font(11.5), text3());
            }
        }
    }
    // Read / write sparkline.
    let spark_w = vx - 18.0 - act.left();
    if spark_w >= 70.0 {
        let sr = Rect::from_min_max(pos2(act.left(), act.top() + 4.0), pos2(vx - 18.0, act.bottom() - 2.0));
        let rh: Vec<f32> = disk.read_hist.iter().map(|v| finite(*v)).collect();
        let wh: Vec<f32> = disk.write_hist.iter().map(|v| finite(*v)).collect();
        let max = rh.iter().chain(wh.iter()).copied().fold(512.0 * 1024.0, f32::max) * 1.15;
        p.line_segment([pos2(sr.left(), sr.bottom()), pos2(sr.right(), sr.bottom())], Stroke::new(1.0, white(14)));
        glass::sparkline(p, sr, &wh, max, STOR_HIST, WRITE);
        glass::sparkline(p, sr, &rh, max, STOR_HIST, READ);
    }
}

// ---------------------------------------------------------------- partition map

struct Seg {
    len: u64,
    kind: SegKind,
    letter: Option<char>,
    /// Used fraction of the volume on it (letter volumes).
    used: Option<f32>,
    label: String,
    /// Longer label when there is room ("Media (M:)").
    long: Option<String>,
    detail: String,
}

#[derive(Clone, Copy, PartialEq)]
enum SegKind {
    Volume,
    Efi,
    Msr,
    Recovery,
    Unallocated,
    Data,
    Other,
    Unknown,
}

fn seg_color(k: SegKind, used: Option<f32>) -> Rgb {
    match k {
        SegKind::Volume => glyphs::fill_color(used.unwrap_or(0.0)),
        SegKind::Efi => glass::PURPLE,
        SegKind::Msr => (142, 142, 152),
        SegKind::Recovery => (64, 200, 180),
        SegKind::Data => (120, 150, 200),
        SegKind::Other | SegKind::Unknown | SegKind::Unallocated => (130, 130, 140),
    }
}

/// Segments of a disk's partition map, falling back to the volumes known to live on it when the
/// partition table can't be read (it needs administrator rights on some systems).
fn segments(disk: &Disk, d: &Drives) -> Vec<Seg> {
    let vol_of = |l: Option<char>| l.and_then(|l| d.volumes.iter().find(|v| v.letter == Some(l)));
    let mut out = Vec::new();
    if !disk.partitions.is_empty() {
        for p in &disk.partitions {
            let size_s = size(p.length);
            let (kind, label, detail) = match &p.kind {
                PartKind::Efi => (SegKind::Efi, "EFI".to_owned(), format!("EFI system partition \u{b7} {size_s}\nStarts Windows; has no drive letter.")),
                PartKind::Msr => (SegKind::Msr, "MSR".to_owned(), format!("Microsoft reserved \u{b7} {size_s}\nUsed internally by Windows.")),
                PartKind::Recovery => (SegKind::Recovery, "Recovery".to_owned(), format!("Recovery partition \u{b7} {size_s}\nWindows Recovery Environment.")),
                PartKind::Unallocated => (SegKind::Unallocated, "Unallocated".to_owned(), format!("Unallocated \u{b7} {size_s}\nNot part of any partition. Disk Management can use it.")),
                PartKind::Other(s) => (SegKind::Other, s.clone(), format!("{s} \u{b7} {size_s}")),
                PartKind::Data => match (p.letter, vol_of(p.letter)) {
                    (Some(l), Some(v)) => (
                        SegKind::Volume,
                        format!("{l}:"),
                        format!("{} \u{b7} {}\n{} used \u{b7} {} free ({:.0}% full)", v.display_name(), size(p.length), size(v.used()), size(v.free), v.fill() * 100.0),
                    ),
                    (Some(l), None) => (SegKind::Volume, format!("{l}:"), format!("{l}: \u{b7} {size_s}")),
                    (None, _) => {
                        let name = if p.label.is_empty() { "Data".to_owned() } else { p.label.clone() };
                        (SegKind::Data, name.clone(), format!("{name} \u{b7} {size_s}\nNo drive letter."))
                    }
                },
            };
            let used = if kind == SegKind::Volume { vol_of(p.letter).map(|v| v.fill()) } else { None };
            let long = if kind == SegKind::Volume { vol_of(p.letter).map(|v| v.display_name()) } else { None };
            out.push(Seg { len: p.length, kind, letter: p.letter, used, label, long, detail });
        }
        return out;
    }
    let mut known = 0u64;
    for v in d.volumes.iter().filter(|v| v.disks.contains(&disk.number) && v.total > 0) {
        known += v.total;
        out.push(Seg {
            len: v.total,
            kind: SegKind::Volume,
            letter: v.letter,
            used: Some(v.fill()),
            label: v.short_name(),
            long: Some(v.display_name()),
            detail: format!("{} \u{b7} {}\n{} used \u{b7} {} free", v.display_name(), size(v.total), size(v.used()), size(v.free)),
        });
    }
    let rest = disk.size.saturating_sub(known);
    if rest > disk.size / 200 || out.is_empty() {
        out.push(Seg {
            len: rest.max(1),
            kind: SegKind::Unknown,
            letter: None,
            used: None,
            label: if out.is_empty() { "Partition layout unavailable".to_owned() } else { "Other".to_owned() },
            long: None,
            detail: format!("{} not accounted for by lettered volumes\n(the partition table needs administrator rights to read)", size(rest)),
        });
    }
    out
}

fn partition_map(ui: &mut Ui, p: &Painter, bar: Rect, disk: &Disk, d: &Drives, selected: bool) {
    let segs = segments(disk, d);
    let gap = 3.0;
    let lens: Vec<f64> = segs.iter().map(|s| s.len as f64).collect();
    let widths = spread(&lens, bar.width(), gap, 7.0);
    let mut x = bar.left();
    let rad = 8.0f32;
    for (s, w) in segs.iter().zip(widths) {
        let seg = Rect::from_min_size(pos2(x, bar.top()), vec2(w, bar.height()));
        x += w + gap;
        // Layer-aware (unlike the raw pointer position): a popover above the bar hides it from the pointer.
        let hot = ui.rect_contains_pointer(seg.expand2(vec2(gap / 2.0, 2.0)));
        let rr = rad.min(seg.width() / 2.0);
        let col = seg_color(s.kind, s.used);
        match s.kind {
            SegKind::Unallocated | SegKind::Unknown => {
                glass::gradient_rrect(p, seg, rr, white(if hot { 12 } else { 6 }), white(2));
                let hp = p.with_clip_rect(seg.shrink(1.0).intersect(p.clip_rect()));
                let mut hx = seg.left() - seg.height();
                while hx < seg.right() {
                    hp.line_segment([pos2(hx, seg.bottom()), pos2(hx + seg.height(), seg.top())], Stroke::new(1.0, white(if hot { 30 } else { 18 })));
                    hx += 7.0;
                }
                glass::rim(p, seg, rr, 0.55);
            }
            _ => {
                let base_a = if s.kind == SegKind::Volume { 46 } else { 64 };
                glass::gradient_rrect(p, seg, rr, rgba(col, base_a + if hot { 22 } else { 0 }), rgba(col, base_a / 2));
                if let Some(u) = s.used.filter(|u| u.is_finite() && *u > 0.0) {
                    let f = Rect::from_min_size(seg.min, vec2(seg.width() * u.min(1.0), seg.height()));
                    glass::glow(p, f, rr, rgba(col, if hot || selected { 90 } else { 60 }), 12.0);
                    glass::gradient_rrect(p, f, rr, rgba(glass::lerp_rgb(col, (255, 255, 255), 0.3), 215), rgba(col, 150));
                }
                let hl = Rect::from_min_max(seg.min + vec2(2.0, 1.5), pos2(seg.right() - 2.0, seg.top() + seg.height() * 0.42));
                if hl.width() > 4.0 {
                    glass::gradient_rrect(p, hl, rr * 0.7, white(50), white(0));
                }
                glass::rim_tinted(p, seg, rr, if hot { 1.25 } else { 0.8 }, Some((col, 0.3)));
            }
        }
        // Label inside when it fits: "C:  931 GB" → "C:" → nothing.
        let main_col = match s.kind {
            SegKind::Unallocated | SegKind::Unknown => text2(),
            _ => TEXT,
        };
        let sg = p.layout_no_wrap(size(s.len), glass::font(11.0), text2());
        let cy = seg.center().y;
        let room = seg.width() - 16.0;
        let lg = s.long.as_ref().map(|l| p.layout_no_wrap(l.clone(), glass::font_sb(11.5), main_col));
        let ng = p.layout_no_wrap(s.label.clone(), glass::font_sb(11.5), main_col);
        if let Some(lg) = lg.filter(|lg| lg.size().x + 7.0 + sg.size().x <= room) {
            p.galley(pos2(seg.left() + 8.0, cy - lg.size().y / 2.0), lg.clone(), main_col);
            p.galley(pos2(seg.left() + 8.0 + lg.size().x + 7.0, cy - sg.size().y / 2.0), sg, text2());
        } else if ng.size().x + 7.0 + sg.size().x <= room {
            p.galley(pos2(seg.left() + 8.0, cy - ng.size().y / 2.0), ng.clone(), main_col);
            p.galley(pos2(seg.left() + 8.0 + ng.size().x + 7.0, cy - sg.size().y / 2.0), sg, text2());
        } else if ng.size().x <= room {
            p.galley(pos2(seg.left() + 8.0, cy - ng.size().y / 2.0), ng, main_col);
        } else if s.letter.is_some() && seg.width() >= 22.0 {
            let l = format!("{}", s.letter.unwrap_or('?'));
            p.text(seg.center(), Align2::CENTER_CENTER, l, glass::font_sb(11.0), main_col);
        }
        if hot {
            tip(ui, &s.detail);
        }
    }
}

// ---------------------------------------------------------------- detail panel

fn detail(ui: &mut Ui, rect: Rect, st: &mut DisksUi, cx: &mut Cx, d: &Drives) {
    let Some(n) = st.shown else {
        return;
    };
    let Some(disk) = d.disk(n) else {
        return;
    };
    let inner = rect.shrink2(vec2(18.0, 16.0));
    let painter = ui.painter_at(rect);
    let badge = Rect::from_min_size(inner.min + vec2(0.0, 2.0), vec2(40.0, 40.0));
    glyphs::drive_badge(&painter, badge, crate::storage::model::DriveKind::Fixed, disk.media, disk.bus);
    let tx = badge.right() + 12.0;
    let close_r = Rect::from_center_size(pos2(inner.right() - 8.0, inner.top() + 10.0), vec2(24.0, 24.0));
    let close = ui.interact(close_r, Id::new("stor-disks-close"), Sense::click());
    glass::close_glyph(&painter, close_r.center(), close.hovered());
    if close.clicked() {
        st.select = None;
        return;
    }
    let model = if disk.model.trim().is_empty() { format!("Disk {}", disk.number) } else { disk.model.trim().to_owned() };
    let g = glass::elided(&painter, &model, close_r.left() - 8.0 - tx, glass::font_sb(17.0), TEXT);
    painter.galley(pos2(tx, badge.top() - 1.0), g, TEXT);
    let sub = format!("Disk {} \u{b7} {} \u{b7} {}", disk.number, disk.kind_label(), marketing(disk.size));
    let g = glass::elided(&painter, &sub, inner.right() - tx - 4.0, glass::font(12.5), text2());
    painter.galley(pos2(tx, badge.top() + 23.0), g, text2());

    let btn_h = 32.0;
    let buttons_top = inner.bottom() - btn_h;
    let body = Rect::from_min_max(pos2(inner.left(), badge.bottom() + 16.0), pos2(inner.right() + 8.0, buttons_top - 12.0));
    if body.height() > 20.0 {
        ui.scope_builder(UiBuilder::new().max_rect(body), |ui| {
            ui.set_clip_rect(body.intersect(rect));
            ScrollArea::vertical()
                .id_salt(("stor-disks-detail", n))
                .auto_shrink([false, false])
                .show(ui, |ui| detail_body(ui, disk, d, cx));
        });
    }
    let half = (inner.width() - 8.0) / 2.0;
    let b1 = Rect::from_min_size(pos2(inner.left(), buttons_top), vec2(half, btn_h));
    let b2 = Rect::from_min_size(pos2(inner.left() + half + 8.0, buttons_top), vec2(half, btn_h));
    if glass::pill_button(ui, Id::new("stor-disks-opt"), b1, "Optimize", Tone::Glass, false).clicked() {
        actions::optimize();
    }
    if glass::pill_button(ui, Id::new("stor-disks-dm"), b2, "Disk Management", Tone::Glass, false).clicked() {
        actions::disk_management();
    }
}

fn detail_body(ui: &mut Ui, disk: &Disk, d: &Drives, cx: &mut Cx) {
    let w = ui.available_width() - 8.0;
    let painter = ui.painter().clone();
    let h = &disk.health;

    // Health hero: status and temperature.
    let (r, _) = ui.allocate_exact_size(vec2(w, 64.0), Sense::hover());
    let (status, col) = health_status(disk);
    glass::caps(&painter, r.min, "Health", text2());
    let sc = pos2(r.left() + 12.0, r.top() + 36.0);
    let has_status = h.status != HealthStatus::Unknown;
    glyphs::shield(&painter, sc, 22.0, has_status && h.status == HealthStatus::Healthy, rgba(col, 255));
    if has_status {
        glass::glow(&painter, Rect::from_center_size(sc, vec2(18.0, 18.0)), 9.0, rgba(col, 60), 16.0);
    }
    let sg = glass::elided(&painter, status, w * 0.55, glass::font_sb(19.0), if has_status { glass::lerp_color(rgba(col, 255), Color32::WHITE, 0.35) } else { text2() });
    painter.galley(pos2(sc.x + 18.0, sc.y - sg.size().y / 2.0), sg, TEXT);
    if let Some(t) = disk.temperature_c.filter(|t| t.is_finite()) {
        let tc = temp_color(disk, t);
        glass::caps(&painter, pos2(r.right() - 84.0, r.top()), "Temperature", text2());
        let tg = painter.layout_no_wrap(format!("{t:.0}\u{b0}"), glass::font_sb(22.0), TEXT);
        let tx = r.right() - tg.size().x;
        glyphs::thermometer(&painter, pos2(tx - 11.0, sc.y), 17.0, rgba(tc, 255));
        painter.galley(pos2(tx, sc.y - tg.size().y / 2.0), tg, TEXT);
    }
    if let Some(note) = &h.note {
        let g = para(&painter, note, w, glass::font(12.0), text2(), 3);
        let (r, _) = ui.allocate_exact_size(vec2(w, g.size().y + 6.0), Sense::hover());
        painter.galley(r.min, g, text2());
    }

    // NVMe wear and spare.
    if let Some(wear) = h.wear_percent {
        ui.add_space(6.0);
        let (r, _) = ui.allocate_exact_size(vec2(w, 40.0), Sense::hover());
        glass::caps(&painter, r.min, "Wear", text2());
        let wcol = if wear >= 90 { glass::RED } else if wear >= 70 { glass::ORANGE } else { glass::GREEN };
        painter.text(pos2(r.right(), r.top() + 6.0), Align2::RIGHT_CENTER, format!("{wear}% of rated life used"), glass::font_sb(12.0), TEXT);
        let bar = Rect::from_min_size(pos2(r.left(), r.top() + 20.0), vec2(w, 10.0));
        widgets::progress(&painter, bar, (wear as f32 / 100.0).max(0.012), wcol);
    }
    if h.needs_admin && h.status == HealthStatus::Unknown {
        ui.add_space(6.0);
        admin_explainer(ui, w, cx.is_admin);
    }

    ui.add_space(4.0);
    widgets::divider(ui, w);
    let mut copied = None;
    let mut kv = |ui: &mut Ui, k: &str, val: &str, copy: bool| {
        if widgets::kv(ui, w, k, val, copy).1 {
            ui.ctx().copy_text(val.to_owned());
            copied = Some(format!("{k} copied"));
        }
    };
    let any_health = h.available_spare.is_some()
        || h.power_on_hours.is_some()
        || h.power_cycles.is_some()
        || h.unsafe_shutdowns.is_some()
        || h.media_errors.is_some()
        || h.data_read.is_some()
        || h.data_written.is_some();
    if any_health {
        if let Some(s) = h.available_spare {
            kv(ui, "Available spare", &format!("{s}%"), false);
        }
        if let Some(hrs) = h.power_on_hours {
            kv(ui, "Powered on", &format!("{} h \u{b7} {}", count(hrs), fmt::duration(hrs.saturating_mul(3600))), false);
        }
        if let Some(c) = h.power_cycles {
            kv(ui, "Power cycles", &count(c), false);
        }
        if let Some(c) = h.unsafe_shutdowns {
            kv(ui, "Unsafe shutdowns", &count(c), false);
        }
        if let Some(c) = h.media_errors {
            kv(ui, "Media errors", &count(c), false);
        }
        if let Some(b) = h.data_read {
            kv(ui, "Data read", &decimal(b), false);
        }
        if let Some(b) = h.data_written {
            kv(ui, "Data written", &decimal(b), false);
        }
        widgets::divider(ui, w);
    }

    widgets::section(ui, w, "Device");
    kv(ui, "Model", if disk.model.trim().is_empty() { "Unknown" } else { disk.model.trim() }, true);
    if !disk.serial.trim().is_empty() {
        kv(ui, "Serial", disk.serial.trim(), true);
    }
    if !disk.firmware.trim().is_empty() {
        kv(ui, "Firmware", disk.firmware.trim(), true);
    }
    kv(ui, "Bus", disk.bus.label(), false);
    kv(
        ui,
        "Media",
        match disk.media {
            Media::Ssd => "Solid-state (SSD)",
            Media::Hdd => "Spinning disk (HDD)",
            Media::Unknown => "Unknown",
        },
        false,
    );
    kv(ui, "Size", &format!("{} \u{b7} {}", marketing(disk.size), size(disk.size)), false);
    if let Some(t) = disk.trim {
        kv(ui, "TRIM", if t { "Enabled" } else { "Disabled" }, false);
    }
    kv(
        ui,
        "Partition style",
        match disk.style {
            PartStyle::Gpt => "GPT",
            PartStyle::Mbr => "MBR",
            PartStyle::Raw => "Not initialized",
            PartStyle::Unknown => "Unknown",
        },
        false,
    );
    if let Some(t) = disk.temperature_c.filter(|t| t.is_finite()) {
        let warn = warn_c(disk);
        kv(ui, "Temperature", &format!("{t:.0} \u{b0}C \u{b7} warns at {warn:.0} \u{b0}C"), false);
    }
    if disk.removable {
        kv(ui, "Removable", "Yes", false);
    }

    // Partitions.
    widgets::divider(ui, w);
    widgets::section(ui, w, "Partitions");
    let segs = segments(disk, d);
    let mut goto_letter = None;
    for s in &segs {
        let (r, resp) = ui.allocate_exact_size(vec2(w, 26.0), if s.letter.is_some() { Sense::click() } else { Sense::hover() });
        let col = seg_color(s.kind, s.used);
        let sw = Rect::from_center_size(pos2(r.left() + 6.0, r.center().y), vec2(10.0, 10.0));
        if matches!(s.kind, SegKind::Unallocated | SegKind::Unknown) {
            painter.rect_stroke(sw, 3.0, Stroke::new(1.0, white(70)), egui::StrokeKind::Inside);
        } else {
            glass::glow(&painter, sw, 3.0, rgba(col, 90), 8.0);
            painter.rect_filled(sw, 3.0, rgba(col, 230));
        }
        let name = match s.letter {
            Some(l) => d.volumes.iter().find(|v| v.letter == Some(l)).map_or(format!("{l}:"), |v| v.display_name()),
            None => match s.kind {
                SegKind::Efi => "EFI system".to_owned(),
                SegKind::Msr => "Microsoft reserved".to_owned(),
                SegKind::Recovery => "Recovery".to_owned(),
                _ => s.label.clone(),
            },
        };
        let hot = s.letter.is_some() && resp.hovered();
        let ncol = if s.letter.is_some() { widgets::LINK } else { TEXT };
        let sz = size(s.len);
        let szg = painter.layout_no_wrap(sz, glass::font_sb(12.5), text2());
        let g = glass::elided(&painter, &name, w - 30.0 - szg.size().x - 10.0, glass::font(12.5), ncol);
        let gy = r.center().y - g.size().y / 2.0;
        let gw = g.size().x;
        painter.galley(pos2(r.left() + 20.0, gy), g, ncol);
        painter.galley(pos2(r.right() - szg.size().x, r.center().y - szg.size().y / 2.0), szg, text2());
        if hot {
            painter.line_segment([pos2(r.left() + 20.0, gy + 16.0), pos2(r.left() + 20.0 + gw, gy + 16.0)], Stroke::new(1.0, ncol));
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        if resp.clicked() {
            goto_letter = s.letter;
        }
    }
    if disk.partitions.is_empty() {
        let g = para(&painter, "The full partition table needs administrator rights; only lettered volumes are shown.", w, glass::font(11.5), text3(), 3);
        let (r, _) = ui.allocate_exact_size(vec2(w, g.size().y + 6.0), Sense::hover());
        painter.galley(r.min + vec2(0.0, 4.0), g, text3());
    }

    // Live activity.
    widgets::divider(ui, w);
    widgets::section(ui, w, "Activity");
    kv(ui, "Active time", &fmt::percent(finite(disk.active).min(100.0)), false);
    kv(ui, "Read", &fmt::rate(disk.read_ps), false);
    kv(ui, "Write", &fmt::rate(disk.write_ps), false);
    kv(ui, "Queue length", &format!("{:.2}", finite(disk.queue)), false);
    kv(ui, "Average latency", &fmt::ms(Some(finite(disk.latency_ms))), false);
    let ah: Vec<f32> = disk.active_hist.iter().map(|v| finite(*v).min(100.0)).collect();
    if ah.len() >= 2 {
        ui.add_space(4.0);
        let (r, _) = ui.allocate_exact_size(vec2(w, 54.0), Sense::hover());
        glass::sparkline(&painter, r.shrink2(vec2(0.0, 4.0)), &ah, 100.0, STOR_HIST, glass::heat(ah.last().copied().unwrap_or(0.0).max(20.0)));
    }
    ui.add_space(8.0);
    if let Some(m) = copied {
        cx.toast(m, false);
    }
    if let Some(l) = goto_letter {
        overview::show_volume(l);
        cx.goto = Some(SPage::Overview);
    }
}

fn admin_explainer(ui: &mut Ui, w: f32, is_admin: bool) {
    let painter = ui.painter().clone();
    let text = if is_admin {
        "This drive didn\u{2019}t report health data. Some USB enclosures and RAID controllers hide SMART from Windows."
    } else {
        "Windows only shares SMART / NVMe health with apps running as administrator. Use \u{201c}Run as administrator\u{201d} on the Processes tab to see wear, error counters and power-on time."
    };
    let g = para(&painter, text, w - 50.0, glass::font(12.0), text2(), 6);
    let (r, _) = ui.allocate_exact_size(vec2(w, g.size().y + 22.0), Sense::hover());
    glass::material(
        &painter,
        r,
        14.0,
        &glass::Mat {
            fill: (10, 4),
            tint: Some((glass::BLUE, 0.05)),
            edge_tint: Some((glass::BLUE, 0.3)),
            band: 6.0,
            band_strength: 0.8,
            rim: 0.8,
            shadow: None,
            spot: 0,
            spill: None,
        },
    );
    glyphs::shield(&painter, pos2(r.left() + 20.0, r.top() + 22.0), 20.0, false, rgba(glass::TEAL, 230));
    painter.galley(pos2(r.left() + 38.0, r.top() + 11.0), g, text2());
}

// ---------------------------------------------------------------- keyboard

fn keys(ui: &mut Ui, st: &mut DisksUi, d: &Drives) {
    let ctx = ui.ctx().clone();
    if ctx.wants_keyboard_input() {
        return;
    }
    let (esc, up, down, enter, home, end) = ctx.input(|i| {
        (
            i.key_pressed(Key::Escape),
            i.key_pressed(Key::ArrowUp),
            i.key_pressed(Key::ArrowDown),
            i.key_pressed(Key::Enter),
            i.key_pressed(Key::Home),
            i.key_pressed(Key::End),
        )
    });
    if esc {
        st.select = None;
    }
    let n = d.disks.len();
    if n == 0 {
        return;
    }
    let cur = st.select.and_then(|s| d.disks.iter().position(|k| k.number == s));
    if up || down || home || end || (enter && cur.is_none()) {
        let next = if home {
            0
        } else if end {
            n - 1
        } else {
            match (cur, up) {
                (None, _) => 0,
                (Some(c), true) => c.saturating_sub(1),
                (Some(c), false) if down => (c + 1).min(n - 1),
                (Some(c), false) => c,
            }
        };
        st.select = Some(d.disks[next].number);
        st.scroll_to = Some(next);
    }
}

// ---------------------------------------------------------------- helpers

fn warn_c(disk: &Disk) -> f32 {
    disk.temperature_warn_c.filter(|t| t.is_finite() && *t > 20.0).unwrap_or(if disk.media == Media::Hdd { 55.0 } else { 70.0 })
}

fn temp_color(disk: &Disk, t: f32) -> Rgb {
    let warn = warn_c(disk);
    if t >= warn {
        glass::RED
    } else if t >= warn - 8.0 {
        glass::ORANGE
    } else {
        glass::GREEN
    }
}

/// (chip text, tint, glow) for a disk's health.
fn health_chip(disk: &Disk) -> (&'static str, Rgb, bool) {
    match disk.health.status {
        HealthStatus::Healthy => ("Healthy", glass::GREEN, false),
        HealthStatus::Warning => ("Warning", glass::ORANGE, true),
        HealthStatus::Failing => ("Failing", glass::RED, true),
        HealthStatus::Unknown if disk.health.needs_admin => ("Health needs admin", (142, 142, 152), false),
        HealthStatus::Unknown => ("Health unknown", (142, 142, 152), false),
    }
}

fn health_status(disk: &Disk) -> (&'static str, Rgb) {
    match disk.health.status {
        HealthStatus::Healthy => ("Healthy", glass::GREEN),
        HealthStatus::Warning => ("Needs attention", glass::ORANGE),
        HealthStatus::Failing => ("Failing \u{2014} back up now", glass::RED),
        HealthStatus::Unknown if disk.health.needs_admin => ("Needs admin", (142, 142, 152)),
        HealthStatus::Unknown => ("Not reported", (142, 142, 152)),
    }
}

/// Lifetime data volumes are quoted in decimal units by drive makers ("12.4 TB written").
fn decimal(b: u64) -> String {
    let v = b as f64;
    if v >= 1e12 {
        format!("{:.1} TB", v / 1e12)
    } else if v >= 1e9 {
        format!("{:.0} GB", v / 1e9)
    } else {
        fmt::bytes(b)
    }
}


#[cfg(test)]
mod tests {
    use egui::{LayerId, Order};

    use super::super::overview::headless::Headless;
    use super::*;
    use crate::storage::model::Partition;

    /// Hovering a partition shows its tooltip, but not through a popover (the Appearance panel) above it.
    #[test]
    fn partition_hover_respects_overlays() {
        let part = Partition { number: 1, length: 100 << 30, kind: PartKind::Data, label: "Data".into(), ..Default::default() };
        let disk = Disk { number: 7, size: 100 << 30, partitions: vec![part], ..Default::default() };
        let d = Drives::default();
        let bar = Rect::from_min_size(pos2(20.0, 100.0), vec2(500.0, 30.0));
        let tip_layer = LayerId::new(Order::Tooltip, Id::new("stor-tip"));
        let mut probe = |ui: &mut Ui| {
            let p = ui.painter().clone();
            partition_map(ui, &p, bar, &disk, &d, false);
            ui.ctx().graphics(|g| g.get(tip_layer).is_some_and(|l| !l.is_empty()))
        };
        let mut h = Headless::new();
        assert!(h.hover(bar.center(), &mut probe), "a hovered segment shows its tooltip");
        h.cover = Some(Rect::from_center_size(bar.center(), vec2(200.0, 120.0)));
        assert!(!h.hover(bar.center(), &mut probe), "not through a popover drawn above it");
        h.cover = None;
        assert!(h.hover(bar.center(), &mut probe));
    }
}
