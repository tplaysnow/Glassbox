//! The lab: this app with its own clock and a made-up PC, so that two programs can be compared frame by frame
//! (see bloodbox's PORTING.md, "The lab protocol"). Only the reference copy has this; nothing here runs unless
//! GLASSBOX_LAB is set.

pub mod data;
pub mod dump;
pub mod net;
pub mod stor;
pub mod sys;

use std::collections::VecDeque;
use std::io::Write;
use std::ops::{Add, AddAssign, Sub};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use egui::{pos2, vec2, Event, Key, Modifiers, MouseWheelUnit, PointerButton, Pos2};

pub struct Lab {
    dir: PathBuf,
    /// Every frame is exactly this long, in seconds.
    step: f64,
    shots: Vec<u64>,
    log: bool,
    zero: std::time::Instant,
}

fn var(k: &str) -> Option<String> {
    std::env::var(k).ok()
}

fn lab() -> Option<&'static Lab> {
    static LAB: OnceLock<Option<Lab>> = OnceLock::new();
    LAB.get_or_init(|| {
        let dir = PathBuf::from(var("GLASSBOX_LAB")?);
        let _ = std::fs::create_dir_all(&dir);
        let shots = var("GLASSBOX_LAB_SHOTS").unwrap_or_default().split(',').filter_map(|n| n.trim().parse().ok()).collect();
        Some(Lab {
            dir,
            step: var("GLASSBOX_LAB_STEP").and_then(|s| s.trim().parse().ok()).unwrap_or(0.016666668),
            shots,
            log: var("GLASSBOX_LAB_LOG").is_some(),
            // Far enough from the start of the clock for ages of days.
            zero: std::time::Instant::now() + Duration::from_secs(30 * 86_400),
        })
    })
    .as_ref()
}

pub fn on() -> bool {
    lab().is_some()
}

/// A word of GLASSBOX_LAB_DATA: `fresh` (nothing read yet, as right after the start), `empty`, `error`, `admin`.
pub fn data_is(word: &str) -> bool {
    static WORDS: OnceLock<String> = OnceLock::new();
    WORDS.get_or_init(|| var("GLASSBOX_LAB_DATA").unwrap_or_default()).split(',').any(|w| w.trim() == word)
}

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ------------------------------------------------------------------ the clock

/// The frame being made. The first one is 0.
static FRAME: AtomicU64 = AtomicU64::new(0);
static STARTED: AtomicU64 = AtomicU64::new(0);

/// Seconds on the lab's clock: `frame * step`.
pub fn now() -> f64 {
    FRAME.load(Ordering::Relaxed) as f64 * lab().map_or(0.0, |l| l.step)
}

/// The moment `secs` on the lab's clock (it may be before the start), to the nanosecond.
pub fn at(secs: f64) -> Instant {
    let zero = lab().map_or_else(std::time::Instant::now, |l| l.zero);
    let d = Duration::from_nanos((secs.abs() * 1e9).round() as u64);
    Instant(if secs < 0.0 { zero - d } else { zero + d })
}

/// Seconds since 1970 on the lab's clock.
pub fn unix() -> u64 {
    data::UNIX + now() as u64
}

/// `std::time::Instant`, which in the lab follows the lab's clock.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Instant(std::time::Instant);

impl Instant {
    pub fn now() -> Self {
        if on() { at(now()) } else { Self(std::time::Instant::now()) }
    }
    pub fn elapsed(&self) -> Duration {
        Self::now().0.saturating_duration_since(self.0)
    }
    #[allow(dead_code)]
    pub fn duration_since(&self, t: Self) -> Duration {
        self.0.duration_since(t.0)
    }
    #[allow(dead_code)]
    pub fn saturating_duration_since(&self, t: Self) -> Duration {
        self.0.saturating_duration_since(t.0)
    }
    #[allow(dead_code)]
    pub fn checked_duration_since(&self, t: Self) -> Option<Duration> {
        self.0.checked_duration_since(t.0)
    }
    pub fn checked_sub(&self, d: Duration) -> Option<Self> {
        self.0.checked_sub(d).map(Self)
    }
}

impl Add<Duration> for Instant {
    type Output = Self;
    fn add(self, d: Duration) -> Self {
        Self(self.0 + d)
    }
}

impl AddAssign<Duration> for Instant {
    fn add_assign(&mut self, d: Duration) {
        self.0 += d;
    }
}

impl Sub<Duration> for Instant {
    type Output = Self;
    fn sub(self, d: Duration) -> Self {
        Self(self.0 - d)
    }
}

impl Sub for Instant {
    type Output = Duration;
    fn sub(self, t: Self) -> Duration {
        self.0 - t.0
    }
}

// ------------------------------------------------------------------ numbers both languages work out alike

/// A smooth wave from -1 to 1 with period 1, made of plain arithmetic: every language gets the same bits.
pub fn wave(x: f64) -> f64 {
    let p = x - x.floor();
    if p < 0.5 { 16.0 * p * (0.5 - p) } else { -16.0 * (p - 0.5) * (1.0 - p) }
}

/// Noise from 0 up to 1 for step `k` of series `seed`.
pub fn noise(seed: u64, k: i64) -> f64 {
    let mut h = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (k as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
    h ^= h >> 30;
    h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94D0_49BB_1331_11EB);
    h ^= h >> 31;
    (h >> 11) as f64 / 9_007_199_254_740_992.0
}

// ------------------------------------------------------------------ the pointer script

enum Step {
    Hover(Pos2),
    Click(Pos2),
    Down(Pos2),
    Up(Pos2),
    Wheel(Pos2, f32, Modifiers),
    Key(Key, Modifiers),
    Text(String),
    Ime(egui::ImeEvent),
    SecondClick(Pos2),
}

struct Script {
    steps: VecDeque<(f32, Step)>,
    /// What ends a click or a key press, at the start of the next frame.
    after: Option<Event>,
}

/// GLASSBOX_POINTER, on the lab's clock and with more kinds of steps than the app's own reader knows. What can't
/// be read is dropped.
fn script(spec: &str) -> Script {
    let mut steps: Vec<(f32, Step)> = spec
        .split(';')
        .filter_map(|s| {
            let (kind, rest) = s.trim().split_once(':')?;
            let (what, at) = rest.rsplit_once('@')?;
            let at: f32 = at.trim().parse().ok()?;
            let nums: Vec<f32> = what.split(',').filter_map(|v| v.trim().parse().ok()).filter(|v: &f32| v.is_finite()).collect();
            let xy = || (nums.len() == 2).then(|| pos2(nums[0], nums[1]));
            let kind = kind.trim().to_ascii_lowercase();
            let held = if kind.starts_with("ctrl") { Modifiers::CTRL | Modifiers::COMMAND } else if kind.starts_with("shift") { Modifiers::SHIFT } else { Modifiers::NONE };
            let step = match kind.as_str() {
                "hover" => Step::Hover(xy()?),
                "click" => Step::Click(xy()?),
                "down" => Step::Down(xy()?),
                "up" => Step::Up(xy()?),
                "wheel" | "ctrlwheel" | "shiftwheel" if nums.len() == 3 => Step::Wheel(pos2(nums[0], nums[1]), nums[2], held),
                "key" | "ctrlkey" | "shiftkey" => Step::Key(Key::from_name(what.trim())?, held),
                "text" => Step::Text(what.to_owned()),
                "preedit" => Step::Ime(egui::ImeEvent::Preedit(what.to_owned())),
                "commit" => Step::Ime(egui::ImeEvent::Commit(what.to_owned())),
                "ime" => Step::Ime(if what == "on" { egui::ImeEvent::Enabled } else { egui::ImeEvent::Disabled }),
                "rclick" => Step::SecondClick(xy()?),
                _ => return None,
            };
            (0.0..=3600.0).contains(&at).then_some((at, step))
        })
        .collect();
    steps.sort_by(|a, b| a.0.total_cmp(&b.0));
    Script { steps: steps.into(), after: None }
}

impl Script {
    /// The steps due at `now`. A press, a release and a key each end their frame, so that egui sees what a hand
    /// would have done; what else is due follows in the next frames.
    fn feed(&mut self, now: f32, out: &mut Vec<Event>) {
        let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        let key = |key, pressed, modifiers| Event::Key { key, physical_key: None, pressed, repeat: false, modifiers };
        out.extend(self.after.take());
        while self.steps.front().is_some_and(|s| s.0 <= now) {
            match self.steps.pop_front().unwrap().1 {
                Step::Hover(p) => out.push(Event::PointerMoved(p)),
                Step::Wheel(p, dy, modifiers) => {
                    out.push(Event::PointerMoved(p));
                    out.push(Event::MouseWheel { unit: MouseWheelUnit::Point, delta: vec2(0.0, dy), modifiers });
                }
                Step::Text(t) => out.push(Event::Text(t)),
                Step::Ime(e) => out.push(Event::Ime(e)),
                Step::SecondClick(pos) => {
                    let b = |pressed| Event::PointerButton { pos, button: PointerButton::Secondary, pressed, modifiers: Modifiers::NONE };
                    out.extend([Event::PointerMoved(pos), b(true)]);
                    self.after = Some(b(false));
                    break;
                }
                Step::Click(p) => {
                    out.extend([Event::PointerMoved(p), button(p, true)]);
                    self.after = Some(button(p, false));
                    break;
                }
                Step::Down(p) => {
                    out.extend([Event::PointerMoved(p), button(p, true)]);
                    break;
                }
                Step::Up(p) => {
                    out.extend([Event::PointerMoved(p), button(p, false)]);
                    break;
                }
                Step::Key(k, held) => {
                    out.push(key(k, true, held));
                    self.after = Some(key(k, false, held));
                    break;
                }
            }
        }
    }
}

// ------------------------------------------------------------------ frames

static SCRIPT: Mutex<Option<Script>> = Mutex::new(None);
/// The line of `frames.txt` for the frame being made; a frame's second pass replaces the first one's.
static LINE: Mutex<Option<String>> = Mutex::new(None);
static LOG: Mutex<Option<std::io::BufWriter<std::fs::File>>> = Mutex::new(None);

/// The window of a lab run: far off the screen, never in the way, never in front.
pub fn window(v: egui::ViewportBuilder) -> egui::ViewportBuilder {
    if on() { v.with_position([-6000.0, 60.0]).with_active(false).with_taskbar(false) } else { v }
}

/// Once, when the app is made.
pub fn start(ctx: &egui::Context) {
    let Some(l) = lab() else { return };
    *lock(&SCRIPT) = Some(script(&var("GLASSBOX_POINTER").unwrap_or_default()));
    if l.log {
        *lock(&LOG) = std::fs::File::create(l.dir.join("frames.txt")).ok().map(std::io::BufWriter::new);
    }
    ctx.add_plugin(Camera(ctx.clone()));
}

/// GLASSBOX_LAB_SCALE=1.5: as if the screen were scaled to 150 %.
pub fn scale() -> f32 {
    static SCALE: OnceLock<f32> = OnceLock::new();
    *SCALE.get_or_init(|| var("GLASSBOX_LAB_SCALE").and_then(|s| s.trim().parse().ok()).unwrap_or(1.0))
}

/// First thing in `raw_input_hook`: the next frame's time, and the script's events in place of real ones.
pub fn begin_frame(ctx: &egui::Context, raw: &mut egui::RawInput) {
    let Some(l) = lab() else { return };
    write_line();
    if STARTED.fetch_add(1, Ordering::Relaxed) > 0 {
        FRAME.fetch_add(1, Ordering::Relaxed);
    }
    let t = now();
    raw.time = Some(t);
    // The real window is on a screen at 100 %.
    if let Some(r) = raw.screen_rect {
        let zoom = ctx.zoom_factor();
        raw.screen_rect = Some(egui::Rect::from_min_size(r.min, (r.size() * zoom).round() / (zoom * scale())));
    }
    raw.predicted_dt = l.step as f32;
    raw.focused = true;
    raw.modifiers = Modifiers::NONE;
    raw.hovered_files.clear();
    raw.dropped_files.clear();
    raw.system_theme = Some(egui::Theme::Dark);
    raw.events.clear();
    for v in raw.viewports.values_mut() {
        let ppp = Some(scale());
        *v = egui::ViewportInfo { native_pixels_per_point: ppp, minimized: Some(false), maximized: Some(var("GLASSBOX_LAB_MAXIMIZED").is_some()), fullscreen: Some(false), focused: Some(true), ..Default::default() };
    }
    if let Some(s) = lock(&SCRIPT).as_mut() {
        s.feed(t as f32, &mut raw.events);
    }
    sys::tick();
}

/// GLASSBOX_LAB_TEXT=<file>: instead of the app, a sheet of texts. A line of the file is
/// `<frame>|<R, S or M>|<size>|<x>|<y>|<width, or 0 for one row>|<rows>|<text>`.
pub fn sheet(ctx: &egui::Context) -> bool {
    static TEXT: OnceLock<Option<String>> = OnceLock::new();
    let Some(text) = TEXT.get_or_init(|| std::fs::read_to_string(var("GLASSBOX_LAB_TEXT")?).ok()) else { return false };
    let frame = FRAME.load(Ordering::Relaxed);
    let p = ctx.layer_painter(egui::LayerId::background());
    for line in text.lines() {
        let f: Vec<&str> = line.splitn(8, '|').collect();
        if f.len() < 8 || f[0].parse() != Ok(frame) { continue }
        let n = |i: usize| f[i].parse::<f32>().unwrap_or(0.0);
        let family = match f[1] { "R" => egui::FontFamily::Proportional, "M" => egui::FontFamily::Monospace, _ => crate::glass::semibold() };
        let font = egui::FontId::new(n(2), family);
        if n(5) == 0.0 {
            p.text(pos2(n(3), n(4)), egui::Align2::LEFT_TOP, f[7], font, egui::Color32::WHITE);
        } else {
            let mut job = egui::text::LayoutJob::simple(f[7].to_owned(), font, egui::Color32::WHITE, n(5));
            job.wrap.max_rows = n(6) as usize;
            let g = ctx.fonts_mut(|x| x.layout_job(job));
            p.galley(pos2(n(3), n(4)), g, egui::Color32::WHITE);
        }
    }
    true
}

/// Last thing in `update`: the next frame follows at once, without egui knowing (its repaint times stay what the
/// app asked for).
pub fn next_frame(hwnd: Option<isize>) {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn PostMessageW(hwnd: *mut std::ffi::c_void, msg: u32, w: usize, l: isize) -> i32;
        fn PeekMessageW(msg: *mut u64, hwnd: *mut std::ffi::c_void, min: u32, max: u32, remove: u32) -> i32;
    }
    const WM_PAINT: u32 = 0x000F;
    /// Look only at posted messages: the paint going on now would be found too.
    const PM_QS_POSTMESSAGE: u32 = 0x0098_0000;
    let (true, Some(h)) = (on(), hwnd) else { return };
    let mut msg = [0u64; 8];
    // SAFETY: our own window, and a buffer larger than MSG (48 bytes).
    unsafe {
        if PeekMessageW(msg.as_mut_ptr(), h as *mut _, WM_PAINT, WM_PAINT, PM_QS_POSTMESSAGE) == 0 {
            PostMessageW(h as *mut _, WM_PAINT, 0, 0);
        }
    }
}

fn write_line() {
    if let (Some(line), Some(f)) = (lock(&LINE).take(), lock(&LOG).as_mut()) {
        let _ = writeln!(f, "{line}");
    }
}

/// Sees every frame on its way to the screen: takes its picture, notes what it is made of, and keeps what it wants
/// from the PC (clipboard, browser, window moves) from happening.
struct Camera(egui::Context);

impl egui::Plugin for Camera {
    fn debug_name(&self) -> &'static str {
        "lab"
    }

    fn output_hook(&mut self, out: &mut egui::FullOutput) {
        let Some(l) = lab() else { return };
        let frame = FRAME.load(Ordering::Relaxed);
        out.platform_output.commands.clear();
        out.platform_output.ime = None;
        let mut after = Duration::MAX;
        for v in out.viewport_output.values_mut() {
            v.commands.clear();
            after = after.min(v.repaint_delay);
        }
        if l.log {
            let (mut verts, mut inds, mut calls) = (0, 0, 0);
            for p in self.0.tessellate(out.shapes.clone(), out.pixels_per_point) {
                if let egui::epaint::Primitive::Mesh(m) = p.primitive {
                    verts += m.vertices.len();
                    inds += m.indices.len();
                    calls += 1;
                }
            }
            // -1: nothing asked for another frame.
            let after = if after == Duration::MAX { "-1".to_owned() } else { format!("{:.6}", after.as_secs_f64()) };
            *lock(&LINE) = Some(format!("{frame} {verts} {inds} {calls} {after}"));
        }
        if l.shots.contains(&frame) && var("GLASSBOX_LAB_VERTICES").is_some() {
            // Every corner of every triangle: x, y, u, v (as the painter gets them), colour.
            let mut b = Vec::new();
            for p in self.0.tessellate(out.shapes.clone(), out.pixels_per_point) {
                if let egui::epaint::Primitive::Mesh(m) = p.primitive {
                    for v in &m.vertices {
                        for f in [v.pos.x, v.pos.y, v.uv.x, v.uv.y] { b.extend_from_slice(&f.to_le_bytes()); }
                        b.extend_from_slice(&v.color.to_array());
                    }
                }
            }
            let _ = std::fs::write(l.dir.join(format!("f{frame}.vtx")), b);
        }
        if l.shots.contains(&frame) {
            let all = egui::Rect::from_min_size(Pos2::ZERO, vec2(1.0, 1.0));
            let shoot = eframe::egui_glow::CallbackFn::new(move |info, painter| shoot(frame, info.screen_size_px, painter));
            let callback = egui::Shape::Callback(egui::PaintCallback { rect: all, callback: Arc::new(shoot) });
            out.shapes.push(egui::epaint::ClippedShape { clip_rect: egui::Rect::EVERYTHING, shape: callback });
        }
    }
}

/// Everything of `frame` is drawn: read it back, exactly as the app's own screenshot does. The last one ends the run.
fn shoot(frame: u64, [w, h]: [u32; 2], painter: &eframe::egui_glow::Painter) {
    use eframe::glow::HasContext;
    let Some(l) = lab() else { return };
    let row = w as usize * 4;
    let mut px = vec![0u8; row * h as usize];
    // SAFETY: the painter's context is current while it paints, and the buffer holds w * h RGBA pixels.
    unsafe {
        let gl = painter.gl();
        gl.read_pixels(0, 0, w as i32, h as i32, eframe::glow::RGBA, eframe::glow::UNSIGNED_BYTE, eframe::glow::PixelPackData::Slice(Some(&mut px)));
    }
    let mut out = Vec::with_capacity(px.len() + 8);
    out.extend_from_slice(&w.to_le_bytes());
    out.extend_from_slice(&h.to_le_bytes());
    for r in px.chunks_exact(row).rev() {
        out.extend_from_slice(r);
    }
    let _ = std::fs::write(l.dir.join(format!("f{frame}.rgba")), out);
    if l.shots.iter().all(|s| *s <= frame) {
        write_line();
        *lock(&LOG) = None; // written out when it is dropped
        std::process::exit(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wave_and_the_noise_stay_in_range() {
        for i in -400..400 {
            let x = i as f64 * 0.037;
            assert!((-1.0..=1.0).contains(&wave(x)));
            assert!((wave(x) - wave(x + 3.0)).abs() < 1e-9);
            assert!((0.0..1.0).contains(&noise(7, i)));
        }
        assert_eq!((wave(0.0), wave(0.25), wave(0.5), wave(0.75)), (0.0, 1.0, 0.0, -1.0));
        assert_ne!(noise(1, 5), noise(2, 5));
    }

    #[test]
    fn a_script_gives_each_press_its_own_frame() {
        let mut s = script("click:10,20@1;hover:5,5@1;wheel:1,2,-30@2;key:Escape@3;text:ab,c@3;down:1,1@4;up:9,9@4;hover:x,1@5;nope:1,1@0");
        assert_eq!(s.steps.len(), 7);
        let mut frame = |t: f32| {
            let mut e = Vec::new();
            s.feed(t, &mut e);
            e
        };
        assert!(frame(0.99).is_empty());
        assert!(matches!(frame(1.0)[..], [Event::PointerMoved(_), Event::PointerButton { pressed: true, .. }]));
        assert!(matches!(frame(1.02)[..], [Event::PointerButton { pressed: false, .. }, Event::PointerMoved(_)]));
        assert!(matches!(frame(2.0)[..], [Event::PointerMoved(_), Event::MouseWheel { .. }]));
        assert!(matches!(frame(3.0)[..], [Event::Key { pressed: true, .. }]));
        assert!(matches!(&frame(3.02)[..], [Event::Key { pressed: false, .. }, Event::Text(t)] if t == "ab,c"));
        assert!(matches!(frame(4.0)[..], [Event::PointerMoved(_), Event::PointerButton { pressed: true, .. }]));
        assert!(matches!(frame(4.02)[..], [Event::PointerMoved(_), Event::PointerButton { pressed: false, .. }]));
    }
}
