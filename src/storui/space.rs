//! Storage ▸ Space: what's using the space (sunburst + list), drill-down, move to Recycle Bin.
//!
//! Layout: drive chips + Folder… + Analyze/Rescan/Cancel in the toolbar; the body is one of
//!   * a welcoming hero with big drive tiles (no result yet),
//!   * a live scanning view (liquid progress, counters, a "largest so far" race of glowing bars),
//!   * the result: a sunburst (glass orb in the center, up to five rings) beside a list pane with
//!     [Folders | Largest files | File types] and an action strip for the selected item.
//!
//! Testing hooks (read once at startup, cheap):
//!   GLASSBOX_SPACE_ANALYZE=<path>   analyze a drive or folder as soon as the drives are known
//!   GLASSBOX_SPACE_DRILL=<a\b>      open this folder (relative to the scanned root) when the result arrives
//!   GLASSBOX_SPACE_SELECT=<name>    then select this item
//!   GLASSBOX_SPACE_HOVER=<name>     pretend the pointer rests on this item's sunburst segment
//!   GLASSBOX_SPACE_VIEW=folders|files|types
//!   GLASSBOX_SPACE_CONFIRM=1        arm "Move to Recycle Bin" for the selected item
//!   GLASSBOX_SPACE_PICK=1           open the folder picker once

use std::collections::{HashMap, VecDeque};
use std::f32::consts::{PI, TAU};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::epaint::{PathShape, PathStroke};
use egui::{
    pos2, vec2, Align2, Color32, Context, CursorIcon, Event, FontId, Galley, Id, Key, LayerId, Mesh, Modifiers, Order,
    Painter, PointerButton, Pos2, Rect, Response, ScrollArea, Sense, Shape, Stroke, Ui, UiBuilder, Vec2,
};

use super::{glyphs, Cx};
use crate::fmt;
use crate::glass::{self, rgba, text2, text3, white, Rgb, Tone, TEXT};
use crate::netui::widgets;
use crate::storage::model::{Bus, Category, DriveKind, Media, Node, NodeId, NodeKind, SpaceState, SpaceTree, Volume, NO_NODE};
use crate::storage::{actions, analyzer};

const CONFIRM_SECS: f32 = 4.0;
/// A confirming click or Delete sooner than this after arming is ignored (not re-armed), so a double-click
/// can't arm and confirm before "Click again to recycle" has even been read.
/// A confirming click must come at least this long after arming, so a double-click (the user's own
/// Windows double-click time, clamped to 0.45–1 s) can never arm and confirm in one go.
fn confirm_min() -> Duration {
    Duration::from_secs_f32(crate::win::double_click_secs().clamp(0.45, 1.0))
}
const ROW_H: f32 = 34.0;
const FILE_ROW_H: f32 = 44.0;
const TYPE_ROW_H: f32 = 50.0;
/// Upper bound on sunburst segments (keeps meshes small on huge trees).
const MAX_SEGS: usize = 1500;
/// Children narrower than this (degrees, by ring) are merged into one "Smaller items" segment:
/// 0.4° in the first ring, wider further out so outer rings never turn into hairlines.
const MIN_SEG_DEG: [f64; 5] = [0.4, 0.75, 1.0, 1.25, 1.5];
const GOLDEN: f32 = 137.507_77;
const ROOT_HUE: f32 = 212.0;
const SMALL_GREY: Rgb = (142, 142, 150);
const AGG_GREY: Rgb = (112, 112, 124);
const SAT: [f32; 5] = [0.62, 0.52, 0.46, 0.41, 0.37];
const VAL: [f32; 5] = [0.97, 0.95, 0.93, 0.91, 0.89];
const ALPHA: [f32; 5] = [1.0, 0.92, 0.84, 0.76, 0.68];

// ------------------------------------------------------------------ state

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tab {
    Folders,
    Largest,
    Types,
}

impl Tab {
    const ALL: [Tab; 3] = [Tab::Folders, Tab::Largest, Tab::Types];
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SortKey {
    Size,
    Name,
    Items,
}

/// Folder-picker result: None = still open, Some(None) = cancelled, Some(Some(path)) = chosen.
type PickSlot = Arc<Mutex<Option<Option<String>>>>;

/// One ring segment of the sunburst.
#[derive(Clone, Debug)]
struct Seg {
    /// NO_NODE for a "Smaller items" aggregate.
    node: NodeId,
    parent: NodeId,
    depth: u8,
    /// Radians, 0 = 12 o'clock, clockwise.
    a0: f32,
    a1: f32,
    rgb: Rgb,
    alpha: f32,
    size: u64,
    /// Items merged into an aggregate.
    count: u32,
}

impl Seg {
    fn key(&self) -> u64 {
        if self.node == NO_NODE { (1 << 32) | self.parent as u64 } else { self.node as u64 }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
struct TreeId {
    at: u64,
    elapsed: Duration,
    root: String,
    nodes: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct SunKey {
    at: u64,
    elapsed: Duration,
    current: NodeId,
    size: u64,
    files: u32,
    dirs: u32,
    rings: u8,
}

/// Cached sunburst geometry for one (tree, folder, ring count).
struct Sun {
    key: SunKey,
    segs: Vec<Seg>,
    /// Ring-1 colors by node, so list rows wear the same color as their segment.
    colors: HashMap<NodeId, Rgb>,
    /// The current folder's own color (tints the orb and the card's light).
    hue: Rgb,
}

#[derive(Clone, Copy, Debug)]
enum Motion {
    /// Drilled into a descendant that sat at ring `k`, angles s0..s1, in the old view.
    In { k: f32, s0: f32, s1: f32 },
    /// Went up to an ancestor; the old folder sits at ring `k`, angles s0..s1, in the new view.
    Out { k: f32, s0: f32, s1: f32 },
    Fade,
}

struct Trans {
    from: NodeId,
    to: NodeId,
    /// None until the new geometry exists.
    motion: Option<Motion>,
    old: Vec<Seg>,
    old_colors: HashMap<NodeId, Rgb>,
    old_hue: Rgb,
    id: Id,
}

struct Env {
    analyze: Option<String>,
    drill: Option<String>,
    select: Option<String>,
    hover: Option<String>,
    confirm: bool,
    pick: bool,
    born: Instant,
}

impl Env {
    fn read() -> Self {
        let var = |k: &str| std::env::var(k).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
        Self {
            analyze: var("GLASSBOX_SPACE_ANALYZE"),
            drill: var("GLASSBOX_SPACE_DRILL"),
            select: var("GLASSBOX_SPACE_SELECT"),
            hover: var("GLASSBOX_SPACE_HOVER"),
            confirm: var("GLASSBOX_SPACE_CONFIRM").is_some(),
            pick: var("GLASSBOX_SPACE_PICK").is_some(),
            born: Instant::now(),
        }
    }
}

pub struct SpaceUi {
    /// Drive or folder the user last asked for (highlights a chip before any result exists).
    pick: Option<String>,
    /// Folder at the center of the sunburst and listed on the right.
    current: NodeId,
    tree_id: Option<TreeId>,
    selected: Option<NodeId>,
    /// Row index of the selection (keyboard navigation).
    sel_hint: usize,
    /// (recycled item, its neighbour): the neighbour is selected once the item is gone.
    reselect: Option<(NodeId, NodeId)>,
    tab: Tab,
    sort: SortKey,
    desc: bool,
    cat_filter: Option<Category>,
    confirm: Option<(NodeId, Instant)>,
    /// `recycle_block` of the action strip's target, per (tree address, node): `actions::is_protected` can
    /// query the volume (GetVolumePathNameW — SMB round trips on a mapped drive), so the strip doesn't ask
    /// every frame. Each recycle swaps in a new tree, which recomputes it; the recycle itself checks afresh.
    block: Option<(usize, NodeId, Option<&'static str>)>,
    sun: Option<Sun>,
    trans: Option<Trans>,
    epoch: u64,
    /// Sunburst segment under the pointer (last frame) — the list highlights its row.
    sun_hover: Option<NodeId>,
    /// List row under the pointer (last frame) — the sunburst lifts its segment.
    list_hover: Option<NodeId>,
    /// Segments with a running lift animation (seg keys).
    lifted: Vec<u64>,
    scroll_to: Option<usize>,
    scroll_state: (f32, f32),
    rows: Option<((TreeId, NodeId, SortKey, bool, u64), Vec<NodeId>)>,
    picker: Option<PickSlot>,
    /// Analyze this as soon as the running scan has wound down.
    queued: Option<String>,
    /// `SpaceState::started` of the last error already shown.
    seen_error: Option<Option<Instant>>,
    /// Live-preview colors stay with an entry while the bars reorder.
    slots: HashMap<String, usize>,
    slots_for: Option<Instant>,
    overflow_open: bool,
    overflow_btn: Rect,
    /// Go to this folder (or select this file) as soon as the result covers it.
    open_at: Option<String>,
    env: Env,
}

impl Default for SpaceUi {
    fn default() -> Self {
        let env = Env::read();
        let tab = match std::env::var("GLASSBOX_SPACE_VIEW").unwrap_or_default().to_ascii_lowercase().as_str() {
            "files" | "largest" => Tab::Largest,
            "types" => Tab::Types,
            _ => Tab::Folders,
        };
        Self {
            pick: None,
            current: 0,
            tree_id: None,
            selected: None,
            sel_hint: 0,
            reselect: None,
            tab,
            sort: SortKey::Size,
            desc: true,
            cat_filter: None,
            confirm: None,
            block: None,
            sun: None,
            trans: None,
            epoch: 0,
            sun_hover: None,
            list_hover: None,
            lifted: Vec::new(),
            scroll_to: None,
            scroll_state: (0.0, 0.0),
            rows: None,
            picker: None,
            queued: None,
            seen_error: None,
            slots: HashMap::new(),
            slots_for: None,
            overflow_open: false,
            overflow_btn: Rect::NOTHING,
            open_at: None,
            env,
        }
    }
}

// ------------------------------------------------------------------ small helpers

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn hsv(h: f32, s: f32, v: f32) -> Rgb {
    let h = h.rem_euclid(360.0);
    let c = v * s;
    let hp = h / 60.0;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r, g, b) = match hp as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    let to = |f: f32| ((f + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    (to(r), to(g), to(b))
}

/// "1,204,331".
fn count(n: u64) -> String {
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

/// "912", "84 K", "1.2 M".
fn compact(n: u64) -> String {
    match n {
        0..=9_999 => count(n),
        10_000..=999_999 => format!("{:.0} K", n as f64 / 1e3),
        _ if n < 10_000_000 => format!("{:.1} M", n as f64 / 1e6),
        _ => format!("{:.0} M", n as f64 / 1e6),
    }
}

fn plural(n: u64, one: &str, many: &str) -> String {
    format!("{} {}", compact(n), if n == 1 { one } else { many })
}

fn ext_of(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, e)) if !stem.is_empty() && !e.is_empty() && e.len() <= 12 => e.to_ascii_lowercase(),
        _ => String::new(),
    }
}

fn cat_of(name: &str) -> Category {
    analyzer::category_of(&ext_of(name))
}

fn norm_root(p: &str) -> String {
    p.trim_end_matches('\\').to_ascii_lowercase()
}

fn same_root(a: &str, b: &str) -> bool {
    norm_root(a) == norm_root(b)
}

fn leaf_name(path: &str) -> String {
    path.trim_end_matches('\\').rsplit('\\').find(|s| !s.is_empty()).unwrap_or(path).to_owned()
}

/// Volumes worth analyzing (local and removable; not network or optical).
fn scan_volumes(cx: &Cx) -> Vec<Volume> {
    cx.view
        .drives
        .volumes
        .iter()
        .filter(|v| matches!(v.kind, DriveKind::Fixed | DriveKind::Removable | DriveKind::RamDisk) && v.total > 0)
        .cloned()
        .collect()
}

fn volume_for<'a>(vols: &'a [Volume], root: &str) -> Option<&'a Volume> {
    vols.iter().find(|v| same_root(&v.root, root))
}

fn disk_kind(cx: &Cx, v: &Volume) -> (Media, Bus) {
    v.disks.first().and_then(|n| cx.view.drives.disk(*n)).map_or((Media::Unknown, Bus::Unknown), |d| (d.media, d.bus))
}

/// Is `a` a proper ancestor of `b`?
fn is_ancestor(tree: &SpaceTree, a: NodeId, b: NodeId) -> bool {
    let mut cur = tree.node(b).map_or(NO_NODE, |n| n.parent);
    let mut guard = 0;
    while cur != NO_NODE && guard < 4096 {
        if cur == a {
            return true;
        }
        cur = tree.node(cur).map_or(NO_NODE, |n| n.parent);
        guard += 1;
    }
    false
}

/// The node exists and neither it nor an ancestor was recycled.
fn alive(tree: &SpaceTree, id: NodeId) -> bool {
    let mut cur = id;
    let mut guard = 0;
    while cur != NO_NODE && guard < 4096 {
        match tree.node(cur) {
            Some(n) if !n.removed => cur = n.parent,
            _ => return false,
        }
        guard += 1;
    }
    tree.node(id).is_some()
}

fn child_named(tree: &SpaceTree, parent: NodeId, name: &str) -> Option<NodeId> {
    let p = tree.node(parent)?;
    p.children.iter().copied().find(|&c| tree.node(c).is_some_and(|n| !n.removed && n.name.eq_ignore_ascii_case(name)))
}

fn node_label(tree: &SpaceTree, id: NodeId, root_label: &str) -> String {
    match tree.node(id) {
        Some(_) if id == tree.root => root_label.to_owned(),
        Some(n) if n.kind == NodeKind::SmallFiles => format!("{} small files", count(n.files as u64)),
        Some(n) => n.name.to_string(),
        None => String::new(),
    }
}

fn items_of(n: &Node) -> u64 {
    match n.kind {
        NodeKind::Dir => n.files as u64 + n.dirs as u64,
        _ => n.files as u64,
    }
}

fn pct(part: u64, whole: u64) -> String {
    if whole == 0 {
        return "0%".into();
    }
    let p = part as f64 / whole as f64 * 100.0;
    if p >= 10.0 {
        format!("{p:.0}%")
    } else if p >= 0.1 {
        format!("{p:.1}%")
    } else {
        "<0.1%".into()
    }
}

/// Programs and scripts Glassbox will not launch from a disk map.
fn is_executable(name: &str) -> bool {
    const EXEC: &[&str] = &[
        "exe", "msi", "msp", "msix", "msixbundle", "appx", "appxbundle", "bat", "cmd", "com", "scr", "pif", "cpl", "ps1",
        "psm1", "vbs", "vbe", "js", "jse", "wsf", "wsh", "hta", "lnk", "url", "reg", "inf", "jar", "appref-ms", "application",
        "sys", "dll", "ocx", "drv", "msc", "chm", "scf", "xll", "ws", "gadget", "settingcontent-ms", "library-ms", "search-ms",
    ];
    EXEC.contains(&ext_of(name).as_str())
}

/// Text that is too wide keeps its start and (mostly) its end: "C:\Users\…\Cache\Data".
fn elide_middle(p: &Painter, text: &str, max_w: f32, font: FontId, color: Color32) -> Arc<Galley> {
    let full = p.layout_no_wrap(text.to_owned(), font.clone(), color);
    if full.size().x <= max_w {
        return full;
    }
    let chars: Vec<char> = text.chars().collect();
    if chars.len() < 6 || max_w < 24.0 {
        return glass::elided(p, text, max_w, font, color);
    }
    let build = |keep: usize| -> String {
        let tail = (keep * 3 / 5).max(1);
        let head = keep.saturating_sub(tail).max(1);
        let mut s: String = chars[..head.min(chars.len())].iter().collect();
        s.push('\u{2026}');
        s.extend(chars[chars.len().saturating_sub(tail)..].iter());
        s
    };
    let (mut lo, mut hi) = (2usize, chars.len() - 1);
    let mut best = None;
    while lo <= hi {
        let mid = (lo + hi) / 2;
        let g = p.layout_no_wrap(build(mid), font.clone(), color);
        if g.size().x <= max_w {
            best = Some(g);
            lo = mid + 1;
        } else {
            if mid == 0 {
                break;
            }
            hi = mid - 1;
        }
    }
    best.unwrap_or_else(|| glass::elided(p, text, max_w, font, color))
}

/// Word-wrapped text (never breaks inside a word unless a single word is wider than the line).
fn wrap_words(p: &Painter, text: &str, max_w: f32, font: FontId, color: Color32, max_rows: usize) -> Arc<Galley> {
    let mut job = egui::text::LayoutJob::single_section(
        text.to_owned(),
        egui::TextFormat {
            font_id: font,
            color,
            ..Default::default()
        },
    );
    job.wrap = egui::text::TextWrapping {
        max_width: max_w.max(8.0),
        max_rows,
        break_anywhere: false,
        overflow_character: Some('\u{2026}'),
    };
    p.layout_job(job)
}

fn seed_spring(ctx: &Context, id: Id, value: f32) {
    ctx.data_mut(|d| d.insert_temp(id, (value, 0.0f32)));
}

/// Dense glass bubble (labels and explanations) on the tooltip layer so nothing paints over it.
/// `at` is where the bubble wants its top-left corner; it stays inside `bounds`.
fn bubble(ctx: &Context, at: Pos2, bounds: Rect, dot: Option<Rgb>, title: &str, sub: &str) {
    let p = ctx.layer_painter(LayerId::new(Order::Tooltip, Id::new("space-bubble")));
    let max_w = (bounds.width() - 24.0).clamp(120.0, 380.0);
    let tg = glass::elided(&p, title, max_w, glass::font_sb(13.0), TEXT);
    let sg = (!sub.is_empty()).then(|| glass::elided(&p, sub, max_w, glass::font(12.0), text2()));
    let dot_w = if dot.is_some() { 16.0 } else { 0.0 };
    let w = tg.size().x.max(sg.as_ref().map_or(0.0, |g| g.size().x)) + 28.0 + dot_w;
    let h = if sg.is_some() { 50.0 } else { 32.0 };
    let mut r = Rect::from_min_size(at, vec2(w, h));
    if r.right() > bounds.right() - 6.0 {
        r = r.translate(vec2(bounds.right() - 6.0 - r.right(), 0.0));
    }
    if r.bottom() > bounds.bottom() - 6.0 {
        r = r.translate(vec2(0.0, bounds.bottom() - 6.0 - r.bottom()));
    }
    if r.left() < bounds.left() + 6.0 {
        r = r.translate(vec2(bounds.left() + 6.0 - r.left(), 0.0));
    }
    let rad = 14.0;
    glass::shadow(&p, r, rad, 24, 8, 90);
    glass::gradient_rrect(&p, r, rad, Color32::from_rgba_unmultiplied(46, 46, 62, 238), Color32::from_rgba_unmultiplied(26, 26, 38, 244));
    if let Some(c) = dot {
        glass::gradient_rrect(&p, r, rad, rgba(c, 34), rgba(c, 10));
    }
    glass::lens_band(&p, r, rad, 7.0, 1.1, dot.map(|c| (c, 0.3)));
    glass::rim_tinted(&p, r, rad, 1.1, dot.map(|c| (c, 0.25)));
    let mut x = r.left() + 14.0;
    if let Some(c) = dot {
        let d = pos2(x + 4.0, r.top() + 16.0);
        glass::glow(&p, Rect::from_center_size(d, vec2(9.0, 9.0)), 4.5, rgba(c, 170), 10.0);
        p.circle_filled(d, 4.0, glass::lerp_color(rgba(c, 255), Color32::WHITE, 0.2));
        x += dot_w;
    }
    p.galley(pos2(x, r.top() + 16.0 - tg.size().y / 2.0), tg, TEXT);
    if let Some(g) = sg {
        p.galley(pos2(x, r.top() + 34.0 - g.size().y / 2.0), g, text2());
    }
}

/// Horizontal three-stop gradient quad (for shimmer highlights).
fn hgrad(p: &Painter, r: Rect, edge: Color32, mid: Color32) {
    if !r.is_positive() {
        return;
    }
    let mut m = Mesh::default();
    let xs = [r.left(), r.center().x, r.right()];
    let cs = [edge, mid, edge];
    for i in 0..3 {
        m.colored_vertex(pos2(xs[i], r.top()), cs[i]);
        m.colored_vertex(pos2(xs[i], r.bottom()), cs[i]);
    }
    for i in 0..2u32 {
        let b = i * 2;
        m.add_triangle(b, b + 1, b + 2);
        m.add_triangle(b + 1, b + 3, b + 2);
    }
    p.add(Shape::mesh(m));
}

/// Glowing gradient bar with a faint track (list size bars, type shares, live preview).
fn glow_bar(p: &Painter, track: Rect, frac: f32, color: Rgb, strength: f32) {
    let rad = track.height() / 2.0;
    p.rect_filled(track, rad, white(10));
    let w = track.width() * frac.clamp(0.0, 1.0);
    if w < 0.5 {
        return;
    }
    let fill = Rect::from_min_size(track.min, vec2(w.max(track.height().min(w + 2.0)), track.height()));
    glass::glow(p, fill.expand(1.0), rad + 1.0, rgba(color, (70.0 * strength) as u8), 10.0);
    glass::gradient_rrect(p, fill, rad, rgba(glass::lerp_rgb(color, (255, 255, 255), 0.30), 245), rgba(color, 215));
}

/// Small stacked-pages glyph for aggregated small files.
fn small_files_glyph(p: &Painter, c: Pos2, size: f32, color: Color32) {
    let s = size * 0.28;
    for (i, k) in [(0, 0.55f32), (1, 0.8), (2, 1.0)] {
        let o = vec2(-3.0 + i as f32 * 3.0, -3.0 + i as f32 * 3.0) * (size / 18.0);
        let r = Rect::from_center_size(c + o, vec2(s * 1.6, s * 2.0));
        p.rect_filled(r, 2.0, Color32::from_black_alpha(90));
        p.rect_stroke(r, 2.0, Stroke::new(1.2, color.gamma_multiply(k)), egui::StrokeKind::Middle);
    }
}

fn chevron_up(p: &Painter, c: Pos2, s: f32, color: Color32) {
    p.add(Shape::line(vec![c + vec2(-s, s * 0.5), c + vec2(0.0, -s * 0.5), c + vec2(s, s * 0.5)], Stroke::new(1.6, color)));
}

/// Pill that can't be pressed right now; returns its response so callers can explain why on hover.
fn pill_disabled(ui: &mut Ui, id: Id, r: Rect, label: &str) -> Response {
    let resp = ui.interact(r, id, Sense::hover());
    let p = ui.painter();
    glass::capsule(p, r, 0.0, None);
    p.text(r.center(), Align2::CENTER_CENTER, label, glass::font_sb(13.0), text3());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::NotAllowed);
    }
    resp
}

// ------------------------------------------------------------------ folder picker & open (Win32)

mod native {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::System::Com::{
        CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
    };
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{SendMessageW, SW_SHOWNORMAL};

    type Hwnd = *mut c_void;
    type BrowseCallback = Option<unsafe extern "system" fn(Hwnd, u32, isize, isize) -> i32>;

    /// BROWSEINFOW (x64: 64 bytes; `#[repr(C)]` inserts the padding after ulFlags and iImage).
    #[repr(C)]
    struct BrowseInfoW {
        hwnd_owner: Hwnd,
        pidl_root: *mut c_void,
        display_name: *mut u16,
        title: *const u16,
        flags: u32,
        callback: BrowseCallback,
        lparam: isize,
        image: i32,
    }

    const BIF_RETURNONLYFSDIRS: u32 = 0x0001;
    const BIF_NEWDIALOGSTYLE: u32 = 0x0040;
    const BIF_NONEWFOLDERBUTTON: u32 = 0x0200;
    const BFFM_INITIALIZED: u32 = 1;
    const WM_USER: u32 = 0x0400;
    const BFFM_SETSELECTIONW: u32 = WM_USER + 103;
    const BFFM_SETEXPANDED: u32 = WM_USER + 106;
    /// Display-name buffer: SHBrowseForFolderW assumes MAX_PATH characters.
    const MAX_PATH: usize = 260;
    /// SHGetPathFromIDListEx can return long paths.
    const LONG_PATH: usize = 32_768;

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHBrowseForFolderW(lpbi: *const BrowseInfoW) -> *mut c_void;
        fn SHGetPathFromIDListEx(pidl: *const c_void, path: *mut u16, cch: u32, opts: u32) -> i32;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    unsafe extern "system" fn on_browse(hwnd: Hwnd, msg: u32, _lparam: isize, data: isize) -> i32 {
        if msg == BFFM_INITIALIZED && data != 0 {
            // Start where the user is: select (and scroll to) the folder being shown.
            unsafe {
                SendMessageW(hwnd, BFFM_SETSELECTIONW, 1, data);
                SendMessageW(hwnd, BFFM_SETEXPANDED, 1, data);
            }
        }
        0
    }

    /// Blocking: shows the Windows folder picker (call on a worker thread). None when cancelled.
    pub fn pick_folder(owner: isize, start: Option<&str>) -> Option<String> {
        unsafe {
            let hr = CoInitializeEx(null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32);
            let com = hr >= 0;
            let mut name = vec![0u16; MAX_PATH];
            let title = wide("Choose a folder to analyze");
            let start_w = start.map(wide);
            let bi = BrowseInfoW {
                hwnd_owner: owner as Hwnd,
                pidl_root: null_mut(),
                display_name: name.as_mut_ptr(),
                title: title.as_ptr(),
                flags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE | BIF_NONEWFOLDERBUTTON,
                callback: Some(on_browse),
                lparam: start_w.as_ref().map_or(0, |w| w.as_ptr() as isize),
                image: 0,
            };
            let pidl = SHBrowseForFolderW(&bi);
            let mut out = None;
            if !pidl.is_null() {
                let mut buf = vec![0u16; LONG_PATH];
                if SHGetPathFromIDListEx(pidl, buf.as_mut_ptr(), buf.len() as u32, 0) != 0 {
                    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                    out = Some(String::from_utf16_lossy(&buf[..len]));
                }
                CoTaskMemFree(pidl as *const c_void);
            }
            if com {
                CoUninitialize();
            }
            drop(start_w);
            out.filter(|s| !s.is_empty())
        }
    }

    /// Open a document with its default app (never programs: the caller filters those).
    pub fn open_file(path: String) {
        let _ = std::thread::Builder::new().name("glassbox-open".into()).spawn(move || unsafe {
            let hr = CoInitializeEx(null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32);
            let verb = wide("open");
            let file = wide(&path);
            ShellExecuteW(null_mut(), verb.as_ptr(), file.as_ptr(), null(), null(), SW_SHOWNORMAL);
            if hr >= 0 {
                CoUninitialize();
            }
        });
    }
}

// ------------------------------------------------------------------ control flow

impl SpaceUi {
    /// What the toolbar chips highlight: the running scan, else the shown result, else the user's pick.
    fn shown_root(&self, sp: &SpaceState) -> Option<String> {
        if sp.scanning {
            sp.target.clone()
        } else if let Some(t) = &sp.tree {
            Some(t.root_path.clone())
        } else {
            self.pick.clone()
        }
    }

    fn default_root(&self, vols: &[Volume]) -> String {
        self.pick
            .clone()
            .or_else(|| vols.iter().find(|v| v.is_system).or(vols.first()).map(|v| v.root.clone()))
            .unwrap_or_else(|| "C:\\".into())
    }

    /// Analyze `root`; a running scan is cancelled and this one starts as soon as it has stopped.
    fn start(&mut self, cx: &mut Cx, root: String) {
        let mut root = root;
        if root.len() == 2 && root.ends_with(':') {
            root.push('\\');
        }
        self.pick = Some(root.clone());
        self.overflow_open = false;
        let sp = &cx.view.space;
        if cx.hub.is_analyzing() || sp.scanning {
            if self.queued.is_none() && sp.target.as_deref().is_some_and(|t| same_root(t, &root)) {
                return;
            }
            cx.hub.cancel_analyze();
            self.queued = Some(root);
        } else {
            cx.hub.analyze(root);
        }
    }

    fn open_picker(&mut self, ctx: &Context, cx: &mut Cx) {
        if self.picker.is_some() {
            return;
        }
        let slot: PickSlot = Arc::new(Mutex::new(None));
        let start = self.shown_root(&cx.view.space);
        let owner = cx.hwnd.unwrap_or(0);
        let (s2, c2) = (slot.clone(), ctx.clone());
        let spawned = std::thread::Builder::new().name("glassbox-pick-folder".into()).spawn(move || {
            let res = native::pick_folder(owner, start.as_deref());
            *lock(&s2) = Some(res);
            c2.request_repaint();
        });
        match spawned {
            Ok(_) => self.picker = Some(slot),
            Err(_) => cx.toast("Couldn't open the folder picker", true),
        }
    }

    /// Per-frame housekeeping: picker result, queued scans, error toasts, test hooks, confirm expiry.
    fn poll(&mut self, ctx: &Context, cx: &mut Cx) {
        let picked = self.picker.as_ref().and_then(|s| lock(s).take());
        if let Some(res) = picked {
            self.picker = None;
            if let Some(path) = res {
                self.start(cx, path);
            }
        }
        if self.queued.is_some() && !cx.hub.is_analyzing() {
            if let Some(q) = self.queued.take() {
                // The scan we cancelled reports "Cancelled"; that's expected, not news.
                self.seen_error = Some(cx.view.space.started);
                cx.hub.analyze(q);
            }
        }
        let sp = cx.view.space.clone();
        if !sp.scanning && self.queued.is_none() {
            if let Some(e) = &sp.error {
                if self.seen_error != Some(sp.started) {
                    self.seen_error = Some(sp.started);
                    if e.eq_ignore_ascii_case("cancelled") {
                        cx.toast("Scan cancelled", false);
                    } else {
                        cx.toast(e.clone(), true);
                    }
                }
            }
        }
        if let Some(path) = self.env.analyze.clone() {
            if !cx.view.drives.volumes.is_empty() || self.env.born.elapsed() > Duration::from_millis(1500) {
                self.env.analyze = None;
                self.start(cx, path);
            } else {
                ctx.request_repaint_after(Duration::from_millis(150));
            }
        }
        if self.env.pick {
            self.env.pick = false;
            self.open_picker(ctx, cx);
        }
        if let Some((_, t)) = self.confirm {
            let left = CONFIRM_SECS - t.elapsed().as_secs_f32();
            if left <= 0.0 {
                self.confirm = None;
            } else {
                ctx.request_repaint_after(Duration::from_secs_f32(left + 0.05));
            }
        }
    }

    /// Go to a folder of the analyzed drive, or select a file in it (full path).
    pub fn open_path(&mut self, path: &str) {
        self.open_at = Some(path.to_owned());
    }

    /// A new result resets the view; a changed one (recycled items) keeps it valid.
    fn sync_tree(&mut self, ctx: &Context, tree: &SpaceTree) {
        let id = TreeId {
            at: tree.scanned_at,
            elapsed: tree.elapsed,
            root: tree.root_path.clone(),
            nodes: tree.nodes.len(),
        };
        if self.tree_id.as_ref() != Some(&id) {
            self.tree_id = Some(id);
            self.current = tree.root;
            self.selected = None;
            self.confirm = None;
            self.block = None;
            self.sun = None;
            self.rows = None;
            self.cat_filter = None;
            self.lifted.clear();
            self.sel_hint = 0;
            self.begin_trans(ctx, tree.root, tree.root, Some(Motion::Fade), Vec::new(), HashMap::new(), hsv(ROOT_HUE, 0.5, 1.0));
            if let Some(path) = self.env.drill.take() {
                let mut cur = tree.root;
                for part in path.split(['\\', '/']).filter(|s| !s.is_empty()) {
                    match child_named(tree, cur, part) {
                        Some(c) if tree.node(c).is_some_and(|n| n.kind == NodeKind::Dir) => cur = c,
                        _ => break,
                    }
                }
                self.current = cur;
            }
            if let Some(name) = self.env.select.take() {
                self.selected = child_named(tree, self.current, &name)
                    .or_else(|| tree.largest.iter().copied().find(|&l| tree.node(l).is_some_and(|n| n.name.eq_ignore_ascii_case(&name))));
                self.scroll_to = None;
            }
            if self.env.confirm {
                self.env.confirm = false;
                self.confirm = self.selected.map(|s| (s, Instant::now()));
            }
        }
        // Keep the open folder valid (it may have been recycled).
        let mut guard = 0;
        loop {
            match tree.node(self.current) {
                Some(n) if alive(tree, self.current) && n.kind == NodeKind::Dir => break,
                Some(n) if n.parent != NO_NODE && guard < 4096 => self.current = n.parent,
                _ => {
                    self.current = tree.root;
                    break;
                }
            }
            guard += 1;
        }
        if let Some(s) = self.selected {
            if !alive(tree, s) {
                self.selected = None;
                self.confirm = None;
            }
        }
        let root = tree.root_path.trim_end_matches('\\');
        let inside = |p: &String| p.get(..root.len()).is_some_and(|r| r.eq_ignore_ascii_case(root));
        if let Some(path) = self.open_at.take_if(|p| inside(p)) {
            let (mut at, mut pick) = (tree.root, None);
            for part in path[root.len()..].split('\\').filter(|s| !s.is_empty()) {
                match child_named(tree, at, part) {
                    Some(c) if tree.node(c).is_some_and(|n| n.kind == NodeKind::Dir) => at = c,
                    other => {
                        pick = other;
                        break;
                    }
                }
            }
            self.go(ctx, tree, at, pick);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn begin_trans(
        &mut self,
        ctx: &Context,
        from: NodeId,
        to: NodeId,
        motion: Option<Motion>,
        old: Vec<Seg>,
        old_colors: HashMap<NodeId, Rgb>,
        old_hue: Rgb,
    ) {
        if let Some(t) = &self.trans {
            glass::forget_spring(ctx, t.id);
        }
        self.epoch = self.epoch.wrapping_add(1);
        let id = Id::new(("space-trans", self.epoch));
        seed_spring(ctx, id, 0.0);
        ctx.request_repaint();
        self.trans = Some(Trans {
            from,
            to,
            motion,
            old,
            old_colors,
            old_hue,
            id,
        });
    }

    /// Open folder `to` (animated), optionally selecting one of its items.
    fn go(&mut self, ctx: &Context, tree: &SpaceTree, to: NodeId, select: Option<NodeId>) {
        let ok = tree.node(to).is_some_and(|n| n.kind == NodeKind::Dir) && alive(tree, to);
        if !ok {
            return;
        }
        if to != self.current {
            let (old, old_colors, old_hue) = match &self.sun {
                Some(s) => (
                    s.segs.clone(),
                    s.segs.iter().filter(|g| g.node != NO_NODE).map(|g| (g.node, g.rgb)).collect(),
                    s.hue,
                ),
                None => (Vec::new(), HashMap::new(), hsv(ROOT_HUE, 0.5, 1.0)),
            };
            self.begin_trans(ctx, self.current, to, None, old, old_colors, old_hue);
            self.current = to;
            self.confirm = None;
        }
        self.selected = select;
        self.scroll_to = None;
        if select.is_some() {
            self.tab = Tab::Folders;
        }
    }

    fn go_up(&mut self, ctx: &Context, tree: &SpaceTree) {
        if self.current == tree.root {
            return;
        }
        if let Some(p) = tree.node(self.current).map(|n| n.parent).filter(|&p| p != NO_NODE) {
            let from = self.current;
            self.go(ctx, tree, p, Some(from));
        }
    }

    /// Build (or reuse) the sunburst geometry for the open folder, and resolve a pending transition.
    fn ensure_sun(&mut self, tree: &SpaceTree, rings: u8) {
        let Some(root) = tree.node(tree.root) else {
            return;
        };
        let key = SunKey {
            at: tree.scanned_at,
            elapsed: tree.elapsed,
            current: self.current,
            size: root.size,
            files: root.files,
            dirs: root.dirs,
            rings,
        };
        if self.sun.as_ref().is_some_and(|s| s.key == key) {
            return;
        }
        let sun = build_sun(tree, self.current, key);
        if let Some(tr) = &mut self.trans {
            if tr.motion.is_none() {
                let m = if is_ancestor(tree, tr.from, tr.to) {
                    tr.old.iter().find(|s| s.node == tr.to).map(|s| Motion::In {
                        k: s.depth as f32,
                        s0: s.a0,
                        s1: s.a1,
                    })
                } else if is_ancestor(tree, tr.to, tr.from) {
                    sun.segs.iter().find(|s| s.node == tr.from).map(|s| Motion::Out {
                        k: s.depth as f32,
                        s0: s.a0,
                        s1: s.a1,
                    })
                } else {
                    None
                };
                tr.motion = Some(m.unwrap_or(Motion::Fade));
            }
        }
        self.sun = Some(sun);
    }

    /// Children of the open folder in the chosen order (cached until something changes).
    fn folder_rows(&mut self, tree: &SpaceTree) -> Vec<NodeId> {
        let Some(id) = self.tree_id.clone() else {
            return Vec::new();
        };
        let size = tree.node(tree.root).map_or(0, |n| n.size ^ ((n.files as u64) << 40) ^ ((n.dirs as u64) << 20));
        let key = (id, self.current, self.sort, self.desc, size);
        if let Some((k, rows)) = &self.rows {
            if *k == key {
                return rows.clone();
            }
        }
        let mut rows: Vec<NodeId> = tree
            .node(self.current)
            .map(|n| n.children.iter().copied().filter(|&c| tree.node(c).is_some_and(|x| !x.removed)).collect())
            .unwrap_or_default();
        let node = |i: NodeId| tree.node(i);
        let lower = |i: NodeId| node(i).map(|n| n.name.to_lowercase()).unwrap_or_default();
        match self.sort {
            SortKey::Size => rows.sort_by_key(|&i| std::cmp::Reverse(node(i).map_or(0, |n| n.size))),
            SortKey::Name => {
                let mut keyed: Vec<(String, NodeId)> = rows.iter().map(|&i| (lower(i), i)).collect();
                keyed.sort();
                rows = keyed.into_iter().map(|(_, i)| i).collect();
                // Small-file groups go last when sorting by name.
                rows.sort_by_key(|&i| node(i).is_some_and(|n| n.kind == NodeKind::SmallFiles));
            }
            SortKey::Items => rows.sort_by_key(|&i| std::cmp::Reverse(node(i).map_or(0, items_of))),
        }
        let natural_desc = self.sort != SortKey::Name;
        if self.desc != natural_desc {
            rows.reverse();
        }
        self.rows = Some((key, rows.clone()));
        rows
    }

    fn largest_rows(&self, tree: &SpaceTree) -> Vec<NodeId> {
        tree.largest
            .iter()
            .copied()
            .filter(|&l| alive(tree, l))
            .filter(|&l| self.cat_filter.is_none_or(|c| tree.node(l).is_some_and(|n| cat_of(&n.name) == c)))
            .collect()
    }

    fn lifts(&mut self, ctx: &Context, hovered: Option<u64>) -> Vec<(u64, f32)> {
        if let Some(h) = hovered {
            if !self.lifted.contains(&h) {
                ctx.animate_value_with_time(Id::new(("space-lift", h)), 0.0, 0.16);
                self.lifted.push(h);
            }
        }
        let mut out = Vec::new();
        self.lifted.retain(|&k| {
            let target = if Some(k) == hovered { 1.0 } else { 0.0 };
            let v = ctx.animate_value_with_time(Id::new(("space-lift", k)), target, 0.16);
            if v > 0.002 || target > 0.0 {
                out.push((k, smooth(v)));
                true
            } else {
                false
            }
        });
        if self.lifted.len() > 6 {
            self.lifted.drain(..self.lifted.len() - 6);
        }
        out
    }
}

// ------------------------------------------------------------------ sunburst geometry

fn jitter(rank: usize) -> f32 {
    [0.0, 9.0, -9.0, 17.0, -17.0][rank % 5]
}

/// The folder's hue: each step down shifts by (rank × golden angle), so the largest child keeps its parent's color.
fn hue_of(tree: &SpaceTree, id: NodeId) -> f32 {
    let chain = tree.ancestry(id);
    let mut h = ROOT_HUE;
    for w in chain.windows(2) {
        let rank = tree.node(w[0]).and_then(|n| n.children.iter().position(|&c| c == w[1])).unwrap_or(0);
        h += rank as f32 * GOLDEN;
    }
    h.rem_euclid(360.0)
}

/// Nearly the whole turn: drawn as a closed ring (no seam at 12 o'clock, no sideways lift).
fn is_full(a0: f32, a1: f32) -> bool {
    a1 - a0 >= TAU - 1e-3
}

fn seg_color(n: &Node, depth: u8, hue: f32) -> (Rgb, f32) {
    let d = (depth.max(1) - 1).min(4) as usize;
    let a = ALPHA[d];
    match n.kind {
        NodeKind::Dir if n.denied => (hsv(hue, 0.08, 0.66), a * 0.8),
        NodeKind::Dir => (hsv(hue, SAT[d], VAL[d]), a),
        NodeKind::File => (glass::lerp_rgb(glyphs::category_color(cat_of(&n.name)), (255, 255, 255), d as f32 * 0.07), a),
        NodeKind::SmallFiles => (SMALL_GREY, a * 0.66),
    }
}

/// Lay out rings breadth-first, so the segment budget is spent on the inner rings first.
fn build_sun(tree: &SpaceTree, current: NodeId, key: SunKey) -> Sun {
    let base = hue_of(tree, current);
    let mut segs: Vec<Seg> = Vec::new();
    let mut colors = HashMap::new();
    // (node, ring of its children, angles, hue, children get distinct hues)
    let mut queue: VecDeque<(NodeId, u8, f64, f64, f32, bool)> = VecDeque::new();
    queue.push_back((current, 1, 0.0, std::f64::consts::TAU, base, true));
    while let Some((id, depth, a0, a1, hue, spread)) = queue.pop_front() {
        if segs.len() >= MAX_SEGS {
            break;
        }
        let Some(n) = tree.node(id) else {
            continue;
        };
        if n.size == 0 {
            continue;
        }
        let total = n.size as f64;
        let span = a1 - a0;
        let mut a = a0;
        let (mut rest, mut rest_n) = (0u64, 0u32);
        for (rank, &cid) in n.children.iter().enumerate() {
            let Some(ch) = tree.node(cid) else {
                continue;
            };
            if ch.removed || ch.size == 0 {
                continue;
            }
            let ang = span * ch.size as f64 / total;
            let min = MIN_SEG_DEG[(depth.max(1) - 1).min(4) as usize].to_radians();
            if ang < min || segs.len() >= MAX_SEGS {
                rest += ch.size;
                rest_n += 1;
                continue;
            }
            // Distinct hues where the picture first splits; shades of the parent's hue below that.
            let h = if spread { hue + rank as f32 * GOLDEN } else { hue + jitter(rank) };
            let (rgb, alpha) = seg_color(ch, depth, h);
            if depth == 1 {
                colors.insert(cid, rgb);
            }
            let end = (a + ang).min(a1);
            segs.push(Seg {
                node: cid,
                parent: id,
                depth,
                a0: a as f32,
                a1: end as f32,
                rgb,
                alpha,
                size: ch.size,
                count: 1,
            });
            if ch.kind == NodeKind::Dir && depth < key.rings && !ch.children.is_empty() {
                let sole = spread && ch.size as f64 >= total * 0.95;
                queue.push_back((cid, depth + 1, a, end, h, sole));
            }
            a = end;
        }
        let ang = (span * rest as f64 / total).min(a1 - a);
        if rest_n > 0 && ang > 0.0015 {
            let d = (depth.max(1) - 1).min(4) as usize;
            segs.push(Seg {
                node: NO_NODE,
                parent: id,
                depth,
                a0: a as f32,
                a1: (a + ang) as f32,
                rgb: AGG_GREY,
                alpha: ALPHA[d] * 0.62,
                size: rest,
                count: rest_n,
            });
        }
    }
    let hue = if current == tree.root { hsv(ROOT_HUE, 0.5, 1.0) } else { hsv(base, 0.6, 1.0) };
    Sun { key, segs, colors, hue }
}

#[derive(Clone, Copy)]
struct Radii {
    c: Pos2,
    orb: f32,
    start: f32,
    ring: f32,
    rings: u8,
}

impl Radii {
    fn new(area: Rect) -> Self {
        let outer = (area.width().min(area.height()) * 0.5 - 14.0).max(52.0);
        let orb = (outer * 0.31).max(40.0);
        let start = orb + 7.0;
        let rings = (((outer - start) / 30.0).floor() as i32).clamp(2, 5) as u8;
        let ring = (outer - start) / rings as f32;
        Self {
            c: area.center(),
            orb,
            start,
            ring,
            rings,
        }
    }

    /// Inner/outer radius of ring `depth` (fractional while animating), with a 2 px gap between rings.
    fn span(&self, depth: f32) -> (f32, f32) {
        let i = self.start + (depth - 1.0) * self.ring;
        (i + 1.0, i + self.ring - 1.0)
    }
}

fn dir_at(a: f32) -> Vec2 {
    vec2(a.sin(), -a.cos())
}

/// Annular band a0..a1 between r0 < r1 with a constant-width pixel gap trimmed from both ends.
#[allow(clippy::too_many_arguments)]
fn band(mesh: &mut Mesh, c: Pos2, r0: f32, r1: f32, a0: f32, a1: f32, gap: f32, c0: Color32, c1: Color32) {
    if r1 <= r0 + 0.1 || !(a1 > a0) {
        return;
    }
    let gap = if is_full(a0, a1) { 0.0 } else { gap };
    let t0 = gap * 0.5 / r0.max(1.0);
    let t1 = gap * 0.5 / r1.max(1.0);
    let (i0, i1) = (a0 + t0, a1 - t0);
    let (o0, o1) = (a0 + t1, a1 - t1);
    if i1 <= i0 || o1 <= o0 {
        return;
    }
    let n = (((a1 - a0) * r1 / 4.0).ceil() as usize).clamp(1, 160);
    let base = mesh.vertices.len() as u32;
    mesh.reserve_vertices(2 * (n + 1));
    mesh.reserve_triangles(2 * n);
    for k in 0..=n {
        let f = k as f32 / n as f32;
        mesh.colored_vertex(c + dir_at(i0 + (i1 - i0) * f) * r0, c0);
        mesh.colored_vertex(c + dir_at(o0 + (o1 - o0) * f) * r1, c1);
    }
    for k in 0..n as u32 {
        let (a, b, cc, d) = (base + 2 * k, base + 2 * k + 1, base + 2 * k + 2, base + 2 * k + 3);
        mesh.add_triangle(a, b, cc);
        mesh.add_triangle(b, d, cc);
    }
}

fn arc_points(c: Pos2, r: f32, a0: f32, a1: f32, out: &mut Vec<Pos2>, rev: bool) {
    let n = (((a1 - a0) * r / 4.0).ceil() as usize).clamp(1, 160);
    for k in 0..=n {
        let f = if rev { 1.0 - k as f32 / n as f32 } else { k as f32 / n as f32 };
        out.push(c + dir_at(a0 + (a1 - a0) * f) * r);
    }
}

/// A segment as it should be drawn this frame (after the drill animation's transform).
#[derive(Clone, Copy)]
struct Draw {
    a0: f32,
    a1: f32,
    depth: f32,
    alpha: f32,
    rgb: Rgb,
}

fn xf_new(s: &Seg, motion: Option<Motion>, t: f32, rings: u8, old_colors: Option<&HashMap<NodeId, Rgb>>) -> Option<Draw> {
    let tt = t.clamp(0.0, 1.0);
    let mut d = Draw {
        a0: s.a0,
        a1: s.a1,
        depth: s.depth as f32,
        alpha: s.alpha,
        rgb: s.rgb,
    };
    match motion {
        None => {}
        Some(Motion::In { k, s0, s1 }) => {
            let map = |a: f32| s0 + a / TAU * (s1 - s0);
            d.a0 = lerp(map(s.a0), s.a0, tt);
            d.a1 = lerp(map(s.a1), s.a1, tt);
            d.depth = s.depth as f32 + k * (1.0 - t);
        }
        Some(Motion::Out { k, s0, s1 }) => {
            let span = (s1 - s0).max(1e-4);
            let map = |a: f32| ((a - s0) / span * TAU).clamp(-PI, TAU + PI);
            let inside = s.a0 >= s0 - 1e-3 && s.a1 <= s1 + 1e-3 && s.depth as f32 > k;
            d.a0 = lerp(map(s.a0), s.a0, tt);
            d.a1 = lerp(map(s.a1), s.a1, tt);
            if !inside {
                d.alpha *= tt * tt;
            }
            d.depth = s.depth as f32 - k * (1.0 - t);
        }
        Some(Motion::Fade) => d.alpha *= tt,
    }
    if tt < 1.0 {
        if let Some(o) = old_colors.and_then(|m| m.get(&s.node)) {
            d.rgb = glass::lerp_rgb(*o, s.rgb, smooth(tt));
        }
    }
    let over = d.depth - rings as f32;
    if over > 0.0 {
        d.alpha *= (1.0 - over).clamp(0.0, 1.0);
    }
    (d.depth >= 0.55 && d.alpha >= 0.01 && d.a1 - d.a0 > 1e-4).then_some(d)
}

/// Old segments outside the drilled folder swing away and fade while it opens up.
fn xf_old(s: &Seg, k: f32, s0: f32, s1: f32, t: f32) -> Option<Draw> {
    let tt = t.clamp(0.0, 1.0);
    let inside = s.a0 >= s0 - 1e-3 && s.a1 <= s1 + 1e-3 && s.depth as f32 >= k;
    if inside {
        return None;
    }
    let span = (s1 - s0).max(1e-4);
    let map = |a: f32| ((a - s0) / span * TAU).clamp(-PI, TAU + PI);
    let d = Draw {
        a0: lerp(s.a0, map(s.a0), tt),
        a1: lerp(s.a1, map(s.a1), tt),
        depth: s.depth as f32 - k * t,
        alpha: s.alpha * (1.0 - tt * 1.7).max(0.0),
        rgb: s.rgb,
    };
    (d.depth >= 0.55 && d.alpha >= 0.01 && d.a1 > d.a0).then_some(d)
}

/// Add one segment: soft halo (glow mesh), radial-gradient body and a specular outer edge (body mesh).
fn push_seg(glow: &mut Mesh, body: &mut Mesh, rad: &Radii, d: &Draw, lift: f32) {
    let (r0, mut r1) = rad.span(d.depth);
    if r1 <= rad.orb + 2.0 {
        return;
    }
    let r0 = r0.max(rad.orb + 4.0);
    let mid = (d.a0 + d.a1) * 0.5;
    // Lift outward along the segment's middle; wide segments mostly swell instead of sliding.
    let slide = (1.0 - (d.a1 - d.a0) / PI).clamp(0.0, 1.0);
    let c = rad.c + dir_at(mid) * (5.0 * lift * slide);
    r1 += 2.5 * lift;
    let a = d.alpha;
    let bright = glass::lerp_rgb(d.rgb, (255, 255, 255), 0.14 + 0.22 * lift);
    let deep = glass::lerp_rgb(d.rgb, (0, 0, 0), 0.22 - 0.1 * lift);
    let gap = 1.6;
    band(glow, c, r1 - 1.0, r1 + 7.0 + 7.0 * lift, d.a0, d.a1, gap, rgba(d.rgb, (a * (44.0 + 90.0 * lift)) as u8), rgba(d.rgb, 0));
    band(body, c, r0, r1, d.a0, d.a1, gap, rgba(deep, (a * 215.0) as u8), rgba(bright, (a * 248.0) as u8));
    band(body, c, (r1 - 3.0).max(r0), r1, d.a0, d.a1, gap, white(0), white((a * (60.0 + 100.0 * lift)) as u8));
    band(body, c, r0, (r0 + 2.0).min(r1), d.a0, d.a1, gap, Color32::from_black_alpha((a * 50.0) as u8), Color32::TRANSPARENT);
}

/// Crisp rim around a lifted or selected segment.
fn seg_outline(p: &Painter, rad: &Radii, d: &Draw, lift: f32, color: Color32) {
    let (r0, r1) = rad.span(d.depth);
    let r0 = r0.max(rad.orb + 4.0);
    let r1 = r1 + 2.5 * lift;
    let mid = (d.a0 + d.a1) * 0.5;
    let slide = (1.0 - (d.a1 - d.a0) / PI).clamp(0.0, 1.0);
    let c = rad.c + dir_at(mid) * (5.0 * lift * slide);
    if is_full(d.a0, d.a1) {
        p.circle_stroke(c, r1, Stroke::new(1.2, color));
        p.circle_stroke(c, r0, Stroke::new(1.2, color));
        return;
    }
    let g0 = 0.8 / r0.max(1.0);
    let g1 = 0.8 / r1.max(1.0);
    if d.a1 - d.a0 <= 2.0 * g0 {
        return;
    }
    let mut pts = Vec::new();
    arc_points(c, r1, d.a0 + g1, d.a1 - g1, &mut pts, false);
    arc_points(c, r0, d.a0 + g0, d.a1 - g0, &mut pts, true);
    p.add(Shape::Path(PathShape {
        points: pts,
        closed: true,
        fill: Color32::TRANSPARENT,
        stroke: PathStroke::new(1.2, color),
    }));
}

enum Hit {
    Orb,
    Seg(usize),
}

fn hit_test(rad: &Radii, segs: &[Seg], pos: Pos2) -> Option<Hit> {
    let d = pos - rad.c;
    let r = d.length();
    if r <= rad.orb {
        return Some(Hit::Orb);
    }
    let depth = ((r - rad.start) / rad.ring).floor() as i32 + 1;
    if depth < 1 || depth > rad.rings as i32 {
        return None;
    }
    let mut a = d.x.atan2(-d.y);
    if a < 0.0 {
        a += TAU;
    }
    segs.iter().position(|s| s.depth as i32 == depth && a >= s.a0 && a < s.a1).map(Hit::Seg)
}

// ------------------------------------------------------------------ toolbar

pub fn toolbar(ui: &mut Ui, rect: Rect, st: &mut SpaceUi, cx: &mut Cx) {
    let ctx = ui.ctx().clone();
    st.poll(&ctx, cx);
    let sp = cx.view.space.clone();
    let vols = scan_volumes(cx);
    let busy = sp.scanning || cx.hub.is_analyzing() || st.queued.is_some();
    let shown = st.shown_root(&sp);
    let h = (rect.height() - 6.0).max(20.0);
    let y = rect.center().y - h / 2.0;
    let narrow = rect.width() < 520.0;

    // Primary action on the far right.
    let aw = if narrow { 84.0 } else { 98.0 };
    let act = Rect::from_min_size(pos2(rect.right() - aw, y), vec2(aw, h));
    if busy {
        if glass::pill_button(ui, Id::new("space-cancel"), act, "Cancel", Tone::Danger, false).clicked() {
            st.queued = None;
            cx.hub.cancel_analyze();
        }
    } else if let Some(tree) = &sp.tree {
        if glass::pill_button(ui, Id::new("space-rescan"), act, "Rescan", Tone::Glass, false).clicked() {
            st.start(cx, tree.root_path.clone());
        }
    } else {
        let root = st.default_root(&vols);
        if glass::pill_button(ui, Id::new("space-analyze"), act, "Analyze", Tone::Accent, true).clicked() {
            st.start(cx, root);
        }
    }

    // Folder picker.
    let folder = shown.as_deref().filter(|r| volume_for(&vols, r).is_none() && r.trim_end_matches('\\').len() > 2).map(leaf_name);
    let picking = st.picker.is_some();
    let label = if picking {
        "Choosing\u{2026}".to_owned()
    } else {
        folder.clone().unwrap_or_else(|| "Folder\u{2026}".into())
    };
    let p = ui.painter().clone();
    let lw = p.layout_no_wrap(label.clone(), glass::font_sb(12.5), TEXT).size().x;
    let fw = if narrow && folder.is_none() && !picking { 40.0 } else { (lw + 46.0).clamp(96.0, 190.0) };
    let fr = Rect::from_min_size(pos2(act.left() - 10.0 - fw, y), vec2(fw, h));
    let resp = ui.interact(fr, Id::new("space-folder"), Sense::click());
    let active = folder.is_some();
    let hot = if resp.is_pointer_button_down_on() { 1.0 } else if resp.hovered() || picking { 0.6 } else { 0.0 };
    if active {
        glass::glow(&p, fr, fr.height() / 2.0, rgba(glass::BLUE, 60), 16.0);
    }
    glass::capsule(&p, fr, hot, active.then_some((glass::BLUE, 0.32)));
    let gc = if fw <= 40.0 { fr.center() } else { pos2(fr.left() + 18.0, fr.center().y) };
    glyphs::folder(&p, gc, 15.0, if active || resp.hovered() { TEXT } else { text2() });
    if fw > 40.0 {
        let g = glass::elided(&p, &label, fw - 44.0, glass::font_sb(12.5), TEXT);
        p.galley(pos2(fr.left() + 32.0, fr.center().y - g.size().y / 2.0), g, TEXT);
    }
    if resp.hovered() {
        ctx.set_cursor_icon(CursorIcon::PointingHand);
        if fw <= 40.0 || active {
            let sub = shown.as_deref().filter(|_| active).unwrap_or("Analyze any single folder");
            bubble(&ctx, pos2(fr.left(), fr.bottom() + 8.0), ctx.content_rect(), None, "Choose a folder\u{2026}", sub);
        }
    }
    if resp.clicked() {
        st.open_picker(&ctx, cx);
    }

    // Drive chips (as many as fit; the rest behind a "+N" chip).
    let area = Rect::from_min_max(pos2(rect.left(), y), pos2(fr.left() - 12.0, y + h));
    drive_chips(ui, area, st, cx, &vols, shown.as_deref());
}

fn chip_width(p: &Painter, v: &Volume) -> f32 {
    let name = v.short_name();
    let w = p.layout_no_wrap(name, glass::font_sb(12.5), TEXT).size().x.min(90.0);
    w + 52.0
}

fn drive_chip(ui: &mut Ui, r: Rect, id: Id, v: &Volume, selected: bool) -> Response {
    let resp = ui.interact(r, id, Sense::click());
    let p = ui.painter().clone();
    let hot: f32 = if resp.is_pointer_button_down_on() { 1.0 } else if resp.hovered() { 0.6 } else { 0.0 };
    let (swell, _) = glass::spring(ui.ctx(), id.with("swell"), if selected { 1.0 } else { 0.0 });
    if swell > 0.01 {
        glass::glow(&p, r, r.height() / 2.0, rgba(glass::BLUE, (70.0 * swell.clamp(0.0, 1.0)) as u8), 16.0);
    }
    let tint = (swell > 0.01).then_some((glass::BLUE, 0.34 * swell.clamp(0.0, 1.0)));
    glass::capsule(&p, r, hot.max(0.25 * swell), tint);
    let name = v.short_name();
    let g = glass::elided(&p, &name, 90.0, glass::font_sb(12.5), TEXT);
    let tx = r.left() + 12.0;
    let tw = g.size().x;
    p.galley(pos2(tx, r.center().y - g.size().y / 2.0), g, if selected || resp.hovered() { TEXT } else { white(220) });
    let fill = v.fill();
    let col = glyphs::fill_color(fill);
    let track = Rect::from_min_max(pos2(tx + tw + 8.0, r.center().y - 2.5), pos2(r.right() - 12.0, r.center().y + 2.5));
    if track.width() > 6.0 {
        p.rect_filled(track, 2.5, white(26));
        let f = Rect::from_min_size(track.min, vec2((track.width() * fill).max(3.0), track.height()));
        glass::glow(&p, f, 2.5, rgba(col, 110), 6.0);
        p.rect_filled(f, 2.5, rgba(glass::lerp_rgb(col, (255, 255, 255), 0.2), 255));
    }
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        let sub = format!("{} used of {} \u{00b7} {} free", fmt::bytes(v.used()), fmt::bytes(v.total), fmt::bytes(v.free));
        bubble(ui.ctx(), pos2(r.left(), r.bottom() + 8.0), ui.ctx().content_rect(), Some(col), &v.display_name(), &sub);
    }
    resp
}

fn drive_chips(ui: &mut Ui, area: Rect, st: &mut SpaceUi, cx: &mut Cx, vols: &[Volume], shown: Option<&str>) {
    if vols.is_empty() || area.width() < 40.0 {
        st.overflow_open = false;
        return;
    }
    let p = ui.painter().clone();
    let gap = 6.0;
    let widths: Vec<f32> = vols.iter().map(|v| chip_width(&p, v)).collect();
    let more_w = 46.0;
    let total: f32 = widths.iter().sum::<f32>() + gap * (vols.len() as f32 - 1.0);
    let fit = if total <= area.width() {
        vols.len()
    } else {
        let mut x = 0.0;
        let mut n = 0;
        for w in &widths {
            if x + w + gap + more_w > area.width() {
                break;
            }
            x += w + gap;
            n += 1;
        }
        n
    };
    let mut x = area.left();
    let mut clicked = None;
    for (i, v) in vols.iter().take(fit).enumerate() {
        let r = Rect::from_min_size(pos2(x, area.top()), vec2(widths[i], area.height()));
        let sel = shown.is_some_and(|s| same_root(s, &v.root));
        if drive_chip(ui, r, Id::new(("space-chip", &v.root)), v, sel).clicked() {
            clicked = Some(v.root.clone());
        }
        x += widths[i] + gap;
    }
    if fit < vols.len() {
        let rest = &vols[fit..];
        let r = Rect::from_min_size(pos2(x, area.top()), vec2(more_w, area.height()));
        let resp = ui.interact(r, Id::new("space-chip-more"), Sense::click());
        let sel = shown.is_some_and(|s| rest.iter().any(|v| same_root(s, &v.root)));
        let hot = if resp.hovered() || st.overflow_open { 0.6 } else { 0.0 };
        if sel {
            glass::glow(&p, r, r.height() / 2.0, rgba(glass::BLUE, 60), 16.0);
        }
        glass::capsule(&p, r, hot, sel.then_some((glass::BLUE, 0.3)));
        p.text(r.center(), Align2::CENTER_CENTER, format!("+{}", rest.len()), glass::font_sb(12.5), TEXT);
        if resp.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        if resp.clicked() {
            st.overflow_open = !st.overflow_open;
        }
        st.overflow_btn = r;
        if st.overflow_open {
            if let Some(root) = overflow_menu(ui.ctx(), st, rest, shown) {
                clicked = Some(root);
            }
        }
    } else {
        st.overflow_open = false;
    }
    if let Some(root) = clicked {
        st.start(cx, root);
    }
}

fn overflow_menu(ctx: &Context, st: &mut SpaceUi, rest: &[Volume], shown: Option<&str>) -> Option<String> {
    let row_h = 40.0;
    let size = vec2(260.0, rest.len() as f32 * row_h + 16.0);
    let pos = pos2(st.overflow_btn.left(), st.overflow_btn.bottom() + 8.0);
    let mut picked = None;
    let out = egui::Area::new(Id::new("space-overflow"))
        .order(Order::Foreground)
        .fixed_pos(pos)
        .show(ctx, |ui| {
            let (rect, _) = ui.allocate_exact_size(size, Sense::click());
            let p = ui.painter().clone();
            glass::shadow(&p, rect, 18.0, 36, 12, 80);
            glass::gradient_rrect(&p, rect, 18.0, Color32::from_rgba_unmultiplied(36, 36, 54, 244), Color32::from_rgba_unmultiplied(22, 22, 34, 248));
            glass::material(
                &p,
                rect,
                18.0,
                &glass::Mat {
                    shadow: None,
                    fill: (14, 5),
                    band: 12.0,
                    spot: 12,
                    ..Default::default()
                },
            );
            for (i, v) in rest.iter().enumerate() {
                let r = Rect::from_min_size(pos2(rect.left() + 8.0, rect.top() + 8.0 + i as f32 * row_h), vec2(rect.width() - 16.0, row_h));
                let resp = ui.interact(r, Id::new(("space-over", &v.root)), Sense::click());
                let sel = shown.is_some_and(|s| same_root(s, &v.root));
                if sel {
                    widgets::selection_pill(&p, r.left() - 4.0, r.width() + 8.0, r.top(), row_h, 0.0);
                } else if resp.hovered() {
                    widgets::row_hover(&p, r);
                }
                let col = glyphs::fill_color(v.fill());
                let g = glass::elided(&p, &v.display_name(), r.width() - 110.0, glass::font_sb(13.0), TEXT);
                p.galley(pos2(r.left() + 12.0, r.center().y - g.size().y / 2.0 - 1.0), g, TEXT);
                let track = Rect::from_min_max(pos2(r.right() - 92.0, r.center().y - 2.5), pos2(r.right() - 12.0, r.center().y + 2.5));
                glow_bar(&p, track, v.fill(), col, 1.0);
                p.text(pos2(r.right() - 12.0, r.center().y - 11.0), Align2::RIGHT_CENTER, format!("{} free", fmt::bytes(v.free)), glass::font(11.0), text3());
                if resp.hovered() {
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                }
                if resp.clicked() {
                    picked = Some(v.root.clone());
                }
            }
            rect
        });
    let menu = out.inner;
    let outside = ctx.input(|i| {
        i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !menu.contains(p) && !st.overflow_btn.contains(p))
    });
    // Esc only closes the menu: consumed, so the page's own Esc (clear the selection / disarm) doesn't also
    // see it later in this frame.
    let esc = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
    if outside || esc || picked.is_some() {
        st.overflow_open = false;
    }
    picked
}

// ------------------------------------------------------------------ body

pub fn body(ui: &mut Ui, rect: Rect, st: &mut SpaceUi, cx: &mut Cx) {
    let sp = cx.view.space.clone();
    if sp.scanning || st.queued.is_some() {
        scanning_view(ui, rect, st, &sp, cx);
        return;
    }
    match sp.tree.clone() {
        Some(tree) => result_view(ui, rect, st, &tree, cx),
        None => hero(ui, rect, st, cx, sp.error.as_deref()),
    }
}

// ------------------------------------------------------------------ hero (no result yet)

fn emblem(p: &Painter, c: Pos2, r: f32) {
    let mut glow = Mesh::default();
    let mut body = Mesh::default();
    let rad = Radii {
        c,
        orb: r * 0.36,
        start: r * 0.36 + 2.0,
        ring: (r - r * 0.36 - 2.0) / 2.0,
        rings: 2,
    };
    let fr = [0.42f32, 0.24, 0.16, 0.10, 0.08];
    let mut a = 0.0;
    for (i, f) in fr.iter().enumerate() {
        let span = f * TAU;
        let rgb = hsv(ROOT_HUE + i as f32 * GOLDEN, 0.62, 0.98);
        push_seg(&mut glow, &mut body, &rad, &Draw { a0: a, a1: a + span, depth: 1.0, alpha: 1.0, rgb }, 0.0);
        let sub = [0.6f32, 0.25];
        let mut b = a;
        for (j, g) in sub.iter().enumerate() {
            let s2 = span * g;
            let rgb2 = hsv(ROOT_HUE + i as f32 * GOLDEN + jitter(j), SAT[1], 0.98);
            push_seg(&mut glow, &mut body, &rad, &Draw { a0: b, a1: b + s2, depth: 2.0, alpha: ALPHA[1], rgb: rgb2 }, 0.0);
            b += s2;
        }
        a += span;
    }
    p.add(Shape::mesh(glow));
    p.add(Shape::mesh(body));
    let orb = Rect::from_center_size(c, vec2(rad.orb * 2.0 - 4.0, rad.orb * 2.0 - 4.0));
    glass::material(
        p,
        orb,
        orb.width() / 2.0,
        &glass::Mat {
            fill: (40, 14),
            band: 4.0,
            shadow: Some((10, 2, 50)),
            spot: 0,
            ..Default::default()
        },
    );
}

fn hero(ui: &mut Ui, rect: Rect, st: &mut SpaceUi, cx: &mut Cx, error: Option<&str>) {
    let ctx = ui.ctx().clone();
    widgets::panel(ui.painter(), rect);
    let p = ui.painter().with_clip_rect(rect);
    let vols = scan_volumes(cx);
    if vols.is_empty() {
        match &cx.view.drives.error {
            Some(e) => widgets::empty_state(&p, rect, "Couldn't list your drives", Some(e)),
            None => widgets::empty_state(&p, rect, "Looking for drives\u{2026}", Some("Your drives will appear here in a moment.")),
        }
        return;
    }
    let outer = rect.shrink2(vec2(28.0, 22.0));
    // Content column: centered, at most ~1120 wide, vertically centered when there's room.
    let cw = outer.width().min(1120.0);
    let compact_head = outer.height() < 420.0;
    let er = if compact_head { 20.0 } else { 26.0 };
    let tx_off = er * 2.0 + 16.0;
    let sub = "Pick a drive and Glassbox maps every folder and file on it, largest first. It only reads sizes \u{2014} nothing is moved or deleted unless you ask.";
    let g_sub = wrap_words(&p, sub, (cw - tx_off).max(120.0), glass::font(12.5), text2(), 2);
    let sub_h = g_sub.size().y;
    let err = error.filter(|e| !e.eq_ignore_ascii_case("cancelled"));
    let head_h = ((if compact_head { 30.0 } else { 36.0 }) + sub_h + 16.0).max(er * 2.0 + 14.0) + if err.is_some() { 42.0 } else { 0.0 };
    let n = vols.len() + 1;
    let gap = if compact_head { 10.0 } else { 14.0 };
    let min_w = if compact_head { 208.0 } else { 236.0 };
    let cols = (((cw + gap) / (min_w + gap)).floor() as usize).clamp(1, 4).min(n);
    let tile_w = (cw - gap * (cols as f32 - 1.0)) / cols as f32;
    let rows = n.div_ceil(cols);
    let hint_h = if compact_head { 0.0 } else { 24.0 };
    let avail_total = outer.height() - hint_h;
    let tile_h = ((avail_total - head_h - gap * (rows as f32 - 1.0)) / rows as f32).clamp(78.0, 150.0);
    let grid_h = rows as f32 * tile_h + (rows as f32 - 1.0) * gap;
    let slack = (avail_total - head_h - grid_h - 8.0).max(0.0);
    let inner = Rect::from_min_max(
        pos2(rect.center().x - cw / 2.0, outer.top() + slack * 0.38),
        pos2(rect.center().x + cw / 2.0, outer.bottom()),
    );
    emblem(&p, pos2(inner.left() + er, inner.top() + er + 2.0), er);
    let tx = inner.left() + tx_off;
    p.text(pos2(tx, inner.top() + 2.0), Align2::LEFT_TOP, "What's using your space?", glass::font_sb(if compact_head { 18.0 } else { 21.0 }), TEXT);
    p.galley(pos2(tx, inner.top() + if compact_head { 26.0 } else { 31.0 }), g_sub, text2());
    let mut top = inner.top() + ((if compact_head { 30.0 } else { 36.0 }) + sub_h + 16.0).max(er * 2.0 + 14.0);
    if let Some(e) = err {
        let g = glass::elided(&p, &format!("The last scan stopped: {e}"), inner.width() - 40.0, glass::font(12.5), Color32::from_rgb(255, 176, 168));
        let r = Rect::from_min_size(pos2(inner.left(), top), vec2(g.size().x + 36.0, 28.0));
        glass::capsule(&p, r, 0.0, Some((glass::RED, 0.22)));
        widgets::status_dot(&p, pos2(r.left() + 15.0, r.center().y), glass::RED, true);
        p.galley(pos2(r.left() + 26.0, r.center().y - g.size().y / 2.0), g, Color32::from_rgb(255, 176, 168));
        top = r.bottom() + 14.0;
    }
    let grid = Rect::from_min_max(pos2(rect.left(), top - 6.0), pos2(rect.right(), (outer.bottom() - hint_h).max(top + 40.0)));
    let mut start = None;
    let mut pick = false;
    ui.scope_builder(UiBuilder::new().max_rect(grid), |ui| {
        ui.set_clip_rect(grid.intersect(rect));
        ScrollArea::vertical().id_salt("space-hero").auto_shrink([false, false]).show(ui, |ui| {
            let (area, _) = ui.allocate_exact_size(vec2(grid.width(), grid_h + 12.0), Sense::hover());
            for i in 0..n {
                let (row, col) = (i / cols, i % cols);
                let r = Rect::from_min_size(
                    pos2(inner.left() + col as f32 * (tile_w + gap), area.top() + 6.0 + row as f32 * (tile_h + gap)),
                    vec2(tile_w, tile_h),
                );
                if let Some(v) = vols.get(i) {
                    let kind = disk_kind(cx, v);
                    let sel = st.pick.as_deref().is_some_and(|s| same_root(s, &v.root));
                    if drive_tile(ui, r, v, kind, sel) {
                        start = Some(v.root.clone());
                    }
                } else if folder_tile(ui, r, st.picker.is_some()) {
                    pick = true;
                }
            }
        });
    });
    let hint = if compact_head {
        ""
    } else if inner.width() > 560.0 {
        "Tip: drill into any ring to explore it. Backspace goes back up; Delete moves the selected item to the Recycle Bin."
    } else {
        "Tip: click a ring to drill in; Backspace goes back."
    };
    if !hint.is_empty() {
        let g = glass::elided(&p, hint, outer.width(), glass::font(11.5), text3());
        p.galley(pos2(rect.center().x - g.size().x / 2.0, outer.bottom() - g.size().y), g, text3());
    }
    if let Some(root) = start {
        st.start(cx, root);
    }
    if pick {
        st.open_picker(&ctx, cx);
    }
}

fn tile_material(p: &Painter, r: Rect, hot: f32, accent: Rgb, spill: Pos2) {
    glass::material(
        p,
        r,
        18.0,
        &glass::Mat {
            fill: ((18.0 + 12.0 * hot) as u8, (5.0 + 6.0 * hot) as u8),
            tint: None,
            edge_tint: Some((accent, 0.16 + 0.26 * hot)),
            band: 10.0,
            band_strength: 1.0 + 0.4 * hot,
            rim: 1.0 + 0.3 * hot,
            shadow: Some((28, (8.0 + 4.0 * hot) as i8, (40.0 + 20.0 * hot) as u8)),
            spot: (12.0 + 18.0 * hot) as u8,
            spill: Some((spill, rgba(accent, (26.0 + 40.0 * hot) as u8), r.width() * 0.9)),
        },
    );
}

fn drive_tile(ui: &mut Ui, r: Rect, v: &Volume, (media, bus): (Media, Bus), selected: bool) -> bool {
    let id = Id::new(("space-tile", &v.root));
    let resp = ui.interact(r, id, Sense::click());
    let (hot, _) = glass::spring(ui.ctx(), id.with("hot"), if resp.hovered() { 1.0 } else if selected { 0.4 } else { 0.0 });
    let hot = hot.clamp(0.0, 1.2);
    let r = r.translate(vec2(0.0, -2.0 * hot));
    let p = ui.painter().clone();
    let fill = v.fill();
    let col = glyphs::fill_color(fill);
    let compact = r.height() < 104.0;
    let bar = if compact {
        Rect::from_min_max(pos2(r.left() + 16.0, r.bottom() - 19.0), pos2(r.right() - 16.0, r.bottom() - 12.0))
    } else {
        Rect::from_min_max(pos2(r.left() + 18.0, r.bottom() - 24.0), pos2(r.right() - 18.0, r.bottom() - 16.0))
    };
    tile_material(&p, r, hot, col, bar.center());
    let gs = if compact { 24.0 } else { 30.0 };
    let gc = if compact { pos2(r.left() + 28.0, r.top() + 26.0) } else { pos2(r.left() + 32.0, r.top() + 32.0) };
    glyphs::drive(&p, gc, gs, v.kind, media, bus, if hot > 0.3 { TEXT } else { white(225) });
    let tx = if compact { r.left() + 50.0 } else { r.left() + 60.0 };
    let tw = r.right() - 16.0 - tx - if resp.hovered() { 34.0 } else { 0.0 };
    let free_col = rgba(glass::lerp_rgb(col, (255, 255, 255), 0.45), 255);
    if compact {
        let g = glass::elided(&p, &v.display_name(), tw, glass::font_sb(13.5), TEXT);
        p.galley(pos2(tx, r.top() + 11.0), g, TEXT);
        let fr = p.text(pos2(bar.right(), r.top() + 38.0), Align2::RIGHT_CENTER, format!("{} free", fmt::bytes(v.free)), glass::font(12.0), free_col);
        let room = fr.left() - 10.0 - tx;
        let long = format!("{} of {}", fmt::bytes(v.used()), fmt::bytes(v.total));
        let line = if p.layout_no_wrap(long.clone(), glass::font(12.0), text2()).size().x <= room {
            long
        } else {
            format!("{} used", fmt::bytes(v.used()))
        };
        let g = glass::elided(&p, &line, room.max(10.0), glass::font(12.0), text2());
        p.galley(pos2(tx, r.top() + 38.0 - g.size().y / 2.0), g, text2());
    } else {
        let g = glass::elided(&p, &v.display_name(), tw, glass::font_sb(14.5), TEXT);
        p.galley(pos2(tx, r.top() + 16.0), g, TEXT);
        let kind = match (media, bus) {
            (Media::Unknown, _) => v.kind.label().to_owned(),
            _ => format!("{} {}", bus.label(), if media == Media::Ssd { "SSD" } else { "HDD" }),
        };
        let sub = if v.is_system { format!("{} \u{00b7} {kind} \u{00b7} Windows", v.fs) } else { format!("{} \u{00b7} {kind}", v.fs) };
        let g = glass::elided(&p, &sub, tw, glass::font(11.5), text3());
        p.galley(pos2(tx, r.top() + 36.0), g, text3());
        if r.height() >= 116.0 {
            let (num, unit) = fmt::bytes_parts(v.used());
            let vr = glass::big_value(&p, pos2(r.left() + 17.0, bar.top() - 38.0), &num, unit, 21.0);
            p.text(pos2(vr.right() + 5.0, vr.bottom() - 4.0), Align2::LEFT_BOTTOM, format!("of {}", fmt::bytes(v.total)), glass::font(12.0), text2());
        } else {
            p.text(pos2(r.left() + 18.0, bar.top() - 9.0), Align2::LEFT_BOTTOM, format!("{} of {}", fmt::bytes(v.used()), fmt::bytes(v.total)), glass::font_sb(12.5), TEXT);
        }
        p.text(pos2(bar.right(), bar.top() - 9.0), Align2::RIGHT_BOTTOM, format!("{} free", fmt::bytes(v.free)), glass::font(12.0), free_col);
    }
    widgets::progress(&p, bar, fill, col);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        let ar = if compact {
            Rect::from_center_size(pos2(r.right() - 22.0, r.top() + 18.0), vec2(24.0, 24.0))
        } else {
            Rect::from_center_size(pos2(r.right() - 26.0, r.top() + 26.0), vec2(28.0, 28.0))
        };
        glass::capsule(&p, ar, 0.5, Some((glass::BLUE, 0.4)));
        glass::chevron(&p, ar.center(), 3.6, false, TEXT);
    }
    resp.clicked()
}

fn folder_tile(ui: &mut Ui, r: Rect, picking: bool) -> bool {
    let id = Id::new("space-tile-folder");
    let resp = ui.interact(r, id, Sense::click());
    let (hot, _) = glass::spring(ui.ctx(), id.with("hot"), if resp.hovered() || picking { 1.0 } else { 0.0 });
    let hot = hot.clamp(0.0, 1.2);
    let r = r.translate(vec2(0.0, -2.0 * hot));
    let p = ui.painter().clone();
    tile_material(&p, r, hot * 0.7, glass::TEAL, r.center());
    // Dashed inner outline: "drop anything here" affordance.
    let inset = r.shrink(9.0);
    let pts = glass::rounded_points(inset, 12.0);
    let st = Stroke::new(1.2, white((40.0 + 40.0 * hot) as u8));
    for (i, w) in pts.windows(2).enumerate() {
        if i % 2 == 0 {
            p.line_segment([w[0], w[1]], st);
        }
    }
    let title = if picking { "Choosing a folder\u{2026}" } else { "Choose a folder\u{2026}" };
    if r.height() < 104.0 {
        let gc = pos2(r.left() + 30.0, r.center().y);
        glyphs::folder(&p, gc, 24.0, if hot > 0.3 { TEXT } else { white(220) });
        p.text(pos2(r.left() + 52.0, r.center().y - 9.0), Align2::LEFT_CENTER, title, glass::font_sb(13.5), TEXT);
        p.text(pos2(r.left() + 52.0, r.center().y + 10.0), Align2::LEFT_CENTER, "Analyze any single folder", glass::font(11.5), text3());
    } else {
        let gc = pos2(r.center().x, r.center().y - 14.0);
        glyphs::folder(&p, gc, 28.0, if hot > 0.3 { TEXT } else { white(220) });
        p.text(pos2(r.center().x, gc.y + 24.0), Align2::CENTER_CENTER, title, glass::font_sb(13.5), TEXT);
        p.text(pos2(r.center().x, gc.y + 42.0), Align2::CENTER_CENTER, "Analyze any single folder", glass::font(11.5), text3());
    }
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp.clicked()
}

// ------------------------------------------------------------------ scanning

fn liquid_progress(p: &Painter, r: Rect, frac: Option<f32>, time: f32, color: Rgb) {
    let rad = r.height() / 2.0;
    glass::capsule(p, r, 0.0, None);
    let bright = glass::lerp_rgb(color, (255, 255, 255), 0.28);
    match frac {
        Some(t) => {
            let w = (r.width() * t.clamp(0.0, 1.0)).max(r.height());
            let fill = Rect::from_min_size(r.min, vec2(w, r.height()));
            glass::glow(p, fill, rad, rgba(color, 95), 18.0);
            glass::gradient_rrect(p, fill, rad, rgba(bright, 245), rgba(color, 205));
            let ph = (time / 1.7).fract();
            let sw = 90.0f32.min(fill.width());
            let sx = fill.left() - sw + (fill.width() + sw * 2.0) * ph;
            let shine = Rect::from_min_size(pos2(sx - sw / 2.0, fill.top()), vec2(sw, fill.height()));
            hgrad(&p.with_clip_rect(fill.shrink2(vec2(rad * 0.5, 0.0))), shine, white(0), white(90));
            glass::rim_tinted(p, fill, rad, 0.9, Some((color, 0.3)));
            // Glowing head.
            let head = pos2(fill.right() - rad, fill.center().y);
            glass::glow(p, Rect::from_center_size(head, vec2(r.height() * 1.6, r.height() * 1.6)), r.height() * 0.8, rgba(bright, 120), 14.0);
        }
        None => {
            let w = r.width() * 0.26;
            let ph = (time / 1.25) % 2.0;
            let k = smooth(if ph < 1.0 { ph } else { 2.0 - ph });
            let x = r.left() + (r.width() - w) * k;
            let blob = Rect::from_min_size(pos2(x, r.top()), vec2(w, r.height()));
            glass::glow(p, blob, rad, rgba(color, 110), 20.0);
            glass::gradient_rrect(p, blob, rad, rgba(bright, 240), rgba(color, 200));
            glass::rim_tinted(p, blob, rad, 0.9, Some((color, 0.3)));
        }
    }
}

fn scanning_view(ui: &mut Ui, rect: Rect, st: &mut SpaceUi, sp: &SpaceState, cx: &mut Cx) {
    let ctx = ui.ctx().clone();
    ctx.request_repaint_after(Duration::from_millis(33));
    let time = ui.input(|i| i.time) as f32;
    let prog = &sp.progress;
    let vols = scan_volumes(cx);
    let target = st.queued.clone().or_else(|| sp.target.clone()).unwrap_or_default();
    let starting = st.queued.is_some() || prog.files == 0 && prog.dirs == 0;
    let frac = (prog.expected_bytes > 0 && !starting).then(|| (prog.bytes as f64 / prog.expected_bytes as f64).clamp(0.0, 0.995) as f32);
    let accent = glass::BLUE;
    let colw = (rect.width() - 56.0).min(780.0);
    let x0 = rect.center().x - colw / 2.0;
    let x1 = x0 + colw;
    let bar_y = rect.top() + 104.0;
    glass::card_lit(ui.painter(), rect, 22.0, accent, 0.35 + 0.4 * frac.unwrap_or(0.3), pos2(x0 + colw * frac.unwrap_or(0.5), bar_y));
    let p = ui.painter().with_clip_rect(rect);

    // Header: what, and how long.
    let y = rect.top() + 24.0;
    let pulse = 0.5 + 0.5 * (time * 3.2).sin();
    let dot = pos2(x0 + 4.0, y + 7.0);
    glass::glow(&p, Rect::from_center_size(dot, vec2(10.0, 10.0)), 5.0, rgba(accent, (90.0 + 110.0 * pulse) as u8), 12.0);
    p.circle_filled(dot, 3.6, glass::lerp_color(rgba(accent, 255), Color32::WHITE, 0.3));
    glass::caps(&p, pos2(x0 + 14.0, y), if st.queued.is_some() { "Starting" } else { "Analyzing" }, text2());
    let cancel = Rect::from_min_size(pos2(x1 - 92.0, y + 2.0), vec2(92.0, 30.0));
    let elapsed = sp.started.map_or(0, |s| s.elapsed().as_secs());
    let el = format!("{}:{:02}", elapsed / 60, elapsed % 60);
    let er = p.text(pos2(cancel.left() - 18.0, y + 15.0), Align2::RIGHT_TOP, &el, glass::font_sb(21.0), TEXT);
    let cw_ = p.layout_no_wrap("ELAPSED".into(), glass::font_sb(10.5), text3()).size().x + 8.0;
    glass::caps(&p, pos2(er.right() - cw_, y), "Elapsed", text3());
    let title = match volume_for(&vols, &target) {
        Some(v) => v.display_name(),
        None => target.clone(),
    };
    let g = elide_middle(&p, &title, (er.left() - 24.0 - x0).max(80.0), glass::font_sb(21.0), TEXT);
    p.galley(pos2(x0, y + 18.0), g, TEXT);
    if glass::pill_button(ui, Id::new("space-cancel-card"), cancel, "Cancel", Tone::Danger, false).clicked() {
        st.queued = None;
        cx.hub.cancel_analyze();
    }

    // Liquid progress.
    let bar = Rect::from_min_max(pos2(x0, bar_y - 7.0), pos2(x1, bar_y + 7.0));
    liquid_progress(&p, bar, frac, time, accent);
    let line_y = bar.bottom() + 16.0;
    let right_text = match frac {
        Some(f) => format!("{:.0}% of {} used", f * 100.0, fmt::bytes(prog.expected_bytes)),
        None if starting => "Getting ready\u{2026}".into(),
        None => "Counting\u{2026}".into(),
    };
    let rr = p.text(pos2(x1, line_y), Align2::RIGHT_CENTER, right_text, glass::font_sb(12.5), text2());
    if !prog.current.is_empty() {
        let lw = p.text(pos2(x0, line_y), Align2::LEFT_CENTER, "Reading", glass::font(12.0), text3());
        let g = elide_middle(&p, &prog.current, (rr.left() - 18.0 - lw.right() - 6.0).max(40.0), glass::font(12.0), text2());
        p.galley(pos2(lw.right() + 6.0, line_y - g.size().y / 2.0), g, text2());
    }

    // Counters.
    let sy = line_y + 26.0;
    let stats = [
        ("Files", compact(prog.files), ""),
        ("Folders", compact(prog.dirs), ""),
        ("Found", fmt::bytes_parts(prog.bytes).0, fmt::bytes_parts(prog.bytes).1),
    ];
    let cw = colw / 3.0;
    for (i, (label, value, unit)) in stats.iter().enumerate() {
        let x = x0 + i as f32 * cw;
        glass::caps(&p, pos2(x, sy), label, text3());
        glass::big_value(&p, pos2(x - 1.0, sy + 16.0), value, unit, 24.0);
    }

    // "Largest so far": a race of glowing bars that grow and reorder as the walk goes on.
    let py = sy + 70.0;
    p.line_segment([pos2(x0, py), pos2(x1, py)], Stroke::new(1.0, white(18)));
    glass::caps(&p, pos2(x0, py + 14.0), "Largest so far", text3());
    let area = Rect::from_min_max(pos2(x0, py + 38.0), pos2(x1, rect.bottom() - 16.0));
    if st.slots_for != sp.started {
        st.slots.clear();
        st.slots_for = sp.started;
    }
    let row_h = 30.0;
    let n = ((area.height() / row_h).floor().max(0.0) as usize).min(14);
    if prog.top.is_empty() || n == 0 {
        if n > 0 {
            let msg = if starting { "Starting the scan\u{2026}" } else { "Looking for the biggest folders\u{2026}" };
            p.text(pos2(x0, area.top() + 10.0), Align2::LEFT_CENTER, msg, glass::font(12.5), text3());
        }
        return;
    }
    let pr = p.with_clip_rect(area.expand2(vec2(30.0, 4.0)));
    let max = prog.top.first().map_or(1, |t| t.1).max(1);
    let name_w = (colw * 0.3).clamp(110.0, 260.0);
    let bx0 = x0 + name_w + 14.0;
    let bx1 = x1 - 84.0;
    for (rank, (name, bytes)) in prog.top.iter().enumerate().take(n) {
        let fresh = !st.slots.contains_key(name);
        let next = st.slots.len();
        let slot = *st.slots.entry(name.clone()).or_insert(next);
        let yid = Id::new(("space-race-y", name.as_str()));
        let wid = Id::new(("space-race-w", name.as_str()));
        if fresh {
            seed_spring(&ctx, yid, (rank as f32 + 0.8).min(n as f32));
            seed_spring(&ctx, wid, 0.0);
        }
        let (yy, _) = glass::spring(&ctx, yid, rank as f32);
        let (ww, _) = glass::spring(&ctx, wid, *bytes as f32 / max as f32);
        let color = hsv(ROOT_HUE + slot as f32 * GOLDEN, 0.62, 0.98);
        let cy = area.top() + yy * row_h + row_h / 2.0;
        let fade = if rank + 1 == n && prog.top.len() > n { 0.55 } else { 1.0 };
        let g = glass::elided(&pr, name, name_w, glass::font(13.0), TEXT.gamma_multiply(fade));
        pr.galley(pos2(x0, cy - g.size().y / 2.0), g, TEXT);
        let track = Rect::from_min_max(pos2(bx0, cy - 5.0), pos2(bx1, cy + 5.0));
        glow_bar(&pr, track, ww.clamp(0.0, 1.0), color, fade);
        pr.text(pos2(x1, cy), Align2::RIGHT_CENTER, fmt::bytes(*bytes), glass::font_sb(12.5), TEXT.gamma_multiply(fade));
    }
}

// ------------------------------------------------------------------ result

fn result_view(ui: &mut Ui, rect: Rect, st: &mut SpaceUi, tree: &Arc<SpaceTree>, cx: &mut Cx) {
    let ctx = ui.ctx().clone();
    st.sync_tree(&ctx, tree);
    let gap = 12.0;
    let stacked = rect.height() > rect.width() * 1.05;
    let (left, right) = if stacked {
        let th = (rect.height() * 0.5).min(rect.width() + 60.0);
        (
            Rect::from_min_max(rect.min, pos2(rect.right(), rect.top() + th)),
            Rect::from_min_max(pos2(rect.left(), rect.top() + th + gap), rect.max),
        )
    } else {
        let lw = (rect.width() * 0.5).min(rect.height() + 70.0).min(rect.width() - 340.0).max(300.0);
        (
            Rect::from_min_max(rect.min, pos2(rect.left() + lw, rect.bottom())),
            Rect::from_min_max(pos2(rect.left() + lw + gap, rect.top()), rect.max),
        )
    };
    let vols = scan_volumes(cx);
    let root_label = match volume_for(&vols, &tree.root_path) {
        Some(v) => v.display_name(),
        None => leaf_name(&tree.root_path),
    };
    sun_pane(ui, left, st, tree, cx, &vols, &root_label);
    list_pane(ui, right, st, tree, cx, &root_label);
}

fn sun_pane(ui: &mut Ui, r: Rect, st: &mut SpaceUi, tree: &Arc<SpaceTree>, cx: &mut Cx, vols: &[Volume], root_label: &str) {
    let ctx = ui.ctx().clone();
    let inner = r.shrink2(vec2(18.0, 16.0));
    let head_h = 40.0;
    let foot_h = 16.0;
    let area = Rect::from_min_max(pos2(r.left() + 10.0, inner.top() + head_h), pos2(r.right() - 10.0, inner.bottom() - foot_h - 2.0));
    let rad = Radii::new(area);
    st.ensure_sun(tree, rad.rings);

    // Transition progress.
    let (t, motion, done) = match &st.trans {
        Some(tr) => {
            let (x, v) = glass::spring(&ctx, tr.id, 1.0);
            (x, tr.motion, (x - 1.0).abs() < 1e-3 && v.abs() < 1e-3)
        }
        None => (1.0, None, false),
    };
    if done {
        if let Some(tr) = st.trans.take() {
            glass::forget_spring(&ctx, tr.id);
        }
    }
    let tt = t.clamp(0.0, 1.0);
    let Some(sun) = &st.sun else {
        widgets::panel(ui.painter(), r);
        return;
    };
    let hue = match &st.trans {
        Some(tr) => glass::lerp_rgb(tr.old_hue, sun.hue, smooth(tt)),
        None => sun.hue,
    };
    glass::card_lit(ui.painter(), r, 22.0, hue, 0.28, rad.c);
    let p = ui.painter().with_clip_rect(r.shrink(1.0));

    // Header: what was analyzed, and the drive's capacity.
    let vol = volume_for(vols, &tree.root_path);
    let root = tree.node(tree.root);
    let total = root.map_or(0, |n| n.size);
    let title = vol.map_or_else(|| tree.root_path.clone(), |v| v.display_name());
    let mut right_x = inner.right();
    if let Some(v) = vol {
        if inner.width() > 330.0 {
            let track = Rect::from_min_max(pos2(inner.right() - 112.0, inner.top() + 24.0), pos2(inner.right(), inner.top() + 30.0));
            let col = glyphs::fill_color(v.fill());
            glow_bar(&p, track, v.fill(), col, 1.0);
            p.text(pos2(inner.right(), inner.top() + 9.0), Align2::RIGHT_CENTER, format!("{} free of {}", fmt::bytes(v.free), fmt::bytes(v.total)), glass::font(11.5), text2());
            right_x = track.left() - 16.0;
        }
    }
    let g = elide_middle(&p, &title, (right_x - inner.left()).max(60.0), glass::font_sb(15.0), TEXT);
    p.galley(pos2(inner.left(), inner.top()), g, TEXT);
    let files = root.map_or(0, |n| n.files as u64);
    let sub = format!("{} in {}", fmt::bytes(total), plural(files, "file", "files"));
    let g = glass::elided(&p, &sub, (right_x - inner.left()).max(60.0), glass::font(12.0), text2());
    p.galley(pos2(inner.left(), inner.top() + 21.0), g, text2());

    // Footer: how the scan went.
    let mut foot = format!(
        "Scanned in {} \u{00b7} {}",
        fmt::duration(tree.elapsed.as_secs().max(1)),
        fmt::ago(tree.scanned_at)
    );
    if tree.denied_dirs > 0 {
        foot.push_str(&format!(" \u{00b7} {} couldn't be read", plural(tree.denied_dirs as u64, "folder", "folders")));
        if !cx.is_admin {
            foot.push_str(" (run as administrator to include them)");
        }
    }
    if let Some(v) = vol {
        let hidden = v.used().saturating_sub(total);
        if hidden > (1u64 << 30).max(v.used() / 50) {
            foot.push_str(&format!(" \u{00b7} {} not visible to Glassbox", fmt::bytes(hidden)));
        }
    }
    let g = glass::elided(&p, &foot, inner.width(), glass::font(11.5), text3());
    p.galley(pos2(inner.left(), inner.bottom() - g.size().y), g, text3());

    // Interaction (against the settled layout).
    let resp = ui.interact(area, Id::new("space-sun"), Sense::click());
    let hit = resp.hover_pos().and_then(|pos| hit_test(&rad, &sun.segs, pos));
    let mut hover_seg = match hit {
        Some(Hit::Seg(i)) => Some(i),
        _ => None,
    };
    if let Some(name) = &st.env.hover {
        if let Some(c) = child_named(tree, st.current, name) {
            hover_seg = sun.segs.iter().position(|s| s.node == c);
        }
    }
    let orb_hot = matches!(hit, Some(Hit::Orb)) && st.current != tree.root;
    let list_seg = st.list_hover.and_then(|n| sun.segs.iter().position(|s| s.node == n));
    let lift_target = hover_seg.or(list_seg).map(|i| sun.segs[i].key());
    let new_hover = hover_seg.and_then(|i| (sun.segs[i].node != NO_NODE).then_some(sun.segs[i].node));
    if new_hover != st.sun_hover {
        st.sun_hover = new_hover;
        ctx.request_repaint();
    }
    let segs = sun.segs.clone();
    let colors_hue = (hue, sun.hue);
    let _ = colors_hue;
    let lifts = st.lifts(&ctx, if t >= 0.98 { lift_target } else { None });
    let lift_of = |k: u64| lifts.iter().find(|l| l.0 == k).map_or(0.0, |l| l.1);

    // Paint: old rings swinging away, the new rings, then lifted segments on top.
    let mut glow = Mesh::default();
    let mut body = Mesh::default();
    let trans = st.trans.as_ref();
    if let (Some(tr), Some(Motion::In { k, s0, s1 })) = (trans, motion) {
        for s in &tr.old {
            if let Some(d) = xf_old(s, k, s0, s1, t) {
                push_seg(&mut glow, &mut body, &rad, &d, 0.0);
            }
        }
    }
    let old_colors = trans.map(|tr| &tr.old_colors);
    let mut lifted_draws: Vec<(Draw, f32, usize)> = Vec::new();
    let mut sel_draw = None;
    for (i, s) in segs.iter().enumerate() {
        let Some(d) = xf_new(s, motion, t, rad.rings, old_colors) else {
            continue;
        };
        let lift = lift_of(s.key());
        if lift > 0.001 {
            lifted_draws.push((d, lift, i));
            continue;
        }
        if st.selected.is_some_and(|sel| sel == s.node) {
            sel_draw = Some(d);
        }
        push_seg(&mut glow, &mut body, &rad, &d, 0.0);
    }
    p.add(Shape::mesh(glow));
    p.add(Shape::mesh(body));
    if let Some(d) = sel_draw {
        seg_outline(&p, &rad, &d, 0.0, white(150));
    }
    for (d, lift, _) in &lifted_draws {
        let mut g2 = Mesh::default();
        let mut b2 = Mesh::default();
        push_seg(&mut g2, &mut b2, &rad, d, *lift);
        p.add(Shape::mesh(g2));
        p.add(Shape::mesh(b2));
        seg_outline(&p, &rad, d, *lift, white((170.0 * lift) as u8));
    }

    // The orb: the open folder, as a glass bead lit in its color.
    paint_orb(ui, &p, &rad, st, tree, root_label, hue, tt, orb_hot);

    // Hover label.
    let bounds = r.shrink(4.0);
    if let Some(i) = hover_seg {
        let s = &segs[i];
        let cur_size = tree.node(st.current).map_or(0, |n| n.size).max(1);
        let (title, kind_line) = if s.node == NO_NODE {
            (format!("{} smaller items", count(s.count as u64)), String::new())
        } else {
            let n = tree.node(s.node);
            let title = node_label(tree, s.node, root_label);
            let extra = match n {
                Some(n) if n.kind == NodeKind::Dir && n.denied => " \u{00b7} access denied".to_owned(),
                Some(n) if n.kind == NodeKind::Dir => format!(" \u{00b7} {}", plural(items_of(n), "item", "items")),
                Some(n) if n.kind == NodeKind::File => format!(" \u{00b7} {}", cat_of(&n.name).label()),
                _ => String::new(),
            };
            (title, extra)
        };
        let sub = format!("{} \u{00b7} {}{}", fmt::bytes(s.size), pct(s.size, cur_size), kind_line);
        let anchor = match resp.hover_pos() {
            Some(pp) => pp + vec2(16.0, 18.0),
            None => {
                let mid = (s.a0 + s.a1) * 0.5;
                let (_, r1) = rad.span(s.depth as f32);
                rad.c + dir_at(mid) * (r1 + 10.0)
            }
        };
        bubble(&ctx, anchor, bounds, Some(s.rgb), &title, &sub);
        if s.node != NO_NODE || s.parent != st.current {
            ctx.set_cursor_icon(CursorIcon::PointingHand);
        }
    } else if orb_hot {
        ctx.set_cursor_icon(CursorIcon::PointingHand);
        if let Some(pp) = resp.hover_pos() {
            let parent = tree.node(st.current).map_or(NO_NODE, |n| n.parent);
            bubble(&ctx, pp + vec2(16.0, 18.0), bounds, None, &format!("Back to {}", node_label(tree, parent, root_label)), "Backspace also goes up");
        }
    }

    // Clicks.
    if resp.clicked() || resp.secondary_clicked() {
        let secondary = resp.secondary_clicked();
        match hit {
            Some(Hit::Orb) => st.go_up(&ctx, tree),
            Some(Hit::Seg(i)) => {
                let s = &segs[i];
                if s.node == NO_NODE {
                    if s.parent != st.current {
                        st.go(&ctx, tree, s.parent, None);
                    }
                } else if let Some(n) = tree.node(s.node) {
                    if n.kind == NodeKind::Dir && !secondary {
                        st.go(&ctx, tree, s.node, None);
                    } else if s.parent != st.current {
                        st.go(&ctx, tree, s.parent, Some(s.node));
                    } else {
                        st.selected = Some(s.node);
                        st.tab = Tab::Folders;
                        st.scroll_to = None;
                        st.confirm = None;
                    }
                }
            }
            None => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_orb(ui: &Ui, p: &Painter, rad: &Radii, st: &SpaceUi, tree: &SpaceTree, root_label: &str, hue: Rgb, tt: f32, hot: bool) {
    let ctx = ui.ctx();
    let (h, _) = glass::spring(ctx, Id::new("space-orb-hot"), if hot { 1.0 } else { 0.0 });
    let h = h.clamp(0.0, 1.2);
    let bounce = 1.0 + 0.05 * (1.0 - tt);
    let or = (rad.orb - 3.0) * bounce + 2.0 * h;
    let orb = Rect::from_center_size(rad.c, vec2(or * 2.0, or * 2.0));
    glass::glow(p, orb.expand(2.0), or + 2.0, rgba(hue, (54.0 + 40.0 * h) as u8), 30.0);
    glass::material(
        p,
        orb,
        or,
        &glass::Mat {
            fill: ((34.0 + 18.0 * h) as u8, (12.0 + 8.0 * h) as u8),
            tint: Some((hue, 0.14 + 0.06 * h)),
            edge_tint: Some((hue, 0.38)),
            band: (or * 0.2).clamp(6.0, 20.0),
            band_strength: 1.35 + 0.3 * h,
            rim: 1.2 + 0.3 * h,
            shadow: Some((26, 6, 70)),
            spot: (20.0 + 20.0 * h) as u8,
            spill: Some((rad.c + vec2(0.0, or * 0.7), rgba(hue, 40), or * 1.6)),
        },
    );
    let a = (tt * 1.6).min(1.0);
    let c = rad.c;
    let Some(n) = tree.node(st.current) else {
        return;
    };
    let name = node_label(tree, st.current, root_label);
    let name_font = glass::font_sb((or * 0.15).clamp(10.5, 15.0));
    let g = elide_middle(p, &name, or * 1.7, name_font, TEXT.gamma_multiply(a));
    p.galley(pos2(c.x - g.size().x / 2.0, c.y - or * 0.38 - g.size().y / 2.0), g, TEXT);
    let (num, unit) = fmt::bytes_parts(n.size);
    let vs = (or * 0.30).clamp(17.0, 34.0);
    let vg = p.layout_no_wrap(num, glass::font_sb(vs), TEXT.gamma_multiply(a));
    let ug = p.layout_no_wrap(unit.to_owned(), glass::font_sb(vs * 0.5), text2().gamma_multiply(a));
    let w = vg.size().x + 3.0 + ug.size().x;
    let vx = c.x - w / 2.0;
    let vy = c.y - vg.size().y / 2.0 + 1.0;
    let vh = vg.size().y;
    p.galley(pos2(vx, vy), vg.clone(), TEXT);
    p.galley(pos2(vx + vg.size().x + 3.0, vy + vh - ug.size().y - vs * 0.12), ug, text2());
    let items = items_of(n);
    let sub = if n.denied { "Access denied".to_owned() } else { plural(items, "item", "items") };
    let sg = glass::elided(p, &sub, or * 1.5, glass::font((or * 0.12).clamp(10.5, 12.5)), text2().gamma_multiply(a));
    p.galley(pos2(c.x - sg.size().x / 2.0, c.y + or * 0.36 - sg.size().y / 2.0), sg, text2());
    if st.current != tree.root {
        chevron_up(p, pos2(c.x, c.y - or * 0.68), 4.5, if hot { TEXT } else { text3() });
    }
}

// ------------------------------------------------------------------ list pane

#[derive(Clone, Copy)]
struct FCols {
    name: (f32, f32),
    bar: Option<(f32, f32)>,
    size: (f32, f32),
    items: Option<(f32, f32)>,
}

impl FCols {
    fn new(r: Rect) -> Self {
        let w = r.width();
        let mut right = r.right() - 30.0;
        let mut take = |width: f32, gap: f32| {
            let c = (right - width, right);
            right -= width + gap;
            c
        };
        let items = (w >= 470.0).then(|| take(78.0, 14.0));
        let size = take(68.0, 16.0);
        let bar = (w >= 380.0).then(|| take((w * 0.2).clamp(60.0, 150.0), 16.0));
        FCols {
            name: (r.left() + 14.0, right + 16.0),
            bar,
            size,
            items,
        }
    }
}

enum Act {
    Select(NodeId, usize),
    Drill(NodeId),
    Reveal(NodeId),
    ShowInFolder(NodeId),
    Filter(Category),
    ClearFilter,
    Sort(SortKey),
    Go(NodeId),
}

fn list_pane(ui: &mut Ui, r: Rect, st: &mut SpaceUi, tree: &Arc<SpaceTree>, cx: &mut Cx, root_label: &str) {
    let ctx = ui.ctx().clone();
    widgets::panel(ui.painter(), r);
    let inner = r.shrink2(vec2(14.0, 14.0));
    let seg_w = inner.width().min(390.0);
    let seg = Rect::from_min_size(inner.min, vec2(seg_w, 30.0));
    let labels: [&str; 3] = if seg_w >= 330.0 { ["Folders", "Largest files", "File types"] } else { ["Folders", "Files", "Types"] };
    let mut ti = Tab::ALL.iter().position(|t| *t == st.tab).unwrap_or(0);
    if glass::segmented(ui, Id::new("space-tab"), seg, &labels, &mut ti) {
        st.tab = Tab::ALL[ti];
        st.scroll_to = None;
        st.confirm = None;
    }
    let compact = inner.height() < 400.0;
    let strip_h = if compact { 70.0 } else { 98.0 };
    let strip = Rect::from_min_max(pos2(inner.left(), inner.bottom() - strip_h), inner.max);
    let content = Rect::from_min_max(pos2(r.left(), seg.bottom() + 8.0), pos2(r.right(), strip.top() - 10.0));
    let colors = st.sun.as_ref().map(|s| s.colors.clone()).unwrap_or_default();
    let mut acts = Vec::new();
    let rows = match st.tab {
        Tab::Folders => folders_view(ui, content, st, tree, &colors, root_label, cx.is_admin, &mut acts),
        Tab::Largest => largest_view(ui, content, st, tree, &mut acts),
        Tab::Types => {
            types_view(ui, content, st, tree, &mut acts);
            Vec::new()
        }
    };
    widgets::hline(ui.painter(), r.left() + 14.0, r.right() - 14.0, strip.top() - 5.0);
    action_strip(ui, strip, st, tree, cx, root_label, compact);
    keys(&ctx, st, tree, cx, &rows, &mut acts);
    for a in acts {
        match a {
            Act::Select(id, i) => {
                if st.selected != Some(id) {
                    st.confirm = None;
                }
                st.selected = Some(id);
                st.sel_hint = i;
            }
            Act::Drill(id) => st.go(&ctx, tree, id, None),
            Act::Reveal(id) => actions::reveal(&tree.path(id)),
            Act::ShowInFolder(id) => {
                if let Some(parent) = tree.node(id).map(|n| n.parent).filter(|&p| p != NO_NODE) {
                    st.go(&ctx, tree, parent, Some(id));
                }
            }
            Act::Filter(c) => {
                st.cat_filter = Some(c);
                st.tab = Tab::Largest;
                st.selected = None;
                st.scroll_to = None;
            }
            Act::ClearFilter => st.cat_filter = None,
            Act::Sort(k) => {
                if st.sort == k {
                    st.desc = !st.desc;
                } else {
                    st.sort = k;
                    st.desc = k != SortKey::Name;
                }
            }
            Act::Go(id) => st.go(&ctx, tree, id, None),
        }
    }
}

/// Clickable path segments for the open folder; the middle collapses into "…" when space runs out.
fn crumbs(ui: &mut Ui, r: Rect, st: &SpaceUi, tree: &SpaceTree, root_label: &str, acts: &mut Vec<Act>) {
    let p = ui.painter().clone();
    let chain = tree.ancestry(st.current);
    let font = glass::font_sb(12.5);
    let names: Vec<String> = chain.iter().map(|&id| node_label(tree, id, root_label)).collect();
    let widths: Vec<f32> = names.iter().map(|n| p.layout_no_wrap(n.clone(), font.clone(), TEXT).size().x.min(180.0)).collect();
    let sep = 18.0;
    let mut show: Vec<Option<usize>> = (0..chain.len()).map(Some).collect();
    let width_of = |show: &[Option<usize>]| -> f32 { show.iter().map(|s| s.map_or(14.0, |i| widths[i])).sum::<f32>() + sep * (show.len() as f32 - 1.0).max(0.0) };
    while width_of(&show) > r.width() && show.len() > 2 {
        // Collapse from the second segment onward, keeping the root and the open folder.
        if show[1].is_none() {
            // Keep the root, the "…" and the open folder; past that, the open folder's name is elided.
            if show.len() <= 3 {
                break;
            }
            show.remove(2);
        } else {
            show[1] = None;
        }
    }
    let mut x = r.left();
    let cy = r.center().y;
    let last = show.len().saturating_sub(1);
    for (k, s) in show.iter().enumerate() {
        if k > 0 {
            glass::chevron(&p, pos2(x + sep / 2.0 - 1.0, cy), 3.0, false, text3());
            x += sep;
        }
        match s {
            None => {
                p.text(pos2(x, cy), Align2::LEFT_CENTER, "\u{2026}", font.clone(), text3());
                x += 14.0;
            }
            Some(i) => {
                let is_last = k == last;
                let maxw = if is_last { (r.right() - x).max(40.0) } else { widths[*i] };
                let br = Rect::from_min_max(pos2(x - 4.0, r.top()), pos2(x + maxw + 4.0, r.bottom()));
                let resp = ui.interact(br, Id::new(("space-crumb", chain[*i])), Sense::click());
                let col = if is_last {
                    TEXT
                } else if resp.hovered() {
                    widgets::LINK
                } else {
                    text2()
                };
                let g = glass::elided(&p, &names[*i], maxw, font.clone(), col);
                let gw = g.size().x;
                p.galley(pos2(x, cy - g.size().y / 2.0), g, col);
                if !is_last && resp.hovered() {
                    p.line_segment([pos2(x, cy + 9.0), pos2(x + gw, cy + 9.0)], Stroke::new(1.0, widgets::LINK));
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                }
                if !is_last && resp.clicked() {
                    acts.push(Act::Go(chain[*i]));
                }
                x += gw;
            }
        }
    }
}

fn scroll_area_for(st: &mut SpaceUi, rows: usize, row_h: f32, salt: impl std::hash::Hash) -> ScrollArea {
    let mut area = ScrollArea::vertical().id_salt(salt).auto_shrink([false, false]);
    if let Some(target) = st.scroll_to.take() {
        if target < rows {
            let (offset, view_h) = st.scroll_state;
            let top = target as f32 * row_h;
            if top < offset {
                area = area.vertical_scroll_offset(top);
            } else if view_h > row_h && top + row_h > offset + view_h {
                area = area.vertical_scroll_offset(top + row_h - view_h);
            }
        }
    }
    area
}

#[allow(clippy::too_many_arguments)]
fn folders_view(
    ui: &mut Ui,
    r: Rect,
    st: &mut SpaceUi,
    tree: &SpaceTree,
    colors: &HashMap<NodeId, Rgb>,
    root_label: &str,
    is_admin: bool,
    acts: &mut Vec<Act>,
) -> Vec<NodeId> {
    let cr = Rect::from_min_max(pos2(r.left() + 16.0, r.top()), pos2(r.right() - 16.0, r.top() + 26.0));
    crumbs(ui, cr, st, tree, root_label, acts);
    let cols = FCols::new(r);
    let header = Rect::from_min_max(pos2(r.left(), cr.bottom() + 2.0), pos2(r.right(), cr.bottom() + 26.0));
    let (sort, desc) = (st.sort, st.desc);
    if widgets::header_cell(ui, Id::new("space-h-name"), Rect::from_min_max(pos2(cols.name.0, header.top()), pos2(cols.name.1, header.bottom())), "Name", false, sort == SortKey::Name, desc) {
        acts.push(Act::Sort(SortKey::Name));
    }
    if widgets::header_cell(ui, Id::new("space-h-size"), Rect::from_min_max(pos2(cols.size.0, header.top()), pos2(cols.size.1, header.bottom())), "Size", true, sort == SortKey::Size, desc) {
        acts.push(Act::Sort(SortKey::Size));
    }
    if let Some(ic) = cols.items {
        if widgets::header_cell(ui, Id::new("space-h-items"), Rect::from_min_max(pos2(ic.0, header.top()), pos2(ic.1, header.bottom())), "Items", true, sort == SortKey::Items, desc) {
            acts.push(Act::Sort(SortKey::Items));
        }
    }
    widgets::hline(ui.painter(), r.left() + 12.0, r.right() - 12.0, header.bottom() + 2.0);
    let body = Rect::from_min_max(pos2(r.left(), header.bottom() + 4.0), r.max);

    let rows = st.folder_rows(tree);
    if rows.is_empty() {
        let cur = tree.node(st.current);
        let (t, d) = match cur {
            Some(n) if n.denied => (
                "Glassbox couldn't read this folder",
                if is_admin { "Windows denied access to it." } else { "Windows denied access. Run Glassbox as administrator to include it." },
            ),
            _ => ("This folder is empty", "Nothing here takes up space."),
        };
        widgets::empty_state(ui.painter(), body, t, Some(d));
        return rows;
    }
    let max = rows.iter().filter_map(|&i| tree.node(i)).map(|n| n.size).max().unwrap_or(1).max(1);
    let sel_index = st.selected.and_then(|s| rows.iter().position(|&x| x == s));
    let area = scroll_area_for(st, rows.len(), ROW_H, ("space-folders", st.current));
    let sel_spring = Id::new(("space-sel", st.current));
    if sel_index.is_none() {
        glass::forget_spring(ui.ctx(), sel_spring);
    }
    let sun_hover = st.sun_hover;
    let mut new_list_hover = None;
    let out = ui
        .scope_builder(UiBuilder::new().max_rect(body), |ui| {
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            area.show_rows(ui, ROW_H, rows.len(), |ui, range| {
                let content_top = ui.cursor().top() - range.start as f32 * ROW_H;
                let full_w = ui.available_width();
                let left = ui.max_rect().left();
                if let Some(si) = sel_index {
                    let (y, vel) = glass::spring(ui.ctx(), sel_spring, si as f32);
                    let stretch = (vel.abs() * 0.9).min(10.0);
                    widgets::selection_pill(ui.painter(), left, full_w, content_top + y * ROW_H, ROW_H, stretch);
                }
                for i in range {
                    let id = rows[i];
                    let (rr, resp) = ui.allocate_exact_size(vec2(full_w, ROW_H), Sense::click());
                    let Some(n) = tree.node(id) else {
                        continue;
                    };
                    let is_sel = Some(i) == sel_index;
                    if resp.hovered() {
                        new_list_hover = Some(id);
                    }
                    if !is_sel && (resp.hovered() || sun_hover == Some(id)) {
                        widgets::row_hover(ui.painter(), rr);
                    }
                    let color = match n.kind {
                        NodeKind::File => glyphs::category_color(cat_of(&n.name)),
                        NodeKind::SmallFiles => SMALL_GREY,
                        NodeKind::Dir => colors.get(&id).copied().unwrap_or(AGG_GREY),
                    };
                    paint_folder_row(ui.painter(), rr, n, &cols, color, max, resp.hovered() || is_sel);
                    if resp.clicked() {
                        acts.push(Act::Select(id, i));
                    }
                    if resp.double_clicked() {
                        match n.kind {
                            NodeKind::Dir => acts.push(Act::Drill(id)),
                            NodeKind::File => acts.push(Act::Reveal(id)),
                            NodeKind::SmallFiles => {}
                        }
                    }
                    if resp.hovered() && n.kind == NodeKind::Dir {
                        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                    }
                }
            })
        })
        .inner;
    st.scroll_state = (out.state.offset.y, out.inner_rect.height());
    if new_list_hover != st.list_hover {
        st.list_hover = new_list_hover;
        ui.ctx().request_repaint();
    }
    rows
}

fn paint_folder_row(p: &Painter, r: Rect, n: &Node, cols: &FCols, color: Rgb, max: u64, hot: bool) {
    let cy = r.center().y;
    let x = cols.name.0;
    let gc = pos2(x + 10.0, cy);
    let light = glass::lerp_rgb(color, (255, 255, 255), 0.35);
    match n.kind {
        NodeKind::Dir => glyphs::folder(p, gc, 18.0, rgba(light, 255)),
        NodeKind::File => glyphs::category(p, gc, 18.0, cat_of(&n.name), rgba(light, 255)),
        NodeKind::SmallFiles => small_files_glyph(p, gc, 18.0, text2()),
    }
    let tx = x + 28.0;
    let mut name_end = cols.name.1 - 4.0;
    if n.denied {
        let cw = 92.0;
        if name_end - tx > cw + 60.0 {
            name_end -= cw;
        }
    }
    let label = if n.kind == NodeKind::SmallFiles { format!("{} small files", count(n.files as u64)) } else { n.name.to_string() };
    let col = if n.kind == NodeKind::SmallFiles { text2() } else { TEXT };
    let g = glass::elided(p, &label, (name_end - tx).max(20.0), glass::font(13.5), col);
    let gw = g.size().x;
    p.galley(pos2(tx, cy - g.size().y / 2.0), g, col);
    if n.denied && cols.name.1 - (tx + gw) > 90.0 {
        widgets::chip(p, pos2(tx + gw + 8.0, cy), "No access", glass::ORANGE, false);
    }
    if let Some((b0, b1)) = cols.bar {
        let track = Rect::from_min_max(pos2(b0, cy - 3.0), pos2(b1, cy + 3.0));
        glow_bar(p, track, n.size as f32 / max as f32, color, if hot { 1.3 } else { 0.9 });
    }
    p.text(pos2(cols.size.1, cy), Align2::RIGHT_CENTER, fmt::bytes(n.size), glass::font(12.5), TEXT);
    if let Some((_, i1)) = cols.items {
        let (t, c) = match n.kind {
            NodeKind::Dir if n.denied => ("\u{2014}".to_owned(), text3()),
            NodeKind::Dir => (plural(items_of(n), "item", "items"), text2()),
            NodeKind::File => (fmt::ago(n.modified), text3()),
            NodeKind::SmallFiles => (plural(n.files as u64, "file", "files"), text3()),
        };
        p.text(pos2(i1, cy), Align2::RIGHT_CENTER, t, glass::font(12.0), c);
    }
    if n.kind == NodeKind::Dir && hot {
        glass::chevron(p, pos2(r.right() - 16.0, cy), 3.4, false, text2());
    }
}

fn largest_view(ui: &mut Ui, r: Rect, st: &mut SpaceUi, tree: &SpaceTree, acts: &mut Vec<Act>) -> Vec<NodeId> {
    let p = ui.painter().clone();
    let head = Rect::from_min_max(pos2(r.left() + 16.0, r.top()), pos2(r.right() - 16.0, r.top() + 28.0));
    let rows = st.largest_rows(tree);
    match st.cat_filter {
        Some(c) => {
            let cr = widgets::chip(&p, pos2(head.left(), head.center().y), &format!("{}   \u{2715}", c.label()), glyphs::category_color(c), true);
            let resp = ui.interact(cr, Id::new("space-filter-chip"), Sense::click());
            if resp.hovered() {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            }
            if resp.clicked() {
                acts.push(Act::ClearFilter);
            }
        }
        None => {
            glass::caps(&p, pos2(head.left(), head.center().y - 7.0), "Largest files", text2());
        }
    }
    let label = if rows.len() == 1 { "1 file".to_owned() } else { format!("{} files", count(rows.len() as u64)) };
    p.text(pos2(head.right(), head.center().y), Align2::RIGHT_CENTER, label, glass::font(12.0), text3());
    widgets::hline(&p, r.left() + 12.0, r.right() - 12.0, head.bottom() + 2.0);
    let body = Rect::from_min_max(pos2(r.left(), head.bottom() + 4.0), r.max);
    if rows.is_empty() {
        let msg = if st.cat_filter.is_some() { "No large files of this type" } else { "No files found" };
        widgets::empty_state(&p, body, msg, None);
        return rows;
    }
    let sel_index = st.selected.and_then(|s| rows.iter().position(|&x| x == s));
    let area = scroll_area_for(st, rows.len(), FILE_ROW_H, ("space-largest", st.cat_filter.map(|c| c as u8)));
    let sel_spring = Id::new("space-sel-largest");
    if sel_index.is_none() {
        glass::forget_spring(ui.ctx(), sel_spring);
    }
    let out = ui
        .scope_builder(UiBuilder::new().max_rect(body), |ui| {
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            area.show_rows(ui, FILE_ROW_H, rows.len(), |ui, range| {
                let content_top = ui.cursor().top() - range.start as f32 * FILE_ROW_H;
                let full_w = ui.available_width();
                let left = ui.max_rect().left();
                if let Some(si) = sel_index {
                    let (y, vel) = glass::spring(ui.ctx(), sel_spring, si as f32);
                    let stretch = (vel.abs() * 0.9).min(10.0);
                    widgets::selection_pill(ui.painter(), left, full_w, content_top + y * FILE_ROW_H, FILE_ROW_H, stretch);
                }
                for i in range {
                    let id = rows[i];
                    let (rr, resp) = ui.allocate_exact_size(vec2(full_w, FILE_ROW_H), Sense::click());
                    let Some(n) = tree.node(id) else {
                        continue;
                    };
                    let is_sel = Some(i) == sel_index;
                    if !is_sel && resp.hovered() {
                        widgets::row_hover(ui.painter(), rr);
                    }
                    let pp = ui.painter();
                    let cy = rr.center().y;
                    let cat = cat_of(&n.name);
                    let color = glyphs::category_color(cat);
                    glyphs::category(pp, pos2(rr.left() + 24.0, cy), 20.0, cat, rgba(glass::lerp_rgb(color, (255, 255, 255), 0.3), 255));
                    let tx = rr.left() + 44.0;
                    let right_w = 92.0;
                    let tw = (rr.right() - 16.0 - right_w - tx).max(40.0);
                    let g = glass::elided(pp, &n.name, tw, glass::font(13.5), TEXT);
                    pp.galley(pos2(tx, cy - 9.0 - g.size().y / 2.0), g, TEXT);
                    let parent = tree.path(n.parent);
                    let g = elide_middle(pp, &parent, tw, glass::font(11.5), text3());
                    pp.galley(pos2(tx, cy + 9.0 - g.size().y / 2.0), g, text3());
                    pp.text(pos2(rr.right() - 16.0, cy - 9.0), Align2::RIGHT_CENTER, fmt::bytes(n.size), glass::font_sb(12.5), TEXT);
                    pp.text(pos2(rr.right() - 16.0, cy + 9.0), Align2::RIGHT_CENTER, fmt::ago(n.modified), glass::font(11.5), text3());
                    if resp.clicked() {
                        acts.push(Act::Select(id, i));
                    }
                    if resp.double_clicked() {
                        acts.push(Act::ShowInFolder(id));
                    }
                }
            })
        })
        .inner;
    st.scroll_state = (out.state.offset.y, out.inner_rect.height());
    rows
}

fn types_view(ui: &mut Ui, r: Rect, st: &mut SpaceUi, tree: &SpaceTree, acts: &mut Vec<Act>) {
    let p = ui.painter().clone();
    let head = Rect::from_min_max(pos2(r.left() + 16.0, r.top()), pos2(r.right() - 16.0, r.top() + 28.0));
    let cats: Vec<(Category, u64, u64)> = tree.categories.iter().copied().filter(|c| c.1 > 0).collect();
    let total: u64 = cats.iter().map(|c| c.1).sum::<u64>().max(1);
    glass::caps(&p, pos2(head.left(), head.center().y - 7.0), "By file type", text2());
    p.text(pos2(head.right(), head.center().y), Align2::RIGHT_CENTER, "Click a type to see its largest files", glass::font(12.0), text3());
    widgets::hline(&p, r.left() + 12.0, r.right() - 12.0, head.bottom() + 2.0);
    let body = Rect::from_min_max(pos2(r.left(), head.bottom() + 4.0), r.max);
    if cats.is_empty() {
        widgets::empty_state(&p, body, "No files found", None);
        return;
    }
    let max = cats.first().map_or(1, |c| c.1).max(1);
    let _ = st;
    ui.scope_builder(UiBuilder::new().max_rect(body), |ui| {
        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
        ScrollArea::vertical().id_salt("space-types").auto_shrink([false, false]).show_rows(ui, TYPE_ROW_H, cats.len(), |ui, range| {
            let full_w = ui.available_width();
            for i in range {
                let (cat, bytes, files) = cats[i];
                let (rr, resp) = ui.allocate_exact_size(vec2(full_w, TYPE_ROW_H), Sense::click());
                if resp.hovered() {
                    widgets::row_hover(ui.painter(), rr);
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                }
                let pp = ui.painter();
                let cy = rr.center().y;
                let color = glyphs::category_color(cat);
                let badge = Rect::from_center_size(pos2(rr.left() + 32.0, cy), vec2(32.0, 32.0));
                glass::glow(pp, badge, 16.0, rgba(color, if resp.hovered() { 90 } else { 50 }), 12.0);
                glass::capsule(pp, badge, if resp.hovered() { 0.6 } else { 0.0 }, Some((color, 0.36)));
                glyphs::category(pp, badge.center(), 18.0, cat, TEXT);
                let tx = badge.right() + 12.0;
                let right_w = 86.0;
                let label_w = ((rr.width() - 64.0 - right_w) * 0.36).clamp(90.0, 180.0);
                pp.text(pos2(tx, cy - 8.0), Align2::LEFT_CENTER, cat.label(), glass::font_sb(13.5), TEXT);
                pp.text(pos2(tx, cy + 10.0), Align2::LEFT_CENTER, plural(files, "file", "files"), glass::font(11.5), text3());
                let bx0 = tx + label_w;
                let bx1 = rr.right() - 16.0 - right_w;
                if bx1 - bx0 > 30.0 {
                    let track = Rect::from_min_max(pos2(bx0, cy - 4.0), pos2(bx1, cy + 4.0));
                    glow_bar(pp, track, bytes as f32 / max as f32, color, if resp.hovered() { 1.4 } else { 1.0 });
                }
                pp.text(pos2(rr.right() - 16.0, cy - 8.0), Align2::RIGHT_CENTER, fmt::bytes(bytes), glass::font_sb(13.0), TEXT);
                pp.text(pos2(rr.right() - 16.0, cy + 10.0), Align2::RIGHT_CENTER, pct(bytes, total), glass::font(11.5), text2());
                if resp.clicked() {
                    acts.push(Act::Filter(cat));
                }
            }
        });
    });
}

// ------------------------------------------------------------------ actions

/// Why an item can't go to the Recycle Bin, if it can't.
fn recycle_block(tree: &SpaceTree, id: NodeId, path: &str) -> Option<&'static str> {
    let n = tree.node(id)?;
    if id == tree.root {
        return Some(if path.trim_end_matches('\\').len() <= 2 { "Drive roots can't be recycled" } else { "This is the folder you analyzed" });
    }
    if n.kind == NodeKind::SmallFiles {
        return Some("These are many small files \u{2014} open the folder to review them");
    }
    if n.removed {
        return Some("Already moved to the Recycle Bin");
    }
    if actions::is_protected(path) {
        return Some("Windows or your profile needs this \u{2014} Glassbox won't remove it");
    }
    None
}

fn action_strip(ui: &mut Ui, r: Rect, st: &mut SpaceUi, tree: &SpaceTree, cx: &mut Cx, root_label: &str, compact: bool) {
    let ctx = ui.ctx().clone();
    let p = ui.painter().clone();
    let target = st.selected.filter(|&s| alive(tree, s)).unwrap_or(st.current);
    let Some(n) = tree.node(target) else {
        return;
    };
    let path = if n.kind == NodeKind::SmallFiles { tree.path(n.parent) } else { tree.path(target) };
    let is_sel = st.selected.is_some();
    let cur_total = tree.node(tree.root).map_or(0, |x| x.size).max(1);

    // Identity: glyph, name, facts, path.
    let x = r.left() + 2.0;
    let gc = pos2(x + 13.0, r.top() + 15.0);
    let color = match n.kind {
        NodeKind::File => glyphs::category_color(cat_of(&n.name)),
        NodeKind::SmallFiles => SMALL_GREY,
        NodeKind::Dir => st.sun.as_ref().and_then(|s| s.colors.get(&target).copied()).unwrap_or(glass::BLUE),
    };
    let light = rgba(glass::lerp_rgb(color, (255, 255, 255), 0.3), 255);
    match n.kind {
        NodeKind::Dir => glyphs::folder(&p, gc, 24.0, light),
        NodeKind::File => glyphs::category(&p, gc, 24.0, cat_of(&n.name), light),
        NodeKind::SmallFiles => small_files_glyph(&p, gc, 24.0, text2()),
    }
    let tx = x + 36.0;
    let share = pct(n.size, cur_total);
    let share_txt = format!("{share} of {root_label}");
    let sw = p.layout_no_wrap(share_txt.clone(), glass::font(11.5), text3()).size().x;
    let show_share = r.right() - tx > sw + 160.0;
    let title_w = if show_share { r.right() - tx - sw - 12.0 } else { r.right() - tx };
    let title = node_label(tree, target, root_label);
    let g = glass::elided(&p, &title, title_w.max(40.0), glass::font_sb(14.5), TEXT);
    p.galley(pos2(tx, r.top() + 1.0), g, TEXT);
    if show_share {
        p.text(pos2(r.right(), r.top() + 10.0), Align2::RIGHT_CENTER, share_txt, glass::font(11.5), text3());
    }
    let facts = match n.kind {
        NodeKind::Dir if n.denied => format!("Folder \u{00b7} {} \u{00b7} access denied", fmt::bytes(n.size)),
        NodeKind::Dir => format!("Folder \u{00b7} {} \u{00b7} {}", fmt::bytes(n.size), plural(items_of(n), "item", "items")),
        NodeKind::File => {
            let ext = ext_of(&n.name).to_uppercase();
            let kind = if ext.is_empty() { "File".to_owned() } else { format!("{ext} file") };
            format!("{kind} \u{00b7} {} \u{00b7} modified {}", fmt::bytes(n.size), fmt::ago(n.modified))
        }
        NodeKind::SmallFiles => format!("{} small files \u{00b7} {}", count(n.files as u64), fmt::bytes(n.size)),
    };
    let g = glass::elided(&p, &facts, (r.right() - tx).max(40.0), glass::font(12.0), text2());
    p.galley(pos2(tx, r.top() + 21.0), g, text2());
    if !compact {
        let pr = Rect::from_min_max(pos2(tx - 4.0, r.top() + 37.0), pos2(r.right(), r.top() + 55.0));
        let resp = ui.interact(pr, Id::new("space-path"), Sense::click());
        let g = elide_middle(&p, &path, pr.width() - 8.0, glass::font(11.5), text3());
        if resp.hovered() {
            p.rect_filled(Rect::from_min_size(pr.min, vec2(g.size().x + 8.0, pr.height())), 6.0, white(12));
            ctx.set_cursor_icon(CursorIcon::Copy);
        }
        p.galley(pos2(tx, pr.center().y - g.size().y / 2.0), g, if resp.hovered() { text2() } else { text3() });
        if resp.clicked() {
            ctx.copy_text(path.clone());
            cx.toast("Path copied", false);
        }
    }

    // Buttons: Reveal · Open · Copy path · Move to Recycle Bin.
    let bh = 30.0;
    let row = Rect::from_min_max(pos2(r.left(), r.bottom() - bh), r.max);
    let block = st.block_for(tree, target, &path);
    let confirming = st.armed(target).is_some();
    let open_block = match n.kind {
        NodeKind::File if is_executable(&n.name) => Some("Glassbox doesn't launch programs \u{2014} use Reveal"),
        NodeKind::File if cat_of(&n.name) == Category::DiskImage => Some("Opening would mount this disk image \u{2014} use Reveal"),
        NodeKind::SmallFiles => None,
        _ => None,
    };
    let sets: [[&str; 4]; 3] = [
        ["Reveal in Explorer", "Open", "Copy path", if confirming { "Click again to recycle" } else { "Move to Recycle Bin" }],
        ["Reveal", "Open", "Copy path", if confirming { "Click again" } else { "Recycle" }],
        ["Reveal", "Open", "Copy", if confirming { "Confirm" } else { "Recycle" }],
    ];
    let gap = 8.0;
    let measure = |l: &str| p.layout_no_wrap(l.to_owned(), glass::font_sb(13.0), TEXT).size().x + 30.0;
    let mut chosen = sets[2];
    for set in sets {
        let w: f32 = set.iter().map(|l| measure(l)).sum::<f32>() + gap * 3.0;
        if w <= row.width() {
            chosen = set;
            break;
        }
    }
    let natural: Vec<f32> = chosen.iter().map(|l| measure(l)).collect();
    let extra = ((row.width() - natural.iter().sum::<f32>() - gap * 3.0) / 4.0).max(0.0);
    let squeeze = (row.width() - gap * 3.0) / natural.iter().sum::<f32>();
    let widths: Vec<f32> = natural.iter().map(|w| if squeeze < 1.0 { w * squeeze } else { w + extra }).collect();
    let mut bx = row.left();
    let mut rects = [Rect::NOTHING; 4];
    for (i, w) in widths.iter().enumerate() {
        rects[i] = Rect::from_min_size(pos2(bx, row.top()), vec2(*w, bh));
        bx += w + gap;
    }
    if glass::pill_button(ui, Id::new("space-reveal"), rects[0], chosen[0], Tone::Glass, false).clicked() {
        actions::reveal(&path);
    }
    match open_block {
        Some(why) => {
            if pill_disabled(ui, Id::new("space-open-off"), rects[1], chosen[1]).hovered() {
                bubble(&ctx, pos2(rects[1].left(), rects[1].top() - 44.0), ctx.content_rect(), None, why, "");
            }
        }
        None => {
            if glass::pill_button(ui, Id::new("space-open"), rects[1], chosen[1], Tone::Glass, false).clicked() {
                match n.kind {
                    NodeKind::File => native::open_file(path.clone()),
                    _ => actions::open(&path),
                }
            }
        }
    }
    if glass::pill_button(ui, Id::new("space-copy"), rects[2], chosen[2], Tone::Glass, false).clicked() {
        ctx.copy_text(path.clone());
        cx.toast("Path copied", false);
    }
    match block {
        Some(why) => {
            if pill_disabled(ui, Id::new("space-recycle-off"), rects[3], chosen[3]).hovered() {
                let at = pos2(rects[3].left(), rects[3].top() - 44.0);
                bubble(&ctx, at, ctx.content_rect(), Some(glass::ORANGE), why, "");
            }
        }
        None => {
            let resp = glass::pill_button(ui, Id::new("space-recycle"), rects[3], chosen[3], Tone::Danger, confirming);
            if resp.hovered() && !confirming {
                let sub = if is_sel { format!("{} \u{00b7} you can restore it from the Recycle Bin", fmt::bytes(n.size)) } else { "The open folder and everything in it".to_owned() };
                bubble(&ctx, pos2(rects[3].left(), rects[3].top() - 56.0), ctx.content_rect(), Some(glass::RED), "Move to the Recycle Bin", &sub);
            }
            if deliberate(&resp) && st.confirm_press(target) == Step::Go {
                recycle(st, cx, tree, target);
            }
        }
    }
}

/// What a deliberate click or Delete on the two-step recycle confirm does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// Not armed (or the arm expired): arm it.
    Arm,
    /// Armed less than [`confirm_min`] ago: ignore it, and don't re-arm.
    Wait,
    /// Armed long enough ago: recycle.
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

/// `key` went down this frame — a real press, not the OS auto-repeat of a held key.
fn fresh_press(i: &egui::InputState, key: Key) -> bool {
    i.events.iter().any(|e| matches!(e, Event::Key { key: k, pressed: true, repeat: false, .. } if *k == key))
}

impl SpaceUi {
    /// How long ago `id` was armed for recycling, while its arm is live.
    fn armed(&self, id: NodeId) -> Option<Duration> {
        self.confirm.filter(|(c, t)| *c == id && t.elapsed().as_secs_f32() < CONFIRM_SECS).map(|(_, t)| t.elapsed())
    }

    /// A deliberate click / fresh Delete on the recycle confirm for `id`: arms it, is ignored while the arm
    /// is younger than [`confirm_min`], or says Go (the caller recycles, which disarms).
    fn confirm_press(&mut self, id: NodeId) -> Step {
        let step = confirm_step(self.armed(id));
        if step == Step::Arm {
            self.confirm = Some((id, Instant::now()));
        }
        step
    }

    /// `recycle_block` for the action strip, cached per (tree, node) — see `block`.
    fn block_for(&mut self, tree: &SpaceTree, id: NodeId, path: &str) -> Option<&'static str> {
        let at = tree as *const SpaceTree as usize;
        match self.block {
            Some((t, n, why)) if t == at && n == id => why,
            _ => {
                let why = recycle_block(tree, id, path);
                self.block = Some((at, id, why));
                why
            }
        }
    }
}

fn recycle(st: &mut SpaceUi, cx: &mut Cx, tree: &SpaceTree, id: NodeId) {
    st.confirm = None;
    let path = tree.path(id);
    // Fresh, not the strip's cached answer: this is the one check that guards the actual move.
    if recycle_block(tree, id, &path).is_some() {
        return;
    }
    cx.hub.recycle_node(tree, id);
    // Keep the place: the next row takes over once the item is gone (see `keys`/`sync_tree`).
    if st.selected == Some(id) {
        st.pending_reselect(id, tree);
    }
}

impl SpaceUi {
    /// Remember where the recycled row was so the selection moves to its neighbour.
    fn pending_reselect(&mut self, id: NodeId, tree: &SpaceTree) {
        let rows = match self.tab {
            Tab::Folders => self.folder_rows(tree),
            Tab::Largest => self.largest_rows(tree),
            Tab::Types => Vec::new(),
        };
        if let Some(i) = rows.iter().position(|&r| r == id) {
            let next = rows.get(i + 1).or_else(|| i.checked_sub(1).and_then(|j| rows.get(j))).copied();
            self.reselect = next.map(|n| (id, n));
        }
    }
}

// ------------------------------------------------------------------ keyboard

fn keys(ctx: &Context, st: &mut SpaceUi, tree: &SpaceTree, cx: &mut Cx, rows: &[NodeId], acts: &mut Vec<Act>) {
    // Move the selection once a recycled item has disappeared — unless the user picked something else
    // meanwhile. The neighbour starts unarmed: a confirm never carries over to a row the user didn't arm.
    if let Some((gone, next)) = st.reselect {
        if !alive(tree, gone) {
            st.reselect = None;
            if st.selected.is_none_or(|s| s == gone) && alive(tree, next) {
                st.selected = Some(next);
                st.confirm = None;
                st.scroll_to = rows.iter().position(|&r| r == next);
            }
        }
    }
    if ctx.wants_keyboard_input() || st.overflow_open {
        return;
    }
    let (up, down, home, end, enter, back, esc, del, copy, mouse_back) = ctx.input(|i| {
        (
            i.key_pressed(Key::ArrowUp),
            i.key_pressed(Key::ArrowDown),
            i.key_pressed(Key::Home),
            i.key_pressed(Key::End),
            i.key_pressed(Key::Enter),
            i.key_pressed(Key::Backspace),
            i.key_pressed(Key::Escape),
            // Holding Delete must not confirm through auto-repeat (nor arm and recycle the next row).
            fresh_press(i, Key::Delete),
            i.modifiers.command && i.key_pressed(Key::C),
            i.pointer.button_pressed(PointerButton::Extra1),
        )
    });
    if back || mouse_back {
        st.go_up(ctx, tree);
        return;
    }
    if esc {
        if st.confirm.is_some() {
            st.confirm = None;
        } else if st.selected.is_some() {
            st.selected = None;
        } else if st.cat_filter.is_some() && st.tab == Tab::Largest {
            acts.push(Act::ClearFilter);
        }
    }
    let n = rows.len();
    if n > 0 && (up || down || home || end) {
        let cur = st.selected.and_then(|s| rows.iter().position(|&r| r == s));
        let next = if home {
            0
        } else if end {
            n - 1
        } else {
            match (cur, up) {
                (None, _) => 0,
                (Some(c), true) => c.saturating_sub(1),
                (Some(c), false) => (c + 1).min(n - 1),
            }
        };
        if st.selected != Some(rows[next]) {
            st.confirm = None;
        }
        st.selected = Some(rows[next]);
        st.sel_hint = next;
        st.scroll_to = Some(next);
    }
    if enter {
        if let Some(s) = st.selected {
            match (st.tab, tree.node(s).map(|n| n.kind)) {
                (Tab::Folders, Some(NodeKind::Dir)) => acts.push(Act::Drill(s)),
                (Tab::Folders, Some(NodeKind::File)) => acts.push(Act::Reveal(s)),
                (Tab::Largest, Some(_)) => acts.push(Act::ShowInFolder(s)),
                _ => {}
            }
        }
    }
    if copy {
        if let Some(s) = st.selected {
            ctx.copy_text(tree.path(s));
            cx.toast("Path copied", false);
        }
    }
    if del {
        if let Some(s) = st.selected {
            let path = tree.path(s);
            match st.block_for(tree, s, &path) {
                Some(why) => cx.toast(why, true),
                None => match st.confirm_press(s) {
                    Step::Go => recycle(st, cx, tree, s),
                    Step::Wait => {}
                    Step::Arm => cx.toast("Press Delete again to move it to the Recycle Bin", false),
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::overview::headless::{Headless, BTN};
    use super::*;
    use crate::storage::{StorHub, StorView};

    fn node(name: &str, size: u64, parent: NodeId, children: Vec<NodeId>) -> Node {
        Node { name: name.into(), kind: NodeKind::Dir, size, files: 1, dirs: 0, parent, children, modified: 0, denied: false, removed: false }
    }

    /// A scan of a folder that doesn't exist, so nothing here can ever reach real files: three subfolders.
    fn tree() -> SpaceTree {
        let root = crate::storage::actions::test_folder().join("glassbox-test-no-such-folder").to_string_lossy().into_owned();
        assert!(!std::path::Path::new(&root).exists());
        SpaceTree {
            root_path: root,
            nodes: vec![node("root", 600, NO_NODE, vec![1, 2, 3]), node("alpha", 300, 0, vec![]), node("beta", 200, 0, vec![]), node("gamma", 100, 0, vec![])],
            root: 0,
            categories: Vec::new(),
            largest: Vec::new(),
            denied_dirs: 0,
            skipped_links: 0,
            elapsed: Duration::from_secs(1),
            scanned_at: 1,
        }
    }

    /// A hub with no analysis of its own: `recycle_node` drops anything that isn't its current tree.
    struct Rig {
        hub: StorHub,
        view: StorView,
        toasts: Vec<(String, bool)>,
    }

    impl Rig {
        fn new(h: &Headless) -> Self {
            Rig { hub: StorHub::new(&h.ctx), view: StorView::default(), toasts: Vec::new() }
        }

        fn keys(&mut self, ui: &Ui, st: &mut SpaceUi, tree: &SpaceTree, rows: &[NodeId]) {
            let mut cx = Cx { hub: &self.hub, view: &self.view, toasts: &mut self.toasts, is_admin: false, hwnd: None, goto: None };
            keys(ui.ctx(), st, tree, &mut cx, rows, &mut Vec::new());
        }
    }

    fn age(st: &mut SpaceUi, ago: Duration) {
        if let Some((_, t)) = &mut st.confirm {
            *t = Instant::now().checked_sub(ago).expect("uptime");
        }
    }

    #[test]
    fn confirm_waits_after_arming() {
        let ms = Duration::from_millis;
        assert_eq!(confirm_step(None), Step::Arm);
        assert_eq!(confirm_step(Some(ms(0))), Step::Wait);
        assert_eq!(confirm_step(Some(confirm_min() - ms(1))), Step::Wait);
        assert_eq!(confirm_step(Some(confirm_min())), Step::Go);
    }

    /// Holding Delete: the first press arms; auto-repeat neither confirms nor re-arms; a separate press too
    /// soon is ignored; a separate press later recycles; and the neighbour that takes over starts unarmed
    /// while the key is still held.
    #[test]
    fn holding_delete_never_recycles() {
        let mut h = Headless::new();
        let mut rig = Rig::new(&h);
        let tree = tree();
        assert_eq!(recycle_block(&tree, 1, &tree.path(1)), None, "the test folder must be recyclable");
        let mut st = SpaceUi::default();
        st.sync_tree(&h.ctx, &tree);
        st.selected = Some(1);
        let rows = [1, 2, 3];

        h.key(0.1, Key::Delete, true, &mut |ui: &mut Ui| rig.keys(ui, &mut st, &tree, &rows));
        assert_eq!(st.confirm.map(|c| c.0), Some(1), "the first press arms");
        assert_eq!(rig.toasts.len(), 1);

        // Held for 2 s: auto-repeat every 33 ms, with the arm looking old enough to confirm.
        for _ in 0..60 {
            age(&mut st, Duration::from_millis(900));
            h.key(0.033, Key::Delete, true, &mut |ui: &mut Ui| rig.keys(ui, &mut st, &tree, &rows));
        }
        assert_eq!(st.confirm.map(|c| c.0), Some(1), "auto-repeat doesn't confirm");
        assert!(st.reselect.is_none(), "nothing was recycled");
        assert_eq!(rig.toasts.len(), 1, "nor re-armed");

        // A separate press 200 ms after arming: ignored, not re-armed.
        h.key(0.1, Key::Delete, false, &mut |ui: &mut Ui| rig.keys(ui, &mut st, &tree, &rows));
        age(&mut st, Duration::from_millis(200));
        let armed = st.confirm;
        h.key(0.2, Key::Delete, true, &mut |ui: &mut Ui| rig.keys(ui, &mut st, &tree, &rows));
        assert_eq!(st.confirm, armed);
        assert!(st.reselect.is_none());
        assert_eq!(rig.toasts.len(), 1);

        // A separate press 600 ms after arming recycles (the hub here ignores it: not its tree).
        h.key(0.1, Key::Delete, false, &mut |ui: &mut Ui| rig.keys(ui, &mut st, &tree, &rows));
        age(&mut st, Duration::from_millis(600));
        h.key(0.2, Key::Delete, true, &mut |ui: &mut Ui| rig.keys(ui, &mut st, &tree, &rows));
        assert!(st.confirm.is_none());
        assert_eq!(st.reselect, Some((1, 2)), "recycled; beta takes over once alpha is gone");

        // Still holding Delete when the move lands: beta is selected, unarmed, and stays unarmed.
        let mut after = tree.clone();
        analyzer::remove(&mut after, 1);
        st.sync_tree(&h.ctx, &after);
        for _ in 0..60 {
            h.key(0.033, Key::Delete, true, &mut |ui: &mut Ui| rig.keys(ui, &mut st, &after, &[2, 3]));
        }
        assert_eq!(st.selected, Some(2));
        assert!(st.confirm.is_none(), "the confirm doesn't carry to the next row");
        assert_eq!(rig.toasts.len(), 1);
    }

    /// The recycle button by mouse: a double-click arms but never confirms; a click within 450 ms of arming
    /// is ignored without re-arming; a later single click recycles.
    #[test]
    fn recycle_button_needs_two_separate_clicks() {
        let mut h = Headless::new();
        let mut st = SpaceUi::default();
        let mut gone = 0;
        let press = |ui: &mut Ui, st: &mut SpaceUi, gone: &mut u32| {
            let resp = ui.interact(BTN, Id::new("space-recycle"), Sense::click());
            if deliberate(&resp) && st.confirm_press(1) == Step::Go {
                st.confirm = None;
                *gone += 1;
            }
            false
        };
        let at = BTN.center();
        h.frame(0.0, vec![], &mut |ui: &mut Ui| press(ui, &mut st, &mut gone));
        h.click(1.0, at, &mut |ui: &mut Ui| press(ui, &mut st, &mut gone));
        assert!(st.confirm.is_some(), "the first click arms");
        // Even with the arm old enough, the second click of a double-click is not a confirmation.
        age(&mut st, Duration::from_millis(900));
        let t1 = st.confirm.map(|c| c.1);
        h.click(0.1, at, &mut |ui: &mut Ui| press(ui, &mut st, &mut gone));
        assert_eq!(gone, 0, "the double-click's second click never confirms");
        assert_eq!(st.confirm.map(|c| c.1), t1);
        age(&mut st, Duration::from_millis(200));
        let t2 = st.confirm.map(|c| c.1);
        h.click(1.0, at, &mut |ui: &mut Ui| press(ui, &mut st, &mut gone));
        assert_eq!(gone, 0);
        assert_eq!(st.confirm.map(|c| c.1), t2, "an early click doesn't re-arm");
        age(&mut st, Duration::from_millis(600));
        h.click(1.0, at, &mut |ui: &mut Ui| press(ui, &mut st, &mut gone));
        assert_eq!(gone, 1);
    }

    /// The action strip's block reason is computed once per (tree, node), not every frame.
    #[test]
    fn recycle_block_is_cached_per_tree_and_node() {
        let tree = tree();
        let mut st = SpaceUi::default();
        let p1 = tree.path(1);
        assert_eq!(st.block_for(&tree, 1, &p1), recycle_block(&tree, 1, &p1));
        // A planted answer for the same (tree, node) comes back: nothing was asked again.
        st.block = Some((&tree as *const SpaceTree as usize, 1, Some("cached")));
        assert_eq!(st.block_for(&tree, 1, &p1), Some("cached"));
        assert_eq!(st.block_for(&tree, 1, &p1), Some("cached"));
        // Another node: recomputed.
        assert_eq!(st.block_for(&tree, 0, &tree.path(0)), Some("This is the folder you analyzed"));
        // The tree swapped in after a recycle: recomputed (and sees the removal).
        st.block = Some((&tree as *const SpaceTree as usize, 1, None));
        let mut after = tree.clone();
        analyzer::remove(&mut after, 1);
        assert_eq!(st.block_for(&after, 1, &p1), Some("Already moved to the Recycle Bin"));
    }

    /// Esc that closes the "+N" drive menu is not also seen by the page (which would clear the selection).
    #[test]
    fn esc_closing_the_drive_menu_keeps_the_selection() {
        let mut h = Headless::new();
        let mut rig = Rig::new(&h);
        let tree = tree();
        let mut st = SpaceUi::default();
        st.sync_tree(&h.ctx, &tree);
        st.selected = Some(1);
        st.overflow_open = true;
        st.overflow_btn = Rect::from_min_size(pos2(300.0, 10.0), vec2(46.0, 30.0));
        let rest = vec![Volume { root: "Y:\\".into(), letter: Some('Y'), total: 100, free: 50, ..Default::default() }];
        let mut frame = |ui: &mut Ui, st: &mut SpaceUi| {
            if st.overflow_open {
                overflow_menu(ui.ctx(), st, &rest, None);
            }
            rig.keys(ui, st, &tree, &[1, 2, 3]);
        };
        h.frame(0.1, vec![], &mut |ui: &mut Ui| frame(ui, &mut st));
        h.key(0.1, Key::Escape, true, &mut |ui: &mut Ui| frame(ui, &mut st));
        assert!(!st.overflow_open, "Esc closes the menu");
        assert_eq!(st.selected, Some(1), "and only the menu");
        h.key(0.1, Key::Escape, false, &mut |ui: &mut Ui| frame(ui, &mut st));
        h.key(0.1, Key::Escape, true, &mut |ui: &mut Ui| frame(ui, &mut st));
        assert_eq!(st.selected, None, "with the menu closed, Esc clears the selection as before");
    }
}
