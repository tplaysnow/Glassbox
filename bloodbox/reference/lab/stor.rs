//! The made-up drives, folders and cleanup, and stand-ins for the workers behind the Storage tab: an analysis
//! takes four seconds, cleaning one and a half; all of it a function of the lab's clock. Nothing on this PC is read
//! or changed. `demo/stor.blood` is the same in Blood: change both.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::{at, data, lock, noise, now, wave};
use crate::storage::model::*;
use crate::storage::StorView;

const ANALYZE: f64 = 4.0;
const CLEAN: f64 = 1.5;
/// A disk refresh is done after this long, a look for things to clean when the last item is measured.
const REFRESH: f64 = 1.2;

fn measured(i: usize) -> f64 {
    0.35 + 0.14 * i as f64
}

#[derive(Default)]
pub struct Sim {
    /// (folder, start, when it was stopped)
    pub space: Option<(String, f64, Option<f64>)>,
    /// The folder of the tree shown, and when it was finished.
    pub shown: Option<(String, f64)>,
    pub tree: Option<Arc<SpaceTree>>,
    pub scan: Option<f64>,
    /// (item, start)
    pub cleaned: Vec<(String, f64)>,
    pub told: usize,
    pub sense: Option<StorageSense>,
    pub labels: Vec<(String, String)>,
    pub refresh: Option<f64>,
    pub notices: Vec<(String, bool)>,
    pub acts: u64,
    pub made: Option<(u64, i64, StorView)>,
}

static SIM: Mutex<Option<Sim>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut Sim) -> R) -> R {
    f(lock(&SIM).get_or_insert_with(|| {
        let mut s = Sim::default();
        if !["fresh", "empty", "error"].iter().any(|w| super::data_is(w)) {
            s.shown = Some(("C:\\".into(), -1500.0));
            s.tree = Some(Arc::new(tree("C:\\", -1500.0)));
        }
        s
    }))
}

fn act(f: impl FnOnce(&mut Sim, f64)) {
    with(|s| {
        s.acts += 1;
        f(s, now());
    });
}

pub fn is_analyzing() -> bool {
    with(|s| s.analyzing(now()))
}
pub fn analyze(root: String) {
    if !is_analyzing() {
        act(|s, t| s.space = Some((root, t, None)));
    }
}
pub fn cancel_analyze() {
    if is_analyzing() {
        act(|s, t| {
            if let Some(x) = &mut s.space {
                x.2 = Some(t);
            }
        });
    }
}
pub fn refresh_disks() {
    act(|s, t| s.refresh = Some(t));
}
/// The tree stays as it is: nothing was moved.
pub fn recycle_node(name: &str) {
    act(|s, _| s.notices.push((format!("Moved \u{201c}{name}\u{201d} to the Recycle Bin"), false)));
}
pub fn scan_cleanup() {
    if !with(|s| s.measuring(now())) {
        act(|s, t| s.scan = Some(t));
    }
}
/// The first visit to the Cleanup page looks by itself.
pub fn visit_cleanup() {
    if super::data_is("fresh") && with(|s| s.scan.is_none()) {
        scan_cleanup();
    }
}
pub fn run_cleanup(id: &str) {
    if with(|s| s.cleaned.iter().all(|c| c.0 != id || now() - c.1 >= CLEAN)) {
        act(|s, t| s.cleaned.push((id.to_owned(), t)));
    }
}
pub fn set_sense(new: StorageSense) {
    act(|s, _| s.sense = Some(new));
}
pub fn set_label(root: &str, label: &str) {
    act(|s, _| {
        s.labels.retain(|l| l.0 != root);
        s.labels.push((root.to_owned(), label.to_owned()));
        s.notices.push(("Drive renamed".into(), false));
    });
}
pub fn eject(letter: char) {
    act(|s, _| s.notices.push((format!("{letter}: can be removed safely"), false)));
}

/// What to tell the user since the last call: what was said above, and cleanups that are done.
pub fn take_notices() -> Vec<(String, bool)> {
    with(|s| {
        let t = now();
        while let Some((id, a)) = s.cleaned.get(s.told).cloned() {
            if t - a < CLEAN {
                break;
            }
            s.told += 1;
            if let Some(i) = data::clean_items().iter().find(|i| i.id == id) {
                s.notices.push((freed(i), false));
            }
        }
        std::mem::take(&mut s.notices)
    })
}

fn freed(i: &CleanItem) -> String {
    let size = crate::fmt::bytes(i.size.unwrap_or(0));
    if i.action == CleanAction::Recycle { format!("Moved {size} to the Recycle Bin") } else { format!("Freed {size}") }
}

pub fn view() -> StorView {
    with(|s| {
        let t = now();
        if let Some((root, a, None)) = s.space.clone() {
            if t - a >= ANALYZE && s.shown.as_ref().is_none_or(|x| x.1 != a + ANALYZE) {
                s.tree = Some(Arc::new(tree(&root, a + ANALYZE)));
                s.shown = Some((root, a + ANALYZE));
                s.acts += 1;
            }
        }
        let busy = s.busy(t);
        let turn = (t * if busy { 10.0 } else { 1.0 }).floor() as i64 + if busy { 1 << 40 } else { 0 };
        if s.made.as_ref().is_none_or(|(a, k, _)| (*a, *k) != (s.acts, turn)) {
            s.made = Some((s.acts, turn, s.make(t)));
        }
        s.made.as_ref().map(|m| m.2.clone()).unwrap_or_default()
    })
}

/// A disk's rates at second `k`: read, write (bytes/s) and busy time (percent).
fn load(d: &data::DiskSeed, k: i64) -> (f64, f64, f64) {
    let id = 700 + d.disk.number as u64 * 10;
    let x = k as f64;
    let burst = if noise(id, k.div_euclid(3)) > 0.9 { 2.4 } else { 1.0 };
    let swing = |p: f64| (0.55 + 0.45 * wave(x * 0.047 + noise(id, 1) + p)) * (0.75 + 0.5 * noise(id + 2, k)) * burst;
    ((d.read * swing(0.0)).round(), (d.write * swing(0.4)).round(), (d.busy * swing(0.2)).min(100.0))
}

impl Sim {
    fn analyzing(&self, t: f64) -> bool {
        self.space.as_ref().is_some_and(|(_, a, stop)| stop.is_none() && t - a < ANALYZE)
    }
    fn measuring(&self, t: f64) -> bool {
        self.scan.is_some_and(|a| t - a < measured(data::clean_items().len()))
    }
    fn busy(&self, t: f64) -> bool {
        self.analyzing(t) || self.measuring(t - 0.2) || self.measuring(t) || self.cleaned.iter().any(|c| t - c.1 < CLEAN + 0.2) || self.refresh.is_some_and(|a| t - a < REFRESH + 0.2)
    }

    pub fn make(&self, t: f64) -> StorView {
        StorView { drives: Arc::new(self.drives(t)), space: Arc::new(self.space(t)), cleanup: Arc::new(self.cleanup(t)) }
    }

    fn drives(&self, t: f64) -> Drives {
        let k = t.floor() as i64;
        let mut d = Drives { updated: Some(at((k.div_euclid(2) * 2) as f64)), rates_updated: Some(at(k as f64)), ..Default::default() };
        d.disks_updated = Some(at(self.refresh.filter(|a| t - a >= REFRESH).map_or(-20.0, |a| a + REFRESH)));
        if super::data_is("empty") {
            return d;
        }
        if super::data_is("error") {
            d.error = Some("Windows didn\u{2019}t list the drives.".into());
            return d;
        }
        d.volumes = data::volumes();
        let from = if super::data_is("fresh") { 0 } else { k - STOR_HIST as i64 + 1 }.max(k - STOR_HIST as i64 + 1);
        let n = (k - from + 1) as usize;
        let (mut all_read, mut all_write) = (vec![0.0f64; n], vec![0.0f64; n]);
        for s in data::disks() {
            let hist: Vec<(f64, f64, f64)> = (from..=k).map(|i| load(&s, i)).collect();
            for (i, h) in hist.iter().enumerate() {
                all_read[i] += h.0;
                all_write[i] += h.1;
            }
            let (read, write, active) = hist[n - 1];
            for v in d.volumes.iter_mut().filter(|v| v.disks.contains(&s.disk.number)) {
                (v.read_ps, v.write_ps, v.active) = (read, write, active as f32);
            }
            let mut x = s.disk;
            (x.read_ps, x.write_ps, x.active) = (read, write, active as f32);
            x.queue = (active / 100.0 * 1.6) as f32;
            x.latency_ms = if active > 0.0 { (s.latency * (0.9 + active / 100.0)) as f32 } else { 0.0 };
            x.temperature_c = x.temperature_c.map(|c| (c as f64 + (2.0 * wave(k as f64 * 0.013)).round()) as f32);
            x.active_hist = hist.iter().map(|h| h.2 as f32).collect();
            x.read_hist = hist.iter().map(|h| h.0 as f32).collect();
            x.write_hist = hist.iter().map(|h| h.1 as f32).collect();
            d.disks.push(x);
        }
        d.read_hist = all_read.iter().map(|v| *v as f32).collect();
        d.write_hist = all_write.iter().map(|v| *v as f32).collect();
        for v in &mut d.volumes {
            if let Some((_, l)) = self.labels.iter().find(|l| l.0 == v.root) {
                v.label = l.clone();
            }
        }
        d
    }

    fn space(&self, t: f64) -> SpaceState {
        let mut s = SpaceState { tree: self.tree.clone(), ..Default::default() };
        if let Some((root, done)) = &self.shown {
            s.target = Some(root.clone());
            s.started = Some(at(done - ANALYZE));
        }
        if let Some((root, a, stop)) = &self.space {
            s.scanning = self.analyzing(t);
            s.target = Some(root.clone());
            s.started = Some(at(*a));
            let part = ((stop.unwrap_or(t) - a) / ANALYZE).min(1.0);
            s.progress = progress(root, part);
            if stop.is_some() {
                s.error = Some("Cancelled".into());
            } else if !s.scanning && super::data_is("error") {
                s.error = Some("This folder can\u{2019}t be read.".into());
                s.tree = None;
            }
        }
        s
    }

    fn cleanup(&self, t: f64) -> CleanupState {
        let mut c = CleanupState { sense: self.sense.clone().unwrap_or_else(data::sense), sense_loaded: true, updated: Some(at(-60.0)), ..Default::default() };
        if super::data_is("fresh") {
            c.sense_loaded = self.scan.is_some_and(|a| t - a > 0.15);
        }
        if super::data_is("error") {
            c.sense = StorageSense { error: Some("Storage Sense\u{2019}s settings couldn\u{2019}t be read.".into()), ..Default::default() };
        }
        if super::data_is("empty") {
            return c;
        }
        c.items = data::clean_items();
        if super::data_is("fresh") && self.scan.is_none_or(|a| t - a < 0.1) {
            c.items.clear();
        }
        c.scanning = self.measuring(t);
        let n = c.items.len();
        if let Some(a) = self.scan {
            c.updated = if c.scanning { c.updated.filter(|_| !super::data_is("fresh")) } else { Some(at(a + measured(n))) };
        }
        for (i, x) in c.items.iter_mut().enumerate() {
            let before = x.clone();
            // A look starts over: outcomes go, sizes come back one by one.
            if let Some(a) = self.scan {
                (x.result, x.result_ok) = (None, false);
                if t - a < measured(i) {
                    (x.size, x.files) = (None, 0);
                }
            }
            for (_, a) in self.cleaned.iter().filter(|c| c.0 == before.id) {
                if t - a < CLEAN {
                    x.busy = true;
                } else if self.scan.is_none_or(|s| *a > s) {
                    if before.action != CleanAction::Recycle {
                        c.freed += x.size.unwrap_or(0);
                    }
                    (x.size, x.files, x.result, x.result_ok) = (Some(0), 0, Some(freed(&before)), true);
                }
            }
        }
        c
    }
}

// ------------------------------------------------------------------ the analyzed folder

fn progress(root: &str, part: f64) -> SpaceProgress {
    let full = tree(root, 0.0);
    let top = &full.nodes[0].children;
    let done = part * (2.0 - part);
    let dirs: Vec<NodeId> = (1..full.nodes.len() as NodeId).filter(|i| full.nodes[*i as usize].kind == NodeKind::Dir).collect();
    let cur = dirs[((part * (dirs.len() * 6) as f64) as usize) % dirs.len()];
    let mut p = SpaceProgress {
        files: (full.nodes[0].files as f64 * done) as u64,
        dirs: (full.nodes[0].dirs as f64 * 310.0 * done) as u64,
        bytes: (full.nodes[0].size as f64 * done) as u64,
        current: full.path(cur),
        expected_bytes: if root.len() <= 3 { full.nodes[0].size + (38 << 30) } else { 0 },
        top: Vec::new(),
    };
    for (i, id) in top.iter().enumerate() {
        // Each one starts to be read a little after the one before, and grows until it is all there.
        let own = ((done - 0.04 * i as f64) / 0.5).clamp(0.0, 1.0);
        let n = &full.nodes[*id as usize];
        let size = (n.size as f64 * own) as u64;
        if size > 0 {
            p.top.push((n.name.to_string(), size));
        }
    }
    p.top.sort_by(|a, b| b.1.cmp(&a.1));
    p
}

/// The made-up folders under `root`, as an analysis that ended at `done` would report them.
pub fn tree(root: &str, done: f64) -> SpaceTree {
    let mut nodes: Vec<Node> = Vec::new();
    let mut cats = [(0u64, 0u64); 12];
    let mut open: Vec<NodeId> = Vec::new();
    for line in data::SPACE.lines() {
        let mut f = line.splitn(7, '|');
        let depth = f.next().and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
        let kind = f.next().unwrap_or("");
        let mut num = || f.next().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
        let (cat, size, files, days) = (num() as usize, num(), num(), num());
        let name = f.next().unwrap_or("");
        let id = nodes.len() as NodeId;
        open.truncate(depth);
        let parent = open.last().copied().unwrap_or(NO_NODE);
        if let Some(p) = nodes.get_mut(parent as usize) {
            p.children.push(id);
        }
        let dir = matches!(kind, "D" | "X");
        if dir {
            open.push(id);
        } else {
            cats[cat].0 += size;
            cats[cat].1 += files;
        }
        nodes.push(Node {
            name: if id == 0 { root.into() } else { name.into() },
            kind: if dir { NodeKind::Dir } else if kind == "F" { NodeKind::File } else { NodeKind::SmallFiles },
            size,
            files: files as u32,
            dirs: 0,
            parent,
            children: Vec::new(),
            modified: data::UNIX - days * 86_400 - id as u64 * 61,
            denied: kind == "X",
            removed: false,
        });
    }
    // Children come after their parent, so one pass from the end sees finished totals.
    for i in (0..nodes.len()).rev() {
        let mut kids = std::mem::take(&mut nodes[i].children);
        if kids.is_empty() {
            continue;
        }
        kids.sort_by(|a, b| nodes[*b as usize].size.cmp(&nodes[*a as usize].size).then(a.cmp(b)));
        let (mut size, mut files, mut dirs, mut newest) = (0, 0, 0, 0);
        for c in &kids {
            let n = &nodes[*c as usize];
            size += n.size;
            files += n.files;
            dirs += n.dirs + u32::from(n.kind == NodeKind::Dir);
            newest = newest.max(n.modified);
        }
        let n = &mut nodes[i];
        (n.size, n.files, n.dirs, n.modified, n.children) = (size, files, dirs, newest, kids);
    }
    let mut largest: Vec<NodeId> = (0..nodes.len() as NodeId).filter(|i| nodes[*i as usize].kind == NodeKind::File).collect();
    largest.sort_by(|a, b| nodes[*b as usize].size.cmp(&nodes[*a as usize].size).then(a.cmp(b)));
    largest.truncate(200);
    let mut categories: Vec<(Category, u64, u64)> = Category::ALL.iter().zip(cats).filter(|(_, c)| c.1 > 0).map(|(k, c)| (*k, c.0, c.1)).collect();
    categories.sort_by(|a, b| b.1.cmp(&a.1).then(b.2.cmp(&a.2)));
    SpaceTree {
        root_path: root.into(),
        denied_dirs: nodes.iter().filter(|n| n.denied).count() as u32,
        nodes,
        root: 0,
        categories,
        largest,
        skipped_links: 11,
        elapsed: Duration::from_secs_f64(ANALYZE),
        scanned_at: data::UNIX.wrapping_add_signed(done as i64),
    }
}
