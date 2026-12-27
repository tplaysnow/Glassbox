//! GPU ▸ Processes: the apps using the GPUs right now, in a table like the Processes tab's (sortable columns,
//! search, the springy selection lens). Double-click, Enter or "Show in Processes" jumps to the app there.

use std::borrow::Cow;
use std::collections::HashMap;

use egui::{pos2, vec2, Align2, Id, Key, Rect, Response, ScrollArea, Sense, Ui, UiBuilder};

use super::{engine_color, pct, Cx};
use crate::fmt;
use crate::glass::{self, rgba, text2, text3, Tone, TEXT};
use crate::gpu::{GpuProc, GpuView};
use crate::netui::{widgets, Action, ProcRef};

const ROW_H: f32 = widgets::ROW_H;
const SEARCH_ID: &str = "gpu-proc-search";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Sort {
    Name,
    Pid,
    Gpu,
    Engine,
    Usage,
    Dedicated,
    Shared,
}

pub struct ProcsUi {
    search: String,
    sort: Sort,
    desc: bool,
    /// The selected row: (PID, GPU key). A process using two GPUs has a row for each.
    sel: Option<(u32, u64)>,
    /// Row order of the last frame (keyboard navigation).
    order: Vec<(u32, u64)>,
    scroll_to: Option<usize>,
    /// The sort changed: scroll the selected row into view once the new order is known.
    reveal: bool,
    scroll_state: (f32, f32),
}

impl ProcsUi {
    pub fn find(&mut self, text: &str) {
        self.search = text.to_owned();
    }

    pub fn search_text(&self) -> &str {
        self.search.trim()
    }
}

impl Default for ProcsUi {
    fn default() -> Self {
        Self { search: String::new(), sort: Sort::Usage, desc: true, sel: None, order: Vec::new(), scroll_to: None, reveal: false, scroll_state: (0.0, 0.0) }
    }
}

/// What a row shows, resolved for sorting and searching.
struct RowIn<'a> {
    p: &'a GpuProc,
    name: Cow<'a, str>,
    gpu: &'a str,
}

/// Indices of the rows matching `q` (name, PID, engine or GPU), sorted by `sort` (busiest first breaks ties).
fn order(rows: &[RowIn], q: &str, sort: Sort, desc: bool) -> Vec<usize> {
    let q = q.trim().to_lowercase();
    let mut idx: Vec<usize> = (0..rows.len())
        .filter(|&i| {
            let r = &rows[i];
            q.is_empty()
                || r.name.to_lowercase().contains(&q)
                || r.p.pid.to_string().starts_with(&q)
                || r.p.engine.to_lowercase().contains(&q)
                || r.gpu.to_lowercase().contains(&q)
        })
        .collect();
    let util = |p: &GpuProc| if p.util.is_finite() { p.util } else { -1.0 };
    // Case-insensitive without allocating a lowercase copy per comparison.
    fn lower(s: &str) -> impl Iterator<Item = char> + '_ {
        s.chars().flat_map(char::to_lowercase)
    }
    idx.sort_by(|&a, &b| {
        let (x, y) = (&rows[a], &rows[b]);
        let o = match sort {
            Sort::Name => lower(&x.name).cmp(lower(&y.name)),
            Sort::Pid => x.p.pid.cmp(&y.p.pid),
            Sort::Gpu => lower(x.gpu).cmp(lower(y.gpu)),
            Sort::Engine => lower(&x.p.engine).cmp(lower(&y.p.engine)),
            Sort::Usage => util(x.p).total_cmp(&util(y.p)),
            Sort::Dedicated => x.p.dedicated.cmp(&y.p.dedicated),
            Sort::Shared => x.p.shared.cmp(&y.p.shared),
        };
        let o = if desc { o.reverse() } else { o };
        // Idle rows have no engine: they go after the named ones in both directions.
        let o = if sort == Sort::Engine { x.p.engine.is_empty().cmp(&y.p.engine.is_empty()).then(o) } else { o };
        o.then_with(|| util(y.p).total_cmp(&util(x.p))).then_with(|| x.p.pid.cmp(&y.p.pid)).then_with(|| x.p.gpu.cmp(&y.p.gpu))
    });
    idx
}

/// One row per (process, GPU), named from the app's process snapshot ("Process 1234" when it isn't in it).
fn rows_in<'a>(view: &'a GpuView, procs: &'a HashMap<u32, ProcRef>, gpu_names: &'a [(u64, String)]) -> Vec<RowIn<'a>> {
    view.procs
        .iter()
        .map(|p| RowIn {
            p,
            name: match procs.get(&p.pid) {
                Some(r) => Cow::Borrowed(r.name.as_str()),
                None if p.pid == 4 => Cow::Borrowed("System"),
                None => Cow::Owned(format!("Process {}", p.pid)),
            },
            gpu: gpu_names.iter().find(|(k, _)| *k == p.gpu).map_or("", |(_, n)| n.as_str()),
        })
        .collect()
}

// ------------------------------------------------------------------ toolbar

pub fn toolbar(ui: &mut Ui, rect: Rect, st: &mut ProcsUi, cx: &mut Cx) {
    let p = ui.painter().clone();
    let (y, h) = (rect.top() + 2.0, rect.height() - 4.0);
    // "Show in Processes" on the far right, live once a known process is selected.
    let bw = 150.0;
    let br = Rect::from_min_size(pos2(rect.right() - bw, y), vec2(bw, h));
    let target = st.sel.map(|(pid, _)| pid).filter(|pid| cx.procs.contains_key(pid));
    if let Some(pid) = target {
        if glass::pill_button(ui, Id::new("gpu-proc-show"), br, "Show in Processes", Tone::Accent, false).clicked() {
            cx.actions.push(Action::ShowProcess(pid));
        }
    } else {
        let resp = ui.interact(br, Id::new("gpu-proc-show-off"), Sense::hover());
        glass::capsule(&p, br, 0.0, None);
        p.text(br.center(), Align2::CENTER_CENTER, "Show in Processes", glass::font_sb(13.0), text3());
        resp.on_hover_text(if st.sel.is_some() { "That process has ended" } else { "Select an app first" });
    }
    let sw = (rect.width() - bw - 24.0).min(300.0);
    if sw >= 140.0 {
        let sr = Rect::from_min_size(pos2(rect.left(), rect.top()), vec2(sw, rect.height()));
        widgets::search_field(ui, Id::new(SEARCH_ID), sr, &mut st.search, if sw >= 230.0 { "Search app, PID or engine" } else { "Search" });
        // Count between the search field and the button.
        let v = cx.view;
        if v.procs_ready && !v.procs.is_empty() {
            let apps = distinct(v.procs.iter().map(|p| p.pid));
            let gpus = distinct(v.procs.iter().map(|p| p.gpu));
            let mut label = format!("{apps} app{}", if apps == 1 { "" } else { "s" });
            if v.gpus.len() >= 2 {
                label.push_str(&format!(" on {gpus} GPU{}", if gpus == 1 { "" } else { "s" }));
            }
            let room = br.left() - 14.0 - (sr.right() + 14.0);
            let g = p.layout_no_wrap(label, glass::font(12.5), text2());
            if g.size().x <= room {
                p.galley(pos2(br.left() - 14.0 - g.size().x, rect.center().y - g.size().y / 2.0), g, text2());
            }
        }
    }
}

fn distinct<T: Ord>(it: impl Iterator<Item = T>) -> usize {
    let mut v: Vec<T> = it.collect();
    v.sort_unstable();
    v.dedup();
    v.len()
}

// ------------------------------------------------------------------ body

/// Column spans (x0, x1), taken from the right. Shared, Engine and GPU drop out as the table narrows.
struct Cols {
    name: (f32, f32),
    pid: (f32, f32),
    gpu: Option<(f32, f32)>,
    engine: Option<(f32, f32)>,
    usage: (f32, f32),
    dedicated: (f32, f32),
    shared: Option<(f32, f32)>,
}

/// The Name column keeps at least this much; optional columns drop out (Shared, then Engine, then GPU) to give it.
const NAME_MIN: f32 = 200.0;

impl Cols {
    fn new(r: Rect, multi: bool) -> Self {
        let w = r.width();
        let gpu_w = (w * 0.14).clamp(110.0, 180.0);
        let sets = [(true, true, multi), (false, true, multi), (false, false, multi), (false, false, false)];
        let mut cols = None;
        for (shared, engine, gpu) in sets {
            let c = Self::with(r, shared, engine, gpu.then_some(gpu_w));
            let fits = c.name.1 - c.name.0 >= NAME_MIN;
            cols = Some(c);
            if fits {
                break;
            }
        }
        cols.expect("at least one column set")
    }

    fn with(r: Rect, shared: bool, engine: bool, gpu: Option<f32>) -> Self {
        let mut right = r.right() - 18.0;
        let mut take = |width: f32, gap: f32| {
            let c = (right - width, right);
            right -= width + gap;
            c
        };
        let shared = shared.then(|| take(84.0, 12.0));
        let dedicated = take(90.0, 12.0);
        let usage = take(70.0, 18.0);
        let engine = engine.then(|| take(122.0, 14.0));
        let gpu = gpu.map(|gw| take(gw, 14.0));
        let pid = take(56.0, 14.0);
        Cols { name: (r.left() + 12.0, right + 14.0), pid, gpu, engine, usage, dedicated, shared }
    }
}

pub fn body(ui: &mut Ui, rect: Rect, st: &mut ProcsUi, cx: &mut Cx) {
    let p = ui.painter().clone();
    widgets::panel(&p, rect);
    let view = cx.view;
    if view.gpus.is_empty() {
        let (title, detail) = match (&view.error, view.updated) {
            (Some(e), _) => ("Couldn\u{2019}t read your GPUs", Some(e.as_str())),
            (None, None) => ("Reading GPU\u{2026}", None),
            (None, Some(_)) => ("No GPU found", Some("Windows didn\u{2019}t report a graphics adapter Glassbox can measure.")),
        };
        widgets::empty_state(&p, rect, title, detail);
        return;
    }
    if let Some(e) = &view.procs_error {
        widgets::empty_state(&p, rect, "Per-app GPU use isn\u{2019}t available", Some(e.as_str()));
        return;
    }
    if !view.procs_ready {
        widgets::empty_state(&p, rect, "Measuring GPU use\u{2026}", Some("Glassbox compares two samples to see which apps use the GPU."));
        return;
    }
    if view.procs.is_empty() {
        widgets::empty_state(&p, rect, "No app is using the GPU right now", Some("Games, video, browsers and creative apps show up here while they draw or compute."));
        st.order.clear();
        return;
    }
    let multi = view.gpus.len() >= 2;
    let procs = cx.procs;
    let gpu_names: Vec<(u64, String)> = view.gpus.iter().map(|g| (g.key, g.short_name())).collect();
    let rows = rows_in(view, procs, &gpu_names);

    let cols = Cols::new(rect, multi);
    let header = Rect::from_min_size(rect.min + vec2(0.0, 6.0), vec2(rect.width(), 28.0));
    let mut specs: Vec<(Sort, &str, (f32, f32), bool)> = vec![(Sort::Name, "Name", cols.name, false), (Sort::Pid, "PID", cols.pid, true)];
    if let Some(c) = cols.gpu {
        specs.push((Sort::Gpu, "GPU", c, false));
    }
    if let Some(c) = cols.engine {
        specs.push((Sort::Engine, "Engine", c, false));
    }
    specs.push((Sort::Usage, "Usage", cols.usage, true));
    specs.push((Sort::Dedicated, "Dedicated", cols.dedicated, true));
    if let Some(c) = cols.shared {
        specs.push((Sort::Shared, "Shared", c, true));
    }
    for (key, label, (x0, x1), right) in specs {
        let r = Rect::from_min_max(pos2(x0, header.top()), pos2(x1, header.bottom()));
        let active = st.sort == key;
        if widgets::header_cell(ui, Id::new(("gpu-proc-hdr", label)), r, label, right, active, st.desc) {
            if active {
                st.desc = !st.desc;
            } else {
                st.sort = key;
                st.desc = matches!(key, Sort::Usage | Sort::Dedicated | Sort::Shared);
            }
            st.reveal = true;
        }
    }
    widgets::hline(&p, rect.left() + 12.0, rect.right() - 12.0, header.bottom() + 3.0);
    let body = Rect::from_min_max(pos2(rect.left(), header.bottom() + 6.0), pos2(rect.right(), rect.bottom() - 6.0));

    let idx = order(&rows, &st.search, st.sort, st.desc);
    st.order = idx.iter().map(|&i| (rows[i].p.pid, rows[i].p.gpu)).collect();
    if std::mem::take(&mut st.reveal) {
        st.scroll_to = st.sel.and_then(|s| st.order.iter().position(|k| *k == s));
    }
    if let Some(pid) = keys(ui, st, procs) {
        cx.actions.push(Action::ShowProcess(pid));
    }
    if idx.is_empty() {
        widgets::empty_state(&p, body, &format!("No apps match \u{201c}{}\u{201d}", st.search.trim()), Some("Try an app name, a PID or an engine like 3D or Video Decode."));
        return;
    }
    let sel_index = st.sel.and_then(|s| st.order.iter().position(|k| *k == s));
    let spring_id = Id::new("gpu-proc-sel-spring");
    if sel_index.is_none() {
        glass::forget_spring(ui.ctx(), spring_id);
    }
    let mut area = ScrollArea::vertical().id_salt("gpu-proc-rows").auto_shrink([false, false]);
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
    let mut open = None;
    let cxr: &Cx = cx;
    let out = ui
        .scope_builder(UiBuilder::new().max_rect(body), |ui| {
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            area.show_rows(ui, ROW_H, idx.len(), |ui, range| {
                let content_top = ui.cursor().top() - range.start as f32 * ROW_H;
                let full_w = ui.available_width();
                let left = ui.max_rect().left();
                if let Some(si) = sel_index {
                    let (y, vel) = glass::spring(ui.ctx(), spring_id, si as f32);
                    let stretch = (vel.abs() * 0.9).min(10.0);
                    widgets::selection_pill(ui.painter(), left, full_w, content_top + y * ROW_H, ROW_H, stretch);
                }
                for i in range {
                    let row = &rows[idx[i]];
                    let (r, resp) = ui.allocate_exact_size(vec2(full_w, ROW_H), Sense::click());
                    paint_row(ui, r, &resp, &cols, row, view, cxr, Some(i) == sel_index);
                    if resp.clicked() {
                        clicked = Some((row.p.pid, row.p.gpu));
                    }
                    if resp.double_clicked() && procs.contains_key(&row.p.pid) {
                        open = Some(row.p.pid);
                    }
                }
            })
        })
        .inner;
    st.scroll_state = (out.state.offset.y, out.inner_rect.height());
    if let Some(k) = clicked {
        st.sel = Some(k);
    }
    if let Some(pid) = open {
        cx.actions.push(Action::ShowProcess(pid));
    }
}

/// Arrow keys / Home / End move the selection, Enter shows the app on the Processes tab, Esc clears the search
/// or the selection, Ctrl+F finds.
/// Returns the PID to show when Enter was pressed on a selected app.
fn keys(ui: &Ui, st: &mut ProcsUi, procs: &HashMap<u32, ProcRef>) -> Option<u32> {
    let ctx = ui.ctx().clone();
    let sid = Id::new(SEARCH_ID);
    let (find, esc, up, down, home, end, enter) = ctx.input(|i| {
        (
            i.modifiers.command && i.key_pressed(Key::F),
            i.key_pressed(Key::Escape),
            i.key_pressed(Key::ArrowUp),
            i.key_pressed(Key::ArrowDown),
            i.key_pressed(Key::Home),
            i.key_pressed(Key::End),
            i.key_pressed(Key::Enter),
        )
    });
    if find {
        ctx.memory_mut(|m| m.request_focus(sid));
    }
    // The search field has already run this frame (toolbar before body), and it gives up focus on Enter; egui
    // drops focus on Escape before any widget runs. Last frame's focus tells that the key was meant for the field.
    let in_search = ctx.memory(|m| m.has_focus(sid) || m.had_focus_last_frame(sid));
    if ctx.wants_keyboard_input() && !in_search {
        return None;
    }
    if esc {
        if in_search {
            st.search.clear();
            ctx.memory_mut(|m| m.surrender_focus(sid));
        } else if st.sel.is_some() {
            st.sel = None;
        } else {
            st.search.clear();
        }
        return None;
    }
    let n = st.order.len();
    if n > 0 && (up || down || (!in_search && (home || end))) {
        let cur = st.sel.and_then(|s| st.order.iter().position(|k| *k == s));
        let next = match cur {
            _ if home && !in_search => 0,
            _ if end && !in_search => n - 1,
            None => 0,
            Some(c) if up => c.saturating_sub(1),
            Some(c) => (c + 1).min(n - 1),
        };
        st.sel = Some(st.order[next]);
        st.scroll_to = Some(next);
    }
    // Only a row that is in the list (not one the search has hidden) opens.
    let listed = st.sel.filter(|s| st.order.contains(s));
    listed.map(|(pid, _)| pid).filter(|pid| enter && !in_search && procs.contains_key(pid))
}

#[allow(clippy::too_many_arguments)]
fn paint_row(ui: &Ui, r: Rect, resp: &Response, cols: &Cols, row: &RowIn, view: &GpuView, cx: &Cx, selected: bool) {
    let p = ui.painter();
    if resp.hovered() && !selected {
        widgets::row_hover(p, r);
    }
    let cy = r.center().y;
    let gp = row.p;
    let known = cx.procs.contains_key(&gp.pid) || gp.pid == 4;
    let main = if known { TEXT } else { text2() };
    let small = glass::font(12.5);

    // Name
    let (x0, x1) = cols.name;
    cx.proc_icon(p, Rect::from_center_size(pos2(x0 + 10.0, cy), vec2(20.0, 20.0)), gp.pid);
    let g = glass::elided(p, &row.name, x1 - x0 - 36.0, glass::font(13.5), main);
    p.galley(pos2(x0 + 30.0, cy - g.size().y / 2.0), g, main);

    p.text(pos2(cols.pid.1, cy), Align2::RIGHT_CENTER, gp.pid.to_string(), small.clone(), text2());
    if let Some((g0, g1)) = cols.gpu {
        let g = glass::elided(p, row.gpu, g1 - g0, small.clone(), text2());
        p.galley(pos2(g0, cy - g.size().y / 2.0), g, text2());
    }
    if let Some((e0, e1)) = cols.engine {
        if gp.engine.is_empty() {
            // Idle (no engine busy enough to name): a quiet dash, like the other tables' empty values.
            p.text(pos2(e0, cy), Align2::LEFT_CENTER, "\u{2014}", small.clone(), text3());
        } else {
            let col = engine_color(&gp.engine);
            p.circle_filled(pos2(e0 + 3.5, cy), 3.0, rgba(col, 230));
            let g = glass::elided(p, &gp.engine, e1 - e0 - 12.0, small.clone(), text2());
            p.galley(pos2(e0 + 12.0, cy - g.size().y / 2.0), g, text2());
        }
    }

    // Usage with a heat pill behind it, like the CPU column of the Processes tab.
    let u = gp.util;
    if u.is_finite() && u >= 0.5 {
        let pill = egui::Rect::from_min_max(pos2(cols.usage.0 + 8.0, cy - 11.0), pos2(cols.usage.1 + 9.0, cy + 11.0));
        let a = (28.0 + (u / 30.0).min(1.0) * 120.0) as u8;
        let heat = glass::heat((u * 2.5).min(100.0));
        glass::glow(p, pill.shrink(1.0), 10.0, rgba(heat, (a as f32 * 0.85) as u8), 16.0);
        glass::gradient_rrect(p, pill, 11.0, rgba(heat, a), rgba(heat, (a as f32 * 0.55) as u8));
    }
    let ucol = if !u.is_finite() || u < 0.05 { text3() } else { main };
    let ut = if u.is_finite() && u < 10.0 { fmt::percent(u) } else { pct(u) };
    p.text(pos2(cols.usage.1, cy), Align2::RIGHT_CENTER, ut, small.clone(), ucol);

    // Dedicated memory, with a purple pill when it is a large share of the card's memory.
    let total = view.gpu(gp.gpu).and_then(|g| g.dedicated_total).filter(|t| *t > 0);
    let share = total.map_or(0.0, |t| gp.dedicated as f32 / t as f32);
    if share > 0.02 {
        let pill = egui::Rect::from_min_max(pos2(cols.dedicated.0 + 4.0, cy - 11.0), pos2(cols.dedicated.1 + 9.0, cy + 11.0));
        let a = (26.0 + (share / 0.25).min(1.0) * 110.0) as u8;
        glass::glow(p, pill.shrink(1.0), 10.0, rgba(glass::PURPLE, (a as f32 * 0.85) as u8), 16.0);
        glass::gradient_rrect(p, pill, 11.0, rgba(glass::PURPLE, a), rgba(glass::PURPLE, (a as f32 * 0.55) as u8));
    }
    let dcol = if gp.dedicated == 0 { text3() } else { main };
    p.text(pos2(cols.dedicated.1, cy), Align2::RIGHT_CENTER, fmt::bytes(gp.dedicated), small.clone(), dcol);
    if let Some((_, s1)) = cols.shared {
        let scol = if gp.shared == 0 { text3() } else { text2() };
        p.text(pos2(s1, cy), Align2::RIGHT_CENTER, fmt::bytes(gp.shared), small, scol);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc_(pid: u32, gpu: u64, util: f32, engine: &str, dedicated: u64) -> GpuProc {
        GpuProc { pid, gpu, util, engine: engine.into(), dedicated, shared: dedicated / 10 }
    }

    #[test]
    fn rows_sort_and_filter() {
        let procs = [
            proc_(10, 1, 31.0, "3D", 2000),
            proc_(20, 1, 12.0, "Video Decode", 600),
            proc_(30, 2, f32::NAN, "3D", 0),
            proc_(10, 2, 8.0, "Compute", 1300),
            proc_(40, 1, 12.0, "3D", 400),
        ];
        let names = ["game.exe", "Edge", "dwm.exe", "game.exe", "obs64.exe"];
        let gpus = ["RTX 4080", "RTX 4080", "UHD Graphics 770", "UHD Graphics 770", "RTX 4080"];
        let rows: Vec<RowIn> = procs.iter().zip(names).zip(gpus).map(|((p, name), gpu)| RowIn { p, name: Cow::Borrowed(name), gpu }).collect();
        let pids = |v: Vec<usize>| v.iter().map(|&i| (rows[i].p.pid, rows[i].p.gpu)).collect::<Vec<_>>();
        // Busiest first; equal usage breaks by PID; unmeasured last.
        assert_eq!(pids(order(&rows, "", Sort::Usage, true)), vec![(10, 1), (20, 1), (40, 1), (10, 2), (30, 2)]);
        assert_eq!(pids(order(&rows, "", Sort::Usage, false))[0], (30, 2));
        // Names sort case-insensitively; the process on two GPUs keeps both rows, busiest first.
        assert_eq!(pids(order(&rows, "", Sort::Name, false)), vec![(30, 2), (20, 1), (10, 1), (10, 2), (40, 1)]);
        assert_eq!(pids(order(&rows, "", Sort::Dedicated, true)), vec![(10, 1), (10, 2), (20, 1), (40, 1), (30, 2)]);
        // Search: name, PID prefix, engine, GPU.
        assert_eq!(pids(order(&rows, "GAME", Sort::Usage, true)), vec![(10, 1), (10, 2)]);
        assert_eq!(pids(order(&rows, "2", Sort::Usage, true)), vec![(20, 1)]);
        assert_eq!(pids(order(&rows, "obs", Sort::Usage, true)), vec![(40, 1)]);
        assert_eq!(pids(order(&rows, "video", Sort::Usage, true)), vec![(20, 1)]);
        assert_eq!(pids(order(&rows, " uhd ", Sort::Pid, false)), vec![(10, 2), (30, 2)]);
        assert!(order(&rows, "nothing", Sort::Usage, true).is_empty());
    }

    #[test]
    fn idle_rows_sort_after_named_engines() {
        let procs = [proc_(10, 1, 0.0, "", 100), proc_(20, 1, 4.0, "Video Decode", 100), proc_(30, 1, 9.0, "3D", 100), proc_(40, 1, 0.0, "", 100)];
        let rows: Vec<RowIn> = procs.iter().map(|p| RowIn { p, name: Cow::Borrowed("app"), gpu: "GPU" }).collect();
        let pids = |v: Vec<usize>| v.iter().map(|&i| rows[i].p.pid).collect::<Vec<_>>();
        assert_eq!(pids(order(&rows, "", Sort::Engine, false)), vec![30, 20, 10, 40]);
        assert_eq!(pids(order(&rows, "", Sort::Engine, true)), vec![20, 30, 10, 40]);
    }

    /// One frame of the page's keyboard handling, in its real order: the search field (toolbar) runs first,
    /// then keys() (body). Returns what keys() returned.
    fn key_frame(ctx: &egui::Context, st: &mut ProcsUi, procs: &HashMap<u32, ProcRef>, events: Vec<egui::Event>) -> Option<u32> {
        let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0))), events, ..Default::default() };
        let mut out = None;
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                widgets::search_field(ui, Id::new(SEARCH_ID), Rect::from_min_size(pos2(10.0, 10.0), vec2(300.0, 30.0)), &mut st.search, "Search");
                out = keys(ui, st, procs);
            });
        });
        out
    }

    fn press(key: Key) -> egui::Event {
        egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }
    }

    /// A selected row (PID 14220), the search focused and "chrome" typed into it.
    fn typing_setup() -> (egui::Context, ProcsUi, HashMap<u32, ProcRef>) {
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = std::num::NonZeroUsize::MIN);
        let procs: HashMap<u32, ProcRef> = [14220, 9832].into_iter().map(|pid| (pid, ProcRef { name: format!("app{pid}"), exe: None, icon: None })).collect();
        let mut st = ProcsUi { sel: Some((14220, 1)), order: vec![(14220, 1), (9832, 1)], ..Default::default() };
        key_frame(&ctx, &mut st, &procs, vec![]);
        ctx.memory_mut(|m| m.request_focus(Id::new(SEARCH_ID)));
        key_frame(&ctx, &mut st, &procs, vec![]);
        key_frame(&ctx, &mut st, &procs, vec![egui::Event::Text("chrome".into())]);
        assert_eq!(st.search, "chrome");
        assert!(ctx.memory(|m| m.has_focus(Id::new(SEARCH_ID))));
        (ctx, st, procs)
    }

    #[test]
    fn enter_in_the_search_does_not_open_the_selected_app() {
        let (ctx, mut st, procs) = typing_setup();
        assert_eq!(key_frame(&ctx, &mut st, &procs, vec![press(Key::Enter)]), None);
        assert_eq!(st.search, "chrome");
        assert!(!ctx.memory(|m| m.has_focus(Id::new(SEARCH_ID))), "Enter ends the search input");
        // With the field left, Enter opens the selected app, as long as it is in the list.
        assert_eq!(key_frame(&ctx, &mut st, &procs, vec![press(Key::Enter)]), Some(14220));
        st.order = vec![(9832, 1)];
        assert_eq!(key_frame(&ctx, &mut st, &procs, vec![press(Key::Enter)]), None, "the search hides the selected row");
    }

    #[test]
    fn esc_in_the_search_clears_it_and_keeps_the_selection() {
        let (ctx, mut st, procs) = typing_setup();
        key_frame(&ctx, &mut st, &procs, vec![press(Key::Escape)]);
        assert_eq!(st.search, "");
        assert_eq!(st.sel, Some((14220, 1)));
        // The next Esc (outside the field) clears the selection.
        key_frame(&ctx, &mut st, &procs, vec![press(Key::Escape)]);
        assert_eq!(st.sel, None);
    }

    #[test]
    fn columns_drop_out_as_the_table_narrows() {
        let wide = Cols::new(Rect::from_min_size(pos2(0.0, 0.0), vec2(1100.0, 400.0)), true);
        assert!(wide.gpu.is_some() && wide.engine.is_some() && wide.shared.is_some());
        assert!(wide.name.1 - wide.name.0 > 300.0);
        let single = Cols::new(Rect::from_min_size(pos2(0.0, 0.0), vec2(1100.0, 400.0)), false);
        assert!(single.gpu.is_none());
        // The smallest window: Shared goes first so the name keeps its room.
        let small = Cols::new(Rect::from_min_size(pos2(16.0, 0.0), vec2(748.0, 400.0)), true);
        assert!(small.shared.is_none() && small.engine.is_some() && small.gpu.is_some());
        assert!(small.name.1 - small.name.0 >= NAME_MIN, "{:?}", small.name);
        let small1 = Cols::new(Rect::from_min_size(pos2(16.0, 0.0), vec2(748.0, 400.0)), false);
        assert!(small1.shared.is_some() && small1.engine.is_some());
        let mid = Cols::new(Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 400.0)), true);
        assert!(mid.gpu.is_some() && mid.shared.is_none() && mid.engine.is_none());
        let narrow = Cols::new(Rect::from_min_size(pos2(0.0, 0.0), vec2(560.0, 400.0)), true);
        assert!(narrow.gpu.is_none() && narrow.shared.is_none() && narrow.engine.is_none());
        assert!(narrow.name.1 - narrow.name.0 >= NAME_MIN, "{:?}", narrow.name);
        // Columns never overlap.
        for c in [&wide, &single, &small, &small1, &mid, &narrow] {
            let mut spans = vec![c.name, c.pid, c.usage, c.dedicated];
            spans.extend(c.gpu);
            spans.extend(c.engine);
            spans.extend(c.shared);
            spans.sort_by(|a, b| a.0.total_cmp(&b.0));
            for w in spans.windows(2) {
                assert!(w[0].1 <= w[1].0, "{:?} overlaps {:?}", w[0], w[1]);
            }
        }
    }
}
