//! GPU backend: a hub that owns a background worker sampling every real GPU (utilization per engine,
//! memory, sensors) and, while the GPU tab's Processes page is visible, the processes using them.
//! The UI reads cheap snapshots via [`GpuHub::view`]. The worker samples only while something GPU-related
//! is on screen ([`GpuHub::set_visible`]) and follows the app's refresh speed ([`GpuHub::set_interval_ms`]).
//!
//! Where the numbers come from: the adapter list, engine busy time and memory from Windows' kernel graphics
//! interface (`kmt`, what Task Manager uses); NVIDIA sensors from the driver's NVML (`nvml`); other GPUs'
//! sensors from Windows' own performance data when the driver reports it; per-process use from Windows' GPU
//! performance counters (`procs`). Between samples, and whenever nothing GPU-related is on screen, the
//! worker blocks on a condition variable and costs nothing.

pub mod kmt;
pub mod model;
pub mod nvml;
pub mod procs;

pub use model::{Engine, GPage, Gpu, GpuKind, GpuProc, GpuView, Sensors, Vendor, HIST};

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::demand::Demand;

const NO_GPU: &str = "Windows didn't report any GPUs.";
/// Check this often whether GPUs were added or removed (or a driver restarted), while sampling.
const RELIST: Duration = Duration::from_secs(30);
/// After the adapter list changed or a read failed (a driver restart or update takes several seconds and
/// removes and re-adds its GPU), check this often instead, for SETTLE after the last change.
const RELIST_SOON: Duration = Duration::from_secs(2);
const SETTLE: Duration = Duration::from_secs(60);
/// After a baseline sample (the first one, or back from a pause), the first real one follows this soon.
const QUICK: Duration = Duration::from_millis(250);
/// The Processes page's first rates follow its baseline this soon.
const QUICK_PROCS: Duration = Duration::from_millis(500);
/// Regular samples are taken this long before the app's next refresh tick is expected, so the frame that
/// tick draws shows them (a sample takes about 1 ms).
const LEAD: Duration = Duration::from_millis(50);
/// Frames that start this soon after the worker asked for a repaint itself are its own, not the app's tick.
const OWN_FRAMES: Duration = Duration::from_millis(50);
/// NVML is restarted after this many samples in a row in which every reading of a GPU it had read failed.
const NVML_LOST: u8 = 3;
const NVIDIA: u32 = 0x10DE;

#[derive(Clone)]
pub struct GpuHub {
    inner: Arc<Inner>,
}

/// Shared by the hub's clones; when the last one goes away the worker stops (and shuts NVML down).
struct Inner {
    sh: Arc<Shared>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.sh.quit.store(true, Ordering::Relaxed);
        self.sh.poke();
    }
}

struct Shared {
    /// The Processes tab's GPU card is on screen.
    card: AtomicBool,
    /// GPage::code of the visible GPU tab page; 0 = the tab isn't visible.
    page: AtomicU8,
    /// Pages whose data an AI app asked for, by `GPage as usize` (both can be, unlike on screen).
    wanted: Demand<2>,
    /// Refresh interval in ms; 0 = paused (values freeze).
    interval_ms: AtomicU32,
    /// When the UI's latest frame started, and the latest frame that followed a quiet spell (ns since
    /// `start`, 0 = none): when nothing else is going on, that is the app's own refresh tick.
    frame_ns: AtomicU64,
    tick_ns: AtomicU64,
    quit: AtomicBool,
    /// Bumped whenever one of the above changes; the worker waits on it.
    wake: Mutex<u64>,
    cv: Condvar,
    view: Mutex<GpuView>,
    start: Instant,
    demo: bool,
}

impl Shared {
    fn new(demo: bool) -> Shared {
        Shared {
            card: AtomicBool::new(false),
            page: AtomicU8::new(0),
            wanted: Demand::default(),
            interval_ms: AtomicU32::new(1000),
            frame_ns: AtomicU64::new(0),
            tick_ns: AtomicU64::new(0),
            quit: AtomicBool::new(false),
            wake: Mutex::new(0),
            cv: Condvar::new(),
            view: Mutex::new(GpuView::default()),
            start: Instant::now(),
            demo,
        }
    }

    fn poke(&self) {
        *lock(&self.wake) += 1;
        self.cv.notify_all();
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl GpuHub {
    /// Starts the worker thread (it sleeps until something is visible).
    pub fn new(ctx: &egui::Context) -> Self {
        let sh = Arc::new(Shared::new(std::env::var_os("GLASSBOX_GPU_DEMO").is_some()));
        if !sh.demo {
            let (sh, ctx) = (sh.clone(), ctx.clone());
            let _ = std::thread::Builder::new().name("glassbox-gpu".into()).spawn(move || worker(sh, ctx));
        }
        Self { inner: Arc::new(Inner { sh }) }
    }

    /// The latest data. Cheap (clones Arcs); call every frame.
    pub fn view(&self) -> GpuView {
        let sh = &self.inner.sh;
        if sh.demo {
            // Animates with the frames the app's refresh draws anyway (no frames of its own).
            return GpuView::demo(sh.start.elapsed().as_secs_f32());
        }
        lock(&sh.view).clone()
    }

    /// What is on screen this frame: `card` = the Processes tab's GPU card; `page` = the GPU tab's page.
    /// Call every frame. With nothing visible (or the window minimized: pass false/None) the worker idles.
    /// The frames also tell the worker when the app's refresh ticks, so its samples land in step with them.
    pub fn set_visible(&self, card: bool, page: Option<GPage>) {
        let sh = &self.inner.sh;
        let code = page.map_or(0, GPage::code);
        let was_card = sh.card.swap(card, Ordering::Relaxed);
        let was_page = sh.page.swap(code, Ordering::Relaxed);
        let mut poke = was_card != card || was_page != code;
        // A frame after a quiet spell of 0.4 intervals: when idle, the app's refresh tick (it draws two frames
        // per tick, nothing in between).
        let now = (sh.start.elapsed().as_nanos() as u64).max(1);
        let quiet = sh.interval_ms.load(Ordering::Relaxed) as u64 * 400_000;
        let prev = sh.frame_ns.swap(now, Ordering::Relaxed);
        if (card || code != 0) && quiet > 0 && now.saturating_sub(prev) >= quiet {
            sh.tick_ns.store(now, Ordering::Relaxed);
            poke = true;
        }
        if poke {
            sh.poke();
        }
    }

    /// An AI app asked for this page's data: keep it fresh for `time`, whatever is on screen. (Not through
    /// `set_visible`: the UI calls that every frame, and its calls time the samples.)
    pub fn want(&self, page: GPage, time: Duration) {
        let sh = &self.inner.sh;
        let had = sh.wanted.wants(page as usize);
        sh.wanted.want(page as usize, time);
        if !had {
            sh.poke();
        }
    }

    /// The app's refresh speed (500 / 1000 / 2000 ms; 0 = paused). Sampling follows it so the GPU card
    /// ticks with the other cards.
    pub fn set_interval_ms(&self, ms: u32) {
        let sh = &self.inner.sh;
        if sh.interval_ms.swap(ms, Ordering::Relaxed) != ms {
            sh.poke();
        }
    }
}

fn worker(sh: Arc<Shared>, ctx: egui::Context) {
    let mut s = Sampler::default();
    loop {
        let seen = *lock(&sh.wake);
        if sh.quit.load(Ordering::Relaxed) {
            break;
        }
        let card = sh.card.load(Ordering::Relaxed);
        let page = GPage::from_code(sh.page.load(Ordering::Relaxed));
        let interval = Duration::from_millis(sh.interval_ms.load(Ordering::Relaxed) as u64);
        let shown = card || page.is_some();
        let asked = |p: GPage| sh.wanted.wants(p as usize);
        if !(shown || sh.wanted.any()) {
            // Nothing to show: close the counter queries and wait for a change, without a timeout.
            if s.hide(interval.is_zero()) {
                s.publish(&sh);
            }
            wait(&sh, seen, None);
            continue;
        }

        let procs = page == Some(GPage::Processes) || asked(GPage::Processes);
        let full = page == Some(GPage::Overview) || asked(GPage::Overview);
        // Paused, what is on screen keeps its values (see `freeze`).
        let mut urgent = if interval.is_zero() { s.freeze(procs, full) } else { s.thaw(procs) | s.show(procs, full) };
        s.ensure_engine_query();
        let tick = sh.tick_ns.load(Ordering::Relaxed);
        if tick != 0 {
            s.saw_tick(sh.start + Duration::from_nanos(tick));
        }
        let now = Instant::now();
        let mut changed = urgent;
        if s.gpu_due(interval).is_some_and(|t| now >= t) {
            urgent |= s.tick();
            changed = true;
        } else if s.procs_due(interval).is_some_and(|t| now >= t) {
            changed |= s.sample_procs();
        }
        if changed && (s.publish(&sh) || urgent) && shown {
            // Routine samples need no frame of their own: the app's refresh draws one at the same rhythm, right
            // after them (see `gpu_due`). Only what it wouldn't show in time is drawn now.
            s.kicked = Some(Instant::now());
            ctx.request_repaint();
        }
        wait(&sh, seen, [s.gpu_due(interval), s.procs_due(interval), sh.wanted.next_end()].into_iter().flatten().min());
    }
}

/// Blocks until something visible changes (or the hub is dropped), or until `deadline`.
fn wait(sh: &Shared, seen: u64, deadline: Option<Instant>) {
    let mut g = lock(&sh.wake);
    while *g == seen && !sh.quit.load(Ordering::Relaxed) {
        match deadline {
            None => g = sh.cv.wait(g).unwrap_or_else(|e| e.into_inner()),
            Some(d) => {
                let now = Instant::now();
                if now >= d {
                    break;
                }
                g = sh.cv.wait_timeout(g, d - now).unwrap_or_else(|e| e.into_inner()).0;
            }
        }
    }
}

/// A node query slower than this (median, µs) means the driver does real work for each one (NVIDIA's take
/// 0.2-1 ms each): then the per-process counters stay open while sampling, and every GPU's busy times come
/// from them.
const SLOW_NODE_US: u128 = 50;

/// One GPU being sampled.
struct Live {
    info: kmt::Adapter,
    /// The published state, histories included.
    gpu: Gpu,
    /// Node index -> index into `gpu.engines` (usize::MAX: a nameless node, not shown).
    node_group: Vec<usize>,
    /// Each node's total busy time at the previous sample.
    prev: Vec<Option<i64>>,
    /// The node whose clock is the core clock (the first 3D node).
    node_3d: Option<usize>,
    nvml: Option<usize>,
    /// NVML has read this GPU since it was (re)loaded, and how many samples in a row every reading failed
    /// since (a driver restart or update leaves NVML's session dead).
    nvml_ok: bool,
    nvml_fails: u8,
    /// Its node queries are slow (None until measured on the first sample).
    slow: Option<bool>,
    /// The driver reports the 3D node's clock (seen on the first sample).
    clock_known: bool,
}

impl Live {
    fn new(info: kmt::Adapter) -> Live {
        let (names, node_group) = engine_groups(&info.nodes);
        let node_3d = info.nodes.iter().position(|n| n.name == "3D");
        let gpu = Gpu {
            key: info.key,
            name: info.name.clone(),
            vendor: Vendor::from_pci_id(info.vendor_id),
            kind: info.kind,
            driver_version: info.driver_version.clone(),
            vendor_driver: None,
            driver_date: info.driver_date.clone(),
            location: info.address.map(|(b, d, f)| format!("PCI bus {b}, device {d}, function {f}")),
            wddm: info.wddm.clone(),
            util: 0.0,
            util_hist: nan_hist(),
            engines: names.into_iter().map(|name| Engine { name, util: 0.0, hist: nan_hist() }).collect(),
            dedicated_used: None,
            dedicated_total: info.dedicated_total,
            shared_used: None,
            shared_total: info.shared_total,
            mem_hist: nan_hist(),
            sensors: Sensors::default(),
            temp_hist: nan_hist(),
            power_hist: nan_hist(),
            sensors_from: None,
        };
        let prev = vec![None; info.nodes.len()];
        Live { info, gpu, node_group, prev, node_3d, nvml: None, nvml_ok: false, nvml_fails: 0, slow: None, clock_known: false }
    }
}

#[derive(Default)]
struct Sampler {
    gpus: Vec<Live>,
    /// Every adapter key at the last listing (real GPUs or not), to notice changes cheaply.
    keys: Vec<u64>,
    listed: Option<Instant>,
    relist_now: bool,
    /// Until then the adapter list is checked every RELIST_SOON: it changed, a read failed or the listing
    /// failed lately, and a driver restart brings more changes over several seconds.
    settle_until: Option<Instant>,
    error: Option<String>,
    nvml: Option<nvml::Nvml>,
    /// The adapter list NVML was last tried for, and when (None: not tried, or start over).
    nvml_tried: Option<(Vec<u64>, Instant)>,
    /// The previous sample: when it was taken and whether it only set a baseline.
    last: Option<(Instant, bool)>,
    /// The next sample only sets a baseline (after a pause, rates over the gap would mean nothing).
    rebase: bool,
    /// The app's refresh is paused: the published values stay as they are (see `freeze`).
    frozen: bool,
    /// The app's first refresh tick since the previous sample (it times the next regular one), and when the
    /// worker last asked for a frame itself (those frames aren't the app's tick).
    app_tick: Option<Instant>,
    kicked: Option<Instant>,
    /// The GPU tab's Overview page is visible (read every sensor), and its Processes page.
    full: bool,
    want_procs: bool,
    /// Per-process engine running times: for the process list, and for every GPU's busy times when one
    /// GPU's node queries are slow.
    engine_q: Option<procs::EngineTimes>,
    /// The engine counters couldn't be opened (retried now and then).
    engine_failed: Option<Instant>,
    /// Per-process memory: the Processes page only.
    mem_q: Option<procs::Memory>,
    /// The last engine sample's busy list (reused).
    busy: Vec<procs::Busy>,
    /// The Processes page opened and has no rows yet.
    procs_pending: Option<Instant>,
    procs: Arc<Vec<GpuProc>>,
    procs_ready: bool,
    published: Arc<Vec<Gpu>>,
    updated: Option<Instant>,
    /// The last sample with real busy times.
    measured: Option<Instant>,
    /// How many of those there were since something was last hidden.
    run: usize,
}

impl Sampler {
    /// When the next GPU sample is due; None while paused with nothing left to measure. The first sample,
    /// and the real one that follows a baseline, are taken even when paused, so what is on screen has values
    /// to freeze. A regular sample comes just before the app's next refresh tick (the app ticked at
    /// `app_tick`), so the frame that tick draws shows it; with no tick to go by, an interval after the last.
    fn gpu_due(&self, interval: Duration) -> Option<Instant> {
        let Some((t, baseline)) = self.last else {
            return Some(Instant::now());
        };
        if baseline {
            return Some(if self.rebase { Instant::now() } else { t + QUICK });
        }
        if interval.is_zero() {
            return None;
        }
        if self.rebase {
            return Some(Instant::now());
        }
        Some(match self.app_tick {
            Some(a) => (a + interval.saturating_sub(LEAD)).clamp(t + interval * 3 / 4, t + interval * 3 / 2),
            None => t + interval,
        })
    }

    /// A frame after a quiet spell started at `at`. The first since the previous sample, unless the worker
    /// asked for it, is the app's refresh tick: it times the next regular sample.
    fn saw_tick(&mut self, at: Instant) {
        let fresh = self.last.is_some_and(|(t, _)| at > t);
        let own = self.kicked.is_some_and(|k| at >= k && at < k + OWN_FRAMES);
        if self.app_tick.is_none() && fresh && !own {
            self.app_tick = Some(at);
        }
    }

    /// When the Processes page's first rows are due on their own: soon after it opened, unless a regular
    /// sample (which brings them anyway) comes first or right after.
    fn procs_due(&self, interval: Duration) -> Option<Instant> {
        let t = self.procs_pending? + QUICK_PROCS;
        self.gpu_due(interval).is_none_or(|g| g > t + QUICK).then_some(t)
    }

    /// Nothing GPU-related is on screen: stop sampling until something is. The process list is kept while
    /// the app is paused (its values freeze), dropped otherwise. True if the published view changes.
    fn hide(&mut self, paused: bool) -> bool {
        self.rebase = true;
        self.run = 0;
        self.full = false;
        self.engine_q = None;
        self.app_tick = None;
        self.close_procs();
        self.frozen = paused;
        !paused && self.drop_procs()
    }

    /// Paused with something on screen: the published values stay as they are and no query stays open.
    /// Only what the visible page never had is measured, once: the Overview's readings the card doesn't
    /// refresh, the Processes page's first rows (and the first sample, see `gpu_due`). True if the published
    /// view changes now.
    fn freeze(&mut self, procs: bool, full: bool) -> bool {
        self.frozen = true;
        let changed = full && !self.full && self.read_full(true);
        self.full = full;
        if procs && !self.procs_ready {
            self.show_procs(true);
        } else {
            self.close_procs();
        }
        changed
    }

    /// Back from a pause: the next sample is a baseline (rates over the pause would mean nothing). Rows kept
    /// through the pause stay on the Processes page until fresh ones replace them, and are dropped if it is
    /// gone. True if the published view changes now.
    fn thaw(&mut self, procs: bool) -> bool {
        if !std::mem::take(&mut self.frozen) {
            return false;
        }
        self.rebase = true;
        !procs && self.drop_procs()
    }

    /// What is visible: the Processes page, and the Overview page (every sensor; elsewhere only the cheap
    /// ones refresh). True if the published view changes now.
    fn show(&mut self, procs: bool, full: bool) -> bool {
        // The Overview just opened: fill in the readings the card didn't refresh.
        let changed = full && !self.full && self.read_full(false);
        self.full = full;
        changed | self.show_procs(procs)
    }

    /// Every NVML reading the Overview shows, now; `keep` leaves the card's own readings (temperature,
    /// power) as they are, for a paused app. True if any GPU got them.
    fn read_full(&mut self, keep: bool) -> bool {
        let Some(n) = &self.nvml else {
            return false;
        };
        let mut changed = false;
        for l in self.gpus.iter_mut() {
            if let Some(i) = l.nvml {
                if keep {
                    n.read_extra(i, &mut l.gpu.sensors);
                } else {
                    n.read(i, &mut l.gpu.sensors, true);
                }
                changed = true;
            }
        }
        if changed {
            self.published = Arc::new(self.gpus.iter().map(|l| l.gpu.clone()).collect());
        }
        changed
    }

    /// Opens the process list's queries (its first rows follow soon), or closes them and drops the rows.
    /// True if the published view changes now.
    fn show_procs(&mut self, on: bool) -> bool {
        if !on {
            self.close_procs();
            return self.drop_procs();
        }
        if !self.want_procs {
            self.want_procs = true;
            self.mem_q = procs::Memory::open();
            self.procs_pending = Some(Instant::now());
        }
        false
    }

    fn close_procs(&mut self) {
        self.want_procs = false;
        self.mem_q = None;
        self.procs_pending = None;
    }

    /// True if there was a list to drop.
    fn drop_procs(&mut self) -> bool {
        let had = !self.procs.is_empty() || self.procs_ready;
        if had {
            self.procs = Arc::new(Vec::new());
            self.procs_ready = false;
        }
        had
    }

    /// Opens the engine counters when the process list or a slow GPU's samples need them, closes them
    /// otherwise.
    fn ensure_engine_query(&mut self) {
        // Paused, a slow GPU needs them only for a sample still to come.
        let gpus = self.any_slow() && (!self.frozen || self.gpu_due(Duration::ZERO).is_some());
        if !(self.want_procs || gpus) {
            self.engine_q = None;
        } else if self.engine_q.is_none() && self.engine_failed.is_none_or(|t| t.elapsed() >= RELIST) {
            // Its first sample is a baseline; rates follow with the next one.
            self.engine_q = procs::EngineTimes::open();
            self.engine_failed = self.engine_q.is_none().then(Instant::now);
        }
    }

    fn any_slow(&self) -> bool {
        self.gpus.iter().any(|l| l.slow == Some(true))
    }

    /// The process list on its own (soon after the Processes page opened). True if it was produced;
    /// otherwise it comes with the next regular sample.
    fn sample_procs(&mut self) -> bool {
        let ok = self.engine_q.as_mut().is_some_and(|q| q.sample(&mut self.busy));
        if ok {
            self.build_procs();
        }
        self.procs_pending = None;
        ok
    }

    fn build_procs(&mut self) {
        let mem = self.mem_q.as_mut().map(|m| m.sample()).unwrap_or_default();
        let groups: Vec<procs::GpuEngines<'_>> = self
            .gpus
            .iter()
            .map(|l| procs::GpuEngines { key: l.gpu.key, node_group: &l.node_group, engines: &l.gpu.engines, dedicated_total: l.gpu.dedicated_total })
            .collect();
        self.procs = Arc::new(procs::aggregate(&groups, &self.busy, &mem));
        self.procs_ready = true;
        self.procs_pending = None;
    }

    /// The adapter list is due for a check: something failed, or RELIST passed (RELIST_SOON while settling).
    fn relist_due(&self, now: Instant) -> bool {
        let every = if self.settle_until.is_some_and(|t| now < t) { RELIST_SOON } else { RELIST };
        self.relist_now || self.listed.is_none_or(|t| now.duration_since(t) >= every)
    }

    /// Re-reads the adapter list if it is due or something failed; keeps the state of GPUs still there.
    fn relist(&mut self, now: Instant) {
        if !self.relist_due(now) {
            return;
        }
        let first = self.listed.is_none();
        self.listed = Some(now);
        let forced = std::mem::take(&mut self.relist_now);
        let keys = kmt::adapter_keys();
        if forced || keys.as_ref() != Some(&self.keys) || self.error.is_some() {
            let known: Vec<kmt::Adapter> = self.gpus.iter().map(|l| l.info.clone()).collect();
            let list = kmt::enumerate(&known);
            self.apply_listing(now, first, forced, keys, list);
        }
        // Also with an unchanged list: NVML may have failed to start while a driver restart was finishing.
        self.attach_nvml(now);
    }

    /// Takes a new adapter listing: GPUs still there keep their state and histories, new ones start afresh.
    /// After a change, a forced listing (a read failed) or a failed one, the next checks come soon: a driver
    /// restart or update removes its GPU and adds it back under a new key over several seconds.
    fn apply_listing(&mut self, now: Instant, first: bool, forced: bool, keys: Option<Vec<u64>>, list: Result<Vec<kmt::Adapter>, String>) {
        let keys = keys.unwrap_or_default();
        let changed = keys != self.keys;
        let failed = list.is_err();
        match list {
            Ok(list) => {
                let mut old = std::mem::take(&mut self.gpus);
                // An NVIDIA GPU NVML's session hasn't seen (re-added by a driver restart, or plugged in): its
                // device handles are stale or missing, so NVML starts over.
                if self.nvml.is_some() && list.iter().any(|a| a.vendor_id == NVIDIA && !old.iter().any(|l| l.info.key == a.key)) {
                    self.reset_nvml();
                }
                for info in list {
                    match old.iter().position(|l| l.info.key == info.key) {
                        Some(i) => self.gpus.push(old.swap_remove(i)),
                        None => self.gpus.push(Live::new(info)),
                    }
                }
                self.gpus.sort_by(|a, b| gpu_order(&a.gpu, &b.gpu));
                self.error = self.gpus.is_empty().then(|| NO_GPU.to_string());
                self.keys = keys;
            }
            // Likely passing: the GPUs stay, with the keys they were listed under (so the next check lists
            // again if those changed meanwhile).
            Err(e) => {
                if self.gpus.is_empty() {
                    self.error = Some(e);
                }
            }
        }
        if failed || (!first && (forced || changed)) {
            self.settle_until = Some(now + SETTLE);
        }
    }

    /// Loads NVML for a list with an NVIDIA GPU (once per adapter list, as it's slow to start and pointless
    /// otherwise; again now and then while the list settles, as a driver restart may not be done yet) and
    /// matches GPUs to its devices.
    fn attach_nvml(&mut self, now: Instant) {
        let want = self.gpus.iter().any(|l| l.info.vendor_id == NVIDIA);
        let settling = self.settle_until.is_some_and(|t| now < t);
        let retry = match &self.nvml_tried {
            None => true,
            Some((keys, at)) => *keys != self.keys || (settling && now.duration_since(*at) >= RELIST_SOON),
        };
        if want && self.nvml.is_none() && retry {
            self.nvml_tried = Some((self.keys.clone(), now));
            self.nvml = nvml::Nvml::load();
            for l in &mut self.gpus {
                l.nvml_ok = false;
                l.nvml_fails = 0;
            }
        }
        for l in &mut self.gpus {
            l.nvml = match (&self.nvml, l.info.address) {
                (Some(n), Some(addr)) if l.info.vendor_id == NVIDIA => n.find(addr),
                _ => None,
            };
            l.gpu.vendor_driver = l.nvml.and(self.nvml.as_ref()).and_then(|n| n.driver.clone());
        }
    }

    /// Ends NVML's session (dropping it shuts it down) so the next listing starts a new one.
    fn reset_nvml(&mut self) {
        self.nvml = None;
        self.nvml_tried = None;
    }

    /// Every NVML reading of a GPU it could read before has failed for NVML_LOST samples: its session died
    /// (a driver restart or update).
    fn nvml_lost(&self) -> bool {
        self.nvml.is_some() && self.gpus.iter().any(|l| l.nvml.is_some() && l.nvml_ok && l.nvml_fails >= NVML_LOST)
    }

    /// One sample of every GPU (and of the processes, while that page is open). The first sample, and the
    /// first after a pause, only reads counters as a baseline and adds nothing to the histories. True if it
    /// should be drawn right away rather than with the app's next tick: a baseline, or the first real values.
    fn tick(&mut self) -> bool {
        let now = Instant::now();
        self.relist(now);
        let baseline = self.rebase || self.last.is_none();
        let first_real = self.last.is_some_and(|(_, b)| b);
        let wall = self.last.filter(|_| !baseline).map(|(t, _)| now.duration_since(t).as_nanos() as i64 / 100);
        // With a slow GPU the counters stay open for as long as sampling goes on: then every GPU uses them.
        let shared = self.engine_q.is_some() && self.any_slow();
        let rates = match &mut self.engine_q {
            Some(q) => q.sample(&mut self.busy).then_some(self.busy.as_slice()),
            None => None,
        };
        let src = EngineSource { shared, rates };
        for l in &mut self.gpus {
            if sample_gpu(l, self.nvml.as_ref(), wall, self.full, &src).is_none() {
                self.relist_now = true;
            }
        }
        let have_rates = src.rates.is_some();
        if !baseline && (!shared || have_rates) {
            self.measured = Some(now);
            self.run += 1;
        }
        self.last = Some((now, baseline));
        self.rebase = false;
        self.app_tick = None;
        self.updated = Some(now);
        self.published = Arc::new(self.gpus.iter().map(|l| l.gpu.clone()).collect());
        if self.want_procs && have_rates {
            self.build_procs();
        }
        if self.nvml_lost() {
            self.reset_nvml();
            self.relist_now = true;
        }
        // A GPU measured slow just now needs the counters from the next sample on.
        self.ensure_engine_query();
        baseline || first_real
    }

    /// Hands the state to the UI. True if it changed in a way to show right away: the process list's first
    /// rows (or none any more), an error appearing or clearing, GPUs coming or going.
    fn publish(&self, sh: &Shared) -> bool {
        let mut v = lock(&sh.view);
        // The Processes page is wanted but Windows' GPU Engine counters wouldn't open (they're retried every
        // RELIST): say so instead of "Measuring…" forever.
        let procs_error = (self.want_procs && self.engine_q.is_none() && self.engine_failed.is_some())
            .then(|| "Windows isn\u{2019}t reporting GPU use per app: its GPU performance counters can\u{2019}t be read.".to_owned());
        let notable = v.procs_ready != self.procs_ready
            || v.procs_error != procs_error
            || v.error != self.error
            || !v.gpus.iter().map(|g| g.key).eq(self.published.iter().map(|g| g.key));
        v.gpus = self.published.clone();
        v.procs = self.procs.clone();
        v.procs_ready = self.procs_ready;
        v.procs_error = procs_error;
        v.updated = self.updated;
        v.measured = self.measured;
        v.run = self.run;
        v.error = self.error.clone();
        notable
    }
}

/// Where GPUs get their busy times this sample: `shared` = from the per-process engine counters (open for
/// good because a GPU's node queries are slow), with their rates since the previous sample (None while they
/// only have a baseline).
struct EngineSource<'a> {
    shared: bool,
    rates: Option<&'a [procs::Busy]>,
}

/// Reads one GPU's counters into its published state; `wall` is the time since the previous sample (100 ns
/// units), None for a baseline sample (no rates, no history). None if the adapter didn't answer (gone?).
fn sample_gpu(l: &mut Live, nvml: Option<&nvml::Nvml>, wall: Option<i64>, full: bool, src: &EngineSource<'_>) -> Option<()> {
    let key = l.info.key;
    let mut ok = true;

    // Engines: the busiest node of each type; overall: the busiest engine. From the per-process counters
    // when they are shared (cheaper than asking the driver node by node, and the only cheap way for NVIDIA),
    // else from Windows' node statistics. Each GPU's first sample also measures what its node queries cost.
    let mut busy = vec![0.0f32; l.gpu.engines.len()];
    let mut measured = false;
    let mut clock: Option<(u64, u64)> = None;
    if src.shared && l.slow.is_some() {
        if let (Some(rates), Some(_)) = (src.rates, wall) {
            let mut nodes = vec![0.0f32; l.info.nodes.len()];
            for b in rates.iter().filter(|b| b.key == key) {
                if let Some(n) = nodes.get_mut(b.node as usize) {
                    *n += b.pct;
                }
            }
            for (i, &p) in nodes.iter().enumerate() {
                if let Some(v) = busy.get_mut(l.node_group[i]) {
                    *v = v.max(p.min(100.0));
                }
            }
            measured = true;
        }
        // The node times read earlier are stale now: back on node queries, the first one is a baseline.
        l.prev.fill(None);
        // The core clock needs a node query; only on the GPU tab, when nothing better reports it.
        if full && l.nvml.is_none() && l.clock_known {
            if let Some(n) = l.node_3d {
                clock = kmt::node_time(key, l.info.nodes[n].index).map(|(_, f, m)| (f, m));
            }
        }
    } else {
        let mut costs: Vec<u128> = Vec::new();
        let mut any_delta = false;
        for (i, node) in l.info.nodes.iter().enumerate() {
            let group = l.node_group[i];
            if group == usize::MAX {
                continue;
            }
            let t0 = Instant::now();
            let Some((t, freq, max_freq)) = kmt::node_time(key, node.index) else {
                ok = false;
                l.prev[i] = None;
                continue;
            };
            if l.slow.is_none() {
                costs.push(t0.elapsed().as_micros());
            }
            if Some(i) == l.node_3d {
                clock = Some((freq, max_freq));
            }
            if let (Some(prev), Some(wall)) = (l.prev[i], wall) {
                if let Some(p) = kmt::busy_pct(prev, t, wall) {
                    busy[group] = busy[group].max(p);
                    any_delta = true;
                }
            }
            l.prev[i] = Some(t);
        }
        if l.slow.is_none() && !costs.is_empty() {
            costs.sort_unstable();
            l.slow = Some(costs[costs.len() / 2] > SLOW_NODE_US);
            l.clock_known = clock.is_some_and(|(f, _)| f > 0);
        }
        measured = any_delta;
    }
    if measured {
        for (e, &b) in l.gpu.engines.iter_mut().zip(&busy) {
            e.util = b;
        }
        l.gpu.util = busy.iter().copied().fold(0.0, f32::max);
    }

    // Memory in use: resident bytes; aperture segments are shared (system) memory.
    let (mut dedicated, mut shared, mut any) = (0u64, 0u64, false);
    for seg in &l.info.segments {
        if let Some(b) = kmt::segment_used(key, seg.id) {
            any = true;
            if seg.aperture {
                shared += b;
            } else {
                dedicated += b;
            }
        }
    }
    if any {
        l.gpu.dedicated_used = Some(dedicated);
        l.gpu.shared_used = Some(shared);
    } else if !l.info.segments.is_empty() {
        ok = false;
    }

    // Sensors: NVML for NVIDIA cards, else Windows' performance data.
    let s = &mut l.gpu.sensors;
    match (nvml, l.nvml) {
        (Some(n), Some(i)) => {
            let read = n.read(i, s, full);
            if read {
                l.nvml_ok = true;
                l.nvml_fails = 0;
            } else {
                l.nvml_fails = l.nvml_fails.saturating_add(1);
            }
            l.gpu.sensors_from = read.then_some("NVIDIA driver (NVML)");
        }
        _ => {
            if l.info.perf_data {
                if let Some(p) = kmt::adapter_perf(key) {
                    windows_sensors(s, p.Temperature, p.FanRPM, p.Power, p.MemoryFrequency, p.MaxMemoryFrequency);
                }
            }
            if let Some((f, m)) = clock {
                s.core_mhz = (f >= 1_000_000).then(|| (f / 1_000_000) as u32);
                s.core_max_mhz = (m >= 1_000_000).then(|| (m / 1_000_000) as u32);
            }
            let any = s.temp_c.is_some() || s.fan_rpm.is_some() || s.power_pct.is_some() || s.mem_mhz.is_some() || s.core_mhz.is_some();
            l.gpu.sensors_from = any.then_some("Windows");
        }
    }

    if wall.is_some() {
        // One sample per tick for every history; busy times that couldn't be read this time are unknown.
        let known = |v: f32| if measured { v } else { f32::NAN };
        push_hist(&mut l.gpu.util_hist, known(l.gpu.util));
        for e in &mut l.gpu.engines {
            push_hist(&mut e.hist, known(e.util));
        }
        let mem = match l.gpu.main_memory() {
            (Some(u), Some(t)) if t > 0 => (u as f64 * 100.0 / t as f64).clamp(0.0, 100.0) as f32,
            _ => f32::NAN,
        };
        push_hist(&mut l.gpu.mem_hist, mem);
        let s = &l.gpu.sensors;
        push_hist(&mut l.gpu.temp_hist, s.temp_c.unwrap_or(f32::NAN));
        push_hist(&mut l.gpu.power_hist, s.power_w.or(s.power_pct).unwrap_or(f32::NAN));
    }
    ok.then_some(())
}

/// Windows' adapter performance data into sensor readings; 0 means the driver doesn't report that value.
/// Temperature comes in tenths of °C, power in tenths of a percent, memory clocks in Hz.
fn windows_sensors(s: &mut Sensors, temp_dc: u32, fan_rpm: u32, power_pm: u32, mem_hz: u64, mem_max_hz: u64) {
    s.temp_c = (temp_dc > 0).then(|| temp_dc as f32 / 10.0).filter(|t| *t < 150.0);
    s.fan_rpm = (fan_rpm > 0).then_some(fan_rpm);
    s.power_pct = (power_pm > 0).then(|| (power_pm as f32 / 10.0).clamp(0.0, 100.0));
    s.mem_mhz = (mem_hz >= 1_000_000).then(|| (mem_hz / 1_000_000) as u32);
    s.mem_max_mhz = (mem_max_hz >= 1_000_000).then(|| (mem_max_hz / 1_000_000) as u32);
}

fn nan_hist() -> Vec<f32> {
    vec![f32::NAN; HIST]
}

/// Drops the oldest samples and appends `v`, so a history stays HIST long.
fn push_hist(h: &mut Vec<f32>, v: f32) {
    if h.len() >= HIST {
        h.drain(..=h.len() - HIST);
    }
    h.push(v);
}

/// The engines a GPU shows (unique node names in the stable order) and each node's index into them.
fn engine_groups(nodes: &[kmt::Node]) -> (Vec<String>, Vec<usize>) {
    let mut names: Vec<String> = Vec::new();
    for n in nodes {
        if !n.name.is_empty() && !names.contains(&n.name) {
            names.push(n.name.clone());
        }
    }
    names.sort_by(|a, b| kmt::engine_rank(a).cmp(&kmt::engine_rank(b)).then_with(|| a.cmp(b)));
    let groups = nodes.iter().map(|n| names.iter().position(|x| *x == n.name).unwrap_or(usize::MAX)).collect();
    (names, groups)
}

/// Discrete GPUs first (largest dedicated memory first), then integrated, then the rest.
fn gpu_order(a: &Gpu, b: &Gpu) -> std::cmp::Ordering {
    let rank = |k: GpuKind| match k {
        GpuKind::Discrete => 0,
        GpuKind::Integrated => 1,
        GpuKind::Unknown => 2,
    };
    rank(a.kind)
        .cmp(&rank(b.kind))
        .then(b.dedicated_total.unwrap_or(0).cmp(&a.dedicated_total.unwrap_or(0)))
        .then_with(|| a.name.cmp(&b.name))
        .then(a.key.cmp(&b.key))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(index: u32, name: &str) -> kmt::Node {
        kmt::Node { index, name: name.into() }
    }

    #[test]
    fn engine_names_read_like_task_manager() {
        use windows_sys::Wdk::Graphics::Direct3D::*;
        assert_eq!(kmt::engine_name("VideoDecode", DXGK_ENGINE_TYPE_VIDEO_DECODE), "Video Decode");
        assert_eq!(kmt::engine_name("VideoProcessing", DXGK_ENGINE_TYPE_OTHER), "Video Processing");
        assert_eq!(kmt::engine_name("LegacyOverlay", DXGK_ENGINE_TYPE_OVERLAY), "Legacy Overlay");
        assert_eq!(kmt::engine_name("3D", DXGK_ENGINE_TYPE_3D), "3D");
        assert_eq!(kmt::engine_name("Compute_0", DXGK_ENGINE_TYPE_OTHER), "Compute_0");
        assert_eq!(kmt::engine_name("OFA_0", DXGK_ENGINE_TYPE_OTHER), "OFA_0");
        assert_eq!(kmt::engine_name("VR", DXGK_ENGINE_TYPE_OTHER), "VR");
        assert_eq!(kmt::engine_name("Video Encode", DXGK_ENGINE_TYPE_VIDEO_ENCODE), "Video Encode");
        // No friendly name: the engine type's name, or hidden for "other".
        assert_eq!(kmt::engine_name("", DXGK_ENGINE_TYPE_COPY), "Copy");
        assert_eq!(kmt::engine_name("  ", DXGK_ENGINE_TYPE_VIDEO_PROCESSING), "Video Processing");
        assert_eq!(kmt::engine_name("", DXGK_ENGINE_TYPE_OTHER), "");
    }

    #[test]
    fn engines_group_by_name_in_a_stable_order() {
        let nodes = [
            node(0, "3D"),
            node(1, "Legacy Overlay"),
            node(2, "Video Decode"),
            node(3, "Copy"),
            node(4, "Copy"),
            node(5, "Security"),
            node(6, "Video Encode"),
            node(7, ""),
            node(8, "Cuda"),
            node(9, "Compute_1"),
            node(10, "Compute_0"),
            node(11, "Video Decode"),
            node(12, "Video Processing"),
        ];
        let (names, groups) = engine_groups(&nodes);
        assert_eq!(names, ["3D", "Copy", "Video Decode", "Video Encode", "Video Processing", "Compute_0", "Compute_1", "Cuda", "Legacy Overlay", "Security"]);
        assert_eq!((groups[3], groups[4]), (1, 1));
        assert_eq!((groups[2], groups[11]), (2, 2));
        assert_eq!(groups[7], usize::MAX);
        assert_eq!(groups[10], 5);
    }

    #[test]
    fn busy_percent_from_running_time() {
        // 0.25 s busy in 1 s (100 ns units).
        assert_eq!(kmt::busy_pct(1_000_000, 3_500_000, 10_000_000), Some(25.0));
        assert_eq!(kmt::busy_pct(5, 5, 10_000_000), Some(0.0));
        // More busy time than wall time (timer skew) is clamped.
        assert_eq!(kmt::busy_pct(0, 12_000_000, 10_000_000), Some(100.0));
        // The counter went backwards (driver restart, GPU reset): no value, not a huge one.
        assert_eq!(kmt::busy_pct(9_000_000, 100, 10_000_000), None);
        // Near the top of the range.
        assert_eq!(kmt::busy_pct(i64::MAX - 10_000_000, i64::MAX - 5_000_000, 10_000_000), Some(50.0));
        assert_eq!(kmt::busy_pct(0, 0, 0), None);
    }

    #[test]
    fn per_process_running_time_deltas() {
        let id = |pid: u32, node: u32| procs::make_id(pid, 0x19537, node);
        let mut prev = vec![(id(10, 0), 1_000_000), (id(10, 3), 50), (id(20, 0), 9_000_000), (id(30, 0), 5_000_000)];
        let mut cur = vec![
            (id(10, 0), 3_500_000), // 25 % of 1 s
            (id(10, 3), 50),        // idle: left out
            (id(20, 0), 100),       // went backwards (pid reused, counter reset): 0, not negative
            (id(40, 2), 2_000_000), // new since the last sample: its whole 20 % counts
            (id(50, 0), 90_000_000), // new but more than the interval: an old process we hadn't seen; unknown
        ];
        prev.sort_unstable_by_key(|e| e.0);
        cur.sort_unstable_by_key(|e| e.0);
        let mut out = Vec::new();
        procs::busy_from(&prev, &cur, 10_000_000, &mut out);
        let got: Vec<(u32, u32, f32)> = out.iter().map(|b| (b.pid, b.node, b.pct)).collect();
        assert_eq!(got, [(10, 0, 25.0), (40, 2, 20.0)]);
        assert!(out.iter().all(|b| b.key == 0x19537));
        // Process 30 exited: nothing for it. No time passed: nothing at all.
        procs::busy_from(&prev, &cur, 0, &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn counter_instance_names() {
        let i = procs::parse_instance("pid_1234_luid_0x00000000_0x0000D1C6_phys_0_eng_3_engtype_VideoDecode").unwrap();
        assert_eq!((i.pid, i.key, i.phys, i.node), (1234, 0xD1C6, 0, Some(3)));
        let i = procs::parse_instance("pid_28948_luid_0x00000001_0x00019537_phys_0_eng_13_engtype_Security_1").unwrap();
        assert_eq!((i.key, i.node), ((1 << 32) | 0x19537, Some(13)));
        // Nameless engine type; upper case.
        let i = procs::parse_instance("pid_7_luid_0x00000000_0x0001aa13_phys_0_eng_11_engtype_").unwrap();
        assert_eq!((i.key, i.node), (0x1AA13, Some(11)));
        let i = procs::parse_instance("PID_7_LUID_0X00000000_0X0001AA13_PHYS_1_ENG_0_ENGTYPE_3d").unwrap();
        assert_eq!((i.key, i.phys, i.node), (0x1AA13, 1, Some(0)));
        // Process memory instances have no engine part.
        let i = procs::parse_instance("pid_4_luid_0x00000000_0x00019537_phys_0").unwrap();
        assert_eq!((i.pid, i.key, i.node), (4, 0x19537, None));
        assert!(procs::parse_instance("luid_0x00000000_0x00019537_phys_0").is_none());
        assert!(procs::parse_instance("_Total").is_none());
        assert!(procs::parse_instance("pid_x_luid_0x0_0x1_phys_0").is_none());
        assert!(procs::parse_instance("pid_1_luid_0x0_0x1_phys_0_eng_x_engtype_3D").is_none());
    }

    fn eng(name: &str) -> Engine {
        Engine { name: name.into(), util: 0.0, hist: Vec::new() }
    }

    #[test]
    fn processes_take_their_busiest_engine_type() {
        let engines = [eng("3D"), eng("Copy"), eng("Video Decode")];
        // Nodes: 0 = 3D, 1 = Copy, 2 = Copy, 3 = Video Decode, 4 = nameless.
        let node_group = [0, 1, 1, 2, usize::MAX];
        let gpus = [procs::GpuEngines { key: 0x19537, node_group: &node_group, engines: &engines, dedicated_total: Some(24 << 30) }];
        let b = |pid: u32, node: u32, pct: f32| procs::Busy { pid, key: 0x19537, node, pct };
        let busy = [
            b(100, 0, 10.0),
            // Two Copy nodes add up: 12 % beats 3D's 10 %.
            b(100, 1, 7.0),
            b(100, 2, 5.0),
            b(200, 3, 30.0),
            b(200, 0, 2.0),
            // A GPU we don't list; pid 0; an unknown and a nameless node.
            procs::Busy { pid: 400, key: 0x1B0AB, node: 0, pct: 50.0 },
            b(0, 0, 40.0),
            b(500, 9, 3.0),
            b(600, 4, 9.0),
        ];
        let m = |pid: u32, dedicated: u64, shared: u64, local: u64| procs::ProcMem { pid, key: 0x19537, dedicated, shared, local };
        let mem = [
            m(100, 1000, 10, 900),
            m(300, 4096, 64, 4096),
            m(700, 0, 0, 0),
            // More "dedicated" than the card has: what is resident on it instead.
            m(800, 343 << 30, 300, 9 << 20),
        ];
        let out = procs::aggregate(&gpus, &busy, &mem);
        let got: Vec<(u32, f32, &str, u64, u64)> = out.iter().map(|p| (p.pid, p.util, p.engine.as_str(), p.dedicated, p.shared)).collect();
        assert_eq!(got, [(200, 30.0, "Video Decode", 0, 0), (100, 12.0, "Copy", 1000, 10), (800, 0.0, "", 9 << 20, 300), (300, 0.0, "", 4096, 64)]);
        assert!(out.iter().all(|p| p.gpu == 0x19537));
    }

    #[test]
    fn process_order_is_stable() {
        let p = |pid: u32, util: f32, dedicated: u64| GpuProc { pid, gpu: 1, util, engine: String::new(), dedicated, shared: 0 };
        let mut v = vec![p(3, 1.0, 10), p(1, 5.0, 0), p(2, 1.0, 10), p(4, 1.0, 99)];
        procs::sort_procs(&mut v);
        assert_eq!(v.iter().map(|p| p.pid).collect::<Vec<_>>(), [1, 4, 2, 3]);
    }

    #[test]
    fn kind_detection() {
        const RENDER: u32 = 1;
        const HYBRID_DISCRETE: u32 = 1 << 4;
        const HYBRID_INTEGRATED: u32 = 1 << 5;
        let gb = 1u64 << 30;
        // Desktop: RTX on its own bus, Intel UHD at 0:2.0 with 128 MB stolen memory.
        assert_eq!(kmt::gpu_kind(Some(RENDER), 0x10DE, Some((1, 0, 0)), Some(24 * gb), false), GpuKind::Discrete);
        assert_eq!(kmt::gpu_kind(Some(RENDER), 0x8086, Some((0, 2, 0)), Some(128 << 20), false), GpuKind::Integrated);
        // Intel Arc (discrete) is not at 0:2.0.
        assert_eq!(kmt::gpu_kind(Some(RENDER), 0x8086, Some((3, 0, 0)), Some(16 * gb), false), GpuKind::Discrete);
        // AMD APU: a 2 GB carve-out the firmware takes from RAM.
        assert_eq!(kmt::gpu_kind(Some(RENDER), 0x1002, Some((4, 0, 0)), Some(2 * gb), true), GpuKind::Integrated);
        // Hybrid laptops say so.
        assert_eq!(kmt::gpu_kind(Some(RENDER | HYBRID_INTEGRATED), 0x1002, Some((4, 0, 0)), Some(4 * gb), false), GpuKind::Integrated);
        assert_eq!(kmt::gpu_kind(Some(RENDER | HYBRID_DISCRETE), 0x10DE, Some((1, 0, 0)), Some(256 << 20), true), GpuKind::Discrete);
        // Qualcomm SoC; unknown memory.
        assert_eq!(kmt::gpu_kind(Some(RENDER), 0x4D4F_4351, None, Some(0), false), GpuKind::Integrated);
        assert_eq!(kmt::gpu_kind(Some(RENDER), 0x1234, None, None, false), GpuKind::Unknown);
    }

    #[test]
    fn only_real_gpus() {
        const RENDER: u32 = 1;
        const DISPLAY: u32 = 2;
        const SOFTWARE: u32 = 4;
        const INDIRECT: u32 = 1 << 6;
        const COMPUTE_ONLY: u32 = 1 << 11;
        assert!(kmt::is_real_gpu(Some(RENDER | DISPLAY), 0x10DE, 14));
        // Basic Render Driver, Basic Display Adapter, a virtual monitor, an NPU, no engines.
        assert!(!kmt::is_real_gpu(Some(RENDER | SOFTWARE), 0x1414, 25));
        assert!(!kmt::is_real_gpu(Some(DISPLAY), 0x1414, 0));
        assert!(!kmt::is_real_gpu(Some(DISPLAY | INDIRECT), 0x0000, 1));
        assert!(!kmt::is_real_gpu(Some(RENDER | COMPUTE_ONLY), 0x8086, 1));
        assert!(!kmt::is_real_gpu(Some(RENDER), 0x10DE, 0));
        assert!(kmt::is_real_gpu(None, 0x1002, 4));
        assert!(!kmt::is_real_gpu(None, 0x1414, 4));
    }

    fn gpu(key: u64, kind: GpuKind, dedicated: Option<u64>) -> Gpu {
        Live::new(kmt::Adapter {
            key,
            name: format!("GPU {key}"),
            vendor_id: 0x10DE,
            kind,
            dedicated_total: dedicated,
            shared_total: Some(1 << 34),
            address: None,
            wddm: None,
            driver_version: None,
            driver_date: None,
            nodes: Vec::new(),
            segments: Vec::new(),
            perf_data: false,
        })
        .gpu
    }

    #[test]
    fn gpu_ordering() {
        let gb = 1u64 << 30;
        let mut v = vec![
            gpu(1, GpuKind::Integrated, Some(128 << 20)),
            gpu(2, GpuKind::Unknown, None),
            gpu(3, GpuKind::Discrete, Some(8 * gb)),
            gpu(4, GpuKind::Discrete, Some(24 * gb)),
            gpu(5, GpuKind::Integrated, Some(512 << 20)),
        ];
        v.sort_by(gpu_order);
        assert_eq!(v.iter().map(|g| g.key).collect::<Vec<_>>(), [4, 3, 5, 1, 2]);
        assert!(v.iter().all(|g| g.util_hist.len() == HIST && g.util_hist.iter().all(|x| x.is_nan())));
    }

    #[test]
    fn labels() {
        assert_eq!(kmt::wddm_label(3200).as_deref(), Some("WDDM 3.2"));
        assert_eq!(kmt::wddm_label(1105).as_deref(), Some("WDDM 1.1"));
        assert_eq!(kmt::wddm_label(0), None);
        assert_eq!(kmt::version_label((32 << 48) | (16 << 16) | 1692), "32.0.16.1692");
        // 2026-09-04 00:00 UTC; the Unix epoch; nothing.
        assert_eq!(kmt::filetime_date(134_329_536_000_000_000).as_deref(), Some("2026-09-04"));
        assert_eq!(kmt::filetime_date(116_444_736_000_000_000).as_deref(), Some("1970-01-01"));
        assert_eq!(kmt::filetime_date(0), None);
        assert_eq!(
            kmt::instance_from_key("\\REGISTRY\\MACHINE\\SYSTEM\\ControlSet001\\Enum\\PCI\\VEN_10DE&DEV_2204\\4&209e2803&0&0008\\Device Parameters"),
            Some("PCI\\VEN_10DE&DEV_2204\\4&209e2803&0&0008")
        );
        assert_eq!(
            kmt::instance_from_key("\\Registry\\Machine\\SYSTEM\\ControlSet001\\Enum\\PCI\\VEN_10DE&DEV_2204\\4&209e2803&0&0008"),
            Some("PCI\\VEN_10DE&DEV_2204\\4&209e2803&0&0008")
        );
        assert_eq!(kmt::instance_from_key("PCI\\VEN_8086&DEV_4680\\3&11583659&0&10"), Some("PCI\\VEN_8086&DEV_4680\\3&11583659&0&10"));
        assert_eq!(nvml::bus_id_function("00000000:01:00.0"), Some(0));
        assert_eq!(nvml::bus_id_function("00000000:65:00.1"), Some(1));
        assert_eq!(nvml::reasons(0x1), ["Idle"]);
        assert_eq!(nvml::reasons(0x4 | 0x20), ["Power limit", "Temperature"]);
        assert!(nvml::reasons(0).is_empty());
    }

    #[test]
    fn windows_sensor_units() {
        let mut s = Sensors::default();
        windows_sensors(&mut s, 653, 1200, 425, 9_501_000_000, 10_000_000_000);
        assert_eq!((s.temp_c, s.fan_rpm, s.power_pct, s.mem_mhz, s.mem_max_mhz), (Some(65.3), Some(1200), Some(42.5), Some(9501), Some(10000)));
        // Zero means "not reported".
        windows_sensors(&mut s, 0, 0, 0, 0, 0);
        assert_eq!((s.temp_c, s.fan_rpm, s.power_pct, s.mem_mhz, s.mem_max_mhz), (None, None, None, None, None));
    }

    #[test]
    fn histories_stay_hist_long() {
        let mut h = nan_hist();
        for i in 0..200 {
            push_hist(&mut h, i as f32);
        }
        assert_eq!(h.len(), HIST);
        assert_eq!(*h.last().unwrap(), 199.0);
        assert_eq!(h[0], (200 - HIST) as f32);
    }

    #[test]
    fn baseline_then_quick_then_interval() {
        let mut s = Sampler::default();
        let interval = Duration::from_secs(2);
        assert!(s.gpu_due(interval).unwrap() <= Instant::now());
        let t = Instant::now();
        s.last = Some((t, true));
        assert_eq!(s.gpu_due(interval), Some(t + QUICK));
        s.last = Some((t, false));
        assert_eq!(s.gpu_due(interval), Some(t + interval));
        // Back from being hidden: due now, and that sample is a baseline.
        s.hide(false);
        assert!(s.gpu_due(interval).unwrap() <= Instant::now());
    }

    fn row(pid: u32) -> GpuProc {
        GpuProc { pid, gpu: 1, util: 12.0, engine: "3D".into(), dedicated: 1 << 20, shared: 0 }
    }

    #[test]
    fn paused_values_freeze() {
        let mut s = Sampler::default();
        // Nothing measured yet: the first sample comes even when paused, and the real one after its baseline.
        assert!(s.gpu_due(Duration::ZERO).is_some());
        let t = Instant::now();
        s.last = Some((t, true));
        assert_eq!(s.gpu_due(Duration::ZERO), Some(t + QUICK));
        // Then nothing more, also after being hidden and shown again.
        s.last = Some((t, false));
        assert_eq!(s.gpu_due(Duration::ZERO), None);
        s.hide(true);
        assert_eq!(s.gpu_due(Duration::ZERO), None);

        // Paused on the Processes page: its rows stay, and no query stays open for them.
        s.want_procs = true;
        s.procs = Arc::new(vec![row(7)]);
        s.procs_ready = true;
        assert!(!s.freeze(true, false));
        assert!(s.procs_ready && s.procs.len() == 1 && !s.want_procs && s.mem_q.is_none() && s.procs_due(Duration::ZERO).is_none());
        // Another page and back, or hidden and shown, still paused: the same rows.
        assert!(!s.freeze(false, true));
        assert!(!s.hide(true));
        assert!(!s.freeze(true, false));
        assert!(s.procs_ready && s.procs[0].pid == 7);
        // Resumed on that page: they stay until fresh ones replace them, and the next sample is a baseline.
        assert!(!s.thaw(true));
        assert!(s.rebase && s.procs_ready && s.procs.len() == 1);
        s.show(true, false);
        assert!(s.want_procs && s.procs_pending.is_some() && s.procs_ready);
        // Resumed elsewhere: dropped.
        s.freeze(true, false);
        assert!(s.thaw(false));
        assert!(!s.procs_ready && s.procs.is_empty());
        // Unpaused while hidden: dropped too.
        s.procs = Arc::new(vec![row(8)]);
        s.procs_ready = true;
        s.freeze(true, false);
        assert!(!s.hide(true));
        assert!(s.hide(false));
        assert!(!s.procs_ready && s.procs.is_empty());

        // The Processes page opened while paused, with no rows yet: they are measured once.
        s.rebase = false;
        assert!(!s.freeze(true, false));
        assert!(s.want_procs);
        assert!(s.procs_due(Duration::ZERO).is_some_and(|d| d <= Instant::now() + QUICK_PROCS));
    }

    #[test]
    fn samples_land_just_before_the_apps_tick() {
        let ms = Duration::from_millis;
        let mut s = Sampler::default();
        let i = Duration::from_secs(1);
        let t = Instant::now();
        s.last = Some((t, false));
        // No tick seen: an interval after the last sample.
        assert_eq!(s.gpu_due(i), Some(t + i));
        // A tick before that sample, or frames the worker asked for itself, don't count.
        if let Some(before) = t.checked_sub(ms(100)) {
            s.saw_tick(before);
        }
        s.kicked = Some(t + ms(2));
        s.saw_tick(t + ms(10));
        assert_eq!(s.app_tick, None);
        // The app ticked 130 ms after the sample: the next one is due LEAD before its next tick. Later frames
        // after a quiet spell (a click) don't move that.
        s.saw_tick(t + ms(130));
        s.saw_tick(t + ms(600));
        assert_eq!(s.gpu_due(i), Some(t + ms(130) + i - LEAD));
        // Never far off the plain rhythm.
        s.app_tick = Some(t + ms(900));
        assert_eq!(s.gpu_due(i), Some(t + i * 3 / 2));
        s.app_tick = Some(t + ms(1));
        assert_eq!(s.gpu_due(i), Some(t + ms(1) + i - LEAD));
        assert_eq!(s.gpu_due(ms(100)), Some(t + ms(75)));
        // Paused: nothing to time.
        assert_eq!(s.gpu_due(Duration::ZERO), None);
    }

    fn adapter(key: u64, vendor_id: u32) -> kmt::Adapter {
        kmt::Adapter {
            key,
            name: format!("GPU {key}"),
            vendor_id,
            kind: if vendor_id == NVIDIA { GpuKind::Discrete } else { GpuKind::Integrated },
            dedicated_total: Some(8 << 30),
            shared_total: Some(1 << 34),
            address: Some((key as u32, 0, 0)),
            wddm: None,
            driver_version: None,
            driver_date: None,
            nodes: Vec::new(),
            segments: Vec::new(),
            perf_data: false,
        }
    }

    fn keys(s: &Sampler) -> Vec<u64> {
        s.gpus.iter().map(|l| l.info.key).collect()
    }

    /// A driver restart: the GPU goes missing for a while and comes back under a new key.
    #[test]
    fn adapter_changes_are_followed_closely() {
        const INTEL: u32 = 0x8086;
        let mut s = Sampler::default();
        let t0 = Instant::now();
        s.listed = Some(t0);
        s.apply_listing(t0, true, false, Some(vec![1, 2, 3]), Ok(vec![adapter(1, INTEL), adapter(2, NVIDIA)]));
        assert_eq!(keys(&s), [2, 1]);
        // The first listing is no change: the next check comes after RELIST.
        assert!(!s.relist_due(t0 + RELIST_SOON) && s.relist_due(t0 + RELIST));
        s.gpus.iter_mut().for_each(|l| l.gpu.util_hist[HIST - 1] = 42.0);

        // A read failed and the listing failed too: the GPUs, their histories and the keys they were listed
        // under stay, and the next check comes soon.
        let t1 = t0 + Duration::from_secs(5);
        s.listed = Some(t1);
        s.apply_listing(t1, false, true, Some(vec![1, 3]), Err(NO_GPU.into()));
        assert_eq!(keys(&s), [2, 1]);
        assert!(s.gpus.iter().all(|l| l.gpu.util_hist[HIST - 1] == 42.0));
        assert_eq!((s.keys.as_slice(), &s.error), (&[1, 2, 3][..], &None));
        assert!(s.relist_due(t1 + RELIST_SOON));

        // The NVIDIA GPU is gone for a while; the list is checked every RELIST_SOON meanwhile...
        s.apply_listing(t1, false, true, Some(vec![1, 3]), Ok(vec![adapter(1, INTEL)]));
        assert_eq!((keys(&s), s.keys.clone()), (vec![1], vec![1, 3]));
        let t2 = t1 + Duration::from_secs(20);
        s.listed = Some(t2);
        assert!(!s.relist_due(t2 + RELIST_SOON / 2) && s.relist_due(t2 + RELIST_SOON));
        // ...so it is back within RELIST_SOON under its new key, the other GPU's history intact.
        s.apply_listing(t2 + RELIST_SOON, false, false, Some(vec![1, 4]), Ok(vec![adapter(1, INTEL), adapter(4, NVIDIA)]));
        assert_eq!(keys(&s), [4, 1]);
        assert_eq!(s.gpus[1].gpu.util_hist[HIST - 1], 42.0);
        // Once nothing changed for SETTLE, back to RELIST.
        let calm = t2 + RELIST_SOON + SETTLE;
        s.listed = Some(calm);
        assert!(!s.relist_due(calm + RELIST_SOON) && s.relist_due(calm + RELIST));

        // A single-GPU PC: no GPU while the driver restarts, then the GPU again and no error.
        s.apply_listing(calm, false, true, Some(vec![3]), Ok(Vec::new()));
        assert_eq!(s.error.as_deref(), Some(NO_GPU));
        s.apply_listing(calm, false, false, Some(vec![5]), Ok(vec![adapter(5, NVIDIA)]));
        assert_eq!((keys(&s), &s.error), (vec![5], &None));
    }

    /// A driver restart re-adds the NVIDIA GPU under a new key, or leaves NVML's session dead: NVML starts
    /// over (where NVML is installed).
    #[test]
    fn nvml_restarts_after_a_driver_restart() {
        let Some(n) = nvml::Nvml::load() else {
            return;
        };
        let mut s = Sampler::default();
        let t = Instant::now();
        s.apply_listing(t, true, false, Some(vec![2]), Ok(vec![adapter(2, NVIDIA)]));
        s.nvml = Some(n);
        s.nvml_tried = Some((s.keys.clone(), t));
        // The same GPU listed again: NVML stays.
        s.apply_listing(t, false, true, Some(vec![2]), Ok(vec![adapter(2, NVIDIA)]));
        assert!(s.nvml.is_some());
        // Back under a new key: NVML starts over, and the next attach loads it again.
        s.apply_listing(t, false, true, Some(vec![5]), Ok(vec![adapter(5, NVIDIA)]));
        assert!(s.nvml.is_none() && s.nvml_tried.is_none());
        s.attach_nvml(t);
        assert!(s.nvml.is_some());
        // A GPU NVML read before, every reading failing NVML_LOST samples in a row: the session is dead.
        let l = &mut s.gpus[0];
        (l.nvml, l.nvml_ok, l.nvml_fails) = (Some(0), true, NVML_LOST - 1);
        assert!(!s.nvml_lost());
        s.gpus[0].nvml_fails = NVML_LOST;
        assert!(s.nvml_lost());
        // One it never read doesn't count (no restart loop).
        s.gpus[0].nvml_ok = false;
        assert!(!s.nvml_lost());
    }

    /// Routine samples leave the frames to the app's refresh; what it wouldn't show in time asks for one.
    #[test]
    fn only_notable_changes_ask_for_a_frame() {
        let sh = Shared::new(false);
        let mut s = Sampler::default();
        s.updated = Some(Instant::now());
        // GPUs appearing are notable; the same GPUs with new values aren't.
        s.published = Arc::new(vec![gpu(1, GpuKind::Discrete, None)]);
        assert!(s.publish(&sh));
        s.updated = Some(Instant::now());
        s.published = Arc::new(vec![gpu(1, GpuKind::Discrete, Some(1 << 30))]);
        assert!(!s.publish(&sh));
        // The process list's first rows are; new rows after that aren't.
        s.procs_ready = true;
        assert!(s.publish(&sh));
        s.procs = Arc::new(vec![row(3)]);
        assert!(!s.publish(&sh));
        // An error appearing or clearing is, and so are GPUs going away.
        s.error = Some(NO_GPU.into());
        assert!(s.publish(&sh));
        s.error = None;
        assert!(s.publish(&sh));
        s.published = Arc::new(Vec::new());
        assert!(s.publish(&sh));
        assert_eq!(lock(&sh.view).procs.len(), 1);
    }

    /// The first `updated` other than `after` (within 10 s).
    fn next_update(hub: &GpuHub, after: Option<Instant>) -> Option<Instant> {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(10) {
            let u = hub.view().updated;
            if u.is_some() && u != after {
                return u;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        None
    }

    /// Worker scheduling end to end: idles without a timeout, wakes on set_visible, freezes when paused,
    /// stops when dropped. Reads the real GPUs (but no process counters).
    #[test]
    fn hub_wakes_and_idles() {
        let hub = GpuHub::new(&egui::Context::default());
        std::thread::sleep(Duration::from_millis(200));
        assert!(hub.view().updated.is_none(), "sampled while nothing was visible");
        hub.set_visible(true, None);
        let first = next_update(&hub, None).expect("no sample after becoming visible");
        let real = next_update(&hub, Some(first)).expect("no real sample after the baseline");
        assert!(real - first < Duration::from_millis(900), "the real sample came late");
        hub.set_visible(false, None);
        std::thread::sleep(Duration::from_millis(1500));
        let frozen = hub.view().updated;
        std::thread::sleep(Duration::from_millis(1500));
        assert_eq!(hub.view().updated, frozen, "kept sampling while hidden");
        assert!(frozen >= Some(real));
        // Paused: values freeze, on screen or not.
        hub.set_interval_ms(0);
        hub.set_visible(true, None);
        std::thread::sleep(Duration::from_millis(600));
        assert_eq!(hub.view().updated, frozen, "sampled while paused");
        drop(hub);

        // Paused before anything was measured: the first values still come (a baseline, then a real sample),
        // then nothing.
        let hub = GpuHub::new(&egui::Context::default());
        hub.set_interval_ms(0);
        hub.set_visible(true, None);
        let first = next_update(&hub, None).expect("no first sample while paused");
        let real = next_update(&hub, Some(first)).expect("no real sample while paused");
        std::thread::sleep(Duration::from_millis(1300));
        assert_eq!(hub.view().updated, Some(real), "kept sampling while paused");
    }

    fn dump(s: &Sampler) {
        let mb = |b: Option<u64>| b.map_or("-".into(), |b| format!("{:.1} MB", b as f64 / (1u64 << 20) as f64));
        for l in &s.gpus {
            let g = &l.gpu;
            println!("== {} (key {:#x}, vendor {:?} {:#06x}, {:?}, slow nodes {:?})", g.name, g.key, g.vendor, l.info.vendor_id, g.kind, l.slow);
            println!("   driver {:?} / vendor {:?} / date {:?} / {:?} / {:?}", g.driver_version, g.vendor_driver, g.driver_date, g.wddm, g.location);
            println!("   util {:.1} %   engines:", g.util);
            for e in &g.engines {
                println!("      {:<18} {:5.1} %  hist tail {:?}", e.name, e.util, &e.hist[HIST - 3..]);
            }
            let nodes: Vec<String> = l.info.nodes.iter().map(|n| format!("{}:{}", n.index, n.name)).collect();
            println!("   nodes {}", nodes.join(" "));
            println!("   segments {:?}", l.info.segments);
            println!("   dedicated {} / {}   shared {} / {}", mb(g.dedicated_used), mb(g.dedicated_total), mb(g.shared_used), mb(g.shared_total));
            let t = &g.sensors;
            println!(
                "   sensors from {:?} (perf data {}): temp {:?} C, power {:?} W / limit {:?} W, power {:?} %, fan {:?} % {:?} rpm",
                g.sensors_from, l.info.perf_data, t.temp_c, t.power_w, t.power_limit_w, t.power_pct, t.fan_pct, t.fan_rpm
            );
            println!(
                "      core {:?}/{:?} MHz, mem {:?}/{:?} MHz, P{:?}, held back by {:?}, PCIe {:?} of {:?}, encoder {:?} %, decoder {:?} %",
                t.core_mhz, t.core_max_mhz, t.mem_mhz, t.mem_max_mhz, t.pstate, t.throttle, t.pcie, t.pcie_max, t.encoder_pct, t.decoder_pct
            );
            println!(
                "   hist tails: util {:?} mem {:?} temp {:?} power {:?}",
                &g.util_hist[HIST - 3..],
                &g.mem_hist[HIST - 3..],
                &g.temp_hist[HIST - 3..],
                &g.power_hist[HIST - 3..]
            );
        }
        println!("error {:?}, relist forced {}, settling {}", s.error, s.relist_now, s.settle_until.is_some());
    }

    /// Prints every field for every GPU and the busiest processes, cross-checks the per-process busy sums
    /// against Windows' own node counters, then times the ticks.
    /// cargo test --release live -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live() {
        let mut s = Sampler::default();
        let t = Instant::now();
        s.tick();
        println!("first tick (listing, NVML start, baseline): {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
        s.show(true, true);
        s.ensure_engine_query();
        std::thread::sleep(Duration::from_millis(1000));
        // Both sources over the same second: D3DKMT node times and the per-process counters.
        let before: Vec<Vec<Option<i64>>> = s.gpus.iter().map(|l| l.info.nodes.iter().map(|n| kmt::node_time(l.info.key, n.index).map(|x| x.0)).collect()).collect();
        let t0 = Instant::now();
        s.tick();
        let wall = t0.elapsed();
        std::thread::sleep(Duration::from_millis(1000));
        let t1 = Instant::now();
        s.tick();
        let after: Vec<Vec<Option<i64>>> = s.gpus.iter().map(|l| l.info.nodes.iter().map(|n| kmt::node_time(l.info.key, n.index).map(|x| x.0)).collect()).collect();
        let span = (t1.elapsed() + Duration::from_millis(1000) + wall).as_nanos() as i64 / 100;
        dump(&s);
        for (l, (b, a)) in s.gpus.iter().zip(before.iter().zip(&after)) {
            let direct: Vec<String> = l
                .info
                .nodes
                .iter()
                .enumerate()
                .filter(|(i, _)| l.node_group[*i] != usize::MAX)
                .map(|(i, n)| format!("{}={:.1}", n.name, b[i].zip(a[i]).and_then(|(b, a)| kmt::busy_pct(b, a, span)).unwrap_or(f32::NAN)))
                .collect();
            println!("   {} node busy % over ~2 s straight from D3DKMT: {}", l.gpu.name, direct.join(" "));
        }
        println!("procs ready {} ({} rows):", s.procs_ready, s.procs.len());
        for p in s.procs.iter().take(12) {
            println!("   pid {:>6} gpu {:#x} {:5.1} % {:<14} dedicated {:>8.1} MB shared {:>7.1} MB", p.pid, p.gpu, p.util, p.engine, p.dedicated as f64 / 1048576.0, p.shared as f64 / 1048576.0);
        }

        // Cost per tick at the app's default 1 s rhythm (drivers and NVML cache values and let the GPU sleep
        // between samples, so back-to-back timings would flatter them). CPU time from this thread's cycles.
        const N: u32 = 12;
        const GAP: Duration = Duration::from_millis(1000);
        let mhz = cycles_per_us();
        let part = |label: &str, f: &mut dyn FnMut()| {
            let (mut wall, mut cyc, mut worst) = (Duration::ZERO, 0u64, Duration::ZERO);
            for _ in 0..N {
                std::thread::sleep(GAP);
                let (t, c) = (Instant::now(), thread_cycles());
                f();
                let e = t.elapsed();
                cyc += thread_cycles() - c;
                wall += e;
                worst = worst.max(e);
            }
            println!(
                "{label}: {:.0} us wall (worst {:.0}), {:.0} us CPU per tick",
                wall.as_secs_f64() * 1e6 / N as f64,
                worst.as_secs_f64() * 1e6,
                cyc as f64 / mhz / N as f64
            );
        };
        let show = |s: &mut Sampler, procs: bool, full: bool| {
            s.show(procs, full);
            s.ensure_engine_query();
        };
        show(&mut s, false, false);
        part("(a) card only: whole tick", &mut || {
            s.tick();
        });
        show(&mut s, false, true);
        part("(a') GPU tab overview: whole tick", &mut || {
            s.tick();
        });
        show(&mut s, true, false);
        part("(b) GPU tab processes page: whole tick", &mut || {
            s.tick();
        });
        show(&mut s, false, false);

        let mut e = procs::EngineTimes::open().unwrap();
        let mut busy = Vec::new();
        part("   engine counters (query, parse, deltas)", &mut || {
            e.sample(&mut busy);
        });
        let (mut q, mut w) = (0.0, 0.0);
        for _ in 0..N {
            std::thread::sleep(GAP);
            let (a, b) = e.bench();
            q += a;
            w += b;
        }
        println!("      of which the query {:.0} us, walking + parsing the instances {:.0} us", q / N as f64, w / N as f64);
        let mut m = procs::Memory::open().unwrap();
        part("   process memory counters", &mut || drop(m.sample()));
        if let (Some(n), Some(i)) = (&s.nvml, s.gpus[0].nvml) {
            let mut x = Sensors::default();
            part("   NVML light (card)", &mut || {
                n.read(i, &mut x, false);
            });
            part("   NVML full (GPU tab)", &mut || {
                n.read(i, &mut x, true);
            });
        }
        for l in &s.gpus {
            let nodes: Vec<u32> = l.info.nodes.iter().enumerate().filter(|(i, _)| l.node_group[*i] != usize::MAX).map(|(_, n)| n.index).collect();
            let key = l.info.key;
            part(&format!("   D3DKMT node queries, {} ({} nodes)", l.gpu.name, nodes.len()), &mut || {
                for &n in &nodes {
                    let _ = kmt::node_time(key, n);
                }
            });
            let segs: Vec<u32> = l.info.segments.iter().map(|g| g.id).collect();
            part(&format!("   D3DKMT segments + perf data, {}", l.gpu.name), &mut || {
                for &g in &segs {
                    let _ = kmt::segment_used(key, g);
                }
                let _ = kmt::adapter_perf(key);
            });
        }
    }

    fn thread_cycles() -> u64 {
        use windows_sys::Win32::System::Threading::GetCurrentThread;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn QueryThreadCycleTime(thread: windows_sys::Win32::Foundation::HANDLE, cycles: *mut u64) -> i32;
        }
        let mut c = 0u64;
        unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut c) };
        c
    }

    /// Thread cycles per microsecond (spins for 50 ms).
    fn cycles_per_us() -> f64 {
        let (t, c) = (Instant::now(), thread_cycles());
        while t.elapsed() < Duration::from_millis(50) {
            std::hint::spin_loop();
        }
        (thread_cycles() - c) as f64 / (t.elapsed().as_secs_f64() * 1e6)
    }

    /// The worker's CPU use while nothing is visible, and while sampling (whole test process, which is
    /// otherwise asleep), from the process's CPU cycles.
    #[test]
    #[ignore]
    fn idle_cost() {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn QueryProcessCycleTime(process: windows_sys::Win32::Foundation::HANDLE, cycles: *mut u64) -> i32;
        }
        let cycles = || {
            let mut c = 0u64;
            unsafe { QueryProcessCycleTime(windows_sys::Win32::System::Threading::GetCurrentProcess(), &mut c) };
            c
        };
        let mhz = cycles_per_us();
        let hub = GpuHub::new(&egui::Context::default());
        hub.set_visible(true, Some(GPage::Overview));
        std::thread::sleep(Duration::from_secs(2));
        hub.set_visible(false, None);
        std::thread::sleep(Duration::from_millis(300));
        let window = |label: &str| {
            let (c, t) = (cycles(), Instant::now());
            std::thread::sleep(Duration::from_secs(10));
            let us = (cycles() - c) as f64 / mhz;
            println!("{label}: {:.3} ms CPU in {:.1} s ({:.0} us per second)", us / 1e3, t.elapsed().as_secs_f64(), us / t.elapsed().as_secs_f64());
        };
        window("nothing visible");
        hub.set_visible(true, None);
        std::thread::sleep(Duration::from_millis(500));
        window("card visible (1 s interval)");
        hub.set_visible(true, Some(GPage::Overview));
        std::thread::sleep(Duration::from_millis(500));
        window("GPU tab overview visible (1 s interval)");
        hub.set_visible(false, Some(GPage::Processes));
        std::thread::sleep(Duration::from_millis(1500));
        window("GPU tab processes page visible (1 s interval)");
        println!("rows {}", hub.view().procs.len());
        // Hidden long enough for the worker to stop, then shown again: how soon is there a fresh sample?
        hub.set_visible(false, None);
        std::thread::sleep(Duration::from_millis(300));
        let before = hub.view().updated;
        let t = Instant::now();
        hub.set_visible(true, None);
        while hub.view().updated == before && t.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_micros(200));
        }
        let first = t.elapsed();
        let before = hub.view().updated;
        while hub.view().updated == before && t.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_micros(200));
        }
        println!("hidden -> visible: baseline after {:.1} ms, first measured sample after {:.1} ms", first.as_secs_f64() * 1e3, t.elapsed().as_secs_f64() * 1e3);
    }
}
