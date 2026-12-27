use std::cmp::Ordering as CmpOrdering;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{
    pos2, vec2, Align2, Color32, Context, CursorIcon, Event, FontData, FontDefinitions, FontFamily, FontId, Id, Key,
    Margin, Mesh, Modifiers, Painter, PointerButton, Rect, ResizeDirection, RichText, ScrollArea, Sense, Shape,
    Stroke, TextEdit, TextStyle, TextureHandle, TextureOptions, Ui, UiBuilder, ViewportCommand, Visuals,
};

use crate::collector::{self, Control, Msg, ProcInfo, Snapshot};
use crate::fmt;
use crate::glass::{self, rgba, text2, text3, white, Tone, WinAction, TEXT};
use crate::gpu::{GPage, GpuHub, GpuView};
use crate::gpuui::{self, GpuUi};
use crate::mcp::{self, McpHub, UiCmd, WindowCmd};
use crate::mcpui::{self, McpUi};
use crate::net::{NetHub, Page};
use crate::netui::{self, NetUi};
use crate::storage::{SPage, StorHub};
use crate::storui::{self, StorUi};
use crate::{tasks, win};

/// Top-level tabs in the title bar.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Processes,
    Network,
    Storage,
    Gpu,
    Ai,
}

const TABS: [Tab; 5] = [Tab::Processes, Tab::Network, Tab::Storage, Tab::Gpu, Tab::Ai];
const TAB_LABELS: [&str; 5] = ["Processes", "Network", "Storage", "GPU", "AI"];
/// Their widths in proportion: a long word gets more room than a short one (and "AI" some for its badge).
const TAB_SHARES: [f32; 5] = [1.22, 1.06, 1.02, 0.82, 0.88];

/// Height of the title bar.
const TITLE_H: f32 = 48.0;
/// The AI tab's light stays on this long after a call.
const AI_BUSY: Duration = Duration::from_millis(2500);
/// Widest picture of the window an AI app gets, in pixels.
const SHOT_W: usize = 1600;

const HIST: usize = 90;
const ROW_H: f32 = 34.0;
const SPEEDS: [u32; 4] = [500, 1000, 2000, 0];
const DETAIL_W: f32 = 340.0;
const CONFIRM_SECS: f32 = 4.0;
/// A confirming click (or Delete press) must come at least this long after arming, so a
/// double-click can't arm and confirm in one go. Raised to the system double-click time.
const CONFIRM_MIN_SECS: f32 = 0.45;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortKey {
    Name,
    Pid,
    User,
    Cpu,
    Mem,
    Io,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    List,
    Tree,
}

struct Row {
    idx: usize,
    depth: u16,
    has_kids: bool,
    collapsed: bool,
    dim: bool,
    cpu: f32,
    mem: u64,
    io: f64,
}

#[derive(Clone, Copy)]
struct Agg {
    cpu: f32,
    mem: u64,
    io: f64,
    any: bool,
}

struct Cols {
    name: (f32, f32),
    pid: (f32, f32),
    user: Option<(f32, f32)>,
    cpu: (f32, f32),
    mem: (f32, f32),
    io: Option<(f32, f32)>,
}

impl Cols {
    fn new(r: Rect) -> Self {
        let mut right = r.right() - 18.0;
        let w = r.width();
        let mut take = |width: f32, gap: f32| {
            let c = (right - width, right);
            right -= width + gap;
            c
        };
        let io = (w >= 600.0).then(|| take(86.0, 12.0));
        let mem = take(84.0, 12.0);
        let cpu = take(76.0, 18.0);
        let user = (w >= 840.0).then(|| take(118.0, 12.0));
        let pid = take(56.0, 14.0);
        Cols {
            name: (r.left() + 12.0, right + 14.0),
            pid,
            user,
            cpu,
            mem,
            io,
        }
    }
}

struct Toast {
    text: String,
    error: bool,
    at: Instant,
}

/// An armed End task / End tree: the process it was armed for and when.
#[derive(Clone, Copy)]
struct Armed {
    pid: u32,
    /// The process's CreateTime when armed, so a reused PID is never the one ended.
    create: i64,
    tree: bool,
    at: Instant,
}

#[derive(Debug, PartialEq, Eq)]
enum ConfirmClick {
    Arm,
    Ignore,
    Act,
}

/// What a click on a two-click confirm does. `armed_age` is how long ago it was armed for this
/// target (None if not armed or expired); `multi_click` is a double/triple click.
fn confirm_click(armed_age: Option<f32>, multi_click: bool, min_age: f32) -> ConfirmClick {
    match armed_age {
        None => ConfirmClick::Arm,
        // Too soon after arming, or part of a double-click: neither confirm nor re-arm.
        Some(age) if multi_click || age < min_age => ConfirmClick::Ignore,
        Some(_) => ConfirmClick::Act,
    }
}

fn confirm_min_secs() -> f32 {
    win::double_click_secs().clamp(CONFIRM_MIN_SECS, 1.0)
}

/// What the cached process rows were built from.
struct RowsKey {
    snap: Arc<Snapshot>,
    search: String,
    sort: SortKey,
    desc: bool,
    view: View,
    collapsed_gen: u64,
}

/// Appearance settings, persisted to %APPDATA%\Glassbox\settings.ini.
#[derive(Clone, Copy, PartialEq)]
struct Settings {
    /// 0 = nearly opaque, 1 = fully see-through.
    transparency: f32,
    glow: f32,
    shine: f32,
    ambient: f32,
    frosted: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            transparency: 0.5,
            glow: 1.0,
            shine: 1.0,
            ambient: 1.0,
            frosted: true,
        }
    }
}

impl Settings {
    fn path() -> Option<std::path::PathBuf> {
        std::env::var_os("APPDATA").map(|a| std::path::PathBuf::from(a).join("Glassbox").join("settings.ini"))
    }

    fn load() -> Self {
        let mut s = Self::default();
        let Some(text) = Self::path().and_then(|p| std::fs::read_to_string(p).ok()) else {
            return s;
        };
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let (k, v) = (k.trim(), v.trim());
            let f = v.parse::<f32>().ok().filter(|f| f.is_finite());
            match (k, f) {
                ("transparency", Some(f)) => s.transparency = f.clamp(0.0, 1.0),
                ("glow", Some(f)) => s.glow = f.clamp(0.0, 2.0),
                ("shine", Some(f)) => s.shine = f.clamp(0.0, 2.0),
                ("ambient", Some(f)) => s.ambient = f.clamp(0.0, 2.0),
                ("backdrop", _) => s.frosted = !v.eq_ignore_ascii_case("clear"),
                _ => {}
            }
        }
        s
    }

    fn save(&self) {
        let Some(path) = Self::path() else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(
            path,
            format!(
                "transparency={:.3}\nglow={:.3}\nshine={:.3}\nambient={:.3}\nbackdrop={}\n",
                self.transparency,
                self.glow,
                self.shine,
                self.ambient,
                if self.frosted { "frosted" } else { "clear" }
            ),
        );
    }
}

/// `s` with the changes an AI app asked for, within the sliders' limits.
fn changed_look(s: Settings, l: mcp::LookChange) -> Settings {
    let base = if l.reset { Settings::default() } else { s };
    Settings {
        transparency: l.transparency.map_or(base.transparency, |v| v.clamp(0.0, 1.0)),
        glow: l.glow.map_or(base.glow, |v| v.clamp(0.0, 2.0)),
        shine: l.shine.map_or(base.shine, |v| v.clamp(0.0, 2.0)),
        ambient: l.ambient.map_or(base.ambient, |v| v.clamp(0.0, 2.0)),
        frosted: l.frosted.unwrap_or(base.frosted),
    }
}

/// Marks a picture of the window that was taken for an AI app.
struct ShotForAi;

/// One labelled slider row in the Appearance popover. Returns true if changed.
#[allow(clippy::too_many_arguments)]
fn setting_row(ui: &mut Ui, p: &Painter, x: f32, w: f32, y: f32, label: &str, value: &mut f32, max: f32, accent: glass::Rgb) -> bool {
    p.text(pos2(x, y), Align2::LEFT_TOP, label, glass::font(12.5), text2());
    p.text(pos2(x + w, y), Align2::RIGHT_TOP, format!("{:.0}%", *value * 100.0), glass::font_sb(12.5), TEXT);
    let r = Rect::from_min_size(pos2(x + 8.0, y + 22.0), vec2(w - 16.0, 22.0));
    glass::slider(ui, Id::new(("setting", label)), r, value, 0.0, max, accent)
}

pub struct GlassApp {
    rx: Receiver<Msg>,
    ctl: Arc<Control>,
    snap: Option<Arc<Snapshot>>,
    cpu_hist: VecDeque<f32>,
    mem_hist: VecDeque<f32>,
    io_hist: VecDeque<f32>,
    net_hist: VecDeque<f32>,
    proc_hist: HashMap<u32, VecDeque<f32>>,
    icons: HashMap<String, TextureHandle>,
    search: String,
    sort: SortKey,
    desc: bool,
    view: View,
    collapsed: HashSet<u32>,
    /// Bumped whenever `collapsed` changes (part of the rows cache key).
    collapsed_gen: u64,
    /// Table rows, rebuilt only when `rows_key` no longer matches.
    rows: Vec<Row>,
    rows_key: Option<RowsKey>,
    selected: Option<u32>,
    confirm: Option<Armed>,
    toast: Option<Toast>,
    speed: usize,
    is_admin: bool,
    glass_ok: bool,
    visible_order: Vec<u32>,
    scroll_to: Option<usize>,
    /// Scroll to this PID once the table has been rebuilt (e.g. after jumping from the Network tab).
    scroll_to_pid: Option<u32>,
    scroll_state: (f32, f32),
    my_pid: u32,
    /// GLASSBOX_FRAMELOG=<file>: append frames-per-second lines (diagnostics only).
    frame_log: Option<(String, Instant, u32)>,
    /// GLASSBOX_SELECT=<pid|name>: preselect a process once data arrives (demo/testing).
    pending_select: Option<String>,
    settings: Settings,
    settings_open: bool,
    settings_dirty: bool,
    settings_btn: Rect,
    hwnd: Option<isize>,
    tab: Tab,
    net: NetHub,
    net_ui: NetUi,
    /// PID -> name/icon for the Network tab's Connections and the GPU tab's Processes pages, rebuilt per
    /// snapshot while one of them is shown.
    proc_refs: HashMap<u32, netui::ProcRef>,
    proc_refs_for: Option<Arc<Snapshot>>,
    stor: StorHub,
    stor_ui: StorUi,
    gpu: GpuHub,
    gpu_ui: GpuUi,
    /// AI apps: what they may do, what they did, what they ask for.
    mcp: McpHub,
    mcp_ui: McpUi,
    /// AI apps waiting for a picture of the window.
    shots: Vec<mpsc::Sender<Result<Vec<u8>, String>>>,
    /// An AI app asked to close the window: do it then.
    close_at: Option<Instant>,
    snapper: Option<crate::snap::Snapper>,
    /// GLASSBOX_FPSLOG=<file>: append the frame count every 5 s (finds idle repaint loops).
    fps_log: Option<(String, Instant, u32)>,
    /// GLASSBOX_POINTER: scripted pointer input for testing (see [`PointerScript`]).
    pointer_script: Option<PointerScript>,
    /// A stat card just opened a tab: until this instant, presses over the card's spot are dropped, so the rest
    /// of a double-click can't land on a control of the new tab (Copy details, Analyze space…).
    nav_guard: Option<(Instant, Rect)>,
    /// `nav_guard` dropped a press, so it drops that press's release too.
    nav_guard_held: bool,
}

/// The stat cards in order, and their relative widths: CPU is a little wider (its per-core bars need the room).
const CARD_CPU: usize = 0;
const CARD_GPU: usize = 1;
const CARD_MEM: usize = 2;
const CARD_DISK: usize = 3;
const CARD_NET: usize = 4;
const CARD_WEIGHTS: [f32; 5] = [1.3, 1.0, 1.0, 1.0, 1.0];
const CARD_GAP: f32 = 12.0;
/// Narrowest card that keeps its chart beside the text. Below it every card stacks its chart under the text
/// (one rule for the whole row, so the cards stay alike).
const CARD_SIDE_MIN: f32 = 205.0;

/// The five stat cards side by side in `rect`, and whether they are wide enough for the side-by-side layout.
fn card_rects(rect: Rect) -> ([Rect; 5], bool) {
    let unit = (rect.width() - CARD_GAP * 4.0) / CARD_WEIGHTS.iter().sum::<f32>();
    let mut x = rect.left();
    let rs = std::array::from_fn(|i| {
        let r = Rect::from_min_size(pos2(x, rect.top()), vec2(unit * CARD_WEIGHTS[i], rect.height()));
        x += r.width() + CARD_GAP;
        r
    });
    (rs, unit >= CARD_SIDE_MIN)
}

/// A card's text column and chart. Side by side: text on the left, chart on the right. Stacked: the text fills
/// the card and the chart runs along its bottom.
fn card_split(r: Rect, side: bool) -> (Rect, Rect) {
    if side {
        let cut = r.left() + (r.width() * 0.55).clamp(124.0, 210.0);
        (
            Rect::from_min_max(r.min, pos2(cut, r.max.y)),
            Rect::from_min_max(pos2(cut + 4.0, r.top() + 18.0), pos2(r.right() - 16.0, r.bottom() - 16.0)),
        )
    } else {
        (r, Rect::from_min_max(pos2(r.left() + 16.0, r.bottom() - 36.0), pos2(r.right() - 16.0, r.bottom() - 12.0)))
    }
}

/// The title bar's tab control: 60 to 95 px a tab, centered in the bar but kept between the title (`free_l`)
/// and the controls on the right (`free_r`).
fn tabs_rect(bar: Rect, free_l: f32, free_r: f32) -> Rect {
    let w = 474.0f32.min(free_r - free_l).max(300.0);
    let cx = bar.center().x.clamp(free_l + w / 2.0, (free_r - w / 2.0).max(free_l + w / 2.0));
    Rect::from_center_size(pos2(cx, bar.center().y), vec2(w, 30.0))
}

/// The GPU card's text for the primary GPU: (value, sub-line variants, second-line variants), longest first.
/// `w` is the width of the text column (to shorten a long GPU name but keep its temperature). Stacked cards
/// have no second line, so their sub line carries the temperature when it fits.
fn gpu_card_text(p: &Painter, view: &GpuView, w: f32, side: bool) -> ((String, &'static str), Vec<String>, Vec<String>) {
    let Some(g) = view.primary() else {
        // The error itself when it fits; a cut-off error says nothing, so then a pointer to the GPU tab (the card
        // opens it), which shows the whole message.
        let (sub, sub2): (&[&str], Vec<String>) = match (&view.error, view.updated) {
            (Some(e), _) => (&["Couldn\u{2019}t read GPUs", "Unavailable"], vec![e.clone(), "Open for details".into()]),
            (None, None) => (&["Reading GPU\u{2026}"], vec![]),
            (None, Some(_)) => (&["No GPU found"], vec![]),
        };
        return (("\u{2014}".into(), ""), sub.iter().map(|s| s.to_string()).collect(), sub2);
    };
    let value = if g.util.is_finite() { (format!("{:.0}", g.util.clamp(0.0, 100.0)), "%") } else { ("\u{2014}".into(), "") };
    let tail = g.sensors.temp_c.map(|t| format!(" \u{b7} {}", gpuui::temp(t))).unwrap_or_default();
    let mut sub = match gpuui::memory_line(g) {
        Some((m, which)) => vec![format!("{m} {which}"), m],
        None => vec!["Memory not reported".into()],
    };
    if !side && !tail.is_empty() {
        sub.insert(0, format!("{}{tail}", sub[sub.len() - 1]));
    }
    (value, sub, vec![gpuui::elide_head(p, &g.short_name(), &tail, w, &glass::font(11.5))])
}

/// The PIDs of the `n` apps using the most memory (the GLASSBOX_GPU_PIDS test hook lends them to the demo data).
fn busiest_pids(s: &Snapshot, n: usize) -> Vec<u32> {
    let mut v: Vec<(u64, u32)> = s.procs.iter().filter(|p| p.pid > 4 && p.exe.is_some()).map(|p| (p.mem, p.pid)).collect();
    v.sort_unstable_by(|a, b| b.cmp(a));
    v.into_iter().take(n).map(|x| x.1).collect()
}

/// Drops primary-button presses inside `rect` while `active`, plus the release of every press it dropped
/// (`held` carries that across frames).
fn guard_clicks(events: &mut Vec<Event>, rect: Rect, active: bool, held: &mut bool) {
    events.retain(|e| match *e {
        Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, .. } if active && rect.contains(pos) => {
            *held = true;
            false
        }
        Event::PointerButton { button: PointerButton::Primary, pressed: false, .. } if *held => {
            *held = false;
            false
        }
        _ => true,
    });
}

/// Test hook: `GLASSBOX_POINTER="hover:781,112@3;click:1054,112@5"` moves the pointer to (or clicks at) a
/// position in points, that many seconds after launch. It drives clicks and hovers in an off-screen window
/// without touching the real mouse.
struct PointerScript {
    start: Instant,
    steps: VecDeque<(f32, bool, egui::Pos2)>,
    /// A click's release, sent in the frame after its press so egui sees a real click.
    release: Option<egui::Pos2>,
}

impl PointerScript {
    fn from_env() -> Option<Self> {
        Self::parse(&std::env::var("GLASSBOX_POINTER").ok()?)
    }

    /// Steps that don't parse (unknown kind, bad numbers, a time outside 0..=3600 s) are dropped.
    fn parse(spec: &str) -> Option<Self> {
        let mut steps = spec
            .split(';')
            .filter_map(|step| {
                let (kind, rest) = step.trim().split_once(':')?;
                let click = match kind.trim().to_ascii_lowercase().as_str() {
                    "hover" => false,
                    "click" => true,
                    _ => return None,
                };
                let (xy, at) = rest.split_once('@')?;
                let (x, y) = xy.split_once(',')?;
                let (x, y, at): (f32, f32, f32) = (x.trim().parse().ok()?, y.trim().parse().ok()?, at.trim().parse().ok()?);
                (x.is_finite() && y.is_finite() && (0.0..=3600.0).contains(&at)).then(|| (at, click, pos2(x, y)))
            })
            .collect::<VecDeque<_>>();
        steps.make_contiguous().sort_by(|a, b| a.0.total_cmp(&b.0));
        (!steps.is_empty()).then(|| Self { start: Instant::now(), steps, release: None })
    }

    /// Adds the due steps to this frame's input (from `raw_input_hook`, before egui starts the frame).
    fn feed(&mut self, input: &mut egui::RawInput) {
        let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        if let Some(pos) = self.release.take() {
            input.events.push(button(pos, false));
        }
        let now = self.start.elapsed().as_secs_f32();
        while self.steps.front().is_some_and(|s| s.0 <= now) {
            let (_, click, pos) = self.steps.pop_front().unwrap();
            input.events.push(Event::PointerMoved(pos));
            if click {
                // Nothing else this frame: a later move would drag the press off its target. The release and
                // any further due steps follow in the next frames.
                input.events.push(button(pos, true));
                self.release = Some(pos);
                break;
            }
        }
    }

    /// Wakes the app for the next step (from `update`: a repaint asked for before the frame starts is lost).
    fn schedule(&self, ctx: &Context) {
        if self.release.is_some() {
            ctx.request_repaint();
        } else if let Some(&(at, ..)) = self.steps.front() {
            ctx.request_repaint_after(Duration::from_secs_f32((at - self.start.elapsed().as_secs_f32()).max(0.0)));
        }
    }
}

fn push_hist(h: &mut VecDeque<f32>, v: f32) {
    if h.len() >= HIST {
        h.pop_front();
    }
    h.push_back(v);
}

fn hwnd_of(cc: &eframe::CreationContext<'_>) -> Option<windows_sys::Win32::Foundation::HWND> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match cc.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get() as windows_sys::Win32::Foundation::HWND),
        _ => None,
    }
}

fn setup_fonts(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    let dir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into()) + "\\Fonts\\";
    let load = |f: &str| std::fs::read(format!("{dir}{f}")).ok();
    let add = |fonts: &mut FontDefinitions, key: &str, bytes: Vec<u8>| {
        fonts.font_data.insert(key.to_owned(), Arc::new(FontData::from_owned(bytes)));
    };
    let base: Vec<String> = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();

    let mut prop = base.clone();
    if let Some(b) = load("segoeui.ttf") {
        add(&mut fonts, "segoe", b);
        prop.insert(0, "segoe".into());
    }
    let mut semi = prop.clone();
    if let Some(b) = load("seguisb.ttf") {
        add(&mut fonts, "segoe-sb", b);
        semi.insert(0, "segoe-sb".into());
    }
    let mut mono = fonts.families.get(&FontFamily::Monospace).cloned().unwrap_or_default();
    if let Some(b) = load("CascadiaMono.ttf").or_else(|| load("consola.ttf")) {
        add(&mut fonts, "mono", b);
        mono.insert(0, "mono".into());
    }
    fonts.families.insert(FontFamily::Proportional, prop);
    fonts.families.insert(glass::semibold(), semi);
    fonts.families.insert(FontFamily::Monospace, mono);
    ctx.set_fonts(fonts);
}

fn setup_style(ctx: &Context) {
    ctx.all_styles_mut(|style| {
        style.visuals = Visuals::dark();
        let v = &mut style.visuals;
        v.panel_fill = Color32::TRANSPARENT;
        v.window_fill = Color32::from_rgba_unmultiplied(28, 28, 36, 240);
        v.extreme_bg_color = Color32::TRANSPARENT;
        v.selection.bg_fill = rgba(glass::BLUE, 130);
        v.selection.stroke = Stroke::new(1.0, TEXT);
        v.text_cursor.stroke = Stroke::new(1.6, Color32::from_rgb(110, 180, 255));
        v.widgets.noninteractive.fg_stroke.color = TEXT;
        v.widgets.inactive.fg_stroke.color = TEXT;
        v.widgets.inactive.bg_fill = white(46);
        v.widgets.hovered.bg_fill = white(90);
        v.widgets.active.bg_fill = white(140);
        style.spacing.scroll = egui::style::ScrollStyle::floating();
        style.interaction.selectable_labels = false;
        style.text_styles = [
            (TextStyle::Heading, FontId::new(20.0, glass::semibold())),
            (TextStyle::Body, FontId::proportional(14.0)),
            (TextStyle::Button, FontId::proportional(14.0)),
            (TextStyle::Small, FontId::proportional(11.5)),
            (TextStyle::Monospace, FontId::monospace(12.5)),
        ]
        .into();
    });
}

impl GlassApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let hwnd = hwnd_of(cc);
        let glass_ok = hwnd.map(win::apply_glass).unwrap_or(false);
        let hwnd = hwnd.map(|h| h as isize);
        let settings = Settings::load();
        if let (Some(h), false) = (hwnd, settings.frosted) {
            win::set_backdrop(h, false);
        }
        setup_fonts(&cc.egui_ctx);
        setup_style(&cc.egui_ctx);
        let (tx, rx) = mpsc::channel();
        let ctl = Arc::new(Control {
            interval_ms: AtomicU32::new(SPEEDS[1]),
            refresh_now: AtomicBool::new(false),
            live: Default::default(),
        });
        collector::spawn(cc.egui_ctx.clone(), tx, ctl.clone());
        let is_admin = win::is_admin();
        let (net, stor, gpu) = (NetHub::new(&cc.egui_ctx), StorHub::new(&cc.egui_ctx), GpuHub::new(&cc.egui_ctx));
        let back = mcp::Backend { ctl: ctl.clone(), net: net.clone(), stor: stor.clone(), gpu: gpu.clone(), hwnd, admin: is_admin };
        let demo = std::env::var_os("GLASSBOX_MCP_DEMO").is_some();
        let mcp = if demo { McpHub::demo(&cc.egui_ctx, back) } else { McpHub::new(&cc.egui_ctx, back) };
        Self {
            rx,
            ctl,
            snap: None,
            cpu_hist: VecDeque::with_capacity(HIST),
            mem_hist: VecDeque::with_capacity(HIST),
            io_hist: VecDeque::with_capacity(HIST),
            net_hist: VecDeque::with_capacity(HIST),
            proc_hist: HashMap::new(),
            icons: HashMap::new(),
            search: String::new(),
            sort: SortKey::Cpu,
            desc: true,
            view: View::List,
            collapsed: HashSet::new(),
            collapsed_gen: 0,
            rows: Vec::new(),
            rows_key: None,
            selected: None,
            confirm: None,
            toast: None,
            speed: 1,
            is_admin,
            glass_ok,
            visible_order: Vec::new(),
            scroll_to: None,
            scroll_to_pid: None,
            scroll_state: (0.0, 0.0),
            my_pid: std::process::id(),
            frame_log: std::env::var("GLASSBOX_FRAMELOG").ok().map(|f| (f, Instant::now(), 0)),
            pending_select: std::env::var("GLASSBOX_SELECT").ok(),
            settings,
            settings_open: false,
            settings_dirty: false,
            settings_btn: Rect::NOTHING,
            hwnd,
            tab: Tab::Processes,
            net,
            net_ui: NetUi::default(),
            proc_refs: HashMap::new(),
            proc_refs_for: None,
            stor,
            stor_ui: StorUi::default(),
            gpu,
            gpu_ui: GpuUi::default(),
            mcp,
            mcp_ui: McpUi::default(),
            shots: Vec::new(),
            close_at: None,
            snapper: crate::snap::Snapper::from_env(),
            fps_log: std::env::var("GLASSBOX_FPSLOG").ok().map(|p| (p, Instant::now(), 0)),
            pointer_script: PointerScript::from_env(),
            nav_guard: None,
            nav_guard_held: false,
        }
        .with_env_view()
    }

    fn with_env_view(mut self) -> Self {
        if std::env::var("GLASSBOX_VIEW").is_ok_and(|v| v.eq_ignore_ascii_case("tree")) {
            self.view = View::Tree;
        }
        if std::env::var_os("GLASSBOX_SETTINGS_OPEN").is_some() {
            self.settings_open = true;
        }
        // GLASSBOX_TAB=network opens the Network tab (testing); GLASSBOX_NETPAGE picks the page.
        match std::env::var("GLASSBOX_TAB").unwrap_or_default().to_ascii_lowercase().as_str() {
            "network" => self.tab = Tab::Network,
            "storage" => self.tab = Tab::Storage,
            "gpu" => self.tab = Tab::Gpu,
            "ai" => self.tab = Tab::Ai,
            _ => {}
        }
        self.gpu.set_interval_ms(SPEEDS[self.speed]);
        self
    }

    /// Lay out and paint the Storage tab.
    fn storage_tab(&mut self, ui: &mut Ui, area: Rect) {
        let view = self.stor.view();
        let mut toasts = Vec::new();
        {
            let mut cx = storui::Cx {
                hub: &self.stor,
                view: &view,
                toasts: &mut toasts,
                is_admin: self.is_admin,
                hwnd: self.hwnd,
                goto: None,
            };
            storui::show(ui, area, &mut self.stor_ui, &mut cx);
        }
        for (text, error) in toasts {
            self.notify(text, error);
        }
    }

    /// Process names and icons by PID for the pages that list processes, rebuilt once per snapshot.
    fn refresh_proc_refs(&mut self) {
        let Some(s) = &self.snap else {
            return;
        };
        if self.proc_refs_for.as_ref().is_some_and(|old| Arc::ptr_eq(old, s)) {
            return;
        }
        self.proc_refs = s
            .procs
            .iter()
            .map(|p| {
                let icon = p.exe.as_ref().and_then(|e| self.icons.get(e)).map(|t| t.id());
                (p.pid, netui::ProcRef { name: p.name.clone(), exe: p.exe.clone(), icon })
            })
            .collect();
        self.proc_refs_for = Some(s.clone());
    }

    /// What the Network and GPU pages asked the app to do.
    fn apply_actions(&mut self, actions: Vec<netui::Action>) {
        for a in actions {
            match a {
                netui::Action::ShowProcess(pid) => {
                    self.tab = Tab::Processes;
                    self.search.clear();
                    self.selected = Some(pid);
                    self.scroll_to_pid = Some(pid);
                }
                netui::Action::Toast(text, error) => self.notify(text, error),
            }
        }
    }

    /// Lay out and paint the Network tab, then apply what its pages asked for.
    fn network_tab(&mut self, ui: &mut Ui, area: Rect) {
        // Process names and icons are only needed by the Connections page.
        if self.net_ui.page == Page::Connections {
            self.refresh_proc_refs();
        }
        let view = self.net.view();
        let mut actions = Vec::new();
        {
            let mut cx = netui::Cx {
                hub: &self.net,
                view: &view,
                procs: &self.proc_refs,
                actions: &mut actions,
                is_admin: self.is_admin,
                goto: None,
            };
            netui::show(ui, area, &mut self.net_ui, &mut cx);
        }
        self.apply_actions(actions);
    }

    /// Lay out and paint the GPU tab, then apply what its pages asked for.
    fn gpu_tab(&mut self, ui: &mut Ui, area: Rect, view: &GpuView) {
        if self.gpu_ui.page == crate::gpu::GPage::Processes {
            self.refresh_proc_refs();
        }
        let mut actions = Vec::new();
        {
            let mut cx = gpuui::Cx { view, procs: &self.proc_refs, actions: &mut actions, goto: None };
            gpuui::show(ui, area, &mut self.gpu_ui, &mut cx);
        }
        self.apply_actions(actions);
    }

    /// Lay out and paint the AI tab.
    fn ai_tab(&mut self, ui: &mut Ui, area: Rect) {
        let view = self.mcp.view();
        let mut toasts = Vec::new();
        mcpui::show(ui, area, &mut self.mcp_ui, &mut mcpui::Cx { hub: &self.mcp, view: &view, toasts: &mut toasts });
        for (text, error) in toasts {
            self.notify(text, error);
        }
    }

    // ---------------------------------------------------------------- AI apps

    /// Carries out what AI apps asked the window to do, in order.
    fn apply_ai(&mut self, ctx: &Context) {
        for cmd in self.mcp.take_ui() {
            match cmd {
                UiCmd::Show(s) => self.show_for_ai(ctx, *s),
                UiCmd::Speed(ms) => {
                    if let Some(i) = SPEEDS.iter().position(|s| *s == ms) {
                        self.set_speed(i);
                    }
                }
                UiCmd::Look(l) => self.set_look(changed_look(self.settings, l)),
                UiCmd::Window(w) => self.move_window(ctx, w),
                // A minimized window has no picture (and egui can't take one: it would be 0 pixels wide).
                UiCmd::Shot(to) if ctx.input(|i| i.viewport().minimized == Some(true)) => {
                    let _ = to.send(Err("The Glassbox window is minimized.".into()));
                }
                UiCmd::Shot(to) => {
                    self.shots.push(to);
                    ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::UserData::new(ShotForAi)));
                    ctx.request_repaint();
                }
            }
        }
        self.deliver_shots(ctx);
        if self.close_at.is_some_and(|t| Instant::now() >= t) {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
    }

    /// Hands a finished picture of the window to the AI apps that asked for one.
    fn deliver_shots(&mut self, ctx: &Context) {
        if self.shots.is_empty() {
            return;
        }
        let shot = ctx.input(|i| {
            i.events.iter().find_map(|e| match e {
                Event::Screenshot { image, user_data, .. } if user_data.data.as_ref().is_some_and(|d| d.is::<ShotForAi>()) => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(img) = shot {
            let to = std::mem::take(&mut self.shots);
            // Making the PNG takes a moment; not on the thread that draws.
            let _ = std::thread::Builder::new().name("glassbox-shot".into()).spawn(move || {
                let png = crate::snap::png(&img, SHOT_W);
                for t in to {
                    let _ = t.send(png.clone());
                }
            });
        }
    }

    /// Opens a page and picks something there, so the user sees what their AI is talking about.
    fn show_for_ai(&mut self, ctx: &Context, s: mcp::Show) {
        let before = (self.tab, self.net_ui.page, self.stor_ui.page, self.gpu_ui.page);
        self.tab = match s.tab {
            Some("processes") => Tab::Processes,
            Some("network") => Tab::Network,
            Some("storage") => Tab::Storage,
            Some("gpu") => Tab::Gpu,
            Some("ai") => Tab::Ai,
            _ => self.tab,
        };
        self.net_ui.page = s.net.unwrap_or(self.net_ui.page);
        self.stor_ui.page = s.stor.unwrap_or(self.stor_ui.page);
        self.gpu_ui.page = s.gpu.unwrap_or(self.gpu_ui.page);
        self.settings_open = false;

        // Pages without a way to select a process by its PID find it with their search instead.
        let find = s.search.clone().or(s.pid.map(|p| p.to_string()));
        match self.tab {
            Tab::Processes => {
                if let Some(tree) = s.tree {
                    self.view = if tree { View::Tree } else { View::List };
                }
                if s.search.is_some() || s.pid.is_some() {
                    self.search = s.search.unwrap_or_default();
                }
                if let Some(pid) = s.pid {
                    self.reveal_process(pid);
                }
            }
            Tab::Network => match self.net_ui.page {
                Page::Devices => {
                    if let Some(key) = &s.device {
                        self.net_ui.devices.pick(key);
                    } else if let Some(q) = &s.search {
                        self.net_ui.devices.find(q);
                    }
                }
                Page::Connections => {
                    if let Some(q) = &find {
                        self.net_ui.conns.find(q);
                    }
                }
                _ => {}
            },
            Tab::Storage => {
                if let Some(l) = s.drive {
                    storui::overview::show_volume(l);
                }
                if let Some(n) = s.disk {
                    storui::disks::show_disk(n);
                }
                if let Some(f) = &s.folder {
                    self.stor_ui.space.open_path(f);
                }
            }
            Tab::Gpu => {
                if let (Some(q), GPage::Processes) = (&find, self.gpu_ui.page) {
                    self.gpu_ui.procs.find(q);
                }
            }
            Tab::Ai => {}
        }

        // The page changed under the user's pointer: a click they had already begun must not land on it.
        if before != (self.tab, self.net_ui.page, self.stor_ui.page, self.gpu_ui.page) {
            let mut below = ctx.viewport_rect();
            below.min.y += TITLE_H;
            let hold = win::double_click_secs().clamp(0.2, 1.0);
            self.nav_guard = Some((Instant::now() + Duration::from_secs_f32(hold), below));
        }
        if let Some(h) = self.hwnd {
            win::bring_up(h);
        }
        ctx.request_repaint();
    }

    /// Selects a process and scrolls to it, opening whatever is folded above it in the tree.
    fn reveal_process(&mut self, pid: u32) {
        self.selected = Some(pid);
        self.scroll_to_pid = Some(pid);
        let Some(snap) = self.snap.clone() else {
            return;
        };
        let mut at = snap.procs.iter().find(|p| p.pid == pid);
        for _ in 0..64 {
            let Some(up) = at.and_then(|p| tasks::parent(&snap, p)) else {
                return;
            };
            if self.collapsed.remove(&up.pid) {
                self.collapsed_gen += 1;
            }
            at = Some(up);
        }
    }

    fn move_window(&mut self, ctx: &Context, w: WindowCmd) {
        let (minimized, maximized) = ctx.input(|i| (i.viewport().minimized == Some(true), i.viewport().maximized == Some(true)));
        let up = || {
            if let Some(h) = self.hwnd {
                win::bring_up(h);
            }
        };
        match w {
            WindowCmd::Minimize => ctx.send_viewport_cmd(ViewportCommand::Minimized(true)),
            WindowCmd::Restore if !minimized && maximized => ctx.send_viewport_cmd(ViewportCommand::Maximized(false)),
            WindowCmd::Restore => up(),
            WindowCmd::Maximize => {
                up();
                ctx.send_viewport_cmd(ViewportCommand::Maximized(true));
            }
            // A moment later, so the AI app still gets its answer.
            WindowCmd::Close => {
                let wait = Duration::from_millis(400);
                self.close_at = Some(Instant::now() + wait);
                ctx.request_repaint_after(wait);
            }
        }
        ctx.request_repaint();
    }

    /// What the user is looking at, so an AI app knows what "this" means.
    fn window_state(&self, minimized: bool) -> mcp::WindowState {
        let some = |s: &str| (!s.trim().is_empty()).then(|| s.trim().to_owned());
        let (mut page, mut selected, mut search) = ("", None, None);
        let tab = match self.tab {
            Tab::Processes => {
                search = some(&self.search);
                selected = self.selected.and_then(|pid| {
                    let p = self.snap.as_ref()?.procs.iter().find(|p| p.pid == pid)?;
                    Some(format!("{} (PID {pid})", p.name))
                });
                "Processes"
            }
            Tab::Network => {
                page = self.net_ui.page.label();
                match self.net_ui.page {
                    Page::Devices => {
                        search = some(self.net_ui.devices.search_text());
                        selected = self.net_ui.devices.picked().and_then(|key| {
                            let v = self.net.view();
                            v.devices.devices.iter().find(|d| d.key == key).map(|d| format!("{} ({})", d.display_name(), d.ip))
                        });
                    }
                    Page::Connections => search = some(self.net_ui.conns.search_text()),
                    _ => {}
                }
                "Network"
            }
            Tab::Storage => {
                page = self.stor_ui.page.label();
                selected = match self.stor_ui.page {
                    SPage::Overview => self.stor_ui.overview.picked().map(|r| format!("drive {}", r.trim_end_matches('\\'))),
                    SPage::Disks => self.stor_ui.disks.select.map(|n| format!("disk {n}")),
                    _ => None,
                };
                "Storage"
            }
            Tab::Gpu => {
                page = self.gpu_ui.page.label();
                if self.gpu_ui.page == GPage::Processes {
                    search = some(self.gpu_ui.procs.search_text());
                }
                "GPU"
            }
            Tab::Ai => "AI",
        };
        let s = &self.settings;
        mcp::WindowState { tab, page, selected, search, minimized, transparency: s.transparency, glow: s.glow, shine: s.shine, ambient: s.ambient, frosted: s.frosted }
    }

    /// On the "AI" tab: how many requests wait for the user, or a light while an AI app is at work.
    fn ai_dot(&self, ui: &Ui, tabs: Rect) {
        let v = self.mcp.view();
        let Some(seg) = glass::segments(tabs, &TAB_SHARES).last().copied() else {
            return;
        };
        let p = ui.painter();
        let c = pos2(seg.center().x + 17.0, seg.center().y);
        if !v.requests.is_empty() {
            let r = Rect::from_center_size(c + vec2(2.0, 0.0), vec2(15.0, 15.0));
            glass::glow(p, r, 7.5, rgba(glass::ORANGE, 120), 10.0);
            p.circle_filled(r.center(), 7.5, rgba(glass::ORANGE, 255));
            p.text(r.center(), Align2::CENTER_CENTER, v.requests.len().to_string(), glass::font_sb(10.5), Color32::from_rgb(40, 20, 0));
            return;
        }
        let since = v.last_call.map(|t| t.elapsed()).filter(|t| *t < AI_BUSY);
        if v.running > 0 || since.is_some() {
            glass::glow(p, Rect::from_center_size(c, vec2(6.0, 6.0)), 3.0, rgba(glass::GREEN, 150), 9.0);
            p.circle_filled(c, 3.0, rgba(glass::GREEN, 255));
            // One more frame to put the light out.
            if let (0, Some(t)) = (v.running, since) {
                ui.ctx().request_repaint_after(AI_BUSY - t + Duration::from_millis(20));
            }
        }
    }

    fn settings_popover(&mut self, ctx: &Context) {
        let appear = ctx.animate_bool_with_time(Id::new("settings-appear"), self.settings_open, 0.16);
        if appear <= 0.01 {
            return;
        }
        let size = vec2(316.0, 404.0);
        let pos = pos2(
            self.settings_btn.right() - size.x + 6.0,
            self.settings_btn.bottom() + 10.0 - (1.0 - appear) * 10.0,
        );
        let open = self.settings_open;
        let out = egui::Area::new(Id::new("settings-pop"))
            .order(egui::Order::Foreground)
            .fixed_pos(pos)
            .show(ctx, |ui| {
                ui.set_opacity(appear);
                if !open {
                    ui.disable();
                }
                let (rect, _) = ui.allocate_exact_size(size, Sense::click());
                self.settings_body(ui, rect);
                rect
            });
        let pop = out.inner;
        let outside = ctx.input(|i| {
            i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !pop.contains(p) && !self.settings_btn.contains(p))
        });
        if outside {
            self.settings_open = false;
        }
    }

    fn settings_body(&mut self, ui: &mut Ui, rect: Rect) {
        let p = ui.painter().clone();
        // Denser glass than the cards so the controls stay readable over busy content.
        glass::shadow(&p, rect, 24.0, 44, 16, 80);
        glass::gradient_rrect(&p, rect, 24.0, Color32::from_rgba_unmultiplied(34, 34, 52, 242), Color32::from_rgba_unmultiplied(22, 22, 34, 248));
        glass::material(
            &p,
            rect,
            24.0,
            &glass::Mat {
                shadow: None,
                fill: (16, 6),
                band: 18.0,
                band_strength: 1.25,
                spot: 12,
                ..Default::default()
            },
        );
        let x = rect.left() + 22.0;
        let w = rect.width() - 44.0;
        let mut y = rect.top() + 18.0;
        p.text(pos2(x, y), Align2::LEFT_TOP, "Appearance", glass::font_sb(16.0), TEXT);
        p.text(pos2(x, y + 23.0), Align2::LEFT_TOP, "Tune the liquid glass and its light", glass::font(12.0), text3());
        y += 58.0;

        let mut s = self.settings;
        setting_row(ui, &p, x, w, y, "Window transparency", &mut s.transparency, 1.0, glass::TEAL);
        y += 58.0;
        setting_row(ui, &p, x, w, y, "Glow intensity", &mut s.glow, 2.0, glass::ORANGE);
        y += 58.0;
        setting_row(ui, &p, x, w, y, "Glass shine", &mut s.shine, 2.0, glass::BLUE);
        y += 58.0;
        setting_row(ui, &p, x, w, y, "Ambient light", &mut s.ambient, 2.0, glass::PURPLE);
        y += 58.0;

        p.text(pos2(x, y + 7.0), Align2::LEFT_TOP, "Backdrop", glass::font(12.5), text2());
        if !self.glass_ok {
            p.text(pos2(x, y + 25.0), Align2::LEFT_TOP, "Blur needs Windows 11", glass::font(10.5), text3());
        }
        let seg = Rect::from_min_size(pos2(x + w - 170.0, y), vec2(170.0, 30.0));
        let mut b = if s.frosted { 0 } else { 1 };
        if glass::segmented(ui, Id::new("backdrop"), seg, &["Frosted", "Clear"], &mut b) {
            s.frosted = b == 0;
        }
        y += 48.0;

        let half = (w - 10.0) / 2.0;
        let reset = Rect::from_min_size(pos2(x, y), vec2(half, 32.0));
        let done = Rect::from_min_size(pos2(x + half + 10.0, y), vec2(half, 32.0));
        if glass::pill_button(ui, Id::new("settings-reset"), reset, "Reset", Tone::Glass, false).clicked() {
            s = Settings::default();
        }
        if glass::pill_button(ui, Id::new("settings-done"), done, "Done", Tone::Accent, true).clicked() {
            self.settings_open = false;
        }

        self.set_look(s);
    }

    /// New Appearance settings, from the popover or an AI app: applied now, saved once the pointer is up.
    fn set_look(&mut self, s: Settings) {
        if s == self.settings {
            return;
        }
        if s.frosted != self.settings.frosted {
            if let Some(h) = self.hwnd {
                win::set_backdrop(h, s.frosted);
            }
        }
        self.settings = s;
        self.settings_dirty = true;
    }

    fn tick_diagnostics(&mut self) {
        if let Some(sel) = self.pending_select.clone() {
            if let Some(s) = &self.snap {
                let hit = s
                    .procs
                    .iter()
                    .filter(|p| p.pid.to_string() == sel || p.name.eq_ignore_ascii_case(&sel))
                    .max_by(|a, b| a.cpu.partial_cmp(&b.cpu).unwrap_or(CmpOrdering::Equal));
                if let Some(p) = hit {
                    self.selected = Some(p.pid);
                    self.pending_select = None;
                }
            }
        }
        if let Some((path, since, frames)) = &mut self.frame_log {
            *frames += 1;
            if since.elapsed() >= Duration::from_secs(1) {
                use std::io::Write;
                if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&*path) {
                    let _ = writeln!(f, "fps={}", frames);
                }
                *since = Instant::now();
                *frames = 0;
            }
        }
    }

    // ---------------------------------------------------------------- data

    fn pump(&mut self, ctx: &Context) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Snapshot(s) => self.ingest(s),
                Msg::Icon(path, img) => {
                    let tex = ctx.load_texture(format!("icon:{path}"), img, TextureOptions::LINEAR);
                    self.icons.insert(path, tex);
                }
            }
        }
    }

    fn ingest(&mut self, s: Arc<Snapshot>) {
        push_hist(&mut self.cpu_hist, s.cpu_total);
        push_hist(&mut self.mem_hist, s.mem_used as f32 / s.mem_total.max(1) as f32 * 100.0);
        push_hist(&mut self.io_hist, (s.io_read_ps + s.io_write_ps) as f32);
        push_hist(&mut self.net_hist, (s.net_rx_ps + s.net_tx_ps) as f32);
        // PID -> CreateTime: a PID whose CreateTime changed belongs to a different process now.
        let alive: HashMap<u32, i64> = s.procs.iter().map(|p| (p.pid, p.create)).collect();
        self.proc_hist.retain(|pid, _| alive.contains_key(pid));
        for p in &s.procs {
            push_hist(self.proc_hist.entry(p.pid).or_default(), p.cpu);
        }
        if let Some(sel) = self.selected {
            let was = self.snap.as_ref().and_then(|old| old.procs.iter().find(|p| p.pid == sel)).map(|p| p.create);
            if alive.get(&sel).is_none_or(|now| was.is_some_and(|was| was != *now)) {
                self.selected = None;
            }
        }
        if self.confirm.is_some_and(|c| alive.get(&c.pid) != Some(&c.create)) {
            self.confirm = None;
        }
        self.collapsed.retain(|pid| alive.contains_key(pid));
        self.snap = Some(s);
    }

    fn set_speed(&mut self, i: usize) {
        self.speed = i;
        self.ctl.interval_ms.store(SPEEDS[i], Ordering::Relaxed);
        self.gpu.set_interval_ms(SPEEDS[i]);
        if SPEEDS[i] != 0 {
            self.ctl.refresh_now.store(true, Ordering::Relaxed);
        }
        let msg = match i {
            0 => "Updating every 0.5 seconds",
            1 => "Updating every second",
            2 => "Updating every 2 seconds",
            _ => "Paused. Values are frozen.",
        };
        self.notify(msg, false);
    }

    fn notify(&mut self, text: impl Into<String>, error: bool) {
        self.toast = Some(Toast {
            text: text.into(),
            error,
            at: Instant::now(),
        });
    }

    fn cmp_rows(&self, a: &Row, b: &Row, procs: &[ProcInfo]) -> CmpOrdering {
        let (pa, pb) = (&procs[a.idx], &procs[b.idx]);
        // Case-insensitive without allocating a lowercase copy per comparison.
        fn lower(s: &str) -> impl Iterator<Item = char> + '_ {
            s.chars().flat_map(char::to_lowercase)
        }
        let o = match self.sort {
            SortKey::Name => lower(&pa.name).cmp(lower(&pb.name)),
            SortKey::Pid => pa.pid.cmp(&pb.pid),
            SortKey::User => pa.user.cmp(&pb.user),
            SortKey::Cpu => a.cpu.partial_cmp(&b.cpu).unwrap_or(CmpOrdering::Equal),
            SortKey::Mem => a.mem.cmp(&b.mem),
            SortKey::Io => a.io.partial_cmp(&b.io).unwrap_or(CmpOrdering::Equal),
        };
        let o = if self.desc { o.reverse() } else { o };
        o.then_with(|| pa.pid.cmp(&pb.pid))
    }

    fn build_rows(&self, snap: &Snapshot) -> Vec<Row> {
        let procs = &snap.procs;
        let q = self.search.trim().to_lowercase();
        let is_match: Vec<bool> = procs
            .iter()
            .map(|p| {
                q.is_empty()
                    || p.name.to_lowercase().contains(&q)
                    || p.pid.to_string().starts_with(&q)
                    || p.exe.as_deref().is_some_and(|e| e.to_lowercase().contains(&q))
                    || p.user.as_deref().is_some_and(|u| u.to_lowercase().contains(&q))
            })
            .collect();
        let leaf = |i: usize, p: &ProcInfo| Row {
            idx: i,
            depth: 0,
            has_kids: false,
            collapsed: false,
            dim: false,
            cpu: p.cpu,
            mem: p.mem,
            io: p.read_ps + p.write_ps,
        };

        if self.view == View::List {
            let mut rows: Vec<Row> = procs
                .iter()
                .enumerate()
                .filter(|(i, _)| is_match[*i])
                .map(|(i, p)| leaf(i, p))
                .collect();
            rows.sort_by(|a, b| self.cmp_rows(a, b, procs));
            return rows;
        }

        // Tree: parent links, guarded against PID reuse (a parent must be older than its child).
        let index: HashMap<u32, usize> = procs.iter().enumerate().map(|(i, p)| (p.pid, i)).collect();
        let mut kids: Vec<Vec<usize>> = vec![Vec::new(); procs.len()];
        let mut roots = Vec::new();
        for (i, p) in procs.iter().enumerate() {
            let parent = p
                .ppid
                .and_then(|pp| index.get(&pp).copied())
                .filter(|&pi| pi != i && procs[pi].start_time <= p.start_time);
            match parent {
                Some(pi) => kids[pi].push(i),
                None => roots.push(i),
            }
        }
        fn agg_of(i: usize, procs: &[ProcInfo], kids: &[Vec<usize>], m: &[bool], memo: &mut [Option<Agg>], depth: u32) -> Agg {
            if let Some(a) = memo[i] {
                return a;
            }
            let p = &procs[i];
            let mut a = Agg {
                cpu: p.cpu,
                mem: p.mem,
                io: p.read_ps + p.write_ps,
                any: m[i],
            };
            if depth < 64 {
                for &k in &kids[i] {
                    let c = agg_of(k, procs, kids, m, memo, depth + 1);
                    a.cpu += c.cpu;
                    a.mem += c.mem;
                    a.io += c.io;
                    a.any |= c.any;
                }
            }
            memo[i] = Some(a);
            a
        }
        let mut memo = vec![None; procs.len()];
        for i in 0..procs.len() {
            agg_of(i, procs, &kids, &is_match, &mut memo, 0);
        }
        let agg: Vec<Agg> = memo.into_iter().map(|a| a.expect("computed")).collect();
        let mut out = Vec::new();
        let mut placed = vec![false; procs.len()];
        self.emit(&roots, 0, procs, &kids, &agg, &is_match, !q.is_empty(), &mut out, &mut placed);
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn emit(
        &self,
        list: &[usize],
        depth: u16,
        procs: &[ProcInfo],
        kids: &[Vec<usize>],
        agg: &[Agg],
        is_match: &[bool],
        searching: bool,
        out: &mut Vec<Row>,
        placed: &mut [bool],
    ) {
        let mut items: Vec<Row> = list
            .iter()
            .filter(|&&i| agg[i].any)
            .map(|&i| {
                let has_kids = kids[i].iter().any(|&k| agg[k].any);
                Row {
                    idx: i,
                    depth,
                    has_kids,
                    collapsed: has_kids && !searching && self.collapsed.contains(&procs[i].pid),
                    dim: !is_match[i],
                    cpu: agg[i].cpu,
                    mem: agg[i].mem,
                    io: agg[i].io,
                }
            })
            .collect();
        items.sort_by(|a, b| self.cmp_rows(a, b, procs));
        for mut row in items {
            let i = row.idx;
            if placed[i] {
                continue;
            }
            placed[i] = true;
            let expand = row.has_kids && !row.collapsed;
            if expand {
                // Expanded: show the process's own numbers; collapsed rows keep subtree totals.
                row.cpu = procs[i].cpu;
                row.mem = procs[i].mem;
                row.io = procs[i].read_ps + procs[i].write_ps;
            }
            out.push(row);
            if expand && depth < 64 {
                self.emit(&kids[i], depth + 1, procs, kids, agg, is_match, searching, out, placed);
            }
        }
    }

    /// Ends the process armed as (`pid`, `create`), and with `tree` its descendants (see [`tasks::end`]).
    fn end_process(&mut self, snap: &Snapshot, pid: u32, create: i64, tree: bool) {
        self.confirm = None;
        match tasks::end(snap, pid, create, tree) {
            Ok(done) => {
                self.notify(done, false);
                if self.selected == Some(pid) {
                    self.selected = None;
                }
            }
            Err(e) => self.notify(e, true),
        }
        self.ctl.refresh_now.store(true, Ordering::Relaxed);
    }

    // ---------------------------------------------------------------- input

    fn handle_keys(&mut self, ctx: &Context) {
        // Esc closes the Appearance popover and does nothing else: consume it so the page
        // underneath (which reads its keys later this frame) doesn't act on it too.
        // (NONE also matches Shift/Alt+Esc; `|` so both run.)
        if self.settings_open && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape) | i.consume_key(Modifiers::CTRL, Key::Escape)) {
            self.settings_open = false;
            return;
        }
        let typing = ctx.wants_keyboard_input();
        let (find, esc, del, up, down, home, end) = ctx.input(|i| {
            (
                i.modifiers.command && i.key_pressed(Key::F),
                i.key_pressed(Key::Escape),
                // A fresh press only: holding Delete must not arm and then confirm by auto-repeat.
                i.events.iter().any(|e| matches!(e, Event::Key { key: Key::Delete, pressed: true, repeat: false, .. })),
                i.key_pressed(Key::ArrowUp),
                i.key_pressed(Key::ArrowDown),
                i.key_pressed(Key::Home),
                i.key_pressed(Key::End),
            )
        });
        // The Network pages handle their own keys.
        if self.tab != Tab::Processes {
            return;
        }
        if find {
            ctx.memory_mut(|m| m.request_focus(Id::new("search")));
        }
        if esc {
            // egui drops focus on Escape before any widget runs, so the search field's focus is last frame's.
            if typing || ctx.memory(|m| m.had_focus_last_frame(Id::new("search"))) {
                self.search.clear();
                ctx.memory_mut(|m| m.surrender_focus(Id::new("search")));
            } else if self.confirm.is_some() {
                self.confirm = None;
            } else {
                self.selected = None;
            }
        }
        let n = self.visible_order.len();
        if n > 0 && (up || down || (!typing && (home || end))) {
            let cur = self.selected.and_then(|s| self.visible_order.iter().position(|&p| p == s));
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
            self.selected = Some(self.visible_order[next]);
            self.scroll_to = Some(next);
        }
        if del && !typing {
            if let (Some(pid), Some(snap)) = (self.selected, self.snap.clone()) {
                if let Some(create) = snap.procs.iter().find(|p| p.pid == pid).map(|p| p.create) {
                    match confirm_click(self.armed_age(pid, create, false), false, confirm_min_secs()) {
                        ConfirmClick::Act => self.end_process(&snap, pid, create, false),
                        ConfirmClick::Ignore => {}
                        ConfirmClick::Arm => {
                            self.arm(pid, create, false);
                            self.notify("Press Delete again to end this process", false);
                        }
                    }
                }
            }
        }
    }

    /// Seconds since End task (`tree` = End tree) was armed for this process, unless it wasn't or it expired.
    fn armed_age(&self, pid: u32, create: i64, tree: bool) -> Option<f32> {
        self.confirm
            .filter(|c| c.pid == pid && c.create == create && c.tree == tree)
            .map(|c| c.at.elapsed().as_secs_f32())
            .filter(|&age| age < CONFIRM_SECS)
    }

    fn arm(&mut self, pid: u32, create: i64, tree: bool) {
        self.confirm = Some(Armed { pid, create, tree, at: Instant::now() });
    }

    // ---------------------------------------------------------------- painting

    fn paint_backdrop(&self, painter: &Painter, r: Rect, maximized: bool) {
        // Transparency slider: 0 = nearly opaque tint, 1 = almost pure glass.
        let t = self.settings.transparency;
        let alpha = |clear: f32| (250.0 + (clear - 250.0) * t).round().clamp(0.0, 255.0) as u8;
        let (top, bottom) = (alpha(6.0), alpha(20.0));
        let tl = Color32::from_rgba_unmultiplied(20, 26, 48, top);
        let tr = Color32::from_rgba_unmultiplied(26, 20, 46, top);
        let bl = Color32::from_rgba_unmultiplied(14, 18, 32, bottom);
        let br = Color32::from_rgba_unmultiplied(28, 16, 40, bottom);
        let mut mesh = Mesh::default();
        mesh.colored_vertex(r.left_top(), tl);
        mesh.colored_vertex(r.right_top(), tr);
        mesh.colored_vertex(r.left_bottom(), bl);
        mesh.colored_vertex(r.right_bottom(), br);
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(1, 3, 2);
        painter.add(Shape::mesh(mesh));
        let w = r.width();
        let h = r.height();
        let amb = self.settings.ambient;
        if amb > 0.01 {
            let b = |c: glass::Rgb, a: u8| glass::boost(rgba(c, a), amb);
            glass::blob(painter, pos2(r.left() + w * 0.16, r.top() + h * 0.18), w * 0.42, b(glass::BLUE, 40));
            glass::blob(painter, pos2(r.right() - w * 0.10, r.bottom() - h * 0.12), w * 0.45, b(glass::PURPLE, 34));
            glass::blob(painter, pos2(r.left() + w * 0.62, r.top() + h * 0.02), w * 0.26, b(glass::TEAL, 24));
            glass::blob(painter, pos2(r.left() + w * 0.05, r.bottom() - h * 0.05), w * 0.22, b(glass::PINK, 16));
        }
        if !maximized {
            glass::rim(painter, r, 8.0, 0.55);
        }
    }

    fn title_bar(&mut self, ui: &mut Ui, rect: Rect, maximized: bool) {
        let ctx = ui.ctx().clone();
        let drag = ui.interact(rect, Id::new("titlebar"), Sense::click_and_drag());
        if drag.drag_started_by(PointerButton::Primary) {
            ctx.send_viewport_cmd(ViewportCommand::StartDrag);
        }
        if drag.double_clicked() {
            ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
        }
        if let Some(action) = glass::traffic_lights(ui, pos2(rect.left() + 20.0, rect.center().y)) {
            match action {
                WinAction::Close => ctx.send_viewport_cmd(ViewportCommand::Close),
                WinAction::Minimize => ctx.send_viewport_cmd(ViewportCommand::Minimized(true)),
                WinAction::Zoom => ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized)),
            }
        }
        let p = ui.painter();
        let tr = p.text(pos2(rect.left() + 92.0, rect.center().y - 1.0), Align2::LEFT_CENTER, "Glassbox", glass::font_sb(13.5), TEXT);
        let mut title_right = tr.right();
        if let Some(s) = &self.snap {
            if rect.width() >= 900.0 {
                title_right = p.text(
                    pos2(tr.right() + 10.0, tr.center().y + 0.5),
                    Align2::LEFT_CENTER,
                    format!("up {}", fmt::duration(s.uptime)),
                    glass::font(11.5),
                    text3(),
                )
                .right();
            }
        }
        // Top-level tabs, centered like a macOS toolbar, but never over the title or the controls on the right
        // (settings button + speed control end 260 px from the right edge).
        let (free_l, free_r) = (title_right + 16.0, rect.right() - 16.0 - 260.0 - 12.0);
        let tabs = tabs_rect(rect, free_l, free_r);
        let mut t = TABS.iter().position(|x| *x == self.tab).unwrap_or(0);
        if glass::segmented_by(ui, Id::new("main-tab"), tabs, &TAB_LABELS, &TAB_SHARES, &mut t) {
            self.tab = TABS[t];
        }
        self.ai_dot(ui, tabs);
        let seg = Rect::from_min_size(pos2(rect.right() - 16.0 - 200.0, rect.center().y - 14.0), vec2(200.0, 28.0));
        // Appearance settings button.
        let gr = Rect::from_center_size(pos2(seg.left() - 12.0 - 16.0, rect.center().y), vec2(32.0, 28.0));
        let resp = ui.interact(gr, Id::new("settings-btn"), Sense::click());
        let hot = if self.settings_open { 0.9 } else if resp.hovered() { 0.5 } else { 0.0 };
        if self.settings_open {
            glass::glow(ui.painter(), gr, 14.0, rgba(glass::BLUE, 70), 14.0);
        }
        glass::capsule(ui.painter(), gr, hot, self.settings_open.then_some((glass::BLUE, 0.28)));
        glass::sliders_glyph(ui.painter(), gr.center(), if self.settings_open || resp.hovered() { TEXT } else { text2() });
        if resp.hovered() {
            ctx.set_cursor_icon(CursorIcon::PointingHand);
        }
        if resp.clicked() {
            self.settings_open = !self.settings_open;
        }
        self.settings_btn = gr;
        let mut s = self.speed;
        if glass::segmented(ui, Id::new("speed"), seg, &["0.5s", "1s", "2s", "||"], &mut s) {
            self.set_speed(s);
        }
    }

    /// The five stat cards. GPU, Disk & I/O and Network are buttons that open the GPU, Storage and Network tabs;
    /// a click returns that tab and the card it hit.
    fn cards(&self, ui: &mut Ui, rect: Rect, gpu: &GpuView) -> Option<(Tab, Rect)> {
        let (rs, side) = card_rects(rect);
        let p = ui.painter().clone();
        let Some(s) = self.snap.clone() else {
            for r in rs {
                glass::card(&p, r, 22.0);
            }
            return None;
        };

        // Like the Network overview's Devices card, the whole card is the button (pointing hand). Its chevron
        // follows the label because the chart fills the top-right, and the glass brightens while hovered.
        let mut hot = [0.0f32; 5];
        let mut go = None;
        let links = [
            (CARD_GPU, Tab::Gpu, "card-gpu", "Open GPU"),
            (CARD_DISK, Tab::Storage, "card-storage", "Open Storage"),
            (CARD_NET, Tab::Network, "card-network", "Open Network"),
        ];
        for (i, tab, id, tip) in links {
            let resp = ui.interact(rs[i], Id::new(id), Sense::click());
            hot[i] = ui.ctx().animate_bool_with_time(Id::new(id).with("hot"), resp.hovered(), 0.16);
            if resp.hovered() {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            }
            if resp.on_hover_text(tip).clicked() {
                // Not drawn while the other tab shows: without this the glow would still be on when we come back.
                hot[i] = ui.ctx().animate_bool_with_time(Id::new(id).with("hot"), false, 0.0);
                go = Some((tab, rs[i]));
            }
        }

        // Each card: text column on the left and chart on the right, or the chart along the bottom when narrow.
        let text_block = |r: Rect, label: &str, value: (String, &str), sub: &[String], sub2: &[String], accent: glass::Rgb| -> Rect {
            let x = r.left() + 18.0;
            let lr = glass::caps(&p, pos2(x + 13.0, r.top() + 16.0), label, text2());
            let dot = pos2(x + 4.0, lr.center().y);
            glass::glow(&p, Rect::from_center_size(dot, vec2(8.0, 8.0)), 4.0, rgba(accent, 170), 10.0);
            p.circle_filled(dot, 3.5, glass::lerp_color(rgba(accent, 255), Color32::WHITE, 0.25));
            let w = r.width() - 30.0;
            if side {
                glass::big_value(&p, pos2(x - 1.0, r.top() + 34.0), &value.0, value.1, if r.width() >= 150.0 { 27.0 } else { 25.0 });
                p.galley(pos2(x, r.top() + 74.0), gpuui::fit(&p, sub, w, glass::font(12.5), text2()), text2());
                if !sub2.is_empty() {
                    p.galley(pos2(x, r.top() + 92.0), gpuui::fit(&p, sub2, w, glass::font(11.5), text3()), text3());
                }
            } else {
                // Stacked: one line under the value, then the chart.
                glass::big_value(&p, pos2(x - 1.0, r.top() + 31.0), &value.0, value.1, 22.0);
                p.galley(pos2(x, r.top() + 64.0), gpuui::fit(&p, sub, w, glass::font(12.5), text2()), text2());
            }
            lr
        };
        // "›" after a card's label: dim at rest, bright and nudged right while hovered.
        let link = |lr: Rect, hot: f32| {
            let c = pos2(lr.right() + 8.0 + 2.0 * hot, lr.center().y);
            glass::chevron(&p, c, 3.0, false, glass::lerp_color(text3(), TEXT, hot));
        };

        // Every card is lit from within by its graph: hue = graph color, intensity = load.
        let src = |c: Rect| pos2(c.center().x, c.bottom() - 6.0);
        let io: Vec<f32> = self.io_hist.iter().copied().collect();
        let io_max = io.iter().copied().fold(1024.0 * 1024.0, f32::max) * 1.15;
        let net: Vec<f32> = self.net_hist.iter().copied().collect();
        let net_max = net.iter().copied().fold(64.0 * 1024.0, f32::max) * 1.15;
        let pct = s.mem_used as f32 / s.mem_total.max(1) as f32 * 100.0;
        let g = gpu.primary();
        let g_util = g.map(|g| g.util).filter(|u| u.is_finite());
        let loads = [
            (glass::BLUE, s.cpu_total / 100.0),
            (gpuui::ACCENT, g_util.unwrap_or(0.0) / 100.0),
            (glass::PURPLE, pct / 100.0),
            (glass::ORANGE, io.last().copied().unwrap_or(0.0) / io_max),
            (glass::GREEN, net.last().copied().unwrap_or(0.0) / net_max),
        ];
        for ((r, (accent, load)), hot) in rs.iter().zip(loads).zip(hot) {
            glass::card_lit(&p, *r, 22.0, accent, (load + 0.35 * hot).min(1.0), src(card_split(*r, side).1));
        }

        // CPU
        let (t, c) = card_split(rs[CARD_CPU], side);
        let cores_used = s.cpu_total / 100.0 * s.logical as f32;
        let unit = match s.physical {
            Some(ph) if ph != s.logical => "threads",
            _ => "cores",
        };
        let cores = [format!("{:.1} of {} {unit} busy", cores_used, s.logical), format!("{:.1} of {} busy", cores_used, s.logical)];
        text_block(t, "CPU", (format!("{:.0}", s.cpu_total), "%"), &cores, &[s.cpu_brand.clone()], glass::BLUE);
        let cpu_hist: Vec<f32> = self.cpu_hist.iter().copied().collect();
        if side && c.width() >= 90.0 {
            let bars_h = 22.0;
            let spark = Rect::from_min_max(c.min, pos2(c.right(), c.bottom() - bars_h - 8.0));
            let bars = Rect::from_min_max(pos2(c.left(), c.bottom() - bars_h), c.max);
            glass::sparkline(&p, spark, &cpu_hist, 100.0, HIST, glass::BLUE);
            glass::core_bars(&p, bars, &s.per_core);
        } else {
            glass::sparkline(&p, c, &cpu_hist, 100.0, HIST, glass::BLUE);
        }

        // GPU: the primary GPU's load, its memory, then its name and temperature.
        let (t, c) = card_split(rs[CARD_GPU], side);
        let (value, sub, sub2) = gpu_card_text(&p, gpu, t.width() - 30.0, side);
        let lr = text_block(t, "GPU", value, &sub, &sub2, gpuui::ACCENT);
        link(lr, hot[CARD_GPU]);
        match g {
            Some(g) => gpuui::spark(&p, c, &g.util_hist, 100.0, gpuui::ACCENT),
            // A quiet baseline where the graph will be.
            None => {
                p.line_segment([pos2(c.left(), c.bottom() - 1.0), pos2(c.right(), c.bottom() - 1.0)], Stroke::new(1.0, white(16)));
            }
        }

        // Memory
        let (t, c) = card_split(rs[CARD_MEM], side);
        let of = format!("of {}", fmt::bytes(s.mem_total));
        text_block(
            t,
            "Memory",
            fmt::bytes_parts(s.mem_used),
            &[format!("{of} \u{b7} {pct:.0}%"), of],
            &[format!("{} free", fmt::bytes(s.mem_total.saturating_sub(s.mem_used)))],
            glass::PURPLE,
        );
        glass::sparkline(&p, c, &self.mem_hist.iter().copied().collect::<Vec<_>>(), 100.0, HIST, glass::PURPLE);

        // I/O
        let (t, c) = card_split(rs[CARD_DISK], side);
        let (rd, wr) = (fmt::rate(s.io_read_ps), fmt::rate(s.io_write_ps));
        let io_sub = if side {
            vec![format!("Read {rd}"), format!("R {rd}")]
        } else {
            vec![format!("R {rd} \u{b7} W {wr}"), format!("Read {rd}"), format!("R {rd}")]
        };
        let lr = text_block(
            t,
            "Disk & I/O",
            fmt::rate_parts(s.io_read_ps + s.io_write_ps),
            &io_sub,
            &[format!("Write {wr}"), format!("W {wr}")],
            glass::ORANGE,
        );
        link(lr, hot[CARD_DISK]);
        glass::sparkline(&p, c, &io, io_max, HIST, glass::ORANGE);

        // Network
        let (t, c) = card_split(rs[CARD_NET], side);
        let (down, up) = (format!("\u{2193} {}", fmt::rate(s.net_rx_ps)), format!("\u{2191} {}", fmt::rate(s.net_tx_ps)));
        let net_sub = if side { vec![down.clone()] } else { vec![format!("{down}  {up}"), down.clone()] };
        let lr = text_block(t, "Network", fmt::rate_parts(s.net_rx_ps + s.net_tx_ps), &net_sub, &[up], glass::GREEN);
        link(lr, hot[CARD_NET]);
        glass::sparkline(&p, c, &net, net_max, HIST, glass::GREEN);
        go
    }

    fn toolbar(&mut self, ui: &mut Ui, rect: Rect) {
        let p = ui.painter().clone();
        let search_id = Id::new("search");
        let focused = ui.ctx().memory(|m| m.has_focus(search_id));

        // Search capsule.
        let sw = (rect.width() * 0.34).clamp(220.0, 360.0);
        let sr = Rect::from_min_size(rect.min, vec2(sw, rect.height()));
        let r = sr.height() / 2.0;
        if focused {
            glass::glow(&p, sr.expand(1.0), r + 1.0, rgba(glass::BLUE, 95), 18.0);
        }
        let hot = if focused { 0.7 } else if ui.rect_contains_pointer(sr) { 0.35 } else { 0.0 };
        glass::capsule(&p, sr, hot, focused.then_some((glass::BLUE, 0.16)));
        glass::magnifier(&p, pos2(sr.left() + 18.0, sr.center().y), if focused { TEXT } else { text2() });
        let clear_w = if self.search.is_empty() { 12.0 } else { 32.0 };
        let te = Rect::from_min_max(pos2(sr.left() + 32.0, sr.center().y - 10.0), pos2(sr.right() - clear_w, sr.center().y + 10.0));
        ui.put(
            te,
            TextEdit::singleline(&mut self.search)
                .id(search_id)
                .frame(false)
                .margin(Margin::ZERO)
                .font(glass::font(13.5))
                .text_color(TEXT)
                .desired_width(te.width())
                .hint_text(RichText::new("Search name, PID, path or user").color(text3())),
        );
        if !self.search.is_empty() {
            let cr = Rect::from_center_size(pos2(sr.right() - 17.0, sr.center().y), vec2(20.0, 20.0));
            let resp = ui.interact(cr, Id::new("search-clear"), Sense::click());
            p.circle_filled(cr.center(), 8.0, white(if resp.hovered() { 70 } else { 40 }));
            let st = Stroke::new(1.3, Color32::from_black_alpha(190));
            let c = cr.center();
            p.line_segment([c + vec2(-3.0, -3.0), c + vec2(3.0, 3.0)], st);
            p.line_segment([c + vec2(-3.0, 3.0), c + vec2(3.0, -3.0)], st);
            if resp.clicked() {
                self.search.clear();
            }
        }

        // View switch.
        let vr = Rect::from_min_size(pos2(sr.right() + 12.0, rect.top() + 3.0), vec2(150.0, rect.height() - 6.0));
        let mut v = if self.view == View::List { 0 } else { 1 };
        if glass::segmented(ui, Id::new("view"), vr, &["List", "Tree"], &mut v) {
            self.view = if v == 0 { View::List } else { View::Tree };
            self.scroll_to = None;
        }

        // Right side: admin state + count.
        let mut right = rect.right();
        if self.is_admin {
            let br = Rect::from_min_size(pos2(right - 128.0, rect.top() + 4.0), vec2(128.0, rect.height() - 8.0));
            glass::glow(&p, br, br.height() / 2.0, rgba(glass::GREEN, 45), 14.0);
            glass::capsule(&p, br, 0.0, Some((glass::GREEN, 0.2)));
            p.text(br.center(), Align2::CENTER_CENTER, "Administrator", glass::font_sb(12.5), Color32::from_rgb(150, 235, 170));
            right = br.left() - 14.0;
        } else {
            let br = Rect::from_min_size(pos2(right - 170.0, rect.top() + 2.0), vec2(170.0, rect.height() - 4.0));
            if glass::pill_button(ui, Id::new("elevate"), br, "Run as administrator", Tone::Accent, false).clicked() {
                if win::relaunch_as_admin() {
                    ui.ctx().send_viewport_cmd(ViewportCommand::Close);
                } else {
                    self.notify("Elevation was cancelled", true);
                }
            }
            right = br.left() - 14.0;
        }
        if let Some(s) = &self.snap {
            let shown = self.visible_order.len();
            let label = if self.search.trim().is_empty() {
                format!("{} processes", s.procs.len())
            } else {
                format!("{shown} of {} processes", s.procs.len())
            };
            if right - vr.right() > 120.0 {
                p.text(pos2(right, rect.center().y), Align2::RIGHT_CENTER, label, glass::font(12.5), text2());
            }
        }
    }

    fn paint_icon(&self, painter: &Painter, r: Rect, p: &ProcInfo) {
        match p.exe.as_ref().and_then(|e| self.icons.get(e)) {
            Some(tex) => {
                painter.image(tex.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            }
            None => glass::monogram(painter, r, &p.name),
        }
    }

    fn header(&mut self, ui: &mut Ui, r: Rect, cols: &Cols) {
        let p = ui.painter().clone();
        let mut specs: Vec<(SortKey, &str, (f32, f32), bool)> = vec![(SortKey::Name, "Name", cols.name, false), (SortKey::Pid, "PID", cols.pid, true)];
        if let Some(u) = cols.user {
            specs.push((SortKey::User, "User", u, false));
        }
        specs.push((SortKey::Cpu, "CPU", cols.cpu, true));
        specs.push((SortKey::Mem, "Memory", cols.mem, true));
        if let Some(io) = cols.io {
            specs.push((SortKey::Io, "I/O", io, true));
        }
        let cy = r.center().y;
        for (key, label, (x0, x1), right) in specs {
            let hr = Rect::from_min_max(pos2(x0 - 4.0, r.top()), pos2(x1 + 4.0, r.bottom()));
            let resp = ui.interact(hr, Id::new(("hdr", label)), Sense::click());
            let active = self.sort == key;
            let col = if active {
                TEXT
            } else if resp.hovered() {
                white(215)
            } else {
                text2()
            };
            let tr = if right {
                p.text(pos2(x1, cy), Align2::RIGHT_CENTER, label, glass::font_sb(12.0), col)
            } else {
                p.text(pos2(x0, cy), Align2::LEFT_CENTER, label, glass::font_sb(12.0), col)
            };
            if active {
                let ax = if right { tr.left() - 8.0 } else { tr.right() + 8.0 };
                glass::sort_arrow(&p, pos2(ax, cy), self.desc, rgba(glass::BLUE, 255));
            }
            if resp.hovered() {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            }
            if resp.clicked() {
                if active {
                    self.desc = !self.desc;
                } else {
                    self.sort = key;
                    self.desc = matches!(key, SortKey::Cpu | SortKey::Mem | SortKey::Io);
                }
            }
        }
    }

    /// Rebuilds (filters + sorts) the rows only when the snapshot or a setting that shapes them
    /// changed, not on every hover or scroll frame.
    fn refresh_rows(&mut self, snap: &Arc<Snapshot>) {
        let fresh = self.rows_key.as_ref().is_some_and(|k| {
            Arc::ptr_eq(&k.snap, snap)
                && k.search == self.search
                && k.sort == self.sort
                && k.desc == self.desc
                && k.view == self.view
                && k.collapsed_gen == self.collapsed_gen
        });
        if fresh {
            return;
        }
        self.rows = self.build_rows(snap);
        self.visible_order = self.rows.iter().map(|r| snap.procs[r.idx].pid).collect();
        self.rows_key = Some(RowsKey {
            snap: snap.clone(),
            search: self.search.clone(),
            sort: self.sort,
            desc: self.desc,
            view: self.view,
            collapsed_gen: self.collapsed_gen,
        });
    }

    fn table(&mut self, ui: &mut Ui, rect: Rect, snap: &Arc<Snapshot>) {
        self.refresh_rows(snap);
        // Lent out for the frame (painting rows needs `&mut self`), then put back.
        let rows = std::mem::take(&mut self.rows);
        self.table_rows(ui, rect, snap, &rows);
        self.rows = rows;
    }

    fn table_rows(&mut self, ui: &mut Ui, rect: Rect, snap: &Arc<Snapshot>, rows: &[Row]) {
        if let Some(pid) = self.scroll_to_pid.take() {
            self.scroll_to = self.visible_order.iter().position(|&p| p == pid);
        }
        let cols = Cols::new(rect);
        let header = Rect::from_min_size(rect.min + vec2(0.0, 6.0), vec2(rect.width(), 28.0));
        self.header(ui, header, &cols);
        let p = ui.painter();
        p.line_segment(
            [pos2(rect.left() + 12.0, header.bottom() + 3.0), pos2(rect.right() - 12.0, header.bottom() + 3.0)],
            Stroke::new(1.0, white(20)),
        );
        let body = Rect::from_min_max(pos2(rect.left(), header.bottom() + 6.0), pos2(rect.right(), rect.bottom() - 6.0));

        if rows.is_empty() {
            let msg = if self.search.trim().is_empty() {
                "Reading processes…".to_owned()
            } else {
                format!("No processes match \u{201c}{}\u{201d}", self.search.trim())
            };
            ui.painter().text(body.center(), Align2::CENTER_CENTER, msg, glass::font(14.0), text2());
            return;
        }

        let sel_index = self.selected.and_then(|s| self.visible_order.iter().position(|&p| p == s));
        let mut area = ScrollArea::vertical().id_salt("procs").auto_shrink([false, false]);
        if let Some(target) = self.scroll_to.take() {
            let (offset, view_h) = self.scroll_state;
            let top = target as f32 * ROW_H;
            if top < offset {
                area = area.vertical_scroll_offset(top);
            } else if view_h > ROW_H && top + ROW_H > offset + view_h {
                area = area.vertical_scroll_offset(top + ROW_H - view_h);
            }
        }
        let sel_spring = Id::new("sel-spring");
        if sel_index.is_none() {
            glass::forget_spring(ui.ctx(), sel_spring);
        }
        let mem_total = snap.mem_total.max(1);
        let out = ui
            .scope_builder(UiBuilder::new().max_rect(body), |ui| {
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                area.show_rows(ui, ROW_H, rows.len(), |ui, range| {
                    let content_top = ui.cursor().top() - range.start as f32 * ROW_H;
                    let full_w = ui.available_width();
                    let left = ui.max_rect().left();
                    // Springy glass selection pill that slides between rows.
                    if let Some(si) = sel_index {
                        let (y, vel) = glass::spring(ui.ctx(), sel_spring, si as f32);
                        let stretch = (vel.abs() * 0.9).min(10.0);
                        let pill = Rect::from_min_size(
                            pos2(left + 4.0, content_top + y * ROW_H + 2.0 - stretch * 0.5),
                            vec2(full_w - 8.0, ROW_H - 4.0 + stretch),
                        );
                        let pr = ui.painter();
                        glass::glow(pr, pill, 12.0, rgba(glass::BLUE, 64), 22.0);
                        glass::material(
                            pr,
                            pill,
                            12.0,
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
                    for i in range {
                        let row = &rows[i];
                        let (r, resp) = ui.allocate_exact_size(vec2(full_w, ROW_H), Sense::click());
                        let proc_ = &snap.procs[row.idx];
                        let is_sel = Some(i) == sel_index;
                        self.paint_row(ui, r, &resp, row, proc_, &cols, is_sel, mem_total);
                        if resp.clicked() {
                            self.selected = Some(proc_.pid);
                        }
                        if resp.double_clicked() && self.view == View::Tree && row.has_kids {
                            self.toggle_collapse(proc_.pid, row.collapsed);
                        }
                    }
                })
            })
            .inner;
        self.scroll_state = (out.state.offset.y, out.inner_rect.height());
    }

    fn toggle_collapse(&mut self, pid: u32, collapsed: bool) {
        if collapsed {
            self.collapsed.remove(&pid);
        } else {
            self.collapsed.insert(pid);
        }
        self.collapsed_gen += 1;
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_row(&mut self, ui: &mut Ui, r: Rect, resp: &egui::Response, row: &Row, p: &ProcInfo, cols: &Cols, selected: bool, mem_total: u64) {
        let painter = ui.painter().clone();
        if resp.hovered() && !selected {
            glass::material(
                &painter,
                r.shrink2(vec2(4.0, 2.0)),
                12.0,
                &glass::Mat {
                    fill: (12, 5),
                    band: 5.0,
                    band_strength: 0.6,
                    rim: 0.45,
                    shadow: None,
                    spot: 26,
                    ..Default::default()
                },
            );
        }
        let cy = r.center().y;
        let main = if row.dim { text3() } else { TEXT };
        let mut x = cols.name.0 + row.depth as f32 * 16.0;
        if self.view == View::Tree {
            if row.has_kids {
                let cr = Rect::from_center_size(pos2(x + 5.0, cy), vec2(20.0, 24.0));
                let c = ui.interact(cr, Id::new(("chev", p.pid)), Sense::click());
                glass::chevron(&painter, cr.center(), 3.6, !row.collapsed, if c.hovered() { TEXT } else { text2() });
                if c.clicked() {
                    self.toggle_collapse(p.pid, row.collapsed);
                }
            }
            x += 16.0;
        }
        let icon = Rect::from_center_size(pos2(x + 10.0, cy), vec2(20.0, 20.0));
        self.paint_icon(&painter, icon, p);
        x += 30.0;
        let name_w = cols.name.1 - x - 6.0;
        let g = glass::elided(&painter, &p.name, name_w, glass::font(13.5), main);
        let name_end = x + g.size().x;
        painter.galley(pos2(x, cy - g.size().y / 2.0), g, main);
        if p.pid == self.my_pid && name_end + 60.0 < cols.name.1 {
            painter.text(pos2(name_end + 8.0, cy), Align2::LEFT_CENTER, "this app", glass::font(11.5), rgba(glass::TEAL, 200));
        } else if row.collapsed && name_end + 60.0 < cols.name.1 {
            painter.text(pos2(name_end + 8.0, cy), Align2::LEFT_CENTER, "group total", glass::font(11.0), text3());
        }

        let small = glass::font(12.5);
        painter.text(pos2(cols.pid.1, cy), Align2::RIGHT_CENTER, p.pid.to_string(), small.clone(), text2());
        if let Some((u0, u1)) = cols.user {
            let u = p.user.as_deref().unwrap_or("—");
            let g = glass::elided(&painter, u, u1 - u0, small.clone(), text2());
            painter.galley(pos2(u0, cy - g.size().y / 2.0), g, text2());
        }

        // CPU with a heat pill behind it.
        if row.cpu >= 0.5 {
            let pill = Rect::from_min_max(pos2(cols.cpu.0 + 8.0, cy - 11.0), pos2(cols.cpu.1 + 9.0, cy + 11.0));
            let a = (28.0 + (row.cpu / 30.0).min(1.0) * 120.0) as u8;
            let heat = glass::heat((row.cpu * 2.5).min(100.0));
            glass::glow(&painter, pill.shrink(1.0), 10.0, rgba(heat, (a as f32 * 0.85) as u8), 16.0);
            glass::gradient_rrect(&painter, pill, 11.0, rgba(heat, a), rgba(heat, (a as f32 * 0.55) as u8));
        }
        let cpu_col = if row.cpu < 0.05 { text3() } else { main };
        painter.text(pos2(cols.cpu.1, cy), Align2::RIGHT_CENTER, fmt::percent(row.cpu), small.clone(), cpu_col);

        let mem_share = row.mem as f32 / mem_total as f32;
        if mem_share > 0.02 {
            let pill = Rect::from_min_max(pos2(cols.mem.0 + 4.0, cy - 11.0), pos2(cols.mem.1 + 9.0, cy + 11.0));
            let a = (26.0 + (mem_share / 0.25).min(1.0) * 110.0) as u8;
            glass::glow(&painter, pill.shrink(1.0), 10.0, rgba(glass::PURPLE, (a as f32 * 0.85) as u8), 16.0);
            glass::gradient_rrect(&painter, pill, 11.0, rgba(glass::PURPLE, a), rgba(glass::PURPLE, (a as f32 * 0.55) as u8));
        }
        painter.text(pos2(cols.mem.1, cy), Align2::RIGHT_CENTER, fmt::bytes(row.mem), small.clone(), main);

        if let Some((_, i1)) = cols.io {
            let col = if row.io < 1.0 { text3() } else { main };
            painter.text(pos2(i1, cy), Align2::RIGHT_CENTER, fmt::rate(row.io), small, col);
        }
    }

    fn detail(&mut self, ui: &mut Ui, rect: Rect, snap: &Arc<Snapshot>) {
        let Some(pid) = self.selected else {
            return;
        };
        let Some(p) = snap.procs.iter().find(|p| p.pid == pid).cloned() else {
            return;
        };
        let inner = rect.shrink2(vec2(18.0, 16.0));
        let painter = ui.painter_at(rect);

        // Header.
        let icon_r = Rect::from_min_size(inner.min + vec2(0.0, 2.0), vec2(40.0, 40.0));
        self.paint_icon(&painter, icon_r, &p);
        let tx = icon_r.right() + 12.0;
        let g = glass::elided(&painter, &p.name, inner.right() - tx - 30.0, glass::font_sb(17.0), TEXT);
        painter.galley(pos2(tx, icon_r.top() - 1.0), g, TEXT);
        let sub = format!("PID {} · {}", p.pid, p.user.as_deref().unwrap_or("unknown user"));
        let g = glass::elided(&painter, &sub, inner.right() - tx - 4.0, glass::font(12.5), text2());
        painter.galley(pos2(tx, icon_r.top() + 23.0), g, text2());
        let close_r = Rect::from_center_size(pos2(inner.right() - 8.0, inner.top() + 10.0), vec2(24.0, 24.0));
        let close = ui.interact(close_r, Id::new("detail-close"), Sense::click());
        glass::close_glyph(&painter, close_r.center(), close.hovered());
        if close.clicked() {
            self.selected = None;
            return;
        }

        let has_kids = tasks::children(snap, &p).next().is_some();
        let btn_h = 32.0;
        let buttons_top = inner.bottom() - (btn_h * 2.0 + 8.0);
        let body = Rect::from_min_max(pos2(inner.left(), icon_r.bottom() + 16.0), pos2(inner.right() + 8.0, buttons_top - 12.0));
        if body.height() > 20.0 {
            ui.scope_builder(UiBuilder::new().max_rect(body), |ui| {
                ui.set_clip_rect(body.intersect(rect));
                ScrollArea::vertical()
                    .id_salt("detail-scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.detail_body(ui, &p, snap));
            });
        }

        // Actions.
        let row1 = Rect::from_min_size(pos2(inner.left(), buttons_top), vec2(inner.width(), btn_h));
        let row2 = Rect::from_min_size(pos2(inner.left(), buttons_top + btn_h + 8.0), vec2(inner.width(), btn_h));
        match &p.exe {
            Some(exe) => {
                if glass::pill_button(ui, Id::new("open-loc"), row1, "Open file location", Tone::Glass, false).clicked() {
                    win::open_location(exe);
                }
            }
            None => {
                let pr = ui.painter();
                glass::capsule(pr, row1, 0.0, None);
                pr.text(row1.center(), Align2::CENTER_CENTER, "Location hidden (needs admin)", glass::font(12.5), text3());
            }
        }
        let create = p.create;
        let (c_task, c_tree) = (self.armed_age(pid, create, false).is_some(), self.armed_age(pid, create, true).is_some());
        if let Some(c) = self.confirm {
            let left = CONFIRM_SECS - c.at.elapsed().as_secs_f32();
            if left > 0.0 {
                ui.ctx().request_repaint_after(Duration::from_secs_f32(left + 0.05));
            }
        }
        let (task_r, tree_r) = if has_kids {
            let half = (row2.width() - 8.0) / 2.0;
            (
                Rect::from_min_size(row2.min, vec2(half, btn_h)),
                Some(Rect::from_min_size(row2.min + vec2(half + 8.0, 0.0), vec2(half, btn_h))),
            )
        } else {
            (row2, None)
        };
        let label = if c_task { "Click again to end" } else { "End task" };
        let resp = glass::pill_button(ui, Id::new("end-task"), task_r, label, Tone::Danger, c_task);
        self.end_clicked(&resp, snap, pid, create, false);
        if let Some(tr) = tree_r {
            let label = if c_tree { "Confirm tree" } else { "End tree" };
            let resp = glass::pill_button(ui, Id::new("end-tree"), tr, label, Tone::Danger, c_tree);
            self.end_clicked(&resp, snap, pid, create, true);
        }
    }

    /// A click on End task / End tree arms it, confirms it, or (too soon after arming, or part
    /// of a double-click) is ignored.
    fn end_clicked(&mut self, resp: &egui::Response, snap: &Snapshot, pid: u32, create: i64, tree: bool) {
        if !resp.clicked() {
            return;
        }
        let multi = resp.double_clicked() || resp.triple_clicked();
        match confirm_click(self.armed_age(pid, create, tree), multi, confirm_min_secs()) {
            ConfirmClick::Act => self.end_process(snap, pid, create, tree),
            ConfirmClick::Arm => self.arm(pid, create, tree),
            ConfirmClick::Ignore => {}
        }
    }

    fn detail_body(&mut self, ui: &mut Ui, p: &ProcInfo, snap: &Snapshot) {
        let w = ui.available_width() - 8.0;
        let painter = ui.painter().clone();

        // CPU block with this process's own history.
        let (r, _) = ui.allocate_exact_size(vec2(w, 96.0), Sense::hover());
        glass::caps(&painter, r.min, "CPU", text2());
        glass::big_value(&painter, r.min + vec2(-1.0, 16.0), &format!("{:.1}", p.cpu), "%", 24.0);
        painter.text(
            pos2(r.right(), r.top() + 34.0),
            Align2::RIGHT_CENTER,
            format!("{:.2} cores", p.cores),
            glass::font_sb(13.0),
            if p.cores >= 1.0 { rgba(glass::heat((p.cpu * 2.5).min(100.0)), 255) } else { text2() },
        );
        if let Some(h) = self.proc_hist.get(&p.pid) {
            let vals: Vec<f32> = h.iter().copied().collect();
            let max = vals.iter().copied().fold(5.0, f32::max) * 1.2;
            let sr = Rect::from_min_max(pos2(r.left(), r.top() + 54.0), pos2(r.right(), r.bottom() - 2.0));
            glass::sparkline(&painter, sr, &vals, max, HIST, glass::BLUE);
        }
        ui.add_space(10.0);

        let divider = |ui: &mut Ui| {
            let (r, _) = ui.allocate_exact_size(vec2(w, 13.0), Sense::hover());
            ui.painter().line_segment([pos2(r.left(), r.center().y), pos2(r.right(), r.center().y)], Stroke::new(1.0, white(18)));
        };
        divider(ui);

        let now = win::now_unix();
        let parent = tasks::parent(snap, p);
        let kids = tasks::children(snap, p).count();
        let mut rows: Vec<(&str, String, Option<u32>)> = vec![
            ("Memory", fmt::bytes(p.mem), None),
            ("Disk read", fmt::rate(p.read_ps), None),
            ("Disk write", fmt::rate(p.write_ps), None),
            ("CPU time", fmt::duration(p.cpu_time_ms / 1000), None),
            ("Started", win::format_start(p.start_time), None),
            ("Running for", if p.start_time > 0 { fmt::duration(now.saturating_sub(p.start_time)) } else { "Unknown".into() }, None),
        ];
        match parent {
            Some(par) => rows.push(("Parent", format!("{} ({})", par.name, par.pid), Some(par.pid))),
            None => rows.push(("Parent", p.ppid.map_or("None".into(), |pp| format!("Exited ({pp})")), None)),
        }
        rows.push(("Children", kids.to_string(), None));
        for (k, v, link) in rows {
            let (r, resp) = ui.allocate_exact_size(vec2(w, 24.0), if link.is_some() { Sense::click() } else { Sense::hover() });
            painter.text(pos2(r.left(), r.center().y), Align2::LEFT_CENTER, k, glass::font(12.5), text2());
            let hot = link.is_some() && resp.hovered();
            let col = if link.is_some() { Color32::from_rgb(120, 190, 255) } else { TEXT };
            let g = glass::elided(&painter, &v, w * 0.62, glass::font_sb(12.5), col);
            let vx = r.right() - g.size().x;
            let gy = r.center().y - g.size().y / 2.0;
            let gw = g.size().x;
            painter.galley(pos2(vx, gy), g, col);
            if hot {
                painter.line_segment([pos2(vx, gy + 16.0), pos2(vx + gw, gy + 16.0)], Stroke::new(1.0, col));
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            }
            if let (Some(pp), true) = (link, resp.clicked()) {
                self.selected = Some(pp);
                if let Some(i) = self.visible_order.iter().position(|&x| x == pp) {
                    self.scroll_to = Some(i);
                }
            }
        }
        divider(ui);

        let block = |ui: &mut Ui, label: &str, text: &str, font: FontId, rows: usize| -> bool {
            let (lr, _) = ui.allocate_exact_size(vec2(w, 18.0), Sense::hover());
            glass::caps(&painter, lr.min, label, text2());
            let g = glass::wrapped(&painter, text, w, font, TEXT, rows);
            let (r, resp) = ui.allocate_exact_size(vec2(w, g.size().y + 4.0), Sense::click());
            if resp.hovered() {
                painter.rect_filled(r.expand(3.0), 6.0, white(10));
                ui.ctx().set_cursor_icon(CursorIcon::Copy);
            }
            painter.galley(r.min, g, TEXT);
            ui.add_space(10.0);
            if resp.clicked() {
                ui.ctx().copy_text(text.to_owned());
                return true;
            }
            false
        };
        let mut copied = None;
        if let Some(exe) = &p.exe {
            if block(ui, "Location", exe, glass::font(12.0), 4) {
                copied = Some("Path copied");
            }
        }
        if !p.cmd.trim().is_empty() {
            if block(ui, "Command line", &p.cmd, FontId::monospace(11.5), 10) {
                copied = Some("Command line copied");
            }
        }
        if p.exe.is_none() && p.cmd.trim().is_empty() {
            let g = glass::wrapped(
                &painter,
                "Windows hides this process's path and command line from non-admin apps. Run as administrator to see them.",
                w,
                glass::font(12.0),
                text3(),
                4,
            );
            let (r, _) = ui.allocate_exact_size(g.size(), Sense::hover());
            painter.galley(r.min, g, text3());
        }
        if let Some(msg) = copied {
            self.notify(msg, false);
        }
    }

    fn content(&mut self, ui: &mut Ui, rect: Rect) {
        let Some(snap) = self.snap.clone() else {
            glass::card(ui.painter(), rect, 22.0);
            ui.painter().text(rect.center(), Align2::CENTER_CENTER, "Reading processes…", glass::font(14.0), text2());
            return;
        };
        let target = if self.selected.is_some() { DETAIL_W.min(rect.width() * 0.45) } else { 0.0 };
        let dw = ui.ctx().animate_value_with_time(Id::new("detail-w"), target, 0.2);
        let gap = 12.0 * (dw / DETAIL_W).min(1.0);
        let table_rect = Rect::from_min_max(rect.min, pos2(rect.right() - dw - gap, rect.bottom()));
        glass::card(ui.painter(), table_rect, 22.0);
        self.table(ui, table_rect, &snap);
        if dw > 1.0 {
            let visible = Rect::from_min_max(pos2(rect.right() - dw, rect.top()), rect.max);
            glass::card(ui.painter(), visible, 22.0);
            // Content is laid out at full width and slides in from the right.
            let full = Rect::from_min_size(visible.min, vec2(target.max(dw), rect.height()));
            ui.scope_builder(UiBuilder::new().max_rect(full), |ui| {
                ui.set_clip_rect(visible);
                self.detail(ui, full, &snap);
            });
        }
    }

    fn toast_ui(&mut self, ui: &mut Ui, full: Rect) {
        let Some(t) = &self.toast else {
            return;
        };
        let age = t.at.elapsed().as_secs_f32();
        let life = if t.error { 4.5 } else { 2.6 };
        if age > life {
            self.toast = None;
            return;
        }
        let fade = (age / 0.18).min(1.0) * ((life - age) / 0.35).min(1.0);
        let rise = (1.0 - (age / 0.25).min(1.0)).powi(2) * 14.0;
        let p = ui.painter();
        let g = p.layout_no_wrap(t.text.clone(), glass::font_sb(13.0), TEXT);
        let size = vec2(g.size().x + 44.0, 38.0);
        let r = Rect::from_center_size(pos2(full.center().x, full.bottom() - 46.0 + rise), size);
        let tint = if t.error { glass::RED } else { glass::BLUE };
        glass::glow(p, r, 19.0, rgba(tint, (60.0 * fade) as u8), 22.0);
        glass::shadow(p, r, 19.0, 24, 6, (90.0 * fade) as u8);
        glass::gradient_rrect(p, r, 19.0, Color32::from_rgba_unmultiplied(44, 44, 60, (215.0 * fade) as u8), Color32::from_rgba_unmultiplied(26, 26, 38, (225.0 * fade) as u8));
        glass::gradient_rrect(p, r, 19.0, rgba(tint, (60.0 * fade) as u8), rgba(tint, (20.0 * fade) as u8));
        glass::lens_band(p, r, 19.0, 7.0, 1.2 * fade, Some((tint, 0.3)));
        glass::rim_tinted(p, r, 19.0, 1.2 * fade, Some((tint, 0.25)));
        let dot = pos2(r.left() + 20.0, r.center().y);
        glass::glow(p, Rect::from_center_size(dot, vec2(8.0, 8.0)), 4.0, rgba(tint, (170.0 * fade) as u8), 10.0);
        p.circle_filled(dot, 3.5, rgba(tint, (255.0 * fade) as u8));
        p.galley(pos2(r.left() + 32.0, r.center().y - g.size().y / 2.0), g, TEXT.gamma_multiply(fade));
        ui.ctx().request_repaint_after(Duration::from_millis(30));
    }

    fn resize_handles(&self, ui: &mut Ui, r: Rect) {
        let m = 6.0;
        let c = 14.0;
        let zones = [
            (Rect::from_min_max(pos2(r.left() + c, r.top()), pos2(r.right() - c, r.top() + m)), ResizeDirection::North, CursorIcon::ResizeVertical),
            (Rect::from_min_max(pos2(r.left() + c, r.bottom() - m), pos2(r.right() - c, r.bottom())), ResizeDirection::South, CursorIcon::ResizeVertical),
            (Rect::from_min_max(pos2(r.left(), r.top() + c), pos2(r.left() + m, r.bottom() - c)), ResizeDirection::West, CursorIcon::ResizeHorizontal),
            (Rect::from_min_max(pos2(r.right() - m, r.top() + c), pos2(r.right(), r.bottom() - c)), ResizeDirection::East, CursorIcon::ResizeHorizontal),
            (Rect::from_min_max(r.left_top(), r.left_top() + vec2(c, c)), ResizeDirection::NorthWest, CursorIcon::ResizeNwSe),
            (Rect::from_min_max(r.right_top() + vec2(-c, 0.0), r.right_top() + vec2(0.0, c)), ResizeDirection::NorthEast, CursorIcon::ResizeNeSw),
            (Rect::from_min_max(r.left_bottom() + vec2(0.0, -c), r.left_bottom() + vec2(c, 0.0)), ResizeDirection::SouthWest, CursorIcon::ResizeNeSw),
            (Rect::from_min_max(r.right_bottom() - vec2(c, c), r.right_bottom()), ResizeDirection::SouthEast, CursorIcon::ResizeNwSe),
        ];
        for (i, (zone, dir, cursor)) in zones.into_iter().enumerate() {
            let resp = ui.interact(zone, Id::new(("resize", i)), Sense::drag());
            if resp.hovered() || resp.dragged() {
                ui.ctx().set_cursor_icon(cursor);
            }
            if resp.drag_started() {
                ui.ctx().send_viewport_cmd(ViewportCommand::BeginResize(dir));
            }
        }
    }
}

impl eframe::App for GlassApp {
    fn clear_color(&self, _visuals: &Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn raw_input_hook(&mut self, _ctx: &Context, raw_input: &mut egui::RawInput) {
        if let Some(script) = &mut self.pointer_script {
            script.feed(raw_input);
        }
        // Here, not in update: egui reads presses when the frame begins, before update runs.
        if let Some((until, rect)) = self.nav_guard {
            let active = Instant::now() < until;
            guard_clicks(&mut raw_input.events, rect, active, &mut self.nav_guard_held);
            if !active && !self.nav_guard_held {
                self.nav_guard = None;
            }
        }
    }

    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        glass::set_intensity(self.settings.glow, self.settings.shine);
        self.pump(ctx);
        self.apply_ai(ctx);
        self.tick_diagnostics();
        self.handle_keys(ctx);
        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        let mut window = Rect::NOTHING;
        egui::CentralPanel::default().frame(egui::Frame::NONE).show(ctx, |ui| {
            let full = ui.max_rect();
            window = full;
            self.paint_backdrop(ui.painter(), full, maximized);
            let pad = 16.0;
            let title = Rect::from_min_max(full.min, pos2(full.right(), full.top() + TITLE_H));
            self.title_bar(ui, title, maximized);
            // Minimized: nothing is on screen, so the Network/Storage/GPU workers stop polling
            // (pings, LAN rescans, PDH, SMART, GPU counters) until the window is restored.
            let hidden = ctx.input(|i| i.viewport().minimized == Some(true));
            self.net.set_visible((!hidden && self.tab == Tab::Network).then_some(self.net_ui.page));
            self.stor.set_visible((!hidden && self.tab == Tab::Storage).then_some(self.stor_ui.page));
            self.gpu.set_visible(!hidden && self.tab == Tab::Processes, (!hidden && self.tab == Tab::Gpu).then_some(self.gpu_ui.page));
            self.mcp.frame(!hidden && self.tab == Tab::Ai, self.window_state(hidden));
            for (text, error) in self.stor.take_notices().into_iter().chain(self.mcp.take_notices()) {
                self.notify(text, error);
            }
            match self.tab {
                Tab::Processes => {
                    let cards = Rect::from_min_max(pos2(full.left() + pad, title.bottom() + 2.0), pos2(full.right() - pad, title.bottom() + 126.0));
                    let gpu = gpuui::scenario(self.gpu.view());
                    if let Some((tab, card)) = self.cards(ui, cards, &gpu) {
                        self.tab = tab;
                        let hold = win::double_click_secs().clamp(0.2, 1.0);
                        self.nav_guard = Some((Instant::now() + Duration::from_secs_f32(hold), card.expand(8.0)));
                    }
                    let toolbar = Rect::from_min_max(pos2(full.left() + pad, cards.bottom() + 14.0), pos2(full.right() - pad, cards.bottom() + 48.0));
                    self.toolbar(ui, toolbar);
                    let content = Rect::from_min_max(pos2(full.left() + pad, toolbar.bottom() + 12.0), pos2(full.right() - pad, full.bottom() - pad));
                    self.content(ui, content);
                }
                Tab::Network => {
                    let area = Rect::from_min_max(pos2(full.left() + pad, title.bottom() + 4.0), pos2(full.right() - pad, full.bottom() - pad));
                    self.network_tab(ui, area);
                }
                Tab::Storage => {
                    let area = Rect::from_min_max(pos2(full.left() + pad, title.bottom() + 4.0), pos2(full.right() - pad, full.bottom() - pad));
                    self.storage_tab(ui, area);
                }
                Tab::Gpu => {
                    let area = Rect::from_min_max(pos2(full.left() + pad, title.bottom() + 4.0), pos2(full.right() - pad, full.bottom() - pad));
                    let view = gpuui::scenario(self.gpu.view());
                    let view = gpuui::adopt_pids(view, || self.snap.as_ref().map(|s| busiest_pids(s, 8)).unwrap_or_default());
                    self.gpu_tab(ui, area, &view);
                }
                Tab::Ai => {
                    let area = Rect::from_min_max(pos2(full.left() + pad, title.bottom() + 4.0), pos2(full.right() - pad, full.bottom() - pad));
                    self.ai_tab(ui, area);
                }
            }
            self.toast_ui(ui, full);
            if !maximized {
                self.resize_handles(ui, full);
            }
        });
        self.settings_popover(ctx);
        // Over everything else, whatever tab is on screen: an AI app wants something that needs a yes.
        let view = self.mcp.view();
        let mut toasts = Vec::new();
        mcpui::request_card(ctx, window, &mut self.mcp_ui, &mut mcpui::Cx { hub: &self.mcp, view: &view, toasts: &mut toasts });
        for (text, error) in toasts {
            self.notify(text, error);
        }
        if let Some(s) = &mut self.snapper {
            s.tick(ctx);
        }
        if let Some(script) = &self.pointer_script {
            script.schedule(ctx);
        }
        if let Some((path, since, frames)) = &mut self.fps_log {
            *frames += 1;
            if since.elapsed() >= Duration::from_secs(5) {
                use std::io::Write;
                if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&*path) {
                    let _ = writeln!(f, "{} frames in {:.1} s", frames, since.elapsed().as_secs_f32());
                }
                *since = Instant::now();
                *frames = 0;
            }
        }
        if self.settings_dirty && !ctx.input(|i| i.pointer.any_down()) {
            self.settings.save();
            self.settings_dirty = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(x: f32, y: f32, pressed: bool) -> Event {
        Event::PointerButton { pos: pos2(x, y), button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE }
    }

    #[test]
    fn stat_cards_share_the_row() {
        // The Processes tab's card row at the smallest and the default window widths.
        for (w, side) in [(748.0, false), (968.0, false), (1168.0, true), (2168.0, true)] {
            let row = Rect::from_min_size(pos2(16.0, 50.0), vec2(w, 124.0));
            let (rs, s) = card_rects(row);
            assert_eq!(s, side, "{w}");
            assert!((rs[0].left() - row.left()).abs() < 0.01 && (rs[4].right() - row.right()).abs() < 0.01, "{w}: {rs:?}");
            for pair in rs.windows(2) {
                assert!((pair[1].left() - pair[0].right() - CARD_GAP).abs() < 0.01);
            }
            assert!(rs[CARD_CPU].width() > rs[CARD_GPU].width());
            // Text and chart stay inside their card and apart.
            for r in rs {
                let (t, c) = card_split(r, s);
                assert!(r.contains_rect(t) && r.contains_rect(c));
                if s {
                    assert!(c.left() > t.right() && c.width() >= 40.0, "{w}: {t:?} {c:?}");
                } else {
                    assert!(c.top() >= r.top() + 84.0, "chart under the sub line: {c:?}");
                }
            }
        }
    }

    #[test]
    fn five_tabs_fit_between_title_and_controls() {
        assert!(TABS.len() == TAB_LABELS.len() && TABS.len() == TAB_SHARES.len());
        // 780 px window: the title ends near x 150 and the controls start 272 px from the right.
        let bar = Rect::from_min_size(pos2(0.0, 0.0), vec2(780.0, 48.0));
        let t = tabs_rect(bar, 166.0, 780.0 - 288.0);
        assert!(t.left() >= 166.0 - 0.01 && t.right() <= 780.0 - 288.0 + 0.01 && t.width() >= 300.0);
        // Room for each label (about 7 px a letter) and for the badge beside "AI".
        let segs = glass::segments(t, &TAB_SHARES);
        for (s, label) in segs.iter().zip(TAB_LABELS) {
            assert!(s.width() >= label.len() as f32 * 7.0 + 14.0, "{label}: {}", s.width());
        }
        assert!(segs[4].width() / 2.0 >= 27.0, "the badge ends 26.5 px right of the middle: {}", segs[4].width());
        assert!((segs[4].right() - t.right()).abs() < 0.01);
        // Wide windows: centered, 95 px a tab on average.
        let bar = Rect::from_min_size(pos2(0.0, 0.0), vec2(1600.0, 48.0));
        let t = tabs_rect(bar, 230.0, 1600.0 - 288.0);
        assert_eq!(t.width(), 474.0);
        assert!((t.center().x - 800.0).abs() < 0.01);
    }

    #[test]
    fn ai_changes_stay_within_the_sliders() {
        let now = Settings { transparency: 0.2, glow: 0.3, shine: 0.4, ambient: 0.5, frosted: false };
        assert!(changed_look(now, mcp::LookChange::default()) == now, "nothing asked, nothing changed");
        let wild = mcp::LookChange { transparency: Some(9.0), glow: Some(-1.0), frosted: Some(true), ..Default::default() };
        assert!(changed_look(now, wild) == Settings { transparency: 1.0, glow: 0.0, frosted: true, ..now });
        // Reset and something else at once: everything as it came, but for that.
        let both = mcp::LookChange { reset: true, shine: Some(2.0), ..Default::default() };
        assert!(changed_look(now, both) == Settings { shine: 2.0, ..Settings::default() });
    }

    #[test]
    fn card_guard_drops_the_rest_of_a_double_click() {
        let card = Rect::from_min_max(pos2(100.0, 50.0), pos2(300.0, 170.0));
        let mut held = false;
        // Second press of a double-click on the card: dropped, and so is its release (a frame later).
        let mut ev = vec![Event::PointerMoved(pos2(150.0, 90.0)), press(150.0, 90.0, true)];
        guard_clicks(&mut ev, card, true, &mut held);
        assert_eq!(ev, vec![Event::PointerMoved(pos2(150.0, 90.0))]);
        assert!(held);
        let mut ev = vec![press(150.0, 90.0, false)];
        guard_clicks(&mut ev, card, false, &mut held); // the guard may have expired meanwhile
        assert!(ev.is_empty());
        assert!(!held);
        // Elsewhere, or once the guard has expired, clicks go through untouched.
        let mut ev = vec![press(400.0, 90.0, true), press(400.0, 90.0, false)];
        guard_clicks(&mut ev, card, true, &mut held);
        assert_eq!(ev.len(), 2);
        let mut ev = vec![press(150.0, 90.0, true), press(150.0, 90.0, false)];
        guard_clicks(&mut ev, card, false, &mut held);
        assert_eq!(ev.len(), 2);
        // Other buttons are never touched.
        let mut ev = vec![Event::PointerButton { pos: pos2(150.0, 90.0), button: PointerButton::Secondary, pressed: true, modifiers: Modifiers::NONE }];
        guard_clicks(&mut ev, card, true, &mut held);
        assert_eq!(ev.len(), 1);
        assert!(!held);
    }

    #[test]
    fn pointer_script_parses_strictly_and_in_time_order() {
        let s = PointerScript::parse("click:10,20@5; hover:1,2@1;clik:3,3@2;hover:1,1@inf;hover:1,1@nan;hover:x,1@1;Click: 7 , 8 @ 3").unwrap();
        let steps: Vec<_> = s.steps.iter().map(|&(at, click, p)| (at, click, p.x, p.y)).collect();
        assert_eq!(steps, vec![(1.0, false, 1.0, 2.0), (3.0, true, 7.0, 8.0), (5.0, true, 10.0, 20.0)]);
        assert!(PointerScript::parse("nonsense").is_none());
        assert!(PointerScript::parse("hover:1,1@-1").is_none());
    }

    #[test]
    fn confirm_needs_a_deliberate_second_click() {
        let min = CONFIRM_MIN_SECS;
        // Not armed (or expired): any click arms, even one egui counts as a double-click.
        assert_eq!(confirm_click(None, false, min), ConfirmClick::Arm);
        assert_eq!(confirm_click(None, true, min), ConfirmClick::Arm);
        // The second click of a double-click lands ~100-300 ms after arming: ignored, not re-armed.
        assert_eq!(confirm_click(Some(0.0), false, min), ConfirmClick::Ignore);
        assert_eq!(confirm_click(Some(0.2), true, min), ConfirmClick::Ignore);
        assert_eq!(confirm_click(Some(0.449), false, min), ConfirmClick::Ignore);
        // A double-click is never a confirmation, however late.
        assert_eq!(confirm_click(Some(2.0), true, min), ConfirmClick::Ignore);
        // A separate click after the minimum confirms.
        assert_eq!(confirm_click(Some(0.45), false, min), ConfirmClick::Act);
        assert_eq!(confirm_click(Some(3.9), false, min), ConfirmClick::Act);
        // The system double-click time raises the minimum (clamped to 1 s).
        assert_eq!(confirm_click(Some(0.6), false, 0.7), ConfirmClick::Ignore);
        let m = confirm_min_secs();
        assert!((CONFIRM_MIN_SECS..=1.0).contains(&m), "{m}");
    }

    #[test]
    fn name_order_matches_lowercased_strings() {
        let names = ["svchost.exe", "Svchost.exe", "a", "B", "ab", "Ä", "ä", "İx", "ix", "zz", "", "Code.exe", "code"];
        let lower = |s: &str| s.chars().flat_map(char::to_lowercase).collect::<String>();
        for a in names {
            for b in names {
                let fast = a.chars().flat_map(char::to_lowercase).cmp(b.chars().flat_map(char::to_lowercase));
                assert_eq!(fast, lower(a).cmp(&lower(b)), "{a} vs {b}");
            }
        }
    }
}
