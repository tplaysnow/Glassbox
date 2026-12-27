//! Storage ▸ Cleanup: reclaimable space, safe one-click cleanups and Storage Sense automation.
//!
//! Layout: at ≥ 1100 px the item list sits on the left (~60 %) and the hero + Storage Sense column on the
//! right (that column scrolls if the window is short); narrower, everything stacks in one scrolling column.
//! Destructive actions use the Processes tab's two-click confirm. Everything that touches the disk runs on
//! `StorHub` worker threads; this module only reads snapshots and launches things.
//!
//! Screenshot hooks (view state only; they never arm or run anything): GLASSBOX_CLEANUP_SELECT=<id>,
//! GLASSBOX_CLEANUP_EXPAND=<id,id…>.

use std::cmp::Reverse;
use std::collections::HashSet;
use std::f32::consts::{FRAC_PI_2, TAU};
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{
    pos2, vec2, Align, Align2, Color32, Context, CursorIcon, Event, FontId, Galley, Id, Key, Mesh, Painter, PointerButton,
    Pos2, Rect, Response, ScrollArea, Sense, Shape, Stroke, StrokeKind, Ui, UiBuilder, Vec2,
};

use super::Cx;
use crate::fmt;
use crate::glass::{self, rgba, text2, text3, white, Rgb, Tone, GREEN, TEXT};
use crate::netui::widgets;
use crate::storage::model::{Category, CleanAction, CleanItem, CleanupState, Safety, StorageSense};
use crate::storage::{actions, StorHub};
use crate::storui::glyphs;

const CONFIRM_SECS: f32 = 4.0;
/// A confirming click sooner than this after arming is ignored (not re-armed), so one double-click can't
/// arm and confirm before the "Click again…" label has even been read.
/// A confirming click must come at least this long after arming, so a double-click (the user's own
/// Windows double-click time, clamped to 0.45–1 s) can never arm and confirm in one go.
fn confirm_min() -> Duration {
    Duration::from_secs_f32(crate::win::double_click_secs().clamp(0.45, 1.0))
}
/// How long a Storage Sense change may take to show up in the hub before the UI stops predicting it.
const SENSE_WAIT: f32 = 2.5;
/// Storage Sense is read right after the page opens; "not available" is only believed after this.
const SENSE_LOAD: Duration = Duration::from_secs(2);
/// Confirm key for "Clean safe items".
const ALL: &str = "\u{1}all";
const WIDE: f32 = 1100.0;
const GAP: f32 = 12.0;
const PAD: f32 = 18.0;
const HERO_H: f32 = 246.0;
/// The hero grows (bigger ring, more legend rows) when the right column has room to spare.
const HERO_MAX: f32 = 340.0;
/// Typical Storage Sense card height, used to size the hero without coupling it to the card's animation.
const SENSE_EST: f32 = 404.0;
const RING_D: f32 = 120.0;
const ROW_H: f32 = 64.0;
const RESULT_H: f32 = 18.0;
const PATH_H: f32 = 28.0;
const SB_TOP: f32 = 10.0;
const SB_GROUP: f32 = 58.0;
const SB_TOGGLE: f32 = 44.0;
const SB_H: f32 = SB_TOP + SB_GROUP + SB_TOGGLE + SB_GROUP * 2.0 + 46.0;
const FRAME: Duration = Duration::from_millis(33);
const SECTIONS: [Safety; 3] = [Safety::Safe, Safety::Review, Safety::System];
const GOOD: Color32 = Color32::from_rgb(150, 235, 170);
const BAD: Color32 = Color32::from_rgb(255, 176, 168);
const GIB: f32 = 1024.0 * 1024.0 * 1024.0;

#[derive(Default)]
pub struct CleanupUi {
    /// Armed two-click confirmation: item id (or `ALL`), when it was armed, and what its label showed
    /// (see [`stake`]); the arm is dropped as soon as that changes.
    confirm: Option<(String, Instant, Stake)>,
    expanded: HashSet<String>,
    /// Keyboard/click selection (item id).
    selected: Option<String>,
    /// Scroll the selected row into view (after keyboard navigation).
    scroll_sel: bool,
    /// Items started by "Clean safe items" that are still running.
    batch: HashSet<String>,
    /// Row order, frozen after each scan (largest first) so rows don't jump while they're cleaned.
    order: Vec<String>,
    order_for: Option<Instant>,
    /// Storage Sense change in flight: (wanted, value before, sent at), plus the next one to send.
    sense_pending: Option<(StorageSense, StorageSense, Instant)>,
    sense_queued: Option<StorageSense>,
    first_seen: Option<Instant>,
    /// Content heights measured last frame (cards inside scrolling columns).
    list_h: f32,
    /// Where the item list was last frame (re-sorting waits while the pointer is over it).
    list_rect: Option<Rect>,
    sense_h: f32,
    env_done: bool,
}

impl CleanupUi {
    fn begin(&mut self, ctx: &Context, c: &CleanupState, admin: bool) {
        if !self.env_done {
            self.env_done = true;
            let var = |k: &str| std::env::var(k).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
            if let Some(v) = var("GLASSBOX_CLEANUP_SELECT") {
                self.selected = Some(v);
            }
            if let Some(v) = var("GLASSBOX_CLEANUP_EXPAND") {
                self.expanded.extend(v.split(',').map(|s| s.trim().to_owned()));
            }
        }
        if self.first_seen.is_none() {
            self.first_seen = Some(Instant::now());
            ctx.request_repaint_after(SENSE_LOAD + Duration::from_millis(50));
        }
        if let Some((key, t, was)) = &self.confirm {
            let left = CONFIRM_SECS - t.elapsed().as_secs_f32();
            // A size changed under the armed label (e.g. the Recycle Bin is being re-measured after Space put
            // something in it): the next click must arm again with the new numbers, never confirm the old ones.
            if left <= 0.0 || stake(c, key, admin) != Some(*was) {
                self.confirm = None;
            } else {
                ctx.request_repaint_after(Duration::from_secs_f32(left + 0.05));
            }
        }
        // `run_cleanup` marks items busy synchronously, so anything not busy any more has finished.
        self.batch.retain(|id| c.items.iter().any(|i| &i.id == id && i.busy));
        if !c.items.is_empty() {
            self.expanded.retain(|id| c.items.iter().any(|i| &i.id == id));
            if self.selected.as_ref().is_some_and(|s| !c.items.iter().any(|i| &i.id == s)) {
                self.selected = None;
            }
        }
    }

    fn confirming(&self, id: &str) -> bool {
        self.armed(id).is_some()
    }

    /// How long ago `id` was armed, while its arm is live.
    fn armed(&self, id: &str) -> Option<Duration> {
        match &self.confirm {
            Some((c, t, _)) if c == id && t.elapsed().as_secs_f32() < CONFIRM_SECS => Some(t.elapsed()),
            _ => None,
        }
    }

    /// A [`deliberate`] click on the two-click confirm `key`: arms it (with what its label shows now), is
    /// ignored while the arm is younger than [`confirm_min`], or disarms and returns true: act now.
    fn confirm_click(&mut self, key: &str, now: Option<Stake>) -> bool {
        match confirm_step(self.armed(key)) {
            Step::Arm => {
                self.confirm = now.map(|s| (key.to_owned(), Instant::now(), s));
                false
            }
            Step::Wait => false,
            Step::Go => {
                self.confirm = None;
                true
            }
        }
    }

    /// Item indices in on-screen order: grouped by section; within a section discovery order while
    /// measuring, then largest first (frozen until the next scan). The re-sort never happens under the
    /// user's pointer or while a confirmation is armed, and rows glide to their new places.
    fn display_order(&mut self, c: &CleanupState, ctx: &Context) -> Vec<usize> {
        let pointer_on_list = match (ctx.pointer_hover_pos(), self.list_rect) {
            (Some(p), Some(r)) => r.contains(p),
            _ => false,
        };
        let defer = pointer_on_list || self.confirm.is_some();
        if !c.scanning && c.updated.is_some() && self.order_for != c.updated && !defer {
            let mut idx: Vec<usize> = (0..c.items.len()).collect();
            idx.sort_by_key(|&i| Reverse(c.items[i].size.unwrap_or(0)));
            self.order = idx.iter().map(|&i| c.items[i].id.clone()).collect();
            self.order_for = c.updated;
        }
        // Until the first scan finishes, discovery order; after that the last sorted order holds
        // (a rescan doesn't shuffle the list while it measures) and new items follow in discovery order.
        let mut out = Vec::with_capacity(c.items.len());
        for s in SECTIONS {
            let mut v: Vec<usize> = (0..c.items.len()).filter(|&i| c.items[i].safety == s).collect();
            if !self.order.is_empty() {
                v.sort_by_key(|&i| (self.order.iter().position(|o| *o == c.items[i].id).unwrap_or(usize::MAX), i));
            }
            out.extend(v);
        }
        out
    }

    /// The Storage Sense settings to show: the live value, or a change that is still being written.
    fn sense_shown(&mut self, live: &StorageSense, ctx: &Context, hub: &StorHub) -> StorageSense {
        if let Some((want, base, at)) = &self.sense_pending {
            let left = SENSE_WAIT - at.elapsed().as_secs_f32();
            if live == base && left > 0.0 {
                ctx.request_repaint_after(Duration::from_secs_f32(left + 0.05));
                return self.sense_queued.clone().unwrap_or_else(|| want.clone());
            }
            self.sense_pending = None;
            if let Some(q) = self.sense_queued.take() {
                if &q != live {
                    self.sense_pending = Some((q.clone(), live.clone(), Instant::now()));
                    hub.set_sense(q.clone());
                    ctx.request_repaint_after(Duration::from_secs_f32(SENSE_WAIT + 0.05));
                    return q;
                }
            }
        }
        live.clone()
    }

    /// Writes go one at a time so a fast second click can't race the first write.
    fn send_sense(&mut self, new: StorageSense, live: &StorageSense, hub: &StorHub, ctx: &Context) {
        if self.sense_pending.is_some() {
            self.sense_queued = Some(new);
        } else {
            self.sense_pending = Some((new.clone(), live.clone(), Instant::now()));
            hub.set_sense(new);
        }
        ctx.request_repaint();
    }
}

// ---------------------------------------------------------------------------------------------- two-click confirm

/// What a deliberate click on a two-click confirm does.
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

/// What an armed confirm stands for: (bytes it deletes, of which in the Recycle Bin).
type Stake = (u64, u64);

/// What the confirm `key` (an item id or `ALL`) would delete right now, or None when it can't be
/// confirmed (nothing to delete, or a size is still being measured).
fn stake(c: &CleanupState, key: &str, admin: bool) -> Option<Stake> {
    let bin = |i: &CleanItem| if i.action == CleanAction::EmptyRecycleBin { i.size.unwrap_or(0) } else { 0 };
    if key == ALL {
        let targets = safe_targets(c, admin);
        if stale(c) || targets.is_empty() {
            return None;
        }
        return Some((targets.iter().filter_map(|i| i.size).sum(), targets.iter().map(|i| bin(i)).sum()));
    }
    let it = c.items.iter().find(|i| i.id == key)?;
    it.size.filter(|s| *s > 0).map(|s| (s, bin(it)))
}

/// A Safe item's size is unknown right now — measuring, or the Recycle Bin being re-measured after Space
/// moved something into it. "Clean safe items" waits, so its confirmation shows what will really go.
fn stale(c: &CleanupState) -> bool {
    c.items.iter().any(|i| i.safety == Safety::Safe && destructive(i.action) && i.size.is_none())
}

// ---------------------------------------------------------------------------------------------- toolbar

pub fn toolbar(ui: &mut Ui, rect: Rect, st: &mut CleanupUi, cx: &mut Cx) {
    let c = cx.view.cleanup.clone();
    let p = ui.painter().clone();
    let t = ui.input(|i| i.time);
    let bw = 104.0;
    let br = Rect::from_min_size(pos2(rect.right() - bw, rect.top() + 2.0), vec2(bw, rect.height() - 4.0));
    let pending = c.scanning || c.updated.is_none();
    if pending {
        pill_off(&p, br, "Scanning\u{2026}", Some(t));
    } else if glass::pill_button(ui, Id::new("cl-rescan"), br, "Rescan", Tone::Glass, false).clicked() {
        st.confirm = None;
        cx.hub.scan_cleanup();
    }
    let n = c.items.len();
    let measured = c.items.iter().filter(|i| i.size.is_some()).count();
    let total: u64 = c.items.iter().filter_map(|i| i.size).sum();
    let text = if pending {
        if n == 0 { "Looking for things to clean\u{2026}".to_owned() } else { format!("Measuring {measured} of {n} items\u{2026}") }
    } else if n == 0 {
        if c.updated.is_some() { "Nothing to clean up".to_owned() } else { String::new() }
    } else {
        format!("{n} item{} \u{b7} {} found", if n == 1 { "" } else { "s" }, fmt::bytes(total))
    };
    let avail = br.left() - 14.0 - rect.left();
    if avail > 60.0 && !text.is_empty() {
        let g = glass::elided(&p, &text, avail, glass::font(12.5), text2());
        p.galley(pos2(br.left() - 14.0 - g.size().x, rect.center().y - g.size().y / 2.0), g, text2());
    }
}

// ---------------------------------------------------------------------------------------------- body

pub fn body(ui: &mut Ui, rect: Rect, st: &mut CleanupUi, cx: &mut Cx) {
    let c = cx.view.cleanup.clone();
    let ctx = ui.ctx().clone();
    st.begin(&ctx, &c, cx.is_admin);
    let nav = st.display_order(&c, &ctx);
    keys(ui, st, &c, &nav);

    if rect.width() >= WIDE {
        let right_w = (rect.width() * 0.4).clamp(430.0, 540.0);
        let list_r = Rect::from_min_max(rect.min, pos2(rect.right() - right_w - GAP, rect.bottom()));
        let col = Rect::from_min_max(pos2(list_r.right() + GAP, rect.top()), rect.max);
        list_panel(ui, list_r, st, cx, &c, &nav);
        ui.scope_builder(UiBuilder::new().max_rect(col), |ui| {
            ScrollArea::vertical().id_salt("cl-col").auto_shrink([false, false]).show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                let w = ui.available_width();
                let hero_h = (col.height() - GAP - SENSE_EST).clamp(HERO_H, HERO_MAX);
                let (hr, _) = ui.allocate_exact_size(vec2(w, hero_h), Sense::hover());
                hero(ui, hr, st, cx, &c);
                ui.add_space(GAP);
                sense_card(ui, w, (col.height() - hero_h - GAP).max(0.0), st, cx);
            });
        });
    } else {
        ui.scope_builder(UiBuilder::new().max_rect(rect), |ui| {
            ScrollArea::vertical().id_salt("cl-one").auto_shrink([false, false]).show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                let w = ui.available_width();
                let (hr, _) = ui.allocate_exact_size(vec2(w, HERO_H), Sense::hover());
                hero(ui, hr, st, cx, &c);
                ui.add_space(GAP);
                list_card(ui, w, st, cx, &c, &nav);
                ui.add_space(GAP);
                sense_card(ui, w, 0.0, st, cx);
            });
        });
    }
}

fn keys(ui: &Ui, st: &mut CleanupUi, c: &CleanupState, nav: &[usize]) {
    if ui.ctx().wants_keyboard_input() {
        return;
    }
    let (up, down, enter, esc) = ui.input(|i| {
        (i.key_pressed(Key::ArrowUp), i.key_pressed(Key::ArrowDown), i.key_pressed(Key::Enter), i.key_pressed(Key::Escape))
    });
    if !(up || down || enter || esc) {
        return;
    }
    let ids: Vec<&str> = nav.iter().map(|&i| c.items[i].id.as_str()).collect();
    if (up || down) && !ids.is_empty() {
        let cur = st.selected.as_deref().and_then(|s| ids.iter().position(|x| *x == s));
        let next = match (cur, up) {
            (None, true) => ids.len() - 1,
            (None, false) => 0,
            (Some(i), true) => i.saturating_sub(1),
            (Some(i), false) => (i + 1).min(ids.len() - 1),
        };
        st.selected = Some(ids[next].to_owned());
        st.scroll_sel = true;
    }
    if enter {
        if let Some(s) = st.selected.clone() {
            if !st.expanded.remove(&s) {
                st.expanded.insert(s);
            }
        }
    }
    if esc {
        if st.confirm.is_some() {
            st.confirm = None;
        } else if let Some(s) = st.selected.clone() {
            if !st.expanded.remove(&s) {
                st.selected = None;
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------- item list

fn list_panel(ui: &mut Ui, r: Rect, st: &mut CleanupUi, cx: &mut Cx, c: &CleanupState, nav: &[usize]) {
    st.list_rect = Some(r.intersect(ui.clip_rect()));
    widgets::panel(ui.painter(), r);
    let inner = r.shrink2(vec2(6.0, 8.0));
    if c.items.is_empty() {
        list_placeholder(ui, inner, c);
        return;
    }
    ui.scope_builder(UiBuilder::new().max_rect(inner), |ui| {
        ScrollArea::vertical().id_salt("cl-list").auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            list_rows(ui, st, cx, c, nav);
            ui.add_space(6.0);
        });
    });
}

fn list_card(ui: &mut Ui, w: f32, st: &mut CleanupUi, cx: &mut Cx, c: &CleanupState, nav: &[usize]) {
    let h = if c.items.is_empty() { 330.0 } else { st.list_h.max(120.0) };
    let (r, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
    st.list_rect = Some(r.intersect(ui.clip_rect()));
    widgets::panel(ui.painter(), r);
    let inner = r.shrink2(vec2(6.0, 8.0));
    if c.items.is_empty() {
        list_placeholder(ui, inner, c);
        return;
    }
    let (used, _) = measure_child(ui, inner, |ui| list_rows(ui, st, cx, c, nav));
    let need = used + 16.0 + 6.0;
    if (need - st.list_h).abs() > 0.5 {
        st.list_h = need;
        ui.ctx().request_repaint();
    }
}

/// Lay out content in a child `Ui` at `r` without moving the parent's cursor; returns the content height.
fn measure_child<R>(ui: &mut Ui, r: Rect, f: impl FnOnce(&mut Ui) -> R) -> (f32, R) {
    let mut child = ui.new_child(UiBuilder::new().max_rect(r));
    child.spacing_mut().item_spacing = Vec2::ZERO;
    let top = child.cursor().top();
    let out = f(&mut child);
    (child.cursor().top() - top, out)
}

/// A child `Ui` over `r` whose space is accounted for in the parent (so the parent's cursor ends below `r`
/// or below whatever the child allocated, never above it).
fn sub_ui<R>(ui: &mut Ui, r: Rect, f: impl FnOnce(&mut Ui) -> R) -> R {
    ui.scope_builder(UiBuilder::new().max_rect(r), |ui| {
        ui.expand_to_include_rect(r);
        f(ui)
    })
    .inner
}

enum Entry {
    /// Section, first?, y.
    Section(Safety, bool, f32),
    /// Item index, slot (rank in on-screen order), height, expansion 0..1.
    Row(usize, usize, f32, f32),
}

fn section_h(first: bool) -> f32 {
    if first { 36.0 } else { 48.0 }
}

fn head_h(it: &CleanItem) -> f32 {
    ROW_H + if it.result.is_some() { RESULT_H } else { 0.0 }
}

fn paths_h(it: &CleanItem) -> f32 {
    it.paths.len().max(1) as f32 * PATH_H + 10.0
}

fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn list_rows(ui: &mut Ui, st: &mut CleanupUi, cx: &mut Cx, c: &CleanupState, nav: &[usize]) {
    let ctx = ui.ctx().clone();
    let w = ui.available_width();
    let mut entries = Vec::with_capacity(nav.len() + 3);
    // Target top of each row slot, in on-screen order.
    let mut slots: Vec<f32> = Vec::with_capacity(nav.len());
    let mut y = 0.0;
    let mut last: Option<Safety> = None;
    for &i in nav {
        let it = &c.items[i];
        if last != Some(it.safety) {
            let first = last.is_none();
            last = Some(it.safety);
            entries.push(Entry::Section(it.safety, first, y));
            y += section_h(first);
        }
        let open = smooth(ctx.animate_bool_with_time(Id::new(("cl-open", it.id.as_str())), st.expanded.contains(&it.id), 0.22));
        let h = head_h(it) + paths_h(it) * open;
        entries.push(Entry::Row(i, slots.len(), h, open));
        slots.push(y);
        y += h;
    }
    let (all, _) = ui.allocate_exact_size(vec2(w, y), Sense::hover());

    // Each row springs its rank, so a re-sort glides instead of jumping; heights still follow exactly.
    let slot_y = |rank: f32| -> f32 {
        if slots.is_empty() {
            return 0.0;
        }
        let r = rank.clamp(0.0, (slots.len() - 1) as f32);
        let (k, f) = (r.floor() as usize, r.fract());
        let a = slots[k];
        let b = slots.get(k + 1).copied().unwrap_or(a);
        a + (b - a) * f
    };
    let mut shown_y = vec![0.0f32; c.items.len()];
    for e in &entries {
        if let Entry::Row(i, slot, _, _) = e {
            let (rank, _) = glass::spring(&ctx, Id::new(("cl-rank", c.items[*i].id.as_str())), *slot as f32);
            shown_y[*i] = all.top() + slot_y(rank);
        }
    }

    // The springy blue selection lens follows the selected row (painted under the rows).
    let (sy, sh) = (Id::new("cl-sel-y"), Id::new("cl-sel-h"));
    let sel = nav.iter().copied().find(|&i| st.selected.as_deref() == Some(c.items[i].id.as_str()));
    match sel {
        Some(i) => {
            let (yy, v) = glass::spring(&ctx, sy, shown_y[i] - all.top());
            let (hh, _) = glass::spring(&ctx, sh, head_h(&c.items[i]));
            let stretch = (v.abs() * 0.012).min(8.0);
            widgets::selection_pill(ui.painter(), all.left(), w, all.top() + yy, hh, stretch);
        }
        None => {
            glass::forget_spring(&ctx, sy);
            glass::forget_spring(&ctx, sh);
        }
    }

    for e in entries {
        match e {
            Entry::Section(s, first, sy) => {
                let r = Rect::from_min_size(pos2(all.left(), all.top() + sy), vec2(w, section_h(first)));
                section_header(ui.painter(), r, s, c);
            }
            Entry::Row(i, _, h, open) => {
                let r = Rect::from_min_size(pos2(all.left(), shown_y[i]), vec2(w, h));
                row(ui, r, &c.items[i], open, st, cx, c.scanning);
            }
        }
    }
}

fn section_info(s: Safety) -> (&'static str, &'static str, Rgb) {
    match s {
        Safety::Safe => ("Safe to clean", "Temporary files and caches that rebuild themselves", GREEN),
        Safety::Review => ("Review", "Your own files \u{2014} look before you delete", glass::ORANGE),
        Safety::System => ("Windows tools", "Cleaned up by Windows' own tools", glass::BLUE),
    }
}

fn section_header(p: &Painter, r: Rect, s: Safety, c: &CleanupState) {
    let (label, sub, accent) = section_info(s);
    let cy = r.bottom() - 15.0;
    let x = r.left() + 16.0;
    let dot = pos2(x + 4.0, cy);
    glass::glow(p, Rect::from_center_size(dot, vec2(8.0, 8.0)), 4.0, rgba(accent, 160), 10.0);
    p.circle_filled(dot, 3.5, glass::lerp_color(rgba(accent, 255), Color32::WHITE, 0.25));
    let lr = glass::caps(p, pos2(x + 13.0, cy - 7.0), label, text2());
    let total: u64 = c.items.iter().filter(|i| i.safety == s).filter_map(|i| i.size).sum();
    let right = if total > 0 {
        p.text(pos2(r.right() - 16.0, cy), Align2::RIGHT_CENTER, fmt::bytes(total), glass::font_sb(12.5), text2()).left()
    } else {
        r.right() - 16.0
    };
    let sx = lr.right() + 10.0;
    let sw = right - 16.0 - sx;
    if sw > 60.0 {
        let g = glass::elided(p, sub, sw, glass::font(11.5), text3());
        p.galley(pos2(sx, cy - g.size().y / 2.0), g, text3());
    }
}

fn labels(a: CleanAction) -> (&'static str, &'static str, &'static str) {
    match a {
        CleanAction::EmptyRecycleBin => ("Empty", "Click again to empty", "Emptying\u{2026}"),
        CleanAction::DeleteOld => ("Clean", "Click again to clean", "Cleaning\u{2026}"),
        CleanAction::Recycle => ("Move to Bin", "Click again to move", "Moving\u{2026}"),
        CleanAction::Open => ("Review", "Review", "Opening\u{2026}"),
        CleanAction::DiskCleanup => ("Open Disk Cleanup", "Open Disk Cleanup", "Opening\u{2026}"),
    }
}

fn destructive(a: CleanAction) -> bool {
    matches!(a, CleanAction::EmptyRecycleBin | CleanAction::DeleteOld | CleanAction::Recycle)
}

enum PillKind {
    Go(Tone, bool),
    Off(bool),
}

fn pill_state(it: &CleanItem, admin: bool, armed: bool) -> (String, PillKind) {
    let (label, confirm, busy) = labels(it.action);
    if it.busy {
        return (busy.to_owned(), PillKind::Off(true));
    }
    if it.needs_admin && !admin {
        return ("Needs administrator".to_owned(), PillKind::Off(false));
    }
    if destructive(it.action) {
        match it.size {
            // Being (re-)measured: nothing to confirm until the size is known.
            None => return ("Measuring\u{2026}".to_owned(), PillKind::Off(true)),
            Some(0) => return (label.to_owned(), PillKind::Off(false)),
            // The confirm says how much goes: "Click again to empty 25.0 GB".
            Some(b) if armed => return (format!("{confirm} {}", fmt::bytes(b)), PillKind::Go(Tone::Danger, true)),
            Some(_) => {}
        }
    }
    if it.action == CleanAction::Open && it.paths.is_empty() {
        return (label.to_owned(), PillKind::Off(false));
    }
    (label.to_owned(), PillKind::Go(Tone::Glass, false))
}

fn thousands(n: u64) -> String {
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

fn files_text(n: u64) -> String {
    match n {
        0 => String::new(),
        1 => "1 file".into(),
        n => format!("{} files", thousands(n)),
    }
}

fn text_w(p: &Painter, s: &str, f: FontId) -> f32 {
    p.layout_no_wrap(s.to_owned(), f, TEXT).size().x
}

fn row(ui: &mut Ui, r: Rect, it: &CleanItem, open: f32, st: &mut CleanupUi, cx: &mut Cx, scanning: bool) {
    let head = Rect::from_min_size(r.min, vec2(r.width(), head_h(it)));
    let id = Id::new(("cl-row", it.id.as_str()));
    let resp = ui.interact(head, id, Sense::click());
    let p = ui.painter().clone();
    let t = ui.input(|i| i.time);
    let selected = st.selected.as_deref() == Some(it.id.as_str());
    if selected && st.scroll_sel {
        ui.scroll_to_rect(head.expand2(vec2(0.0, 10.0)), None);
        st.scroll_sel = false;
    }
    let hovered = ui.rect_contains_pointer(head);
    if hovered && !selected {
        widgets::row_hover(&p, head);
    }
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }

    let (glyph, color) = look(it);
    let top = head.top();
    let mid = top + 32.0;
    chevron(&p, pos2(head.left() + 15.0, mid), 3.6, open, if hovered || selected { TEXT } else { text3() });
    let tile_r = Rect::from_center_size(pos2(head.left() + 45.0, mid), vec2(36.0, 36.0));
    tile(&p, tile_r, glyph, color);

    // Action pill (right); its width animates when the label changes ("Clean" ↔ "Click again to clean").
    let (label, kind) = pill_state(it, cx.is_admin, st.confirming(&it.id));
    let target_w = (text_w(&p, &label, glass::font_sb(13.0)) + 32.0).max(84.0);
    let pw = ui.ctx().animate_value_with_time(id.with("pw"), target_w, 0.16);
    let pill = Rect::from_min_size(pos2(head.right() - 14.0 - pw, mid - 15.0), vec2(pw, 30.0));

    // Size column.
    let sx = pill.left() - 16.0;
    let size_font = glass::font_sb(15.0);
    let windows_tool = it.action == CleanAction::DiskCleanup;
    match it.size {
        // A destructive item with no size outside a scan is being re-measured (the Recycle Bin after Space).
        None if scanning || it.busy || destructive(it.action) => {
            shimmer(&p, Rect::from_min_max(pos2(sx - 62.0, top + 15.0), pos2(sx, top + 29.0)), 7.0, t);
            shimmer(&p, Rect::from_min_max(pos2(sx - 40.0, top + 36.0), pos2(sx, top + 45.0)), 4.5, t);
        }
        None | Some(0) if windows_tool => {}
        // Unelevated, an admin-only folder can't be read, so 0 means "unknown", not "empty".
        Some(0) if it.needs_admin && !cx.is_admin => {
            p.text(pos2(sx, top + 22.0), Align2::RIGHT_CENTER, "\u{2014}", size_font, text3());
        }
        None => {
            p.text(pos2(sx, top + 22.0), Align2::RIGHT_CENTER, "\u{2014}", size_font, text3());
        }
        Some(0) => {
            p.text(pos2(sx, top + 22.0), Align2::RIGHT_CENTER, "Empty", glass::font_sb(13.5), text3());
        }
        Some(b) => {
            p.text(pos2(sx, top + 22.0), Align2::RIGHT_CENTER, fmt::bytes(b), size_font, TEXT);
            let f = files_text(it.files);
            if !f.is_empty() {
                p.text(pos2(sx, top + 41.0), Align2::RIGHT_CENTER, f, glass::font(11.5), text3());
            }
        }
    }

    // Title, detail, result.
    let tx = tile_r.right() + 14.0;
    let tw = (sx - 92.0 - tx).max(40.0);
    let g = glass::elided(&p, &it.title, tw, glass::font_sb(14.0), TEXT);
    let title_w = g.size().x;
    p.galley(pos2(tx, top + 13.0), g, TEXT);
    if it.needs_admin && title_w + 70.0 < tw {
        lock_badge(&p, pos2(tx + title_w + 8.0, top + 22.0), cx.is_admin);
    }
    let g = glass::elided(&p, &it.detail, tw, glass::font(12.0), text3());
    p.galley(pos2(tx, top + 33.0), g, text3());
    if let Some(res) = &it.result {
        let ok = it.result_ok;
        let col = if ok { GOOD } else { BAD };
        let gy = top + 58.5;
        if ok {
            p.add(Shape::line(vec![pos2(tx, gy), pos2(tx + 3.5, gy + 3.5), pos2(tx + 10.0, gy - 3.5)], Stroke::new(1.6, col)));
        } else {
            p.circle_stroke(pos2(tx + 5.0, gy), 5.0, Stroke::new(1.3, col));
            p.line_segment([pos2(tx + 5.0, gy - 2.6), pos2(tx + 5.0, gy + 0.6)], Stroke::new(1.3, col));
            p.circle_filled(pos2(tx + 5.0, gy + 2.6), 0.8, col);
        }
        let g = glass::elided(&p, res, (sx - tx - 18.0).max(40.0), glass::font_sb(12.0), col);
        p.galley(pos2(tx + 16.0, gy - g.size().y / 2.0), g, col);
    }
    if it.busy {
        busy_bar(&p, Rect::from_min_max(pos2(tx, head.bottom() - 7.0), pos2(pill.right(), head.bottom() - 4.0)), t, color);
    }

    // Pill.
    match kind {
        PillKind::Off(shine) => pill_off(&p, pill, &label, shine.then_some(t)),
        PillKind::Go(tone, emph) => {
            if deliberate(&glass::pill_button(ui, id.with("act"), pill, &label, tone, emph)) {
                st.selected = Some(it.id.clone());
                act(st, cx, it);
            }
        }
    }

    if resp.clicked() {
        st.selected = Some(it.id.clone());
        if !st.expanded.remove(&it.id) {
            st.expanded.insert(it.id.clone());
        }
    }

    if open > 0.01 {
        paths(ui, r, head, tx, it, open, cx);
    }
}

fn act(st: &mut CleanupUi, cx: &mut Cx, it: &CleanItem) {
    match it.action {
        CleanAction::Open => {
            for p in it.paths.iter().take(4) {
                actions::open(p);
            }
        }
        CleanAction::DiskCleanup => cx.hub.run_cleanup(&it.id),
        _ => {
            if st.confirm_click(&it.id, stake(&cx.view.cleanup, &it.id, cx.is_admin)) {
                cx.hub.run_cleanup(&it.id);
            }
        }
    }
}

/// The expanded part of a row: the item's folders, each copyable and openable.
fn paths(ui: &mut Ui, r: Rect, head: Rect, tx: f32, it: &CleanItem, open: f32, cx: &mut Cx) {
    let block = Rect::from_min_max(pos2(r.left(), head.bottom()), r.max);
    let clip = block.intersect(ui.clip_rect());
    if !clip.is_positive() {
        return;
    }
    let mut p = ui.painter().with_clip_rect(clip);
    p.multiply_opacity(open);
    let live = open > 0.98;
    let x0 = tx - 8.0;
    let x1 = r.right() - 14.0;
    if it.paths.is_empty() {
        let g = glass::elided(&p, "Windows manages these files itself; there is no folder to show.", x1 - tx, glass::font(12.0), text3());
        p.galley(pos2(tx, block.top() + PATH_H / 2.0 - g.size().y / 2.0), g, text3());
        return;
    }
    for (k, path) in it.paths.iter().enumerate() {
        let pr = Rect::from_min_max(pos2(x0, block.top() + k as f32 * PATH_H), pos2(x1, block.top() + (k + 1) as f32 * PATH_H));
        if pr.top() >= clip.bottom() {
            break;
        }
        let cy = pr.center().y;
        let open_r = Rect::from_min_max(pos2(pr.right() - 64.0, cy - 12.0), pos2(pr.right(), cy + 12.0));
        let text_r = Rect::from_min_max(pr.min, pos2(open_r.left() - 8.0, pr.max.y));
        let sense = if live { Sense::click() } else { Sense::hover() };
        let copy = ui.interact(text_r.intersect(clip), Id::new(("cl-path", it.id.as_str(), k)), sense);
        let opn = ui.interact(open_r.intersect(clip), Id::new(("cl-path-open", it.id.as_str(), k)), sense);
        if live && copy.hovered() {
            p.rect_filled(text_r.shrink2(vec2(0.0, 2.0)), 8.0, white(12));
            ui.ctx().set_cursor_icon(CursorIcon::Copy);
        }
        glyph(&p, pos2(pr.left() + 15.0, cy), 13.0, Glyph::Folder, text2());
        let g = glass::elided(&p, path, text_r.width() - 38.0, glass::font(12.0), text2());
        p.galley(pos2(pr.left() + 30.0, cy - g.size().y / 2.0), g, text2());
        if live && copy.hovered() {
            p.text(pos2(text_r.right() - 8.0, cy), Align2::RIGHT_CENTER, "Copy", glass::font(11.0), text3());
        }
        let hot = live && opn.hovered();
        glass::capsule(&p, open_r, if hot { 0.7 } else { 0.0 }, None);
        p.text(open_r.center(), Align2::CENTER_CENTER, "Open", glass::font_sb(12.0), if hot { TEXT } else { widgets::LINK });
        if hot {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        if live && copy.clicked() {
            ui.ctx().copy_text(path.clone());
            cx.toast("Copied", false);
        }
        if live && opn.clicked() {
            actions::open(path);
        }
    }
}

fn list_placeholder(ui: &mut Ui, r: Rect, c: &CleanupState) {
    let p = ui.painter().clone();
    let t = ui.input(|i| i.time);
    if c.scanning || c.updated.is_none() {
        // Skeleton rows while the first scan discovers items.
        let x = r.left() + 16.0;
        shimmer(&p, Rect::from_min_size(pos2(x, r.top() + 14.0), vec2(118.0, 10.0)), 5.0, t);
        let mut y = r.top() + 36.0;
        let fr = [0.46f32, 0.30, 0.38, 0.26, 0.42, 0.33, 0.28, 0.4];
        let text_w = (r.width() - 300.0).max(80.0);
        for f in fr {
            if y + ROW_H > r.bottom() {
                break;
            }
            let mid = y + 32.0;
            shimmer(&p, Rect::from_center_size(pos2(r.left() + 45.0, mid), vec2(36.0, 36.0)), 10.0, t);
            let tx = r.left() + 77.0;
            shimmer(&p, Rect::from_min_size(pos2(tx, y + 16.0), vec2(text_w * f, 12.0)), 6.0, t);
            shimmer(&p, Rect::from_min_size(pos2(tx, y + 36.0), vec2(text_w * (f + 0.25).min(1.0), 9.0)), 4.5, t);
            let pill = Rect::from_min_size(pos2(r.right() - 14.0 - 84.0, mid - 15.0), vec2(84.0, 30.0));
            shimmer(&p, pill, 15.0, t);
            shimmer(&p, Rect::from_min_max(pos2(pill.left() - 16.0 - 58.0, y + 15.0), pos2(pill.left() - 16.0, y + 29.0)), 7.0, t);
            y += ROW_H;
        }
    } else {
        let cc = r.center() - vec2(0.0, 28.0);
        glass::glow(&p, Rect::from_center_size(cc, vec2(54.0, 54.0)), 27.0, rgba(GREEN, 60), 26.0);
        glass::gradient_rrect(&p, Rect::from_center_size(cc, vec2(54.0, 54.0)), 27.0, rgba(GREEN, 90), rgba(GREEN, 45));
        glass::rim_tinted(&p, Rect::from_center_size(cc, vec2(54.0, 54.0)), 27.0, 0.9, Some((GREEN, 0.5)));
        glyph(&p, cc, 30.0, Glyph::Check, Color32::WHITE);
        p.text(cc + vec2(0.0, 46.0), Align2::CENTER_CENTER, "Nothing to clean up", glass::font_sb(15.0), TEXT);
        let g = wrap(
            &p,
            "Glassbox didn't find temporary files, caches or other space it can safely reclaim.",
            (r.width() - 80.0).clamp(160.0, 420.0),
            glass::font(12.5),
            text3(),
            3,
            true,
        );
        p.galley(pos2(cc.x, cc.y + 60.0), g, text3());
    }
}

// ---------------------------------------------------------------------------------------------- hero

struct Seg<'a> {
    it: &'a CleanItem,
    size: u64,
    color: Rgb,
}

fn safe_targets(c: &CleanupState, admin: bool) -> Vec<&CleanItem> {
    c.items
        .iter()
        .filter(|i| {
            i.safety == Safety::Safe && destructive(i.action) && i.size.unwrap_or(0) > 0 && !i.busy && !(i.needs_admin && !admin)
        })
        .collect()
}

fn hero(ui: &mut Ui, r: Rect, st: &mut CleanupUi, cx: &mut Cx, c: &CleanupState) {
    let p = ui.painter().clone();
    let t = ui.input(|i| i.time);
    let inner = r.shrink(PAD);
    let extra = (r.height() - HERO_H).max(0.0);
    let ring_d = RING_D + extra.min(30.0);
    let legend_rows = (2 + ((extra - (ring_d - RING_D)) / 21.0).floor() as usize).clamp(2, 4);
    let rc = pos2(inner.right() - ring_d / 2.0, inner.top() + ring_d / 2.0);
    glass::card_lit(&p, r, widgets::RADIUS, GREEN, 0.42, rc);

    let mut segs: Vec<Seg> = c
        .items
        .iter()
        .filter(|i| i.safety == Safety::Safe && i.size.unwrap_or(0) > 0)
        .map(|i| Seg { it: i, size: i.size.unwrap_or(0), color: look(i).1 })
        .collect();
    segs.sort_by_key(|s| Reverse(s.size));
    let reclaim = c.reclaimable();
    let measuring = c.scanning || c.updated.is_none() || stale(c);
    let x = inner.left();
    let col_text_w = (rc.x - ring_d / 2.0 - 18.0 - x).max(60.0);

    // Caption with a glowing dot, like the Processes cards.
    let all_clean = reclaim == 0 && !measuring;
    let caption = if all_clean { "Safe cleanup" } else { "You can free up" };
    let lr = glass::caps(&p, pos2(x + 13.0, inner.top() + 1.0), caption, text2());
    let dot = pos2(x + 4.0, lr.center().y);
    glass::glow(&p, Rect::from_center_size(dot, vec2(8.0, 8.0)), 4.0, rgba(GREEN, 170), 10.0);
    p.circle_filled(dot, 3.5, glass::lerp_color(rgba(GREEN, 255), Color32::WHITE, 0.25));
    if measuring && lr.right() + 100.0 < x + col_text_w {
        measuring_chip(&p, pos2(lr.right() + 10.0, lr.center().y), t);
    }

    // The number.
    let vy = inner.top() + 20.0;
    if reclaim > 0 {
        let (n, u) = fmt::bytes_parts(reclaim);
        glass::big_value(&p, pos2(x - 1.0, vy), &n, u, 36.0);
    } else if measuring {
        shimmer(&p, Rect::from_min_size(pos2(x, vy + 8.0), vec2(150.0f32.min(col_text_w), 32.0)), 10.0, t);
    } else {
        p.text(pos2(x - 1.0, vy + 1.0), Align2::LEFT_TOP, "All clean", glass::font_sb(32.0), TEXT);
    }

    // Freed this session + admin note.
    let fy = inner.top() + 80.0;
    let fr = p.text(pos2(x, fy), Align2::LEFT_CENTER, "Freed this session:", glass::font(12.5), text2());
    if c.freed > 0 {
        p.text(pos2(fr.right() + 5.0, fy), Align2::LEFT_CENTER, fmt::bytes(c.freed), glass::font_sb(12.5), GOOD);
    } else {
        p.text(pos2(fr.right() + 5.0, fy), Align2::LEFT_CENTER, "nothing yet", glass::font(12.5), text3());
    }
    let admin_bytes: u64 = if cx.is_admin {
        0
    } else {
        c.items.iter().filter(|i| i.safety == Safety::Safe && i.needs_admin).filter_map(|i| i.size).sum()
    };
    if admin_bytes > 0 {
        let g = glass::elided(&p, &format!("{} of it needs administrator", fmt::bytes(admin_bytes)), col_text_w, glass::font(11.5), text3());
        p.galley(pos2(x, fy + 11.0), g, text3());
    }

    // Legend under the text, hover-linked with the ring.
    let legend_top = inner.top() + ring_d + 8.0;
    let cols = (((inner.width() + 16.0) / 196.0).floor() as usize).clamp(1, 3);
    let col_w = (inner.width() - 16.0 * (cols as f32 - 1.0)) / cols as f32;
    let max_entries = cols * legend_rows;
    let shown = if segs.len() > max_entries { max_entries - 1 } else { segs.len() };
    let entry = |k: usize| {
        Rect::from_min_size(pos2(x + (k % cols) as f32 * (col_w + 16.0), legend_top + (k / cols) as f32 * 21.0), vec2(col_w, 21.0))
    };
    let mut hot: Option<usize> = (0..shown).find(|&k| ui.rect_contains_pointer(entry(k)));
    let thick = 12.0 + (ring_d - RING_D) * 0.1;
    let ring_hot = ring(ui, &p, rc, ring_d / 2.0, thick, &segs, hot, measuring && segs.is_empty(), t);
    hot = hot.or(ring_hot);

    // Ring center.
    let r_in = ring_d / 2.0 - thick;
    match hot.and_then(|k| segs.get(k)) {
        Some(s) => {
            let g = glass::elided(&p, &s.it.title, r_in * 1.7, glass::font(11.0), text2());
            p.galley(pos2(rc.x - g.size().x / 2.0, rc.y - 17.0), g, text2());
            p.text(rc + vec2(0.0, 7.0), Align2::CENTER_CENTER, fmt::bytes(s.size), glass::font_sb(15.0), TEXT);
        }
        None if !segs.is_empty() => {
            p.text(rc - vec2(0.0, 6.0), Align2::CENTER_CENTER, segs.len().to_string(), glass::font_sb(24.0), TEXT);
            p.text(rc + vec2(0.0, 15.0), Align2::CENTER_CENTER, if segs.len() == 1 { "item" } else { "items" }, glass::font(11.0), text3());
        }
        None if !measuring => {
            glass::glow(&p, Rect::from_center_size(rc, vec2(36.0, 36.0)), 18.0, rgba(GREEN, 60), 18.0);
            glyph(&p, rc, 34.0, Glyph::Check, rgba(glass::lerp_rgb(GREEN, (255, 255, 255), 0.35), 255));
        }
        None => {}
    }

    for (k, s) in segs.iter().take(shown).enumerate() {
        let er = entry(k);
        if hot == Some(k) {
            p.rect_filled(er.expand2(vec2(5.0, 0.0)), 8.0, white(12));
        }
        let dc = pos2(er.left() + 5.0, er.center().y);
        if s.it.busy {
            spinner(&p, dc, 4.5, t, s.color);
        } else {
            glass::glow(&p, Rect::from_center_size(dc, vec2(8.0, 8.0)), 4.0, rgba(s.color, 150), 9.0);
            p.circle_filled(dc, 3.6, glass::lerp_color(rgba(s.color, 255), Color32::WHITE, 0.2));
        }
        let size = fmt::bytes(s.size);
        let sw = text_w(&p, &size, glass::font(12.0));
        let g = glass::elided(&p, &s.it.title, (er.width() - 16.0 - sw - 10.0).max(20.0), glass::font(12.0), TEXT);
        p.galley(pos2(er.left() + 16.0, er.center().y - g.size().y / 2.0), g, TEXT);
        p.text(pos2(er.right(), er.center().y), Align2::RIGHT_CENTER, size, glass::font(12.0), text2());
    }
    if all_clean && legend_top + 40.0 < inner.bottom() - 34.0 {
        let msg = if c.items.iter().any(|i| i.safety == Safety::Safe) {
            "Temporary files, caches and the Recycle Bin have nothing left to remove."
        } else {
            "Glassbox found no temporary files or caches to remove."
        };
        let g = wrap(&p, msg, col_text_w.max(inner.width() * 0.6), glass::font(12.0), text3(), 2, false);
        p.galley(pos2(x, legend_top + 2.0), g, text3());
    }
    if segs.len() > shown {
        let er = entry(shown);
        let rest: u64 = segs[shown..].iter().map(|s| s.size).sum();
        let dc = pos2(er.left() + 5.0, er.center().y);
        p.circle_stroke(dc, 3.2, Stroke::new(1.2, text2()));
        p.text(pos2(er.left() + 16.0, er.center().y), Align2::LEFT_CENTER, format!("{} more", segs.len() - shown), glass::font(12.0), text2());
        p.text(pos2(er.right(), er.center().y), Align2::RIGHT_CENTER, fmt::bytes(rest), glass::font(12.0), text2());
    }

    // Primary action with the two-click confirm.
    let wide_pill = inner.width() >= 560.0;
    let pw = if wide_pill { 300.0 } else { inner.width() };
    let pill = Rect::from_min_size(pos2(x, inner.bottom() - 34.0), vec2(pw, 34.0));
    let targets = safe_targets(c, cx.is_admin);
    let running = st.batch.len();
    let others_busy = c.items.iter().filter(|i| i.safety == Safety::Safe && i.busy).count();
    if running > 0 || (targets.is_empty() && others_busy > 0) {
        let n = running.max(others_busy);
        pill_off(&p, pill, &format!("Cleaning {n} item{}\u{2026}", if n == 1 { "" } else { "s" }), Some(t));
    } else if targets.is_empty() || measuring {
        // The batch waits for measuring to finish so the confirmation shows the full, final total.
        let label = if measuring {
            "Measuring\u{2026}"
        } else if admin_bytes > 0 && admin_bytes == reclaim {
            "Needs administrator"
        } else {
            "Nothing to clean"
        };
        pill_off(&p, pill, label, measuring.then_some(t));
    } else {
        // `begin` dropped the arm if any size changed since it was armed, so this is what the user armed.
        let now = stake(c, ALL, cx.is_admin);
        let armed = st.confirming(ALL);
        let label = match now {
            Some(s) if armed => {
                let room = pill.width() - 24.0;
                clean_all_label(s, |l| text_w(&p, l, glass::font_sb(13.0)) <= room)
            }
            _ => "Clean safe items".to_owned(),
        };
        let tone = if armed { Tone::Danger } else { Tone::Accent };
        let resp = glass::pill_button(ui, Id::new("cl-clean-all"), pill, &label, tone, true);
        if deliberate(&resp) && st.confirm_click(ALL, now) {
            for it in &targets {
                cx.hub.run_cleanup(&it.id);
                st.batch.insert(it.id.clone());
            }
        }
    }
    if wide_pill {
        let bin = stake(c, ALL, cx.is_admin).filter(|_| st.confirming(ALL)).map_or(0, |(_, bin)| bin);
        let note = if bin > 0 {
            format!("Click again to confirm. Everything in the Recycle Bin ({}) is deleted for good and can't be restored.", fmt::bytes(bin))
        } else {
            "Empties the Recycle Bin and deletes temporary files and caches that apps rebuild. Your own files are never touched.".to_owned()
        };
        let g = wrap(
            &p,
            &note,
            inner.right() - pill.right() - 20.0,
            glass::font(11.5),
            text3(),
            2,
            false,
        );
        p.galley(pos2(pill.right() + 18.0, pill.center().y - g.size().y / 2.0), g, text3());
    }
}

/// The armed "Clean safe items" label: what goes and how much, with the Recycle Bin called out (emptying it
/// is permanent, and Space's "Move to Recycle Bin" fills it). The longest wording that `fits` wins.
fn clean_all_label((total, bin): Stake, fits: impl Fn(&str) -> bool) -> String {
    let (b, rest) = (fmt::bytes(bin), fmt::bytes(total.saturating_sub(bin)));
    let options = if bin == 0 {
        vec![format!("Click again to clean {}", fmt::bytes(total))]
    } else if total <= bin {
        vec![
            format!("Click again to empty the Recycle Bin ({b})"),
            format!("Click again to empty Recycle Bin ({b})"),
            format!("Empty Recycle Bin ({b})"),
        ]
    } else {
        vec![
            format!("Click again to empty the Recycle Bin ({b}) and clean {rest}"),
            format!("Click again: empty Recycle Bin ({b}) + clean {rest}"),
            format!("Empty Recycle Bin ({b}) + clean {rest}"),
            format!("Empty bin ({b}) + clean {rest}"),
        ]
    };
    let n = options.len();
    options.into_iter().enumerate().find_map(|(k, o)| (k + 1 == n || fits(&o)).then_some(o)).unwrap_or_default()
}

/// Donut of reclaimable space by item: glowing segments over a clear glass track. Returns the hovered segment.
#[allow(clippy::too_many_arguments)]
fn ring(ui: &Ui, p: &Painter, c: Pos2, r_out: f32, thick: f32, segs: &[Seg], hot: Option<usize>, spin: bool, t: f64) -> Option<usize> {
    let ctx = ui.ctx();
    let r_in = r_out - thick;
    let r_mid = (r_out + r_in) / 2.0;
    arc_band(p, c, r_in, r_out, 0.0, TAU, white(9), white(17));
    p.circle_stroke(c, r_out - 0.5, Stroke::new(1.0, white(26)));
    p.circle_stroke(c, r_in + 0.5, Stroke::new(1.0, white(12)));

    let vals: Vec<f32> = segs
        .iter()
        .map(|s| ctx.animate_value_with_time(Id::new(("cl-ring", s.it.id.as_str())), s.size as f32 / GIB, 0.5).max(0.0))
        .collect();
    let total: f32 = vals.iter().sum();
    let appear = ctx.animate_bool_with_time(Id::new("cl-ring-in"), total > 0.0, 0.8);
    let sweep = TAU * (1.0 - (1.0 - appear).powi(3));

    let mut hovered = None;
    // Layer-aware: a popover above the ring (Appearance) hides it from the pointer.
    let over = ui.rect_contains_pointer(Rect::from_center_size(c, Vec2::splat(2.0 * (r_out + 5.0))));
    if let Some(pp) = ctx.pointer_hover_pos().filter(|_| over) {
        let d = pp - c;
        let dist = d.length();
        if total > 0.0 && p.clip_rect().contains(pp) && dist >= r_in - 4.0 && dist <= r_out + 5.0 {
            let ang = (d.y.atan2(d.x) + FRAC_PI_2).rem_euclid(TAU);
            let mut a = 0.0;
            for (k, v) in vals.iter().enumerate() {
                let span = v / total * sweep;
                if ang >= a && ang < a + span {
                    hovered = Some(k);
                    break;
                }
                a += span;
            }
        }
    }
    let hot = hot.or(hovered);
    let gap = if segs.len() > 1 { 2.6 / r_mid } else { 0.0 };
    let mut a = -FRAC_PI_2;
    let mut busy = false;
    for (k, s) in segs.iter().enumerate() {
        let span = if total > 0.0 { vals[k] / total * sweep } else { 0.0 };
        let (a0, a1) = (a + gap / 2.0, a + span - gap / 2.0);
        a += span;
        let lift = ctx.animate_bool_with_time(Id::new(("cl-ring-hot", s.it.id.as_str())), hot == Some(k), 0.15);
        if a1 - a0 < 0.004 {
            continue;
        }
        let pulse = if s.it.busy {
            busy = true;
            0.55 + 0.45 * ((t * 4.0).sin() as f32 * 0.5 + 0.5)
        } else {
            1.0
        };
        let pts = arc_pts(c, r_mid, a0, a1);
        p.add(Shape::line(pts.clone(), Stroke::new(thick + 12.0, rgba(s.color, (14.0 * pulse + 16.0 * lift) as u8))));
        p.add(Shape::line(pts, Stroke::new(thick + 4.0, rgba(s.color, (30.0 * pulse + 22.0 * lift) as u8))));
        let ro = r_out + 3.0 * lift;
        let ri = r_in - 1.0 * lift;
        arc_band(
            p,
            c,
            ri,
            ro,
            a0,
            a1,
            rgba(s.color, (205.0 * pulse) as u8),
            rgba(glass::lerp_rgb(s.color, (255, 255, 255), 0.3), (255.0 * pulse) as u8),
        );
    }
    if spin {
        let a0 = (t * 3.2).rem_euclid(TAU as f64) as f32;
        let pts = arc_pts(c, r_mid, a0, a0 + 1.2);
        p.add(Shape::line(pts.clone(), Stroke::new(thick + 8.0, rgba(GREEN, 22))));
        arc_band(p, c, r_in, r_out, a0, a0 + 1.2, rgba(GREEN, 120), rgba(GREEN, 200));
        busy = true;
    }
    if busy {
        ctx.request_repaint_after(FRAME);
    }
    hovered
}

fn arc_pts(c: Pos2, r: f32, a0: f32, a1: f32) -> Vec<Pos2> {
    let n = (((a1 - a0).abs() * r / 3.0).ceil() as usize).clamp(4, 256);
    (0..=n)
        .map(|i| {
            let a = a0 + (a1 - a0) * i as f32 / n as f32;
            c + vec2(a.cos(), a.sin()) * r
        })
        .collect()
}

/// Filled annular sector with a radial gradient (inner → outer color).
#[allow(clippy::too_many_arguments)]
fn arc_band(p: &Painter, c: Pos2, r0: f32, r1: f32, a0: f32, a1: f32, inner: Color32, outer: Color32) {
    let n = (((a1 - a0).abs() * r1 / 3.0).ceil() as usize).clamp(2, 256);
    let mut mesh = Mesh::default();
    mesh.reserve_vertices(2 * (n + 1));
    mesh.reserve_triangles(2 * n);
    for i in 0..=n {
        let a = a0 + (a1 - a0) * i as f32 / n as f32;
        let d = vec2(a.cos(), a.sin());
        mesh.colored_vertex(c + d * r0, inner);
        mesh.colored_vertex(c + d * r1, outer);
    }
    for i in 0..n as u32 {
        let k = 2 * i;
        mesh.add_triangle(k, k + 1, k + 2);
        mesh.add_triangle(k + 1, k + 3, k + 2);
    }
    p.add(Shape::mesh(mesh));
}

// ---------------------------------------------------------------------------------------------- Storage Sense

fn sense_card(ui: &mut Ui, w: f32, min_h: f32, st: &mut CleanupUi, cx: &mut Cx) {
    let ctx = ui.ctx().clone();
    let live = cx.view.cleanup.sense.clone();
    let loaded = cx.view.cleanup.sense_loaded;
    let s = st.sense_shown(&live, &ctx, cx.hub);
    let h = st.sense_h.max(min_h).max(150.0);
    let (r, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
    let usable = s.available && s.error.is_none();
    let on = usable && s.enabled;
    let lit = ctx.animate_bool_with_time(Id::new("cl-ss-lit"), on, 0.3);
    if lit > 0.01 {
        glass::card_lit(ui.painter(), r, widgets::RADIUS, GREEN, 0.16 * lit, pos2(r.left() + PAD + 18.0, r.top() + 34.0));
    } else {
        widgets::panel(ui.painter(), r);
    }
    let inner = r.shrink2(vec2(PAD, 16.0));
    let (used, change) = measure_child(ui, inner, |ui| sense_content(ui, inner.width(), &s, loaded));
    if let Some(n) = change {
        st.send_sense(n, &live, cx.hub, &ctx);
    }

    // The way to Windows' own page is always there, pinned to the bottom.
    let fy = r.bottom() - 16.0 - 24.0;
    ui.painter().line_segment([pos2(inner.left(), fy - 9.0), pos2(inner.right(), fy - 9.0)], Stroke::new(1.0, white(16)));
    if link(ui, pos2(inner.left(), fy + 12.0), "Open Storage Sense settings") {
        actions::storage_settings();
    }
    let need = 16.0 + used + 64.0;
    if (need - st.sense_h).abs() > 0.5 {
        st.sense_h = need;
        ctx.request_repaint();
    }
}

fn cadence_text(days: u32) -> String {
    match days {
        0 => "runs when space is low".into(),
        1 => "runs every day".into(),
        7 => "runs every week".into(),
        30 => "runs every month".into(),
        n => format!("runs every {n} days"),
    }
}

/// Header, banners and settings. Returns the settings the user asked for, if they changed something.
fn sense_content(ui: &mut Ui, w: f32, s: &StorageSense, loaded: bool) -> Option<StorageSense> {
    let ctx = ui.ctx().clone();
    let t = ui.input(|i| i.time);
    let loading = !loaded;
    let usable = s.available && s.error.is_none();
    let mut out = None;

    // Header: tile, title, status, switch.
    let (hr, _) = ui.allocate_exact_size(vec2(w, 44.0), Sense::hover());
    let p = ui.painter().clone();
    let tile_r = Rect::from_min_size(hr.min + vec2(0.0, 4.0), vec2(36.0, 36.0));
    tile(&p, tile_r, Glyph::Sparkle, GREEN);
    let sw = Rect::from_min_size(pos2(hr.right() - 51.0, tile_r.center().y - 15.5), vec2(51.0, 31.0));
    let tx = tile_r.right() + 12.0;
    let tw = (sw.left() - 12.0 - tx).max(40.0);
    let g = glass::elided(&p, "Storage Sense", tw, glass::font_sb(15.5), TEXT);
    p.galley(pos2(tx, tile_r.top() - 1.0), g, TEXT);
    let (status, col) = if loading {
        ("Reading settings\u{2026}".to_owned(), text3())
    } else if !usable {
        ("Not available".to_owned(), text3())
    } else if s.enabled {
        (format!("On \u{b7} {}", cadence_text(s.cadence_days)), GOOD)
    } else {
        ("Off".to_owned(), text3())
    };
    let g = glass::elided(&p, &status, tw, glass::font(12.0), col);
    p.galley(pos2(tx, tile_r.top() + 20.0), g, col);
    sub_ui(ui, hr, |ui| {
        if !usable || s.managed {
            ui.disable();
        }
        if switch(ui, Id::new("cl-ss-on"), sw, usable && s.enabled) {
            let mut n = s.clone();
            n.enabled = !s.enabled;
            out = Some(n);
        }
    });

    if loading {
        ui.add_space(16.0);
        let (r, _) = ui.allocate_exact_size(vec2(w, 40.0), Sense::hover());
        shimmer(&p, Rect::from_min_size(r.min, vec2(w * 0.7, 11.0)), 5.5, t);
        shimmer(&p, Rect::from_min_size(r.min + vec2(0.0, 20.0), vec2(w * 0.45, 11.0)), 5.5, t);
        return out;
    }

    if !usable {
        ui.add_space(14.0);
        let (title, detail, accent) = match &s.error {
            Some(e) => ("Storage Sense settings are unavailable", e.as_str(), glass::ORANGE),
            None => (
                "Storage Sense isn't available",
                "This edition of Windows or this account doesn't offer Storage Sense. You can still free up space with the items on this page.",
                glass::ORANGE,
            ),
        };
        banner(ui, w, title, detail, accent, Glyph::Report);
        return out;
    }

    if s.managed {
        ui.add_space(14.0);
        banner(ui, w, "Managed by your organization", "Your administrator sets Storage Sense on this PC, so these settings are read-only.", glass::BLUE, Glyph::Lock);
    }

    let open = smooth(ctx.animate_bool_with_time(Id::new("cl-ss-open"), s.enabled, 0.26));
    if open > 0.001 {
        let (block, _) = ui.allocate_exact_size(vec2(w, SB_H * open), Sense::hover());
        let inner = Rect::from_min_size(block.min, vec2(w, SB_H));
        let changed = sub_ui(ui, block, |ui| {
            if open < 0.999 {
                ui.set_clip_rect(block.expand2(vec2(10.0, 0.0)).intersect(ui.clip_rect()));
                ui.multiply_opacity(open);
            }
            if s.managed {
                ui.disable();
            }
            sense_settings(ui, inner, s)
        });
        if changed.is_some() {
            out = changed;
        }
    }
    if open < 0.999 {
        if let Some(n) = sense_off(ui, w, s, 1.0 - open) {
            out = Some(n);
        }
    }
    out
}

/// What Storage Sense would do, and a button to turn it on (shown while it's off; `k` fades/collapses it).
fn sense_off(ui: &mut Ui, w: f32, s: &StorageSense, k: f32) -> Option<StorageSense> {
    let p = ui.painter().clone();
    let intro = wrap(
        &p,
        "When it's on, Windows frees up space for you automatically:",
        w,
        glass::font(12.5),
        text2(),
        3,
        false,
    );
    let feats: [(Glyph, &str); 4] = [
        (Glyph::Clock, "Deletes temporary files apps aren't using"),
        (Glyph::Bin, "Empties files that sat in the Recycle Bin for a while"),
        (Glyph::Download, "Can clean up Downloads you haven't opened"),
        (Glyph::Cloud, "Can make unused OneDrive files online-only"),
    ];
    let cta = !s.managed;
    let full_h = 14.0 + intro.size().y + 10.0 + feats.len() as f32 * 26.0 + if cta { 14.0 + 32.0 } else { 0.0 };
    let (block, _) = ui.allocate_exact_size(vec2(w, full_h * k), Sense::hover());
    sub_ui(ui, block, |ui| {
        if k < 0.999 {
            ui.set_clip_rect(block.expand2(vec2(10.0, 0.0)).intersect(ui.clip_rect()));
            ui.multiply_opacity(k);
        }
        let p = ui.painter().clone();
        let mut y = block.top() + 14.0;
        let ih = intro.size().y;
        p.galley(pos2(block.left(), y), intro, text2());
        y += ih + 10.0;
        for (g, text) in feats {
            let cy = y + 13.0;
            let gc = pos2(block.left() + 9.0, cy);
            glyph(&p, gc, 15.0, g, rgba(glass::lerp_rgb(GREEN, (255, 255, 255), 0.45), 230));
            let tg = glass::elided(&p, text, w - 28.0, glass::font(12.5), TEXT);
            p.galley(pos2(block.left() + 28.0, cy - tg.size().y / 2.0), tg, TEXT);
            y += 26.0;
        }
        if cta {
            let br = Rect::from_min_size(pos2(block.left(), y + 14.0), vec2(w.min(230.0), 32.0));
            if k > 0.98 && glass::pill_button(ui, Id::new("cl-ss-turn-on"), br, "Turn on Storage Sense", Tone::Accent, true).clicked() {
                let mut n = s.clone();
                n.enabled = true;
                return Some(n);
            }
            if k <= 0.98 {
                glass::capsule(&p, br, 0.0, Some((glass::BLUE, 0.62)));
                p.text(br.center(), Align2::CENTER_CENTER, "Turn on Storage Sense", glass::font_sb(13.0), TEXT);
            }
        }
        None
    })
}

/// Word-wrapped text (never breaks inside a word unless a single word is wider than a line).
#[allow(clippy::too_many_arguments)]
fn wrap(p: &Painter, text: &str, w: f32, font: FontId, color: Color32, rows: usize, center: bool) -> Arc<Galley> {
    let mut job = LayoutJob::single_section(
        text.to_owned(),
        TextFormat {
            font_id: font,
            color,
            ..Default::default()
        },
    );
    job.wrap = TextWrapping {
        max_width: w.max(8.0),
        max_rows: rows,
        break_anywhere: false,
        overflow_character: Some('\u{2026}'),
    };
    if center {
        job.halign = Align::Center;
    }
    p.layout_job(job)
}

fn fit<'a>(p: &Painter, w: f32, full: &[&'a str], short: &[&'a str]) -> Vec<&'a str> {
    let seg = w / full.len().max(1) as f32;
    let widest = full.iter().map(|l| text_w(p, l, glass::font_sb(12.5))).fold(0.0, f32::max);
    if widest + 16.0 <= seg { full.to_vec() } else { short.to_vec() }
}

fn nearest(vals: &[u32], v: u32) -> usize {
    vals.iter()
        .enumerate()
        .min_by_key(|(_, x)| (**x as i64 - v as i64).unsigned_abs())
        .map_or(0, |(i, _)| i)
}

fn sense_settings(ui: &mut Ui, r: Rect, s: &StorageSense) -> Option<StorageSense> {
    let p = ui.painter().clone();
    let w = r.width();
    let x = r.left();
    let mut y = r.top() + SB_TOP;
    let mut out: Option<StorageSense> = None;
    let label = |y: f32, text: &str| {
        let g = glass::elided(&p, text, w, glass::font(12.5), text2());
        p.galley(pos2(x, y), g, text2());
    };

    label(y, "Run Storage Sense");
    let seg = Rect::from_min_size(pos2(x, y + 19.0), vec2(w, 28.0));
    let names = fit(&p, w, &["Every day", "Every week", "Every month", "When space is low"], &["Daily", "Weekly", "Monthly", "Low space"]);
    let vals = [1u32, 7, 30, 0];
    let mut i = nearest(&vals, s.cadence_days);
    if glass::segmented(ui, Id::new("cl-ss-cadence"), seg, &names, &mut i) {
        let mut n = s.clone();
        n.cadence_days = vals[i];
        out = Some(n);
    }
    y += SB_GROUP;

    let row = Rect::from_min_size(pos2(x, y), vec2(w, 32.0));
    let sw = Rect::from_min_size(pos2(row.right() - 44.0, row.center().y - 13.0), vec2(44.0, 26.0));
    let g = glass::elided(&p, "Delete temporary files apps aren't using", sw.left() - 12.0 - x, glass::font(13.0), TEXT);
    p.galley(pos2(x, row.center().y - g.size().y / 2.0), g, TEXT);
    if switch(ui, Id::new("cl-ss-temp"), sw, s.delete_temp_files) {
        let mut n = s.clone();
        n.delete_temp_files = !s.delete_temp_files;
        out = Some(n);
    }
    y += SB_TOGGLE;

    let days = [0u32, 1, 14, 30, 60];
    let names = fit(&p, w, &["Never", "1 day", "14 days", "30 days", "60 days"], &["Never", "1 d", "14 d", "30 d", "60 d"]);
    let pickers = [
        ("Recycle Bin: delete files older than", s.recycle_bin_days),
        ("Downloads: delete files not opened for", s.downloads_days),
        ("OneDrive: make unused files online-only after", s.cloud_days),
    ];
    for (k, (title, cur)) in pickers.into_iter().enumerate() {
        label(y, title);
        let seg = Rect::from_min_size(pos2(x, y + 19.0), vec2(w, 28.0));
        let mut i = nearest(&days, cur);
        if glass::segmented(ui, Id::new(("cl-ss-days", k)), seg, &names, &mut i) {
            let mut n = s.clone();
            match k {
                0 => n.recycle_bin_days = days[i],
                1 => n.downloads_days = days[i],
                _ => n.cloud_days = days[i],
            }
            out = Some(n);
        }
        y += SB_GROUP;
    }
    out
}

/// Tinted glass banner with a glyph, a title and a wrapped explanation (allocates its own height).
fn banner(ui: &mut Ui, w: f32, title: &str, detail: &str, accent: Rgb, g: Glyph) {
    let p = ui.painter().clone();
    let dg = wrap(&p, detail, w - 54.0, glass::font(11.5), text2(), 4, false);
    let h = 12.0 + 18.0 + dg.size().y + 12.0;
    let (r, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
    glass::material(
        &p,
        r,
        14.0,
        &glass::Mat {
            fill: (14, 6),
            tint: Some((accent, 0.10)),
            edge_tint: Some((accent, 0.35)),
            band: 6.0,
            band_strength: 0.8,
            rim: 0.85,
            shadow: None,
            spot: 14,
            spill: None,
        },
    );
    let ic = pos2(r.left() + 22.0, r.top() + 21.0);
    glass::glow(&p, Rect::from_center_size(ic, vec2(18.0, 18.0)), 9.0, rgba(accent, 50), 12.0);
    glyph(&p, ic, 17.0, g, rgba(glass::lerp_rgb(accent, (255, 255, 255), 0.45), 255));
    let tg = glass::elided(&p, title, w - 54.0, glass::font_sb(12.5), TEXT);
    p.galley(pos2(r.left() + 42.0, r.top() + 12.0), tg, TEXT);
    p.galley(pos2(r.left() + 42.0, r.top() + 31.0), dg, text2());
}

/// Blue text link with a small "opens elsewhere" arrow; underlines on hover.
fn link(ui: &mut Ui, left_center: Pos2, label: &str) -> bool {
    let p = ui.painter().clone();
    let g = p.layout_no_wrap(label.to_owned(), glass::font_sb(12.5), widgets::LINK);
    let gs = g.size();
    let r = Rect::from_min_size(pos2(left_center.x, left_center.y - gs.y / 2.0), vec2(gs.x + 16.0, gs.y));
    let resp = ui.interact(r.expand2(vec2(4.0, 3.0)), Id::new("cl-ss-link"), Sense::click());
    let col = if resp.hovered() { Color32::from_rgb(160, 210, 255) } else { widgets::LINK };
    p.galley(r.min, g, col);
    let a = pos2(r.left() + gs.x + 9.0, r.center().y);
    let st = Stroke::new(1.4, col);
    p.line_segment([a + vec2(-3.0, 3.0), a + vec2(3.0, -3.0)], st);
    p.add(Shape::line(vec![a + vec2(-1.5, -3.0), a + vec2(3.0, -3.0), a + vec2(3.0, 1.5)], st));
    if resp.hovered() {
        p.line_segment([pos2(r.left(), r.bottom() + 1.0), pos2(r.left() + gs.x, r.bottom() + 1.0)], Stroke::new(1.0, col));
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp.clicked()
}

/// iOS-style switch: a capsule track that fills green and glows when on, and a white knob that springs
/// across (and stretches while pressed).
fn switch(ui: &mut Ui, id: Id, r: Rect, on: bool) -> bool {
    let resp = ui.interact(r.expand(3.0), id, Sense::click());
    let ctx = ui.ctx().clone();
    let (t, _) = glass::spring(&ctx, id.with("t"), if on { 1.0 } else { 0.0 });
    let down = resp.is_pointer_button_down_on();
    let (press, _) = glass::spring(&ctx, id.with("press"), if down { 1.0 } else { 0.0 });
    let p = ui.painter();
    let rad = r.height() / 2.0;
    let k = t.clamp(0.0, 1.0);
    if k > 0.01 {
        glass::glow(p, r, rad, rgba(GREEN, (100.0 * k) as u8), 16.0);
    }
    glass::gradient_rrect(p, r, rad, Color32::from_black_alpha(70), Color32::from_black_alpha(36));
    glass::gradient_rrect(p, r, rad, white(22), white(10));
    if k > 0.01 {
        glass::gradient_rrect(
            p,
            r,
            rad,
            rgba(glass::lerp_rgb(GREEN, (255, 255, 255), 0.18), (255.0 * k) as u8),
            rgba(GREEN, (232.0 * k) as u8),
        );
    }
    glass::lens_band(p, r, rad, 5.0, 0.8 + 0.4 * k, Some((GREEN, 0.4 * k)));
    glass::rim_tinted(p, r, rad, 0.9, (k > 0.01).then_some((GREEN, 0.45 * k)));
    let d = r.height() - 4.0;
    let kw = d + 7.0 * press.clamp(0.0, 1.2);
    let travel = r.width() - 4.0 - kw;
    let kx = (r.left() + 2.0 + travel * t).clamp(r.left() + 1.0, r.right() - 1.0 - kw);
    let knob = Rect::from_min_size(pos2(kx, r.top() + 2.0), vec2(kw, d));
    glass::shadow(p, knob, d / 2.0, 8, 2, 80);
    glass::gradient_rrect(p, knob, d / 2.0, Color32::from_rgb(255, 255, 255), Color32::from_rgb(230, 230, 236));
    glass::rim(p, knob, d / 2.0, 0.45);
    if resp.hovered() && ui.is_enabled() {
        ctx.set_cursor_icon(CursorIcon::PointingHand);
    }
    resp.clicked()
}

// ---------------------------------------------------------------------------------------------- small painters

/// Disabled pill: plain glass with dim text, optionally with a moving sheen (work in progress).
fn pill_off(p: &Painter, r: Rect, label: &str, sheen_t: Option<f64>) {
    glass::capsule(p, r, 0.0, None);
    if let Some(t) = sheen_t {
        sheen(p, r, r.height() / 2.0, t, 34);
    }
    let g = glass::elided(p, label, r.width() - 20.0, glass::font_sb(13.0), text3());
    p.galley(r.center() - g.size() / 2.0, g, text3());
}

fn measuring_chip(p: &Painter, left_center: Pos2, t: f64) -> Rect {
    let g = p.layout_no_wrap("Measuring\u{2026}".to_owned(), glass::font_sb(11.0), GOOD);
    let r = Rect::from_min_size(pos2(left_center.x, left_center.y - 10.0), vec2(g.size().x + 18.0, 20.0));
    glass::capsule(p, r, 0.0, Some((GREEN, 0.22)));
    sheen(p, r, 10.0, t, 50);
    p.galley(pos2(r.left() + 9.0, r.center().y - g.size().y / 2.0), g, GOOD);
    r
}

fn lock_badge(p: &Painter, left_center: Pos2, admin: bool) {
    let col = if admin { text3() } else { Color32::from_rgb(255, 214, 140) };
    glyph(p, left_center + vec2(6.0, 0.0), 12.0, Glyph::Lock, col);
    p.text(left_center + vec2(15.0, 0.5), Align2::LEFT_CENTER, "Admin", glass::font_sb(10.5), col);
}

fn bump(u: f32) -> f32 {
    if u.abs() >= 1.0 {
        0.0
    } else {
        let v = 1.0 - u * u;
        v * v
    }
}

/// Screen-space sheen position so every placeholder on screen shimmers in one coherent wave.
fn sheen_x(t: f64) -> f32 {
    ((t * 640.0).rem_euclid(1700.0) - 250.0) as f32
}

/// A rounded rect drawn as vertical strips with a per-x color (exact rounded ends).
fn strip(p: &Painter, r: Rect, radius: f32, col: impl Fn(f32) -> Color32) {
    if !r.is_positive() {
        return;
    }
    let rad = radius.min(r.height() / 2.0).min(r.width() / 2.0).max(0.0);
    let mut xs: Vec<f32> = Vec::with_capacity(64);
    let cap = 6;
    for k in 0..=cap {
        let a = k as f32 / cap as f32 * FRAC_PI_2;
        xs.push(r.left() + rad - rad * a.cos());
    }
    let span = r.width() - 2.0 * rad;
    let mid_n = ((span / 6.0).ceil() as usize).clamp(1, 240);
    for k in 1..mid_n {
        xs.push(r.left() + rad + span * k as f32 / mid_n as f32);
    }
    for k in 0..=cap {
        let a = k as f32 / cap as f32 * FRAC_PI_2;
        xs.push(r.right() - rad + rad * a.sin());
    }
    let mut mesh = Mesh::default();
    mesh.reserve_vertices(xs.len() * 2);
    for &x in &xs {
        let dx = if x < r.left() + rad {
            r.left() + rad - x
        } else if x > r.right() - rad {
            x - (r.right() - rad)
        } else {
            0.0
        };
        let inset = rad - (rad * rad - dx * dx).max(0.0).sqrt();
        let c = col(x);
        mesh.colored_vertex(pos2(x, r.top() + inset), c);
        mesh.colored_vertex(pos2(x, r.bottom() - inset), c);
    }
    for i in 0..(xs.len() as u32).saturating_sub(1) {
        let k = 2 * i;
        mesh.add_triangle(k, k + 1, k + 2);
        mesh.add_triangle(k + 1, k + 3, k + 2);
    }
    p.add(Shape::mesh(mesh));
}

/// Loading placeholder: a faint glass bar with a light wave passing over it.
fn shimmer(p: &Painter, r: Rect, radius: f32, t: f64) {
    let bx = sheen_x(t);
    strip(p, r, radius, |x| glass::lerp_color(white(13), white(38), bump((x - bx) / 130.0)));
    p.ctx().request_repaint_after(FRAME);
}

/// Only the moving light wave (over an existing shape).
fn sheen(p: &Painter, r: Rect, radius: f32, t: f64, peak: u8) {
    let bx = sheen_x(t);
    strip(p, r, radius, |x| white(peak).gamma_multiply(bump((x - bx) / 120.0)));
    p.ctx().request_repaint_after(FRAME);
}

/// Indeterminate progress: a glowing segment sweeping along a thin glass track.
fn busy_bar(p: &Painter, r: Rect, t: f64, color: Rgb) {
    if !r.is_positive() {
        return;
    }
    let rad = r.height() / 2.0;
    strip(p, r, rad, |_| white(16));
    let seg = (r.width() * 0.28).max(30.0);
    let ph = (t.rem_euclid(1.4) / 1.4) as f32;
    let cx = r.left() - seg / 2.0 + (r.width() + seg) * ph;
    let gr = Rect::from_center_size(pos2(cx, r.center().y), vec2(seg * 0.7, r.height() + 2.0)).intersect(r);
    if gr.is_positive() {
        glass::glow(p, gr, rad, rgba(color, 110), 10.0);
    }
    let bright = glass::lerp_rgb(color, (255, 255, 255), 0.25);
    strip(p, r, rad, |x| rgba(bright, (255.0 * bump((x - cx) / (seg / 2.0))) as u8));
    p.ctx().request_repaint_after(FRAME);
}

fn spinner(p: &Painter, c: Pos2, r: f32, t: f64, col: Rgb) {
    let a0 = (t * 5.0).rem_euclid(TAU as f64) as f32;
    p.add(Shape::line(arc_pts(c, r, a0, a0 + 4.4), Stroke::new(1.7, rgba(col, 255))));
    p.ctx().request_repaint_after(FRAME);
}

/// Disclosure chevron that rotates from "›" (closed) to "⌄" (open) as `t` goes 0 → 1.
fn chevron(p: &Painter, c: Pos2, s: f32, t: f32, col: Color32) {
    let a = t * FRAC_PI_2;
    let (sn, cs) = a.sin_cos();
    let rot = |v: Vec2| c + vec2(v.x * cs - v.y * sn, v.x * sn + v.y * cs);
    let pts = vec![rot(vec2(-s * 0.5, -s)), rot(vec2(s * 0.5, 0.0)), rot(vec2(-s * 0.5, s))];
    p.add(Shape::line(pts, Stroke::new(1.5, col)));
}

// ---------------------------------------------------------------------------------------------- glyphs

#[derive(Clone, Copy, PartialEq, Eq)]
enum Glyph {
    Bin,
    Clock,
    Globe,
    Code,
    Download,
    Sparkle,
    Windows,
    Report,
    Photo,
    Folder,
    Package,
    Check,
    Lock,
    Cloud,
}

/// Glyph and accent color for an item, from what it is.
fn look(it: &CleanItem) -> (Glyph, Rgb) {
    let key = format!("{} {}", it.id, it.title).to_ascii_lowercase();
    let has = |w: &[&str]| w.iter().any(|x| key.contains(x));
    if it.action == CleanAction::EmptyRecycleBin || has(&["recycle"]) {
        (Glyph::Bin, glass::TEAL)
    } else if it.action == CleanAction::DiskCleanup || has(&["windows update", "windows-update", "winsxs", "component store", "delivery"]) {
        (Glyph::Windows, glass::BLUE)
    } else if has(&["ai-model", "ai model", "model", "ollama", "lmstudio", "lm studio", "huggingface", "gguf"]) {
        (Glyph::Sparkle, glyphs::category_color(Category::Model))
    } else if has(&["download"]) {
        (Glyph::Download, GREEN)
    } else if has(&["browser", "chrome", "edge", "firefox", "brave", "opera", "vivaldi"]) {
        (Glyph::Globe, glass::BLUE)
    } else if has(&["thumb", "iconcache", "icon cache"]) {
        (Glyph::Photo, glass::PURPLE)
    } else if has(&["error", "report", "crash", "dump"]) {
        (Glyph::Report, glass::RED)
    } else if has(&["npm", "yarn", "pnpm", "node"]) {
        (Glyph::Code, (255, 55, 95))
    } else if has(&["cargo", "rust", "gradle", "nuget", "pip", "maven", "go-build", "gomod", "conda", "vscode", "android", "dotnet", "cache"]) {
        (Glyph::Code, glyphs::category_color(Category::Code))
    } else if has(&["temp", "tmp"]) {
        (Glyph::Clock, if has(&["windows"]) { (255, 214, 10) } else { glass::ORANGE })
    } else if has(&["log"]) {
        (Glyph::Report, glyphs::category_color(Category::System))
    } else if it.action == CleanAction::Open {
        (Glyph::Folder, glass::TEAL)
    } else {
        (Glyph::Package, glyphs::category_color(Category::Code))
    }
}

/// Tinted glass tile holding a glyph (the row "icon").
fn tile(p: &Painter, r: Rect, g: Glyph, col: Rgb) {
    let rad = 10.0;
    glass::glow(p, r.shrink(3.0), rad, rgba(col, 40), 12.0);
    glass::gradient_rrect(p, r, rad, rgba(glass::lerp_rgb(col, (255, 255, 255), 0.12), 84), rgba(col, 38));
    glass::rim_tinted(p, r, rad, 0.8, Some((col, 0.45)));
    glyph(p, r.center(), r.width() * 0.52, g, rgba(glass::lerp_rgb(col, (255, 255, 255), 0.6), 255));
}

/// Four-point sparkle: an astroid (concave sides, sharp tips), filled as a fan from its center.
fn star(p: &Painter, c: Pos2, r: f32, col: Color32) {
    let n = 64u32;
    let mut mesh = Mesh::default();
    mesh.colored_vertex(c, col);
    for i in 0..n {
        let a = i as f32 / n as f32 * TAU;
        let (sn, cs) = a.sin_cos();
        let f = |v: f32| v.signum() * v.abs().powf(2.6);
        mesh.colored_vertex(c + vec2(f(cs), f(sn)) * r, col);
    }
    for i in 0..n {
        mesh.add_triangle(0, 1 + i, 1 + (i + 1) % n);
    }
    p.add(Shape::mesh(mesh));
}

fn glyph(p: &Painter, c: Pos2, s: f32, g: Glyph, col: Color32) {
    let st = Stroke::new(1.5, col);
    let thin = Stroke::new(1.2, col);
    let v = |x: f32, y: f32| c + vec2(x * s, y * s);
    match g {
        Glyph::Bin => {
            p.line_segment([v(-0.44, -0.3), v(0.44, -0.3)], st);
            p.add(Shape::line(vec![v(-0.14, -0.3), v(-0.14, -0.44), v(0.14, -0.44), v(0.14, -0.3)], st));
            p.add(Shape::closed_line(vec![v(-0.33, -0.18), v(0.33, -0.18), v(0.26, 0.46), v(-0.26, 0.46)], st));
            p.line_segment([v(-0.1, -0.04), v(-0.08, 0.32)], thin);
            p.line_segment([v(0.1, -0.04), v(0.08, 0.32)], thin);
        }
        Glyph::Clock => {
            p.circle_stroke(c, s * 0.44, st);
            p.add(Shape::line(vec![v(0.0, -0.26), v(0.0, 0.0), v(0.2, 0.12)], st));
        }
        Glyph::Globe => {
            p.circle_stroke(c, s * 0.44, st);
            let pts: Vec<Pos2> = (0..=28)
                .map(|i| {
                    let a = i as f32 / 28.0 * TAU;
                    v(a.cos() * 0.18, a.sin() * 0.44)
                })
                .collect();
            p.add(Shape::closed_line(pts, thin));
            p.line_segment([v(-0.44, 0.0), v(0.44, 0.0)], thin);
            p.line_segment([v(-0.37, -0.22), v(0.37, -0.22)], thin);
            p.line_segment([v(-0.37, 0.22), v(0.37, 0.22)], thin);
        }
        Glyph::Code => {
            p.rect_stroke(Rect::from_center_size(c, vec2(s * 0.94, s * 0.78)), s * 0.16, st, StrokeKind::Middle);
            p.add(Shape::line(vec![v(-0.14, -0.14), v(-0.29, 0.0), v(-0.14, 0.14)], st));
            p.add(Shape::line(vec![v(0.14, -0.14), v(0.29, 0.0), v(0.14, 0.14)], st));
            p.line_segment([v(0.05, -0.19), v(-0.05, 0.19)], thin);
        }
        Glyph::Download => {
            p.line_segment([v(0.0, -0.44), v(0.0, 0.14)], st);
            p.add(Shape::line(vec![v(-0.2, -0.06), v(0.0, 0.15), v(0.2, -0.06)], st));
            p.add(Shape::line(vec![v(-0.42, 0.1), v(-0.42, 0.42), v(0.42, 0.42), v(0.42, 0.1)], st));
        }
        Glyph::Sparkle => {
            star(p, v(-0.08, 0.08), s * 0.46, col);
            star(p, v(0.3, -0.3), s * 0.2, col);
        }
        Glyph::Windows => {
            let q = s * 0.38;
            let o = q / 2.0 + s * 0.035;
            for (dx, dy) in [(-1.0f32, -1.0f32), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                p.rect_filled(Rect::from_center_size(c + vec2(dx * o, dy * o), vec2(q, q)), 1.5, col);
            }
        }
        Glyph::Report => {
            p.add(Shape::closed_line(vec![v(-0.32, -0.44), v(0.12, -0.44), v(0.32, -0.24), v(0.32, 0.44), v(-0.32, 0.44)], st));
            p.line_segment([v(0.0, -0.2), v(0.0, 0.1)], st);
            p.circle_filled(v(0.0, 0.25), s * 0.055, col);
        }
        Glyph::Photo => {
            p.rect_stroke(Rect::from_center_size(c, vec2(s * 0.92, s * 0.74)), s * 0.12, st, StrokeKind::Middle);
            p.add(Shape::line(vec![v(-0.38, 0.27), v(-0.1, -0.02), v(0.06, 0.14), v(0.18, 0.03), v(0.38, 0.24)], thin));
            p.circle_filled(v(0.18, -0.14), s * 0.07, col);
        }
        Glyph::Folder => {
            p.add(Shape::closed_line(
                vec![v(-0.46, -0.32), v(-0.14, -0.32), v(-0.03, -0.2), v(0.46, -0.2), v(0.46, 0.36), v(-0.46, 0.36)],
                thin,
            ));
        }
        Glyph::Package => {
            let hex = vec![v(0.0, -0.44), v(0.4, -0.22), v(0.4, 0.22), v(0.0, 0.44), v(-0.4, 0.22), v(-0.4, -0.22)];
            p.add(Shape::closed_line(hex, st));
            p.add(Shape::line(vec![v(-0.4, -0.22), v(0.0, 0.0), v(0.4, -0.22)], thin));
            p.line_segment([v(0.0, 0.0), v(0.0, 0.44)], thin);
        }
        Glyph::Check => {
            p.add(Shape::line(vec![v(-0.3, 0.02), v(-0.08, 0.24), v(0.32, -0.22)], Stroke::new(s * 0.09, col)));
        }
        Glyph::Cloud => {
            p.circle_filled(v(-0.2, 0.1), s * 0.2, col);
            p.circle_filled(v(0.04, -0.06), s * 0.27, col);
            p.circle_filled(v(0.26, 0.12), s * 0.18, col);
            p.rect_filled(Rect::from_min_max(v(-0.2, 0.08), v(0.26, 0.3)), 0.0, col);
        }
        Glyph::Lock => {
            let body = Rect::from_min_max(v(-0.34, -0.04), v(0.34, 0.44));
            p.rect_filled(body, s * 0.1, col);
            let arc: Vec<Pos2> = (0..=16)
                .map(|i| {
                    let a = std::f32::consts::PI + i as f32 / 16.0 * std::f32::consts::PI;
                    v(0.0, -0.16) + vec2(a.cos(), a.sin()) * s * 0.22
                })
                .collect();
            let mut shackle = vec![v(-0.22, -0.04)];
            shackle.extend(arc);
            shackle.push(v(0.22, -0.04));
            p.add(Shape::line(shackle, Stroke::new(s * 0.1, col)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::overview::headless::{Headless, BTN};
    use super::*;

    const GB: u64 = 1 << 30;
    const MB: u64 = 1 << 20;

    fn item(id: &str, action: CleanAction, safety: Safety, size: Option<u64>) -> CleanItem {
        CleanItem {
            id: id.into(),
            title: id.into(),
            detail: String::new(),
            paths: Vec::new(),
            size,
            files: 0,
            action,
            safety,
            needs_admin: false,
            busy: false,
            result: None,
            result_ok: false,
        }
    }

    fn state(bin: Option<u64>) -> CleanupState {
        CleanupState {
            items: vec![
                item("recycle-bin", CleanAction::EmptyRecycleBin, Safety::Safe, bin),
                item("temp", CleanAction::DeleteOld, Safety::Safe, Some(GB)),
                item("downloads", CleanAction::Open, Safety::Review, Some(5 * GB)),
            ],
            updated: Some(Instant::now()),
            ..Default::default()
        }
    }

    /// Pretend the live arm was set `ago`.
    fn age(st: &mut CleanupUi, ago: Duration) {
        if let Some((_, t, _)) = &mut st.confirm {
            *t = Instant::now().checked_sub(ago).expect("uptime");
        }
    }

    fn armed_at(st: &CleanupUi) -> Option<Instant> {
        st.confirm.as_ref().map(|(_, t, _)| *t)
    }

    #[test]
    fn confirm_waits_after_arming() {
        let ms = Duration::from_millis;
        assert_eq!(confirm_step(None), Step::Arm);
        assert_eq!(confirm_step(Some(ms(0))), Step::Wait);
        assert_eq!(confirm_step(Some(ms(200))), Step::Wait);
        assert_eq!(confirm_step(Some(confirm_min() - ms(1))), Step::Wait);
        assert_eq!(confirm_step(Some(confirm_min())), Step::Go);
        assert_eq!(confirm_step(Some(ms(3900))), Step::Go);
    }

    /// "Clean safe items" driven by real egui clicks: a double-click arms but never confirms, a click within
    /// 450 ms of arming is ignored without re-arming, and only a later single click runs the cleanup.
    #[test]
    fn clean_safe_items_needs_two_separate_clicks() {
        let mut h = Headless::new();
        let mut st = CleanupUi::default();
        let c = state(Some(300 * MB));
        let now = stake(&c, ALL, false);
        let mut ran = 0;
        let press = |ui: &mut Ui, st: &mut CleanupUi, ran: &mut u32| {
            let resp = ui.interact(BTN, Id::new("cl-clean-all"), Sense::click());
            if deliberate(&resp) && st.confirm_click(ALL, now) {
                *ran += 1;
            }
            false
        };
        let at = BTN.center();
        h.frame(0.0, vec![], &mut |ui: &mut Ui| press(ui, &mut st, &mut ran));

        // A double-click: the first click arms, the second is ignored.
        h.click(1.0, at, &mut |ui: &mut Ui| press(ui, &mut st, &mut ran));
        let t0 = armed_at(&st).expect("armed by the first click");
        h.click(0.1, at, &mut |ui: &mut Ui| press(ui, &mut st, &mut ran));
        assert_eq!(ran, 0);
        assert_eq!(armed_at(&st), Some(t0), "the double-click's second click neither confirms nor re-arms");

        // Even when the arm is old enough, a click that is part of a double or triple click never confirms.
        age(&mut st, Duration::from_millis(900));
        let t1 = armed_at(&st);
        h.click(0.1, at, &mut |ui: &mut Ui| press(ui, &mut st, &mut ran));
        assert_eq!(ran, 0);
        assert_eq!(armed_at(&st), t1);

        // A single click 200 ms after arming: ignored, and the arm keeps its time.
        age(&mut st, Duration::from_millis(200));
        let t2 = armed_at(&st);
        h.click(1.0, at, &mut |ui: &mut Ui| press(ui, &mut st, &mut ran));
        assert_eq!(ran, 0);
        assert_eq!(armed_at(&st), t2, "an early click doesn't re-arm");

        // A single click 600 ms after arming confirms, once.
        age(&mut st, Duration::from_millis(600));
        h.click(1.0, at, &mut |ui: &mut Ui| press(ui, &mut st, &mut ran));
        assert_eq!(ran, 1);
        assert!(st.confirm.is_none());
    }

    #[test]
    fn held_enter_on_a_focused_confirm_never_confirms() {
        let mut h = Headless::new();
        let mut st = CleanupUi::default();
        let now = stake(&state(Some(300 * MB)), ALL, false);
        let mut ran = 0;
        let id = Id::new("cl-clean-all");
        let press = |ui: &mut Ui, st: &mut CleanupUi, ran: &mut u32| {
            let resp = ui.interact(BTN, id, Sense::click());
            if deliberate(&resp) && st.confirm_click(ALL, now) {
                *ran += 1;
            }
        };
        h.frame(0.0, vec![], &mut |ui: &mut Ui| {
            press(ui, &mut st, &mut ran);
            ui.memory_mut(|m| m.request_focus(id));
        });
        h.key(0.1, Key::Enter, true, &mut |ui: &mut Ui| press(ui, &mut st, &mut ran));
        assert!(st.confirming(ALL), "a fresh Enter arms");
        // The key stays down: auto-repeat every 33 ms for 2 s, with the arm looking old enough.
        for _ in 0..60 {
            age(&mut st, Duration::from_millis(900));
            h.key(0.033, Key::Enter, true, &mut |ui: &mut Ui| press(ui, &mut st, &mut ran));
        }
        assert_eq!(ran, 0, "auto-repeat never confirms");
        h.key(0.1, Key::Enter, false, &mut |ui: &mut Ui| press(ui, &mut st, &mut ran));
        h.key(0.5, Key::Enter, true, &mut |ui: &mut Ui| press(ui, &mut st, &mut ran));
        assert_eq!(ran, 1, "a second, separate press does");
    }

    /// The bin is re-measured after Space recycled into it (size None): nothing can be armed or confirmed
    /// until it is known, and an arm made with the old size is dropped when the size changes.
    #[test]
    fn stale_recycle_bin_blocks_and_disarms_clean_safe_items() {
        let ctx = Context::default();
        let c = state(Some(300 * MB));
        assert_eq!(stake(&c, ALL, false), Some((GB + 300 * MB, 300 * MB)));
        assert_eq!(stake(&c, "recycle-bin", false), Some((300 * MB, 300 * MB)));
        assert_eq!(stake(&c, "temp", false), Some((GB, 0)));

        let mut st = CleanupUi::default();
        assert!(!st.confirm_click(ALL, stake(&c, ALL, false)));
        st.begin(&ctx, &c, false);
        assert!(st.confirming(ALL), "unchanged sizes keep the arm");

        // Space moved 25 GB into the bin; the hub marks the bin stale while it re-measures.
        let measuring = state(None);
        assert!(stale(&measuring));
        assert_eq!(stake(&measuring, ALL, false), None);
        assert_eq!(stake(&measuring, "recycle-bin", false), None);
        st.begin(&ctx, &measuring, false);
        assert!(st.confirm.is_none(), "a stale bin drops the arm");
        assert!(!st.confirm_click(ALL, stake(&measuring, ALL, false)));
        assert!(st.confirm.is_none(), "and nothing can be armed while it is measured");
        let (label, kind) = pill_state(&measuring.items[0], false, false);
        assert_eq!(label, "Measuring\u{2026}");
        assert!(matches!(kind, PillKind::Off(_)), "the bin's Empty button is disabled while measuring");

        // Armed with the old size, then the new size arrives: the arm is dropped, never confirmed.
        st.confirm_click(ALL, stake(&c, ALL, false));
        age(&mut st, Duration::from_millis(900));
        let grown = state(Some(25 * GB + 300 * MB));
        st.begin(&ctx, &grown, false);
        assert!(st.confirm.is_none(), "a grown bin drops the arm");
        assert!(!st.confirm_click(ALL, stake(&grown, ALL, false)), "the next click only arms");
        assert_eq!(st.confirm.as_ref().map(|(_, _, s)| *s), Some((26 * GB + 300 * MB, 25 * GB + 300 * MB)));

        // Per-item "Empty" too.
        let mut st = CleanupUi::default();
        st.confirm_click("recycle-bin", stake(&c, "recycle-bin", false));
        st.begin(&ctx, &grown, false);
        assert!(st.confirm.is_none());
    }

    #[test]
    fn armed_labels_say_what_goes_and_how_much() {
        let bin = item("recycle-bin", CleanAction::EmptyRecycleBin, Safety::Safe, Some(25 * GB));
        let (label, kind) = pill_state(&bin, false, true);
        assert_eq!(label, format!("Click again to empty {}", fmt::bytes(25 * GB)));
        assert!(matches!(kind, PillKind::Go(Tone::Danger, true)));
        let (label, _) = pill_state(&bin, false, false);
        assert_eq!(label, "Empty");

        let (b, rest) = (fmt::bytes(25 * GB), fmt::bytes(GB + 400 * MB));
        let wide = clean_all_label((26 * GB + 400 * MB, 25 * GB), |_| true);
        assert_eq!(wide, format!("Click again to empty the Recycle Bin ({b}) and clean {rest}"));
        // However narrow the pill, the Recycle Bin and both amounts stay in the label.
        let narrow = clean_all_label((26 * GB + 400 * MB, 25 * GB), |_| false);
        assert!(narrow.contains("bin") && narrow.contains(&b) && narrow.contains(&rest), "{narrow}");
        let only_bin = clean_all_label((25 * GB, 25 * GB), |_| false);
        assert!(only_bin.contains("Recycle Bin") && only_bin.contains(&b), "{only_bin}");
        let no_bin = clean_all_label((GB, 0), |_| false);
        assert_eq!(no_bin, format!("Click again to clean {}", fmt::bytes(GB)));
    }

    /// The donut's hover is layer-aware: a popover drawn above it hides it from the pointer.
    #[test]
    fn ring_hover_respects_overlays() {
        let a = item("temp", CleanAction::DeleteOld, Safety::Safe, Some(GB));
        let segs = vec![Seg { it: &a, size: GB, color: GREEN }];
        let c = pos2(300.0, 200.0);
        let mut probe = |ui: &mut Ui| {
            let p = ui.painter().clone();
            ring(ui, &p, c, 60.0, 12.0, &segs, None, false, 0.0)
        };
        let on_band = c + vec2(0.0, -54.0);
        let mut h = Headless::new();
        h.hover(on_band, &mut probe);
        // The appear animation sweeps the ring in; let it finish.
        for _ in 0..20 {
            h.frame(0.1, vec![], &mut probe);
        }
        assert_eq!(h.hover(on_band, &mut probe), Some(0));
        h.cover = Some(Rect::from_center_size(c, vec2(200.0, 200.0)));
        assert_eq!(h.hover(on_band, &mut probe), None, "covered by a popover");
    }
}
