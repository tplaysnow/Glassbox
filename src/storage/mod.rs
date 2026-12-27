//! Storage: volumes, physical disks, live activity, a space analyzer and cleanup.
//!
//! `StorHub` owns one background thread ("glassbox-storage") that only polls while the Storage tab is on
//! screen, plus short-lived worker threads for scans and actions. The UI reads `Arc` snapshots via `view()`
//! and never blocks on the disk.

pub mod actions;
pub mod analyzer;
pub mod cleanup;
pub mod disks;
pub mod model;
pub mod perf;
pub mod sense;
pub mod volumes;

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};

use crate::demand::Demand;
use model::*;

/// Sub-tabs of the Storage tab.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum SPage {
    #[default]
    Overview,
    Disks,
    Space,
    Cleanup,
}

impl SPage {
    pub const ALL: [SPage; 4] = [SPage::Overview, SPage::Disks, SPage::Space, SPage::Cleanup];

    pub fn label(self) -> &'static str {
        match self {
            SPage::Overview => "Overview",
            SPage::Disks => "Disks",
            SPage::Space => "Space",
            SPage::Cleanup => "Cleanup",
        }
    }

    fn code(self) -> u8 {
        self as u8 + 1
    }

    fn from_code(c: u8) -> Option<SPage> {
        SPage::ALL.get(c.checked_sub(1)? as usize).copied()
    }
}

#[derive(Default)]
struct State {
    drives: Arc<Drives>,
    space: Arc<SpaceState>,
    /// Bumped whenever a new scan replaces `space.tree`; node ids are only valid within one scan.
    space_gen: u64,
    cleanup: Arc<CleanupState>,
    /// Storage Sense as last read from the registry and shown (cleanup.sense may hold an optimistic edit):
    /// what the user's edits are relative to. None until the first read.
    sense_base: Option<StorageSense>,
    /// Messages for the user (text, is_error), drained by the UI into toasts.
    notices: Vec<(String, bool)>,
}

/// Immutable snapshot of everything the Storage tab shows.
#[derive(Clone, Default)]
pub struct StorView {
    pub drives: Arc<Drives>,
    pub space: Arc<SpaceState>,
    pub cleanup: Arc<CleanupState>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Default)]
struct Ctl {
    visible: AtomicU8,
    /// Pages whose data an AI app asked for, by `SPage as usize`.
    wanted: Demand<4>,
    worker_started: AtomicBool,
    disks_now: AtomicBool,
    analyzing: AtomicBool,
    analyze_cancel: Arc<AtomicBool>,
    cleanup_scanning: AtomicBool,
    cleanup_cancel: Arc<AtomicBool>,
    cleanup_scanned: AtomicBool,
    /// Storage Sense was read since the Cleanup page was last shown (cleared when the page is left, and when
    /// the window gets focus back).
    sense_read: AtomicBool,
    /// The window had focus at the last `set_visible`.
    focused: AtomicBool,
    /// Storage Sense writes: newest request wins, writes never interleave (reads also take sense_write).
    sense_gen: AtomicU64,
    /// The newest request that has finished (equal to sense_gen when no write is pending).
    sense_done: AtomicU64,
    /// Recycle Bin re-measurements started (see `remeasure_bin`).
    bin_epoch: AtomicU64,
    sense_write: Mutex<()>,
    /// Re-list volumes now (after a rename, format or eject).
    vols_now: AtomicBool,
    /// Space tree edits (recycles) apply one at a time, each to the newest tree.
    tree_edit: Mutex<()>,
    /// Moving things to the Recycle Bin (shared) never overlaps emptying it (exclusive, from the size check
    /// on), so nothing recycled meanwhile is deleted unseen.
    bin: RwLock<()>,
}

#[derive(Clone)]
pub struct StorHub {
    state: Arc<Mutex<State>>,
    ctl: Arc<Ctl>,
    ctx: egui::Context,
}

fn spawn_named(name: &str, f: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new().name(name.to_owned()).spawn(f);
}

impl StorHub {
    pub fn new(ctx: &egui::Context) -> Self {
        Self {
            state: Arc::new(Mutex::new(State::default())),
            ctl: Arc::new(Ctl::default()),
            ctx: ctx.clone(),
        }
    }

    pub fn view(&self) -> StorView {
        let s = lock(&self.state);
        StorView {
            drives: s.drives.clone(),
            space: s.space.clone(),
            cleanup: s.cleanup.clone(),
        }
    }

    /// Messages produced by background actions since the last call (text, is_error).
    pub fn take_notices(&self) -> Vec<(String, bool)> {
        std::mem::take(&mut lock(&self.state).notices)
    }

    fn notify(&self, text: impl Into<String>, error: bool) {
        lock(&self.state).notices.push((text.into(), error));
        self.ctx.request_repaint();
    }

    /// Call every frame: Some(page) while the Storage tab is on screen, None otherwise.
    pub fn set_visible(&self, page: Option<SPage>) {
        self.ctl.visible.store(page.map_or(0, SPage::code), Ordering::Relaxed);
        if page.is_some() {
            self.start_worker();
        }
        // Window focus changes repaint, so this sees every return to the window.
        let focused = self.ctx.input(|i| i.focused);
        let refocused = focused && !self.ctl.focused.swap(focused, Ordering::Relaxed);
        if page == Some(SPage::Cleanup) {
            if !self.ctl.cleanup_scanned.load(Ordering::Relaxed) {
                self.scan_cleanup();
            }
            // Storage Sense is read whenever the page is shown anew, and again when the user comes back to the
            // window (perhaps from Storage Sense's page in Settings, which this page links to).
            if refocused {
                self.ctl.sense_read.store(false, Ordering::Relaxed);
            }
            if !self.ctl.sense_read.swap(true, Ordering::AcqRel) {
                let hub = self.clone();
                spawn_named("glassbox-sense", move || {
                    let _serial = lock(&hub.ctl.sense_write);
                    hub.read_sense();
                    hub.ctx.request_repaint();
                });
            }
        } else {
            // Read again when the page is shown again: the user may change Storage Sense in Settings meanwhile.
            self.ctl.sense_read.store(false, Ordering::Relaxed);
        }
    }

    /// Reads Storage Sense and shows it. The caller holds `sense_write`.
    fn read_sense(&self) -> StorageSense {
        let generation = self.ctl.sense_gen.load(Ordering::Acquire);
        let now = sense::read();
        let mut s = lock(&self.state);
        // While a change is pending, its own write reads the settings back (and they stay the base its edit
        // was made on).
        if self.ctl.sense_gen.load(Ordering::Acquire) == generation && self.ctl.sense_done.load(Ordering::Acquire) == generation {
            s.sense_base = Some(now.clone());
            let c = Arc::make_mut(&mut s.cleanup);
            c.sense = now.clone();
            c.sense_loaded = true;
        }
        now
    }

    /// An AI app asked for this page's data: keep it fresh for `time`, whatever is on screen.
    pub fn want(&self, page: SPage, time: Duration) {
        self.ctl.wanted.want(page as usize, time);
        self.start_worker();
    }

    fn start_worker(&self) {
        if !self.ctl.worker_started.swap(true, Ordering::AcqRel) {
            let hub = self.clone();
            spawn_named("glassbox-storage", move || worker(hub));
        }
    }

    /// Re-read physical disks (model, partitions, health) now.
    pub fn refresh_disks(&self) {
        self.ctl.disks_now.store(true, Ordering::Relaxed);
    }

    // ---------------------------------------------------------------- space analyzer

    pub fn is_analyzing(&self) -> bool {
        self.ctl.analyzing.load(Ordering::Relaxed)
    }

    /// Analyze a folder or drive root (e.g. "C:\\"). Replaces the previous result when done.
    pub fn analyze(&self, root: String) {
        if self.ctl.analyzing.swap(true, Ordering::AcqRel) {
            return;
        }
        self.ctl.analyze_cancel.store(false, Ordering::Relaxed);
        let expected = {
            let s = lock(&self.state);
            let r = root.to_ascii_uppercase();
            s.drives.volumes.iter().find(|v| r.starts_with(&v.root.to_ascii_uppercase()) && r.len() <= 3).map_or(0, |v| v.used())
        };
        {
            let mut s = lock(&self.state);
            let sp = Arc::make_mut(&mut s.space);
            sp.scanning = true;
            sp.target = Some(root.clone());
            sp.started = Some(Instant::now());
            sp.progress = SpaceProgress {
                expected_bytes: expected,
                ..Default::default()
            };
            sp.error = None;
        }
        let hub = self.clone();
        spawn_named("glassbox-analyze", move || {
            let st = hub.state.clone();
            let ctx = hub.ctx.clone();
            let progress = move |p: SpaceProgress| {
                Arc::make_mut(&mut lock(&st).space).progress = p;
                ctx.request_repaint();
            };
            let res = analyzer::scan(&root, expected, &progress, &hub.ctl.analyze_cancel);
            {
                let mut s = lock(&hub.state);
                let new_scan = res.is_ok();
                let sp = Arc::make_mut(&mut s.space);
                sp.scanning = false;
                match res {
                    Ok(tree) => sp.tree = Some(Arc::new(tree)),
                    Err(e) => sp.error = Some(e),
                }
                if new_scan {
                    s.space_gen += 1;
                }
            }
            hub.ctl.analyzing.store(false, Ordering::Release);
            hub.ctx.request_repaint();
        });
    }

    pub fn cancel_analyze(&self) {
        self.ctl.analyze_cancel.store(true, Ordering::Relaxed);
    }

    /// Move an analyzed file or folder to the Recycle Bin, then update the tree. seen is the tree the user
    /// picked id from: ids belong to one scan, so the request is dropped if a newer scan replaced it.
    pub fn recycle_node(&self, seen: &SpaceTree, id: NodeId) {
        let (tree, scan) = {
            let s = lock(&self.state);
            (s.space.tree.clone(), s.space_gen)
        };
        let Some(tree) = tree else {
            return;
        };
        if !std::ptr::eq(tree.as_ref(), seen) {
            self.notify("The scan was just updated \u{2014} select the item again.", true);
            return;
        }
        let Some(node) = tree.node(id) else {
            return;
        };
        if node.kind == NodeKind::SmallFiles || id == tree.root || node.removed {
            return;
        }
        let path = tree.path(id);
        let name = node.name.to_string();
        let hub = self.clone();
        spawn_named("glassbox-recycle", move || match hub.recycle_now(scan, id, path) {
            Ok(()) => {
                hub.notify(format!("Moved \u{201c}{name}\u{201d} to the Recycle Bin"), false);
                hub.remeasure_bin();
            }
            Err(e) => hub.notify(e, true),
        });
    }

    /// The analyzed tree and the scan it belongs to, for `recycle_now`.
    pub fn space_tree(&self) -> Option<(Arc<SpaceTree>, u64)> {
        let s = lock(&self.state);
        s.space.tree.clone().map(|t| (t, s.space_gen))
    }

    /// Moves node `id` of scan `scan`, at `path`, to the Recycle Bin and takes it out of the tree. Blocks until
    /// it is done. Frees no space, so it isn't counted in `freed` (emptying the bin is).
    pub fn recycle_now(&self, scan: u64, id: NodeId, path: String) -> Result<(), String> {
        {
            let _bin = self.ctl.bin.read().unwrap_or_else(|e| e.into_inner());
            actions::recycle(&[path])?;
        }
        self.remove_from_tree(scan, id);
        Ok(())
    }

    /// Mark `id` removed in the current tree if it still comes from scan `scan`. Recycles can finish in any
    /// order: edits apply one at a time, each to the newest tree, so none is lost. The copy is made outside
    /// the state lock (the UI reads the old tree meanwhile); only a new scan can replace the tree in between.
    fn remove_from_tree(&self, scan: u64, id: NodeId) {
        let _one = lock(&self.ctl.tree_edit);
        let cur = {
            let s = lock(&self.state);
            match &s.space.tree {
                Some(t) if s.space_gen == scan => t.clone(),
                _ => return, // a new scan replaced it: its ids mean other files
            }
        };
        if cur.node(id).is_none_or(|n| n.removed) {
            return; // gone already (e.g. its folder was recycled first)
        }
        let mut updated = (*cur).clone();
        analyzer::remove(&mut updated, id);
        let mut s = lock(&self.state);
        if s.space_gen == scan && s.space.tree.as_ref().is_some_and(|t| Arc::ptr_eq(t, &cur)) {
            Arc::make_mut(&mut s.space).tree = Some(Arc::new(updated));
        }
        drop(s);
        self.ctx.request_repaint();
    }

    /// The Recycle Bin just grew: until it is measured again its cleanup item has no size, so neither the
    /// item nor "Clean safe items" offers to empty it at the old (smaller) size.
    pub fn remeasure_bin(&self) {
        let item = {
            let mut s = lock(&self.state);
            if !s.cleanup.items.iter().any(|x| x.action == CleanAction::EmptyRecycleBin && !x.busy) {
                return; // not scanned yet, or being emptied (that run measures it when done)
            }
            let c = Arc::make_mut(&mut s.cleanup);
            let Some(x) = c.items.iter_mut().find(|x| x.action == CleanAction::EmptyRecycleBin && !x.busy) else {
                return;
            };
            x.size = None;
            // Overlapping recycles each re-measure; only the newest measurement may install its size.
            (x.clone(), self.ctl.bin_epoch.fetch_add(1, Ordering::AcqRel) + 1)
        };
        let (item, epoch) = item;
        self.ctx.request_repaint();
        let (size, files) = cleanup::measure(&item, &AtomicBool::new(false));
        let mut s = lock(&self.state);
        if self.ctl.bin_epoch.load(Ordering::Acquire) != epoch {
            return;
        }
        let c = Arc::make_mut(&mut s.cleanup);
        if let Some(x) = c.items.iter_mut().find(|x| x.id == item.id && !x.busy) {
            x.size = Some(size);
            x.files = files;
        }
        drop(s);
        self.ctx.request_repaint();
    }

    // ---------------------------------------------------------------- cleanup

    /// Find cleanup opportunities and measure them.
    pub fn scan_cleanup(&self) {
        if self.ctl.cleanup_scanning.swap(true, Ordering::AcqRel) {
            return;
        }
        self.ctl.cleanup_scanned.store(true, Ordering::Relaxed);
        self.ctl.cleanup_cancel.store(false, Ordering::Relaxed);
        Arc::make_mut(&mut lock(&self.state).cleanup).scanning = true;
        self.ctx.request_repaint();
        let hub = self.clone();
        spawn_named("glassbox-cleanup", move || {
            let mut items = cleanup::discover();
            {
                let mut s = lock(&hub.state);
                let c = Arc::make_mut(&mut s.cleanup);
                carry_running(&c.items, &mut items);
                c.items = items.clone();
            }
            hub.ctx.request_repaint();
            // A few items at a time, so one huge folder (a 140k-file %TEMP%) doesn't hold up the small ones.
            let next = std::sync::atomic::AtomicUsize::new(0);
            let busy = |id: &str| lock(&hub.state).cleanup.items.iter().any(|x| x.id == id && x.busy);
            std::thread::scope(|sc| {
                for _ in 0..items.len().min(4) {
                    sc.spawn(|| {
                        while let Some(it) = items.get(next.fetch_add(1, Ordering::Relaxed)) {
                            if hub.ctl.cleanup_cancel.load(Ordering::Relaxed) {
                                break;
                            }
                            if busy(&it.id) {
                                continue; // being cleaned: the run measures it when it finishes
                            }
                            let (size, files) = cleanup::measure(it, &hub.ctl.cleanup_cancel);
                            let mut s = lock(&hub.state);
                            if let Some(x) = Arc::make_mut(&mut s.cleanup).items.iter_mut().find(|x| x.id == it.id && !x.busy) {
                                x.size = Some(size);
                                x.files = files;
                            }
                            drop(s);
                            hub.ctx.request_repaint();
                        }
                    });
                }
            });
            {
                let mut s = lock(&hub.state);
                let c = Arc::make_mut(&mut s.cleanup);
                c.scanning = false;
                c.updated = Some(Instant::now());
            }
            hub.ctl.cleanup_scanning.store(false, Ordering::Release);
            hub.ctx.request_repaint();
        });
    }

    /// Perform a cleanup item's action (the UI confirms first).
    pub fn run_cleanup(&self, id: &str) {
        self.run_cleanup_of(id, None);
    }

    /// The same for something the user said yes to a while ago, when it was `shown` bytes.
    pub fn run_cleanup_of(&self, id: &str, shown: Option<u64>) {
        let mut item = {
            let mut s = lock(&self.state);
            let c = Arc::make_mut(&mut s.cleanup);
            let Some(x) = c.items.iter_mut().find(|x| x.id == id) else {
                return;
            };
            if x.busy {
                return;
            }
            x.busy = true;
            x.clone()
        };
        item.size = shown.or(item.size);
        self.ctx.request_repaint();
        let hub = self.clone();
        spawn_named("glassbox-clean", move || {
            let bin = &hub.ctl.bin;
            let _emptying = (item.action == CleanAction::EmptyRecycleBin).then(|| bin.write().unwrap_or_else(|e| e.into_inner()));
            let _recycling = (item.action == CleanAction::Recycle).then(|| bin.read().unwrap_or_else(|e| e.into_inner()));
            if item.action == CleanAction::EmptyRecycleBin {
                // Emptying is permanent: only what the user was shown. Anything recycled since (here or in
                // Explorer) gets a fresh look first.
                let now = actions::recycle_bin_size();
                if bin_grew(item.size, now.map(|(bytes, _)| bytes)) {
                    let msg = match now {
                        Some(_) => "The Recycle Bin changed \u{2014} review it and try again",
                        None => "Glassbox couldn't check what's in the Recycle Bin, so it wasn't emptied.",
                    };
                    let mut s = lock(&hub.state);
                    if let Some(x) = Arc::make_mut(&mut s.cleanup).items.iter_mut().find(|x| x.id == item.id) {
                        x.busy = false;
                        if let Some((bytes, n)) = now {
                            x.size = Some(bytes);
                            x.files = n;
                        }
                        x.result = Some(msg.to_owned());
                        x.result_ok = false;
                    }
                    s.notices.push((msg.to_owned(), true));
                    drop(s);
                    hub.ctx.request_repaint();
                    return;
                }
            }
            let res = cleanup::run(&item);
            let (size, files) = cleanup::measure(&item, &AtomicBool::new(false));
            let mut s = lock(&hub.state);
            let c = Arc::make_mut(&mut s.cleanup);
            let mut note = None;
            if let Some(x) = c.items.iter_mut().find(|x| x.id == item.id) {
                x.busy = false;
                x.size = Some(size);
                x.files = files;
                match &res {
                    Ok((_, summary)) => x.result = Some(summary.clone()),
                    Err(e) => x.result = Some(e.clone()),
                }
                x.result_ok = res.is_ok();
            }
            let recycled = item.action == CleanAction::Recycle && res.is_ok();
            match res {
                Ok((freed, summary)) => {
                    // Moving to the Recycle Bin frees nothing yet; emptying it later counts.
                    if item.action != CleanAction::Recycle {
                        c.freed += freed;
                    }
                    note = Some((summary, false));
                }
                Err(e) => note = note.or(Some((e, true))),
            }
            if let Some(n) = note {
                s.notices.push(n);
            }
            drop(s);
            hub.ctx.request_repaint();
            if recycled {
                hub.remeasure_bin();
            }
        });
    }

    /// Change Storage Sense settings (writes the user's Storage Sense configuration). `new` is the settings
    /// shown with the user's edit; only the settings that differ from the last read are written, so changes
    /// made in Windows Settings since then are kept.
    pub fn set_sense(&self, new: StorageSense) {
        let generation = self.ctl.sense_gen.fetch_add(1, Ordering::AcqRel) + 1;
        // Show the change at once; the read-back below confirms (or corrects) it.
        Arc::make_mut(&mut lock(&self.state).cleanup).sense = new.clone();
        self.ctx.request_repaint();
        let hub = self.clone();
        spawn_named("glassbox-sense", move || {
            let _serial = lock(&hub.ctl.sense_write);
            if hub.ctl.sense_gen.load(Ordering::Acquire) != generation {
                return; // A newer change is queued behind us and carries the user's latest intent.
            }
            // `new` holds every edit made since the base was read (a superseded write doesn't move the base).
            let base = lock(&hub.state).sense_base.clone();
            let res = match &base {
                Some(base) => sense::write(base, &new),
                None => Err("Storage Sense settings are still being read; try again in a moment.".to_owned()),
            };
            let now = sense::read();
            {
                let mut s = lock(&hub.state);
                let current = hub.ctl.sense_gen.load(Ordering::Acquire) == generation;
                // A write that reached the registry moves the base even when a newer edit superseded it:
                // the next write is diffed against what is really stored (else undoing this edit is lost).
                if current || res.is_ok() {
                    s.sense_base = Some(now.clone());
                }
                if current {
                    let c = Arc::make_mut(&mut s.cleanup);
                    c.sense = now;
                    c.sense_loaded = true;
                }
                hub.ctl.sense_done.fetch_max(generation, Ordering::AcqRel);
            }
            match res {
                Ok(()) => hub.ctx.request_repaint(),
                Err(e) => hub.notify(e, true),
            }
        });
    }

    /// Storage Sense as Windows has it now. Blocks while it is read.
    pub fn sense_now(&self) -> StorageSense {
        let _serial = lock(&self.ctl.sense_write);
        self.read_sense()
    }

    /// Changes Storage Sense and waits for it: `edit` changes the settings as they are now. Returns them as
    /// Windows has them afterwards.
    pub fn change_sense(&self, edit: impl FnOnce(&mut StorageSense)) -> Result<StorageSense, String> {
        let _serial = lock(&self.ctl.sense_write);
        let base = sense::read();
        let mut new = base.clone();
        edit(&mut new);
        let res = sense::write(&base, &new);
        let now = self.read_sense();
        self.ctx.request_repaint();
        res.map(|()| now)
    }

    // ---------------------------------------------------------------- drive actions

    /// Renames a drive and waits for it.
    pub fn rename_now(&self, root: &str, label: &str) -> Result<(), String> {
        let res = actions::set_label(root, label);
        self.volume_changed(root);
        self.ctl.disks_now.store(true, Ordering::Relaxed);
        res
    }

    /// Ejects a drive and waits for it.
    pub fn eject_now(&self, letter: char) -> Result<(), String> {
        let res = actions::eject(letter);
        self.volume_changed(&format!("{letter}:\\"));
        res
    }

    pub fn set_label(&self, root: String, label: String) {
        let hub = self.clone();
        spawn_named("glassbox-label", move || match hub.rename_now(&root, &label) {
            Ok(()) => hub.notify("Drive renamed", false),
            Err(e) => hub.notify(e, true),
        });
    }

    pub fn eject(&self, letter: char) {
        let hub = self.clone();
        spawn_named("glassbox-eject", move || match hub.eject_now(letter) {
            Ok(()) => hub.notify(format!("{letter}: can be removed safely"), false),
            Err(e) => hub.notify(e, true),
        });
    }

    /// Open Windows' own Format dialog for a drive (refused for the system drive).
    pub fn format_dialog(&self, hwnd: Option<isize>, letter: char) {
        let hub = self.clone();
        spawn_named("glassbox-format", move || {
            // The dialog is modal: it returns once the user closes it, formatted or not.
            if let Err(e) = actions::format_dialog(hwnd, letter) {
                hub.notify(e, true);
            }
            hub.volume_changed(&format!("{letter}:\\"));
            hub.ctl.disks_now.store(true, Ordering::Relaxed);
        });
    }

    /// A volume's label, file system or media may have changed: re-read its facts and list volumes now.
    fn volume_changed(&self, root: &str) {
        volumes::invalidate(root);
        self.ctl.vols_now.store(true, Ordering::Relaxed);
    }
}

/// A rescan replaces the item list, but cleanups already running go on: they keep their state (busy, and
/// the size they showed) until the run finishes and re-measures; one the rescan no longer finds stays listed
/// until the next rescan. Without this a rescan made a running item look idle, so it could be started again.
fn carry_running(old: &[CleanItem], new: &mut Vec<CleanItem>) {
    for o in old.iter().filter(|o| o.busy) {
        match new.iter_mut().find(|n| n.id == o.id) {
            Some(n) => *n = o.clone(),
            None => new.push(o.clone()),
        }
    }
}

/// True unless the Recycle Bin holds no more than the user was shown (`shown`) when they chose to empty it.
/// Growth over 1 MB or over 1% of what was shown is something they haven't seen; unknown sizes count too.
fn bin_grew(shown: Option<u64>, now: Option<u64>) -> bool {
    let (Some(shown), Some(now)) = (shown, now) else {
        return true;
    };
    let grew = now.saturating_sub(shown);
    grew > 1 << 20 || grew > shown / 100
}

fn worker(hub: StorHub) {
    let mut perf = perf::Perf::new();
    let mut last_vol: Option<Instant> = None;
    let mut last_disks: Option<Instant> = None;
    let mut last_perf: Option<Instant> = None;
    let due = |t: Option<Instant>, every: Duration| t.is_none_or(|t| t.elapsed() >= every);

    loop {
        let shown = SPage::from_code(hub.ctl.visible.load(Ordering::Relaxed));
        if shown.is_none() && !hub.ctl.wanted.any() {
            std::thread::sleep(Duration::from_millis(250));
            continue;
        }
        // On screen, or asked for by an AI app.
        let on = |p: SPage| shown == Some(p) || hub.ctl.wanted.wants(p as usize);
        // Nobody sees the tab while only an AI app wants its data: no frames for that.
        let repaint = || {
            if shown.is_some() {
                hub.ctx.request_repaint();
            }
        };

        if hub.ctl.vols_now.swap(false, Ordering::Relaxed) || due(last_vol, Duration::from_secs(2)) {
            last_vol = Some(Instant::now());
            let res = volumes::list();
            {
                let mut s = lock(&hub.state);
                let d = Arc::make_mut(&mut s.drives);
                match res {
                    Ok(mut vols) => {
                        // Keep the live counters until the next perf sample.
                        for v in &mut vols {
                            if let Some(old) = d.volumes.iter().find(|o| o.guid_path == v.guid_path) {
                                v.read_ps = old.read_ps;
                                v.write_ps = old.write_ps;
                                v.active = old.active;
                            }
                        }
                        d.volumes = vols;
                        d.error = None;
                    }
                    Err(e) => d.error = Some(e),
                }
                d.updated = Some(Instant::now());
            }
            repaint();
        }

        let disks_due = hub.ctl.disks_now.swap(false, Ordering::Relaxed)
            || disks::readings_pending()
            || due(last_disks, Duration::from_secs(if on(SPage::Disks) { 15 } else { 60 }));
        if disks_due {
            last_disks = Some(Instant::now());
            let vols = lock(&hub.state).drives.volumes.clone();
            let mut fresh = disks::list(&vols);
            {
                let mut s = lock(&hub.state);
                let d = Arc::make_mut(&mut s.drives);
                for disk in &mut fresh {
                    if let Some(old) = d.disks.iter_mut().find(|o| o.number == disk.number) {
                        disk.active = old.active;
                        disk.read_ps = old.read_ps;
                        disk.write_ps = old.write_ps;
                        disk.queue = old.queue;
                        disk.latency_ms = old.latency_ms;
                        disk.active_hist = std::mem::take(&mut old.active_hist);
                        disk.read_hist = std::mem::take(&mut old.read_hist);
                        disk.write_hist = std::mem::take(&mut old.write_hist);
                    }
                }
                d.disks = fresh;
                d.disks_updated = Some(Instant::now());
            }
            repaint();
        }

        if (on(SPage::Overview) || on(SPage::Disks)) && due(last_perf, Duration::from_secs(1)) {
            last_perf = Some(Instant::now());
            let sample = perf.sample();
            {
                let mut s = lock(&hub.state);
                let d = Arc::make_mut(&mut s.drives);
                let (mut r, mut w) = (0.0f64, 0.0f64);
                for p in &sample.disks {
                    r += p.read_ps;
                    w += p.write_ps;
                    if let Some(disk) = d.disks.iter_mut().find(|x| x.number == p.number) {
                        disk.active = p.active;
                        disk.read_ps = p.read_ps;
                        disk.write_ps = p.write_ps;
                        disk.queue = p.queue;
                        disk.latency_ms = p.latency_ms;
                        push_hist(&mut disk.active_hist, p.active);
                        push_hist(&mut disk.read_hist, p.read_ps as f32);
                        push_hist(&mut disk.write_hist, p.write_ps as f32);
                    }
                }
                for p in &sample.volumes {
                    if let Some(v) = d.volumes.iter_mut().find(|v| v.letter == Some(p.letter)) {
                        v.read_ps = p.read_ps;
                        v.write_ps = p.write_ps;
                        v.active = p.active;
                    }
                }
                push_hist(&mut d.read_hist, r as f32);
                push_hist(&mut d.write_hist, w as f32);
                if sample.rates {
                    d.rates_updated = Some(Instant::now());
                }
            }
            repaint();
        }

        std::thread::sleep(Duration::from_millis(200));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(name: &str, kind: NodeKind, size: u64, parent: NodeId, children: Vec<NodeId>) -> Node {
        Node {
            name: name.into(),
            kind,
            size,
            files: u32::from(kind == NodeKind::File),
            dirs: 0,
            parent,
            children,
            modified: 0,
            denied: false,
            removed: false,
        }
    }

    /// root (0) holding n files of 10 bytes each (ids 1..=n).
    fn tree(n: u32) -> SpaceTree {
        let mut nodes = vec![node("", NodeKind::Dir, 10 * u64::from(n), NO_NODE, (1..=n).collect())];
        nodes[0].files = n;
        for i in 1..=n {
            nodes.push(node(&format!("f{i}.bin"), NodeKind::File, 10, 0, vec![]));
        }
        SpaceTree {
            root_path: r"X:\glassbox-test".into(),
            nodes,
            root: 0,
            categories: vec![],
            largest: vec![],
            denied_dirs: 0,
            skipped_links: 0,
            elapsed: Duration::from_millis(1),
            scanned_at: 1,
        }
    }

    fn hub_with(t: SpaceTree) -> StorHub {
        let hub = StorHub::new(&egui::Context::default());
        {
            let mut s = lock(&hub.state);
            Arc::make_mut(&mut s.space).tree = Some(Arc::new(t));
            s.space_gen = 1;
        }
        hub
    }

    fn current(hub: &StorHub) -> Arc<SpaceTree> {
        hub.view().space.tree.clone().expect("tree")
    }

    /// Recycles finishing out of order (or at once) all land in the tree.
    #[test]
    fn recycles_compose() {
        let hub = hub_with(tree(3));
        let seen = current(&hub); // the tree both requests were made on
        hub.remove_from_tree(1, 2); // B finishes first
        hub.remove_from_tree(1, 1); // A finishes second: used to be dropped (ptr_eq against the old tree)
        let t = current(&hub);
        assert!(!Arc::ptr_eq(&t, &seen));
        assert!(t.nodes[1].removed && t.nodes[2].removed && !t.nodes[3].removed);
        assert_eq!(t.nodes[0].size, 10);
        assert_eq!(t.nodes[0].children, vec![3]);
        // The UI's snapshot is untouched (copy-on-write).
        assert!(!seen.nodes[1].removed && seen.nodes[0].size == 30);
        // Removing again (or a node under a removed folder) changes nothing.
        hub.remove_from_tree(1, 1);
        assert!(Arc::ptr_eq(&t, &current(&hub)));

        // Many at once, from many threads.
        let hub = hub_with(tree(64));
        std::thread::scope(|sc| {
            for id in (1..=64).step_by(2) {
                let h = hub.clone();
                sc.spawn(move || h.remove_from_tree(1, id));
            }
        });
        let t = current(&hub);
        assert_eq!(t.nodes.iter().skip(1).filter(|n| n.removed).count(), 32);
        assert_eq!(t.nodes[0].size, 320);
    }

    /// Ids belong to one scan: a recycle finishing after a new scan doesn't touch the new tree.
    #[test]
    fn recycle_after_new_scan_is_ignored() {
        let hub = hub_with(tree(3));
        lock(&hub.state).space_gen = 2; // a new scan landed
        let before = current(&hub);
        hub.remove_from_tree(1, 1);
        assert!(Arc::ptr_eq(&before, &current(&hub)));
        assert!(!current(&hub).nodes[1].removed);
    }

    /// End to end, on files this test creates: two recycles started from the same tree both land in it, the
    /// Recycle Bin item is re-measured, and nothing counts as freed. Moves two small files it made to the
    /// Recycle Bin. Run explicitly with a scratch folder:
    /// `GLASSBOX_TEST_DIR=<scratch> cargo test recycles_end_to_end -- --ignored`.
    #[test]
    #[ignore]
    fn recycles_end_to_end() {
        let dir = std::env::var("GLASSBOX_TEST_DIR").expect("set GLASSBOX_TEST_DIR to a scratch folder");
        let root = format!(r"{}\glassbox-overlap-{}", dir.trim_end_matches('\\'), std::process::id());
        std::fs::create_dir_all(&root).expect("scratch folder");
        let mib = 1usize << 20;
        for (name, size) in [("glassbox-test-a.bin", mib + 1), ("glassbox-test-b.bin", mib + 2), ("keep.bin", mib + 3)] {
            std::fs::write(format!(r"{root}\{name}"), vec![7u8; size]).expect("scratch file");
        }
        let t = analyzer::scan(&root, 0, &|_| {}, &AtomicBool::new(false)).expect("scan");
        let id = |name: &str| t.nodes.iter().position(|n| &*n.name == name).expect(name) as NodeId;
        let (a, b) = (id("glassbox-test-a.bin"), id("glassbox-test-b.bin"));
        let hub = hub_with(t);
        let mut bin = item("recycle-bin", false, Some(1));
        bin.action = CleanAction::EmptyRecycleBin;
        Arc::make_mut(&mut lock(&hub.state).cleanup).items = vec![bin];
        let seen = current(&hub);
        hub.recycle_node(&seen, a);
        hub.recycle_node(&seen, b);
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let t = current(&hub);
            let measured = hub.view().cleanup.items[0].size.is_some_and(|s| s > 1);
            if t.nodes[a as usize].removed && t.nodes[b as usize].removed && measured {
                break;
            }
            assert!(Instant::now() < deadline, "recycles didn't both land: {:?}", hub.take_notices());
            std::thread::sleep(Duration::from_millis(50));
        }
        let t = current(&hub);
        assert_eq!(t.nodes[t.root as usize].size, (mib + 3) as u64);
        assert!(!std::path::Path::new(&format!(r"{root}\glassbox-test-a.bin")).exists());
        assert!(std::path::Path::new(&format!(r"{root}\keep.bin")).exists());
        assert_eq!(hub.view().cleanup.freed, 0);
        println!("bin re-measured: {:?}; notices: {:?}", hub.view().cleanup.items[0].size, hub.take_notices());
    }

    fn item(id: &str, busy: bool, size: Option<u64>) -> CleanItem {
        CleanItem {
            id: id.into(),
            title: id.into(),
            detail: String::new(),
            paths: vec![],
            size,
            files: 0,
            action: CleanAction::DeleteOld,
            safety: Safety::Safe,
            needs_admin: false,
            busy,
            result: None,
            result_ok: false,
        }
    }

    /// A rescan keeps running items running (busy, with the size they showed).
    #[test]
    fn rescan_keeps_running_items() {
        let old = vec![item("recycle-bin", true, Some(5)), item("temp", false, Some(7)), item("gone", true, Some(9))];
        let mut new = vec![item("recycle-bin", false, None), item("temp", false, None)];
        carry_running(&old, &mut new);
        assert_eq!(new.len(), 3);
        assert!(new[0].busy && new[0].size == Some(5));
        assert!(!new[1].busy && new[1].size.is_none()); // idle items are measured afresh
        assert!(new[2].id == "gone" && new[2].busy);
    }

    /// Emptying is refused when the bin holds materially more than the user was shown.
    #[test]
    fn bin_growth() {
        const MB: u64 = 1 << 20;
        assert!(!bin_grew(Some(300 * MB), Some(300 * MB)));
        assert!(!bin_grew(Some(300 * MB), Some(100 * MB))); // restored or emptied elsewhere: less is fine
        assert!(!bin_grew(Some(300 * MB), Some(300 * MB + MB))); // within 1 MB and 1%
        assert!(bin_grew(Some(300 * MB), Some(300 * MB + 2 * MB))); // > 1 MB
        assert!(bin_grew(Some(300 * MB), Some(25 * 1024 * MB))); // a 25 GB folder recycled since
        assert!(bin_grew(Some(10_000), Some(10_200))); // > 1% of a small bin
        assert!(!bin_grew(Some(10_000), Some(10_100)));
        assert!(bin_grew(None, Some(1))); // never measured / stale
        assert!(bin_grew(Some(5), None)); // can't check
    }
}
