//! Space analyzer: walks a folder tree in parallel and builds a size tree (what's using my space?).
//!
//! How it works
//! - **Walk.** A LIFO stack of directories shared by a few worker threads (how many depends on the drive:
//!   spinning disks get fewer, see [`pick_threads`]). Each folder is read with a single
//!   `FindFirstFileExW(FindExInfoBasic, FIND_FIRST_EX_LARGE_FETCH)` pass over a `\\?\` long path, so deep
//!   trees past MAX_PATH work. "Insert disk" boxes are suppressed on every thread that touches the drive.
//! - **Links.** Name-surrogate reparse points (junctions, directory symlinks, volume mount points, WSL/WCI
//!   links) are never followed; they're counted in `skipped_links`. Other reparse folders (OneDrive and other
//!   cloud-file folders, ProjFS, dedup) hold real data and are walked. Cloud placeholders that aren't on this
//!   PC (`RECALL_ON_DATA_ACCESS`, `RECALL_ON_OPEN`, `OFFLINE`) count as 0 bytes; virtual cloud folders that
//!   haven't been downloaded at all are not opened (that would make the sync app fetch them).
//! - **Tree.** Folders are nodes; files >= 1 MiB are `File` nodes; a folder's remaining files become one
//!   `SmallFiles` node. A folder's children get one contiguous id range, allocated under a short lock, so
//!   every child id is larger than its parent's and the size roll-up is one reverse pass.
//! - **Sizes** are logical sizes (Explorer's "Size"): hard-linked files (WinSxS) count once per link, compressed
//!   and sparse files count their full length. Folders that can't be read are flagged `denied`.
//! - **Categories** are exact at scan time. To keep them exact after `remove`, the per-category split of every
//!   `SmallFiles` node of the latest scan is kept in a compact side table (16 bytes per category per folder);
//!   for any other tree the small files' share is spread over the categories in proportion to what they still
//!   hold (an estimate; see `spread_unknown`).

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, FILETIME, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FindClose, FindExInfoBasic, GetDriveTypeW, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW,
    GetFileAttributesExW, GetFileExInfoStandard, GetFinalPathNameByHandleW, GetFullPathNameW,
    GetVolumeNameForVolumeMountPointW, GetVolumePathNameW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_OFFLINE,
    FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_NAME_NORMALIZED, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FIND_FIRST_EX_LARGE_FETCH, OPEN_EXISTING, VOLUME_NAME_DOS, VOLUME_NAME_GUID, WIN32_FILE_ATTRIBUTE_DATA,
    WIN32_FIND_DATAW,
};
use windows_sys::Win32::System::Diagnostics::Debug::{
    SetThreadErrorMode, SEM_FAILCRITICALERRORS, SEM_NOOPENFILEERRORBOX,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
use windows_sys::Win32::System::Ioctl::{
    PropertyStandardQuery, StorageDeviceSeekPenaltyProperty, IOCTL_STORAGE_QUERY_PROPERTY, STORAGE_PROPERTY_QUERY,
};

use super::model::{Category, Node, NodeId, NodeKind, SpaceProgress, SpaceTree, NO_NODE};

/// Files at least this big get their own node.
const BIG_FILE: u64 = 1 << 20;
/// Length of `SpaceTree::largest`.
const LARGEST: usize = 200;
const PROGRESS_EVERY: Duration = Duration::from_millis(150);
/// How often the scanning thread wakes to check `cancel` (and the progress clock).
const TICK: Duration = Duration::from_millis(40);
/// After a cancel, how long to wait for workers to wind down before returning anyway.
const CANCEL_GRACE: Duration = Duration::from_millis(200);
/// Entries in the live preview (`SpaceProgress::top`).
const TOP_PREVIEW: usize = 100;
/// Check the stop flag every this many entries inside one folder.
const STOP_CHECK: u32 = 1024;
/// Nodes are stored in fixed chunks while scanning so the arena never reallocates (no 2x memory spike).
const CHUNK_BITS: u32 = 15;
const CHUNK: usize = 1 << CHUNK_BITS;
const NO_TOP: u32 = u32::MAX;
const NCAT: usize = Category::ALL.len();
/// ".ts" / ".mts" at least this big is an MPEG transport stream (OBS recordings, TV captures, AVCHD camcorder
/// clips), not TypeScript.
const TS_VIDEO: u64 = 4 << 20;
/// Extensionless content-addressed blobs (Ollama, Hugging Face cache) at least this big are AI models.
const BLOB_MODEL: u64 = 16 << 20;

const ERROR_FILE_NOT_FOUND: u32 = 2;
const ERROR_PATH_NOT_FOUND: u32 = 3;
const ERROR_ACCESS_DENIED: u32 = 5;
const ERROR_NO_MORE_FILES: u32 = 18;
const ERROR_NOT_READY: u32 = 21;
const ERROR_BAD_NETPATH: u32 = 53;
const ERROR_NETNAME_DELETED: u32 = 64;
const ERROR_BAD_NET_NAME: u32 = 67;
const ERROR_INVALID_NAME: u32 = 123;
const ERROR_DIRECTORY: u32 = 267;
const ERROR_NETWORK_UNREACHABLE: u32 = 1231;
/// Reparse tags with this bit are name surrogates: they point somewhere else (links, mount points).
const REPARSE_NAME_SURROGATE: u32 = 0x2000_0000;

// ------------------------------------------------------------------ public API

/// Scan `root` (a drive root like "C:\\" or any folder). Blocking; honours `cancel` (returns Err("Cancelled")).
/// Calls `progress` every ~150 ms with a live preview. `expected_bytes` is the volume's used space (0 if unknown).
pub fn scan(root: &str, expected_bytes: u64, progress: &dyn Fn(SpaceProgress), cancel: &AtomicBool) -> Result<SpaceTree, String> {
    let start = Instant::now();
    let _quiet = ErrorMode::quiet();
    let (display, long) = resolve_root(normalize_root(root)?)?;
    let root_info = root_attributes(&long, &display)?;

    let mut sh = Shared::default();
    let root_name: Box<str> = root_name(&display).into();
    lock(&sh.tree).push(Node {
        name: root_name,
        kind: NodeKind::Dir,
        size: 0,
        files: 0,
        dirs: 0,
        parent: NO_NODE,
        children: Vec::new(),
        modified: root_info,
        denied: false,
        removed: false,
    });

    // The root is read here so the live preview knows the top-level entries before the workers start.
    let mut scr = Scratch::default();
    let mut cats = [(0u64, 0u64); NCAT];
    let root_job = Job {
        node: 0,
        top: NO_TOP,
        parent: Arc::from(&long[..]),
        name: Box::default(),
    };
    // A root with a huge listing honours the caller's cancel directly (workers use the internal flag).
    match process_dir(&sh, &root_job, &mut scr, &mut cats, cancel) {
        Ok(()) => {}
        Err(code) => return Err(open_error(code, &display, true)),
    }
    if cancel.load(Relaxed) {
        return Err("Cancelled".into());
    }
    merge_cats(&mut lock(&sh.tree).cats, &cats);
    {
        let b = lock(&sh.tree);
        let kids = b.get(0).map(|n| n.children.clone()).unwrap_or_default();
        for id in kids {
            if let Some(n) = b.get(id) {
                let initial = if n.kind == NodeKind::Dir { 0 } else { n.size };
                sh.top_names.push(n.name.to_string());
                sh.top.push(AtomicU64::new(initial));
            }
        }
    }
    *lock(&sh.current) = display.clone();
    let root_jobs = std::mem::take(&mut scr.jobs);
    drop(scr);

    let threads = pick_threads(&display);
    {
        let mut q = lock(&sh.queue);
        q.stack = root_jobs;
    }
    let sh = Arc::new(sh);
    *lock(&sh.live) = threads;
    let mut spawned = 0;
    for i in 0..threads {
        let s = sh.clone();
        let res = std::thread::Builder::new()
            .name(format!("glassbox-space-{i}"))
            .stack_size(256 * 1024)
            .spawn(move || worker(s));
        match res {
            Ok(_) => spawned += 1,
            Err(_) => *lock(&sh.live) -= 1,
        }
    }
    if spawned == 0 {
        // Couldn't start any thread (out of resources): walk on this thread, without live progress.
        *lock(&sh.live) = 1;
        worker(sh.clone());
    }

    // Monitor: progress every ~150 ms, cancel checks every ~40 ms, until every worker has exited.
    progress(snapshot(&sh, expected_bytes));
    let mut last = Instant::now();
    loop {
        {
            let live = lock(&sh.live);
            if *live == 0 {
                break;
            }
            let wait = TICK.min(PROGRESS_EVERY.saturating_sub(last.elapsed())).max(Duration::from_millis(1));
            let (live, _) = sh.exit_cv.wait_timeout(live, wait).unwrap_or_else(|e| e.into_inner());
            if *live == 0 {
                break;
            }
        }
        if cancel.load(Relaxed) {
            stop_workers(&sh);
            return Err("Cancelled".into());
        }
        if last.elapsed() >= PROGRESS_EVERY {
            last += PROGRESS_EVERY;
            if last.elapsed() >= PROGRESS_EVERY {
                last = Instant::now(); // fell behind (slow callback): don't burst
            }
            progress(snapshot(&sh, expected_bytes));
        }
    }
    if cancel.load(Relaxed) {
        return Err("Cancelled".into());
    }

    let b = std::mem::take(&mut *lock(&sh.tree));
    let denied_dirs = sh.denied.load(Relaxed);
    let skipped_links = sh.links.load(Relaxed);
    drop(sh);
    finish(b, display, denied_dirs, skipped_links, start, cancel)
}

/// The user moved `id` to the Recycle Bin: mark it removed, detach it from its parent and subtract its size
/// (and file/dir counts) from every ancestor. Also fix `categories` and `largest`.
pub fn remove(tree: &mut SpaceTree, id: NodeId) {
    let Some(node) = tree.nodes.get(id as usize) else {
        return;
    };
    if id == tree.root || node.removed {
        return;
    }
    let size = node.size;
    let files = node.files;
    let dirs = node.dirs + u32::from(node.kind == NodeKind::Dir);
    let parent = node.parent;

    // Mark the whole subtree removed (ids stay valid) and add up what it held per category.
    let mut delta = [(0u64, 0u64); NCAT];
    let mut unknown = (0u64, 0u64);
    let mut denied = 0u32;
    {
        let side = lock(&SIDE);
        let side = side.as_ref().filter(|s| s.matches(tree));
        let mut stack = vec![id];
        let mut guard = tree.nodes.len();
        while let Some(cur) = stack.pop() {
            guard = guard.saturating_sub(1);
            let Some(n) = tree.nodes.get_mut(cur as usize) else {
                continue;
            };
            if n.removed && cur != id {
                continue;
            }
            n.removed = true;
            match n.kind {
                NodeKind::Dir => {
                    denied += u32::from(n.denied);
                    if guard > 0 {
                        stack.extend_from_slice(&n.children);
                    }
                }
                NodeKind::File => {
                    let c = category_of_name(&n.name, n.size) as usize;
                    delta[c].0 += n.size;
                    delta[c].1 += 1;
                }
                NodeKind::SmallFiles => match side.map(|s| s.entries(cur)) {
                    Some(entries) if !entries.is_empty() => {
                        for e in entries {
                            delta[e.cat()].0 += e.bytes;
                            delta[e.cat()].1 += u64::from(e.files());
                        }
                    }
                    _ => {
                        unknown.0 += n.size;
                        unknown.1 += u64::from(n.files);
                    }
                },
            }
        }
    }
    if unknown != (0, 0) {
        spread_unknown(&tree.categories, unknown, &mut delta);
    }
    tree.denied_dirs = tree.denied_dirs.saturating_sub(denied);

    // Detach, then walk up: subtract, refresh "newest modified", and re-sort (the child on the path shrank).
    if let Some(p) = tree.nodes.get_mut(parent as usize) {
        p.children.retain(|&c| c != id);
    }
    let mut cur = parent;
    let mut direct = true;
    let mut hops = 0usize;
    while cur != NO_NODE && hops <= tree.nodes.len() {
        hops += 1;
        let Some(n) = tree.nodes.get_mut(cur as usize) else {
            break;
        };
        n.size = n.size.saturating_sub(size);
        n.files = n.files.saturating_sub(files);
        n.dirs = n.dirs.saturating_sub(dirs);
        let next = n.parent;
        let mut kids = std::mem::take(&mut n.children);
        let nodes = &tree.nodes;
        let sz = |c: NodeId| nodes.get(c as usize).map_or(0, |n| n.size);
        if !direct {
            // Nearly sorted: the stable merge sort finishes this in about one pass.
            kids.sort_by(|&a, &b| sz(b).cmp(&sz(a)));
        }
        let newest = kids.iter().filter_map(|&c| nodes.get(c as usize)).map(|c| c.modified).max();
        if let Some(n) = tree.nodes.get_mut(cur as usize) {
            n.children = kids;
            if let Some(m) = newest {
                n.modified = m;
            }
        }
        direct = false;
        cur = next;
    }

    for (i, &(bytes, count)) in delta.iter().enumerate() {
        if bytes == 0 && count == 0 {
            continue;
        }
        let cat = Category::ALL[i];
        if let Some(e) = tree.categories.iter_mut().find(|e| e.0 == cat) {
            e.1 = e.1.saturating_sub(bytes);
            e.2 = e.2.saturating_sub(count);
        }
    }
    tree.categories.retain(|e| e.1 > 0 || e.2 > 0);
    tree.categories.sort_by(|a, b| b.1.cmp(&a.1).then(b.2.cmp(&a.2)));

    let before = tree.largest.len();
    tree.largest.retain(|&i| tree.nodes.get(i as usize).is_some_and(|n| !n.removed));
    if tree.largest.len() < before && before >= LARGEST {
        // The list was full, so files beyond it may now qualify.
        tree.largest = top_files(&tree.nodes);
    }
}

/// Category for a file extension (lowercase, without the dot).
/// Also accepts a leading dot and upper case. ".ts"/".mts" are TypeScript here; see [`category_of_name`] for
/// the size-aware rule used by the analyzer (big ".ts"/".mts" files are video).
pub fn category_of(ext: &str) -> Category {
    let ext = ext.strip_prefix('.').unwrap_or(ext);
    if ext.bytes().any(|b| b.is_ascii_uppercase()) {
        let mut buf = [0u8; 24];
        if ext.len() > buf.len() {
            return Category::Other;
        }
        for (d, s) in buf.iter_mut().zip(ext.bytes()) {
            *d = s.to_ascii_lowercase();
        }
        return std::str::from_utf8(&buf[..ext.len()]).map_or(Category::Other, ext_category);
    }
    ext_category(ext)
}

/// Category of a file from its name and size, exactly as the analyzer counts it (the categories breakdown,
/// `remove`). Prefer this over [`category_of`] to color a `File` node.
pub fn category_of_name(name: &str, size: u64) -> Category {
    match name.rsplit_once('.') {
        Some((_, ext)) if !ext.is_empty() => {
            let mut buf = [0u8; 24];
            match lower_ascii(ext.bytes().map(u32::from), ext.len(), &mut buf) {
                Some(e) => classify(e, size, || false),
                None => Category::Other,
            }
        }
        _ => classify("", size, || is_blob_name(name.as_bytes())),
    }
}

// ------------------------------------------------------------------ walking

/// One folder waiting to be read. Its path is `parent` + "\" + `name`: siblings share their parent's path,
/// so a wide folder (WinSxS, node_modules) queues ~50 bytes per subfolder instead of a full path each.
struct Job {
    node: NodeId,
    /// Index into `Shared::top` (the root's top-level entry this folder is under); NO_TOP for the root.
    top: u32,
    /// "\\?\C:\dir" (no trailing separator, no NUL).
    parent: Arc<[u16]>,
    /// Empty for the root (whose full path is `parent`).
    name: Box<[u16]>,
}

#[derive(Default)]
struct Queue {
    stack: Vec<Job>,
    /// Jobs being processed right now.
    active: usize,
    done: bool,
}

/// Compact per-category split of a SmallFiles node: 4-bit category packed above a 27-bit file count.
#[derive(Clone, Copy)]
struct SmallCat {
    node: NodeId,
    cat_files: u32,
    bytes: u64,
}

const CAT_SHIFT: u32 = 27;
const FILES_MASK: u32 = (1 << CAT_SHIFT) - 1;

impl SmallCat {
    fn new(node: NodeId, cat: usize, files: u32, bytes: u64) -> Self {
        Self {
            node,
            cat_files: ((cat as u32) << CAT_SHIFT) | files.min(FILES_MASK),
            bytes,
        }
    }
    fn cat(self) -> usize {
        ((self.cat_files >> CAT_SHIFT) as usize).min(NCAT - 1)
    }
    fn files(self) -> u32 {
        self.cat_files & FILES_MASK
    }
}

/// Node arena used while scanning.
#[derive(Default)]
struct Builder {
    chunks: Vec<Vec<Node>>,
    len: usize,
    /// Per-category split of SmallFiles nodes, in node order (chunked: no reallocation copies).
    small: SmallChunks,
    /// (bytes, files) per category.
    cats: [(u64, u64); NCAT],
}

impl Builder {
    fn push(&mut self, n: Node) -> NodeId {
        if self.chunks.last().is_none_or(|c| c.len() >= CHUNK) {
            self.chunks.push(Vec::with_capacity(CHUNK));
        }
        if let Some(c) = self.chunks.last_mut() {
            c.push(n);
        }
        self.len += 1;
        (self.len - 1) as NodeId
    }
    fn get(&self, id: NodeId) -> Option<&Node> {
        self.chunks.get((id >> CHUNK_BITS) as usize)?.get(id as usize & (CHUNK - 1))
    }
    fn get_mut(&mut self, id: NodeId) -> Option<&mut Node> {
        self.chunks.get_mut((id >> CHUNK_BITS) as usize)?.get_mut(id as usize & (CHUNK - 1))
    }
}

#[derive(Default)]
struct Shared {
    queue: Mutex<Queue>,
    work_cv: Condvar,
    tree: Mutex<Builder>,
    /// Worker threads still running.
    live: Mutex<usize>,
    exit_cv: Condvar,
    /// Internal stop flag (the caller's `cancel` can be reset for the next scan while old workers wind down).
    stop: AtomicBool,
    files: AtomicU64,
    dirs: AtomicU64,
    bytes: AtomicU64,
    denied: AtomicU32,
    links: AtomicU32,
    /// The root's entries (in node order: folders, big files, small files) and their live sizes.
    top_names: Vec<String>,
    top: Vec<AtomicU64>,
    /// Set by the monitor; the next worker to start a folder publishes its path in `current`.
    want_current: AtomicBool,
    current: Mutex<String>,
}

impl Shared {
    /// Report `new` jobs (and the end of the current one), then take the next job. None = all done / stopped.
    fn next_job(&self, new: &mut Vec<Job>, finished: bool) -> Option<Job> {
        let mut q = lock(&self.queue);
        if finished {
            q.active = q.active.saturating_sub(1);
        }
        if !new.is_empty() {
            let many = new.len() > 1;
            q.stack.append(new);
            if many {
                self.work_cv.notify_all();
            } else {
                self.work_cv.notify_one();
            }
        }
        loop {
            if self.stop.load(Relaxed) || q.done {
                q.done = true;
                self.work_cv.notify_all();
                return None;
            }
            if let Some(j) = q.stack.pop() {
                q.active += 1;
                return Some(j);
            }
            if q.active == 0 {
                q.done = true;
                self.work_cv.notify_all();
                return None;
            }
            q = self.work_cv.wait(q).unwrap_or_else(|e| e.into_inner());
        }
    }
}

#[derive(Default)]
struct Scratch {
    /// Full path of the folder being read.
    path: Vec<u16>,
    dirs: Vec<Node>,
    /// Exact UTF-16 names of `dirs`, same order.
    names: Vec<Box<[u16]>>,
    bigs: Vec<Node>,
    /// Small files of the current folder per category: (bytes, files).
    small: [(u64, u32); NCAT],
    jobs: Vec<Job>,
}

impl Scratch {
    /// Don't let one huge folder (WinSxS: 25k+ subfolders) pin megabytes per thread for the rest of the scan.
    fn trim(&mut self) {
        const KEEP: usize = 1024;
        if self.dirs.capacity() > KEEP {
            self.dirs = Vec::new();
        }
        if self.names.capacity() > KEEP {
            self.names = Vec::new();
        }
        if self.bigs.capacity() > KEEP {
            self.bigs = Vec::new();
        }
        if self.jobs.capacity() > KEEP && self.jobs.is_empty() {
            self.jobs = Vec::new();
        }
        if self.path.capacity() > 4 * KEEP {
            self.path = Vec::new();
        }
    }
}

#[derive(Default)]
struct DirStats {
    files: u64,
    bytes: u64,
    small_files: u32,
    small_bytes: u64,
    small_newest: u64,
    links: u32,
}

fn worker(sh: Arc<Shared>) {
    let _quiet = ErrorMode::quiet();
    // Below normal: a scan saturates its workers, the rest of the PC (and our own UI) should not notice.
    unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    let mut scr = Scratch::default();
    let mut cats = [(0u64, 0u64); NCAT];
    let mut new = Vec::new();
    let mut next = sh.next_job(&mut new, false);
    while let Some(job) = next {
        if !sh.stop.load(Relaxed) && process_dir(&sh, &job, &mut scr, &mut cats, &sh.stop).is_err() {
            if let Some(n) = lock(&sh.tree).get_mut(job.node) {
                n.denied = true;
            }
            sh.denied.fetch_add(1, Relaxed);
        }
        drop(job);
        std::mem::swap(&mut new, &mut scr.jobs);
        scr.trim();
        next = sh.next_job(&mut new, true);
    }
    merge_cats(&mut lock(&sh.tree).cats, &cats);
    drop(scr);
    let mut live = lock(&sh.live);
    *live = live.saturating_sub(1);
    sh.exit_cv.notify_all();
}

/// Read one folder, add its entries to the tree and queue its subfolders in `scr.jobs`.
/// Err(win32 error) when the folder can't be listed (access denied…).
fn process_dir(
    sh: &Shared,
    job: &Job,
    scr: &mut Scratch,
    cats: &mut [(u64, u64); NCAT],
    stop: &AtomicBool,
) -> Result<(), u32> {
    scr.path.clear();
    scr.path.extend_from_slice(&job.parent);
    if !job.name.is_empty() {
        scr.path.push(u16::from(b'\\'));
        scr.path.extend_from_slice(&job.name);
    }
    if sh.want_current.load(Relaxed) && sh.want_current.swap(false, Relaxed) {
        *lock(&sh.current) = display_of(&scr.path);
    }
    let st = read_dir(job.node, scr, cats, stop)?;

    let nsub = scr.dirs.len();
    let count = nsub + scr.bigs.len() + usize::from(st.small_files > 0);
    let mut children: Vec<NodeId> = Vec::with_capacity(count);
    let small = (st.small_files > 0).then(|| Node {
        name: small_name(st.small_files),
        kind: NodeKind::SmallFiles,
        size: st.small_bytes,
        files: st.small_files,
        dirs: 0,
        parent: job.node,
        children: Vec::new(),
        modified: st.small_newest,
        denied: false,
        removed: false,
    });
    let first = {
        let mut b = lock(&sh.tree);
        let first = b.len as NodeId;
        for n in scr.dirs.drain(..) {
            b.push(n);
        }
        for n in scr.bigs.drain(..) {
            b.push(n);
        }
        if let Some(n) = small {
            let id = b.push(n);
            b.small.push(id, &scr.small);
        }
        if count > 0 {
            children.extend(first..first + count as NodeId);
            if let Some(d) = b.get_mut(job.node) {
                d.children = children;
            }
        }
        first
    };

    if nsub > 0 {
        let me: Arc<[u16]> = Arc::from(&scr.path[..]);
        for (i, name) in scr.names.drain(..).enumerate() {
            scr.jobs.push(Job {
                node: first + i as NodeId,
                top: if job.top == NO_TOP { i as u32 } else { job.top },
                parent: me.clone(),
                name,
            });
        }
    }
    if let Some(t) = sh.top.get(job.top as usize) {
        t.fetch_add(st.bytes, Relaxed);
    }
    sh.files.fetch_add(st.files, Relaxed);
    sh.bytes.fetch_add(st.bytes, Relaxed);
    sh.dirs.fetch_add(nsub as u64, Relaxed);
    if st.links > 0 {
        sh.links.fetch_add(st.links, Relaxed);
    }
    Ok(())
}

struct FindHandle(HANDLE);

impl Drop for FindHandle {
    fn drop(&mut self) {
        unsafe {
            FindClose(self.0);
        }
    }
}

/// List the folder at `scr.path`: subfolders -> `scr.dirs` + `scr.names`, big files -> `scr.bigs`,
/// small files -> totals.
fn read_dir(parent: NodeId, scr: &mut Scratch, cats: &mut [(u64, u64); NCAT], stop: &AtomicBool) -> Result<DirStats, u32> {
    scr.dirs.clear();
    scr.names.clear();
    scr.bigs.clear();
    scr.small = [(0, 0); NCAT];
    let mut st = DirStats::default();

    let path = &mut scr.path;
    let base = path.len();
    path.extend_from_slice(&[u16::from(b'\\'), u16::from(b'*'), 0]);
    let mut fd: WIN32_FIND_DATAW = unsafe { zeroed() };
    let h = unsafe {
        FindFirstFileExW(
            path.as_ptr(),
            FindExInfoBasic,
            &mut fd as *mut WIN32_FIND_DATAW as *mut c_void,
            FindExSearchNameMatch,
            null(),
            FIND_FIRST_EX_LARGE_FETCH,
        )
    };
    let err = unsafe { GetLastError() };
    path.truncate(base);
    if h == INVALID_HANDLE_VALUE || h.is_null() {
        return match err {
            // Empty (a drive root has no "." entry) or gone since its parent was listed.
            ERROR_FILE_NOT_FOUND | ERROR_NO_MORE_FILES | ERROR_PATH_NOT_FOUND | ERROR_DIRECTORY => Ok(st),
            e => Err(e),
        };
    }
    let _h = FindHandle(h);
    let mut seen = 0u32;
    loop {
        let len = fd.cFileName.iter().position(|&c| c == 0).unwrap_or(fd.cFileName.len());
        let name = &fd.cFileName[..len];
        if !is_dot(name) {
            entry(&fd, name, parent, scr, cats, &mut st);
        }
        seen += 1;
        if seen % STOP_CHECK == 0 && stop.load(Relaxed) {
            break;
        }
        if unsafe { FindNextFileW(h, &mut fd) } == 0 {
            // ERROR_NO_MORE_FILES normally; any other error ends the listing with what we have.
            break;
        }
    }
    Ok(st)
}

fn entry(
    fd: &WIN32_FIND_DATAW,
    name: &[u16],
    parent: NodeId,
    scr: &mut Scratch,
    cats: &mut [(u64, u64); NCAT],
    st: &mut DirStats,
) {
    let attrs = fd.dwFileAttributes;
    let modified = unix_time(fd.ftLastWriteTime);
    if attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
        if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            let tag = fd.dwReserved0;
            if tag == 0 || tag & REPARSE_NAME_SURROGATE != 0 {
                st.links += 1;
                return;
            }
        }
        if attrs & (FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS) != 0 {
            // A cloud folder that isn't on this PC yet: opening it would make the sync app download it.
            return;
        }
        scr.dirs.push(Node {
            name: wide_name(name),
            kind: NodeKind::Dir,
            size: 0,
            files: 0,
            dirs: 0,
            parent,
            children: Vec::new(),
            modified,
            denied: false,
            removed: false,
        });
        scr.names.push(name.into());
        return;
    }

    let size = if attrs & (FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS | FILE_ATTRIBUTE_RECALL_ON_OPEN) != 0
    {
        0 // online-only cloud file: takes no space here
    } else {
        (u64::from(fd.nFileSizeHigh) << 32) | u64::from(fd.nFileSizeLow)
    };
    let cat = wide_category(name, size) as usize;
    cats[cat].0 += size;
    cats[cat].1 += 1;
    st.files += 1;
    st.bytes += size;
    if size >= BIG_FILE {
        scr.bigs.push(Node {
            name: wide_name(name),
            kind: NodeKind::File,
            size,
            files: 1,
            dirs: 0,
            parent,
            children: Vec::new(),
            modified,
            denied: false,
            removed: false,
        });
    } else {
        st.small_files += 1;
        st.small_bytes += size;
        st.small_newest = st.small_newest.max(modified);
        scr.small[cat].0 += size;
        scr.small[cat].1 += 1;
    }
}

fn stop_workers(sh: &Shared) {
    sh.stop.store(true, Relaxed);
    {
        let _q = lock(&sh.queue);
        sh.work_cv.notify_all();
    }
    // Let the workers wind down (they check the flag per folder and every 1024 entries), but never wait long:
    // one stuck on a slow network folder simply finishes in the background and frees its share then.
    let deadline = Instant::now() + CANCEL_GRACE;
    let mut live = lock(&sh.live);
    while *live > 0 {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        live = sh.exit_cv.wait_timeout(live, left).unwrap_or_else(|e| e.into_inner()).0;
    }
}

fn snapshot(sh: &Shared, expected_bytes: u64) -> SpaceProgress {
    sh.want_current.store(true, Relaxed);
    let mut order: Vec<(u64, usize)> = sh.top.iter().map(|t| t.load(Relaxed)).enumerate().map(|(i, s)| (s, i)).collect();
    if order.len() > TOP_PREVIEW {
        order.select_nth_unstable_by(TOP_PREVIEW - 1, |a, b| b.0.cmp(&a.0));
        order.truncate(TOP_PREVIEW);
    }
    order.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let top = order
        .into_iter()
        .filter_map(|(s, i)| sh.top_names.get(i).map(|n| (n.clone(), s)))
        .collect();
    SpaceProgress {
        files: sh.files.load(Relaxed),
        dirs: sh.dirs.load(Relaxed),
        bytes: sh.bytes.load(Relaxed),
        current: lock(&sh.current).clone(),
        expected_bytes,
        top,
    }
}

// ------------------------------------------------------------------ finishing

/// Turn the arena into the final tree: roll sizes up, sort children, find the largest files.
fn finish(
    mut b: Builder,
    root_path: String,
    denied_dirs: u32,
    skipped_links: u32,
    start: Instant,
    cancel: &AtomicBool,
) -> Result<SpaceTree, String> {
    // Move chunk by chunk so peak memory is the tree plus one chunk, not two trees.
    let mut nodes: Vec<Node> = Vec::with_capacity(b.len);
    for chunk in b.chunks.drain(..) {
        nodes.extend(chunk);
    }
    if cancel.load(Relaxed) {
        return Err("Cancelled".into());
    }

    // Children always have larger ids than their parent, so one reverse pass sees final child totals.
    for i in (0..nodes.len()).rev() {
        if nodes[i].kind != NodeKind::Dir || nodes[i].children.is_empty() {
            continue;
        }
        let mut kids = std::mem::take(&mut nodes[i].children);
        let (mut size, mut files, mut dirs, mut newest) = (0u64, 0u32, 0u32, 0u64);
        for &c in &kids {
            if let Some(n) = nodes.get(c as usize) {
                size += n.size;
                files = files.saturating_add(n.files);
                dirs = dirs.saturating_add(n.dirs + u32::from(n.kind == NodeKind::Dir));
                newest = newest.max(n.modified);
            }
        }
        let sz = |c: NodeId| nodes.get(c as usize).map_or(0, |n| n.size);
        kids.sort_unstable_by(|&a, &b| sz(b).cmp(&sz(a)).then(a.cmp(&b)));
        let n = &mut nodes[i];
        n.children = kids;
        n.size = size;
        n.files = files;
        n.dirs = dirs;
        if newest > 0 {
            n.modified = newest;
        }
    }
    if cancel.load(Relaxed) {
        return Err("Cancelled".into());
    }

    let largest = top_files(&nodes);
    let mut categories: Vec<(Category, u64, u64)> = Category::ALL
        .iter()
        .zip(b.cats.iter())
        .filter(|(_, c)| c.1 > 0)
        .map(|(&cat, &(bytes, files))| (cat, bytes, files))
        .collect();
    categories.sort_by(|a, b| b.1.cmp(&a.1).then(b.2.cmp(&a.2)));

    let tree = SpaceTree {
        root_path,
        nodes,
        root: 0,
        categories,
        largest,
        denied_dirs,
        skipped_links,
        elapsed: start.elapsed(),
        scanned_at: crate::win::now_unix(),
    };

    // Ids are handed out under the same lock that records the split, so the chunks are already in node order.
    let small = std::mem::take(&mut b.small);
    *lock(&SIDE) = Some(Side {
        root: tree.root_path.clone(),
        scanned_at: tree.scanned_at,
        elapsed: tree.elapsed,
        nodes: tree.nodes.len(),
        small,
    });
    Ok(tree)
}

/// The largest live File nodes, largest first.
fn top_files(nodes: &[Node]) -> Vec<NodeId> {
    let mut heap: BinaryHeap<Reverse<(u64, Reverse<NodeId>)>> = BinaryHeap::with_capacity(LARGEST + 1);
    for (i, n) in nodes.iter().enumerate() {
        if n.kind != NodeKind::File || n.removed {
            continue;
        }
        if heap.len() == LARGEST && heap.peek().is_some_and(|Reverse((s, _))| *s >= n.size) {
            continue;
        }
        heap.push(Reverse((n.size, Reverse(i as NodeId))));
        if heap.len() > LARGEST {
            heap.pop();
        }
    }
    let mut v: Vec<(u64, NodeId)> = heap.into_iter().map(|Reverse((s, Reverse(i)))| (s, i)).collect();
    v.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    v.into_iter().map(|(_, i)| i).collect()
}

fn merge_cats(into: &mut [(u64, u64); NCAT], from: &[(u64, u64); NCAT]) {
    for (a, b) in into.iter_mut().zip(from) {
        a.0 += b.0;
        a.1 += b.1;
    }
}

/// Small files whose category split isn't known (a tree that isn't from the latest scan): spread their bytes
/// and counts over the categories in proportion to what those categories still hold once the exactly known
/// part of the removal (`delta`) is taken out. Never takes more than a category has, keeps the totals equal to
/// the tree's, and is exact whenever the removed folder's small files are all of one remaining kind.
fn spread_unknown(categories: &[(Category, u64, u64)], unknown: (u64, u64), delta: &mut [(u64, u64); NCAT]) {
    let mut bytes = [0u64; NCAT];
    let mut files = [0u64; NCAT];
    for &(c, b, f) in categories {
        let i = c as usize;
        bytes[i] = b.saturating_sub(delta[i].0);
        files[i] = f.saturating_sub(delta[i].1);
    }
    let b = share_out(&bytes, unknown.0);
    let f = share_out(&files, unknown.1);
    for (i, d) in delta.iter_mut().enumerate() {
        d.0 += b[i];
        d.1 += f[i];
    }
}

/// Split `amount` in proportion to `weights`; the rounding remainder goes to the heaviest slot, everything to
/// Other when there is no weight at all.
fn share_out(weights: &[u64; NCAT], amount: u64) -> [u64; NCAT] {
    let mut out = [0u64; NCAT];
    let total: u128 = weights.iter().map(|&w| u128::from(w)).sum();
    if total == 0 {
        out[Category::Other as usize] = amount;
        return out;
    }
    let mut given = 0u64;
    for (o, &w) in out.iter_mut().zip(weights) {
        *o = (u128::from(amount) * u128::from(w) / total) as u64;
        given += *o;
    }
    let heaviest = (0..NCAT).max_by_key(|&i| weights[i]).unwrap_or(Category::Other as usize);
    out[heaviest] += amount.saturating_sub(given);
    out
}

// ------------------------------------------------------------------ small-files side table

/// Per-category split of the SmallFiles nodes of the latest finished scan (so `remove` stays exact).
struct Side {
    root: String,
    scanned_at: u64,
    elapsed: Duration,
    nodes: usize,
    small: SmallChunks,
}

static SIDE: Mutex<Option<Side>> = Mutex::new(None);

impl Side {
    fn matches(&self, t: &SpaceTree) -> bool {
        self.root == t.root_path && self.scanned_at == t.scanned_at && self.elapsed == t.elapsed && self.nodes == t.nodes.len()
    }
    fn entries(&self, node: NodeId) -> &[SmallCat] {
        self.small.entries(node)
    }
}

/// SmallCat records in fixed 1 MiB chunks; one node's records never straddle two chunks.
#[derive(Default)]
struct SmallChunks(Vec<Vec<SmallCat>>);

const SMALL_CHUNK: usize = 1 << 16;

impl SmallChunks {
    fn push(&mut self, node: NodeId, split: &[(u64, u32); NCAT]) {
        if self.0.last().is_none_or(|c| c.len() + NCAT > SMALL_CHUNK) {
            self.0.push(Vec::with_capacity(SMALL_CHUNK));
        }
        if let Some(c) = self.0.last_mut() {
            for (cat, &(bytes, files)) in split.iter().enumerate() {
                if files > 0 {
                    c.push(SmallCat::new(node, cat, files, bytes));
                }
            }
        }
    }
    fn entries(&self, node: NodeId) -> &[SmallCat] {
        let i = self.0.partition_point(|c| c.last().is_some_and(|e| e.node < node));
        let Some(c) = self.0.get(i) else {
            return &[];
        };
        let from = c.partition_point(|e| e.node < node);
        let to = from + c[from..].partition_point(|e| e.node == node);
        &c[from..to]
    }
}

// ------------------------------------------------------------------ paths and drives

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Suppresses "There is no disk in the drive" style message boxes on this thread while alive.
struct ErrorMode(u32);

impl ErrorMode {
    fn quiet() -> Self {
        let mut old = 0;
        unsafe {
            SetThreadErrorMode(SEM_FAILCRITICALERRORS | SEM_NOOPENFILEERRORBOX, &mut old);
        }
        ErrorMode(old)
    }
}

impl Drop for ErrorMode {
    fn drop(&mut self) {
        unsafe {
            SetThreadErrorMode(self.0, null_mut());
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn is_dot(name: &[u16]) -> bool {
    const DOT: u16 = b'.' as u16;
    matches!(name, [DOT] | [DOT, DOT])
}

fn wide_name(name: &[u16]) -> Box<str> {
    String::from_utf16_lossy(name).into_boxed_str()
}

fn unix_time(ft: FILETIME) -> u64 {
    let t = (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime);
    (t / 10_000_000).saturating_sub(11_644_473_600)
}

/// "\\?\C:\x" -> "C:\x", "\\?\UNC\srv\share" -> "\\srv\share", "\\?\C:" -> "C:\".
fn display_of(path: &[u16]) -> String {
    let s = String::from_utf16_lossy(path);
    if s.starts_with(r"\\?\Volume{") {
        // A volume with no drive letter: the GUID path is the only name it has.
        let mut out = s;
        if !out[4..].contains('\\') {
            out.push('\\');
        }
        return out;
    }
    let mut out = if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        s
    };
    if out.len() == 2 && out.ends_with(':') {
        out.push('\\');
    }
    out
}

/// Root node name: "C:\" for a drive, the last component for a folder.
fn root_name(display: &str) -> String {
    let t = display.trim_end_matches('\\');
    if t.len() == 2 && t.ends_with(':') {
        return format!("{t}\\");
    }
    match t.rsplit_once('\\') {
        Some((head, last)) if !last.is_empty() && !head.is_empty() && head != "\\" => last.to_owned(),
        _ => display.to_owned(),
    }
}

/// (display path, long path without trailing separator). Display keeps "C:\" for drive roots.
fn normalize_root(root: &str) -> Result<(String, Vec<u16>), String> {
    let mut r = root.trim().trim_matches('"').replace('/', "\\");
    if r.is_empty() {
        return Err("Choose a drive or folder to analyze".into());
    }
    if r.len() == 2 && r.ends_with(':') {
        r.push('\\'); // "C:" alone means "current folder on C:"; the user means the drive
    }
    let full = if r.starts_with(r"\\?\") || r.starts_with(r"\\.\") {
        r
    } else {
        full_path(&r).ok_or_else(|| format!("\u{201c}{r}\u{201d} isn't a valid path"))?
    };
    let full = if full.len() > 3 { full.trim_end_matches('\\').to_owned() } else { full };
    let long = if full.starts_with(r"\\?\") || full.starts_with(r"\\.\") {
        full.trim_end_matches('\\').to_owned()
    } else if let Some(unc) = full.strip_prefix(r"\\") {
        format!(r"\\?\UNC\{}", unc.trim_end_matches('\\'))
    } else {
        format!(r"\\?\{}", full.trim_end_matches('\\'))
    };
    let display = display_of(&long.encode_utf16().collect::<Vec<u16>>());
    Ok((display, long.encode_utf16().collect()))
}

/// The folder a local root really is: a root that is a junction, symlink or SUBST drive (or lies beneath one) is
/// replaced by its target, so every path in the tree is the real one and the protection checks (which compare
/// paths) see e.g. "C:\Users\alice\Documents", not "D:\Links\Me\Documents". Network roots are kept as they
/// are (links on a share resolve on the server). A local root that is a link Windows can't resolve is refused.
fn resolve_root((display, long): (String, Vec<u16>)) -> Result<(String, Vec<u16>), String> {
    if (display.starts_with(r"\\") && !display.starts_with(r"\\?\Volume{")) || is_remote_drive(&display) {
        return Ok((display, long));
    }
    if let Some(real) = final_path(&long) {
        return normalize_root(&real);
    }
    if is_link(&long) {
        return Err(format!("\u{201c}{display}\u{201d} is a link to a folder that can't be opened"));
    }
    Ok((display, long))
}

/// GetFinalPathNameByHandleW ("\\?\C:\Users\alice"; "\\?\Volume{…}\x" on a volume without a drive letter) of
/// the folder at `long`, following links. None if it can't be opened.
fn final_path(long: &[u16]) -> Option<String> {
    // With the slash first: "\\?\C:" alone names the volume device, "\\?\C:\" its root folder.
    let h = [true, false].into_iter().find_map(|slash| {
        let mut p = long.to_vec();
        if slash {
            p.push(u16::from(b'\\'));
        }
        p.push(0);
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
        let h = unsafe { CreateFileW(p.as_ptr(), 0, share, null(), OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, null_mut()) };
        (h != INVALID_HANDLE_VALUE && !h.is_null()).then_some(h)
    })?;
    let mut out = None;
    'flags: for flags in [FILE_NAME_NORMALIZED | VOLUME_NAME_DOS, FILE_NAME_NORMALIZED | VOLUME_NAME_GUID] {
        let mut buf = vec![0u16; 512];
        for _ in 0..4 {
            let n = unsafe { GetFinalPathNameByHandleW(h, buf.as_mut_ptr(), buf.len() as u32, flags) } as usize;
            if n == 0 {
                continue 'flags;
            }
            if n < buf.len() {
                out = Some(String::from_utf16_lossy(&buf[..n]));
                break 'flags;
            }
            buf.resize(n + 1, 0);
        }
    }
    unsafe { CloseHandle(h) };
    out
}

/// The folder at `long` is itself a junction, symlink or mount point.
fn is_link(long: &[u16]) -> bool {
    let mut p = long.to_vec();
    p.push(0);
    let mut fd: WIN32_FIND_DATAW = unsafe { zeroed() };
    let h = unsafe {
        FindFirstFileExW(p.as_ptr(), FindExInfoBasic, &mut fd as *mut WIN32_FIND_DATAW as *mut c_void, FindExSearchNameMatch, null(), 0)
    };
    if h == INVALID_HANDLE_VALUE || h.is_null() {
        return false;
    }
    drop(FindHandle(h));
    fd.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 && (fd.dwReserved0 == 0 || fd.dwReserved0 & REPARSE_NAME_SURROGATE != 0)
}

/// GetFullPathNameW with the documented grow-and-retry loop.
fn full_path(p: &str) -> Option<String> {
    let w = wide(p);
    let mut buf = vec![0u16; 512];
    for _ in 0..4 {
        let n = unsafe { GetFullPathNameW(w.as_ptr(), buf.len() as u32, buf.as_mut_ptr(), null_mut()) } as usize;
        if n == 0 {
            return None;
        }
        if n < buf.len() {
            return Some(String::from_utf16_lossy(&buf[..n]));
        }
        buf.resize(n + 1, 0);
    }
    None
}

/// Check that the root exists and is a folder; returns its modification time.
fn root_attributes(long: &[u16], display: &str) -> Result<u64, String> {
    let mut last_err = 0;
    // With the slash first: "\\?\C:" alone names the volume device, "\\?\C:\" its root folder.
    for slash in [true, false] {
        let mut p = long.to_vec();
        if slash {
            p.push(u16::from(b'\\'));
        }
        p.push(0);
        let mut data: WIN32_FILE_ATTRIBUTE_DATA = unsafe { zeroed() };
        let ok = unsafe {
            GetFileAttributesExW(p.as_ptr(), GetFileExInfoStandard, &mut data as *mut WIN32_FILE_ATTRIBUTE_DATA as *mut c_void)
        };
        if ok != 0 {
            if data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
                return Err(format!("\u{201c}{display}\u{201d} is a file, not a folder"));
            }
            return Ok(unix_time(data.ftLastWriteTime));
        }
        last_err = unsafe { GetLastError() };
    }
    // Files Windows holds open exclusively (pagefile.sys) refuse even attribute queries; their directory entry
    // still says what they are.
    let mut p = long.to_vec();
    p.push(0);
    let mut fd: WIN32_FIND_DATAW = unsafe { zeroed() };
    let h = unsafe {
        FindFirstFileExW(p.as_ptr(), FindExInfoBasic, &mut fd as *mut WIN32_FIND_DATAW as *mut c_void, FindExSearchNameMatch, null(), 0)
    };
    if h != INVALID_HANDLE_VALUE && !h.is_null() {
        drop(FindHandle(h));
        if fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
            return Err(format!("\u{201c}{display}\u{201d} is a file, not a folder"));
        }
        return Ok(unix_time(fd.ftLastWriteTime));
    }
    Err(open_error(last_err, display, false))
}

fn open_error(code: u32, display: &str, listing: bool) -> String {
    match code {
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND | ERROR_INVALID_NAME | ERROR_DIRECTORY => {
            format!("\u{201c}{display}\u{201d} doesn't exist")
        }
        ERROR_ACCESS_DENIED if listing => {
            format!("Access to \u{201c}{display}\u{201d} was denied. Run Glassbox as administrator to analyze it.")
        }
        ERROR_ACCESS_DENIED => format!("Access to \u{201c}{display}\u{201d} was denied"),
        ERROR_NOT_READY => format!("{display} isn't ready (is there a disk in the drive?)"),
        ERROR_BAD_NETPATH | ERROR_BAD_NET_NAME | ERROR_NETNAME_DELETED | ERROR_NETWORK_UNREACHABLE => {
            format!("Can't reach \u{201c}{display}\u{201d} on the network")
        }
        c => format!("Can't open \u{201c}{display}\u{201d} (Windows error {c})"),
    }
}

/// Worker count, from measurements on a 24-thread PC with SATA HDDs, a SATA SSD and NVMe drives:
/// - Spinning disk, cold cache: seek-bound, and more readers didn't help. Alternating the worker limit every
///   5 s during cold scans of a 2 TB HDD (19.5k folders), pooled over both phase orders: 2 -> 681, 4 -> 602,
///   8 -> 560, 16 -> 573 folders/s (each run favoured whichever limit went first and the repeat may have been
///   partly cached, so the differences are within noise). Warm re-scans are CPU-bound and do scale (12k folders: 1 -> 0.38 s, 2 -> 0.26 s,
///   4 -> 0.16 s, 8 -> 0.12 s). 3 keeps head movement low and re-scans quick.
/// - SSD / NVMe: listing a folder costs ~20–50 µs of kernel time (opening it, filter drivers), so the walk is
///   CPU-bound and scales almost linearly (363k folders warm: 1 -> 56 s, 4 -> 17.5 s, 8 -> 11.5 s,
///   16 -> 6.6 s, same total CPU). Half the logical CPUs, capped at 12, leaves the rest of the PC free; the
///   workers also run at below-normal priority.
/// - Network shares (no seek-penalty answer): latency-bound, 8 requests in flight.
///
/// GLASSBOX_SPACE_THREADS=N overrides (tuning / tests).
fn pick_threads(display: &str) -> usize {
    if let Some(n) = std::env::var("GLASSBOX_SPACE_THREADS").ok().and_then(|v| v.trim().parse::<usize>().ok()) {
        return n.clamp(1, 64);
    }
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    match seek_penalty(display) {
        Some(true) => 3,
        Some(false) => (cores / 2).clamp(2, 12),
        None if display.starts_with(r"\\") || is_remote_drive(display) => 8,
        None => (cores / 2).clamp(2, 8),
    }
}

pub(super) fn is_remote_drive(display: &str) -> bool {
    const DRIVE_REMOTE: u32 = 4;
    let b = display.as_bytes();
    if b.len() < 2 || b[1] != b':' {
        return false;
    }
    // b[1] is ':' so b[0] is ASCII and byte 2 is a char boundary.
    let root = wide(&format!("{}\\", &display[..2]));
    unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_REMOTE }
}

#[repr(C)]
struct SeekPenalty {
    version: u32,
    size: u32,
    incurs_seek_penalty: u8,
}

/// Whether the volume holding `path` is on a spinning disk. None for network paths, spanned volumes, errors.
fn seek_penalty(path: &str) -> Option<bool> {
    let w = wide(path);
    let mut mount = [0u16; 1024];
    if unsafe { GetVolumePathNameW(w.as_ptr(), mount.as_mut_ptr(), mount.len() as u32) } == 0 {
        return None;
    }
    let mut guid = [0u16; 64];
    if unsafe { GetVolumeNameForVolumeMountPointW(mount.as_ptr(), guid.as_mut_ptr(), guid.len() as u32) } == 0 {
        return None;
    }
    let mut len = guid.iter().position(|&c| c == 0)?;
    if len > 0 && guid[len - 1] == u16::from(b'\\') {
        len -= 1; // "\\?\Volume{…}\" names the root folder; without the slash it's the volume device
    }
    let mut dev: Vec<u16> = guid[..len].to_vec();
    dev.push(0);
    unsafe {
        // No access rights needed for IOCTL_STORAGE_QUERY_PROPERTY, so this works without elevation.
        let h = CreateFileW(dev.as_ptr(), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, null(), OPEN_EXISTING, 0, null_mut());
        if h == INVALID_HANDLE_VALUE || h.is_null() {
            return None;
        }
        let query = STORAGE_PROPERTY_QUERY {
            PropertyId: StorageDeviceSeekPenaltyProperty,
            QueryType: PropertyStandardQuery,
            AdditionalParameters: [0],
        };
        let mut out: SeekPenalty = zeroed();
        let mut got = 0u32;
        let ok = DeviceIoControl(
            h,
            IOCTL_STORAGE_QUERY_PROPERTY,
            &query as *const STORAGE_PROPERTY_QUERY as *const c_void,
            size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            &mut out as *mut SeekPenalty as *mut c_void,
            size_of::<SeekPenalty>() as u32,
            &mut got,
            null_mut(),
        );
        CloseHandle(h);
        (ok != 0 && got >= 9).then_some(out.incurs_seek_penalty != 0)
    }
}

/// "1 small file", "12,345 small files".
fn small_name(n: u32) -> Box<str> {
    if n == 1 {
        return "1 small file".into();
    }
    let digits = n.to_string();
    let mut s = String::with_capacity(digits.len() + digits.len() / 3 + 12);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            s.push(',');
        }
        s.push(c);
    }
    s.push_str(" small files");
    s.into_boxed_str()
}

// ------------------------------------------------------------------ categories

/// Lowercase ASCII copy of up to `buf.len()` code units; None for non-ASCII or too long.
fn lower_ascii(units: impl Iterator<Item = u32>, len: usize, buf: &mut [u8; 24]) -> Option<&str> {
    if len == 0 || len > buf.len() {
        return None;
    }
    for (d, c) in buf.iter_mut().zip(units) {
        if c >= 0x80 {
            return None;
        }
        *d = (c as u8).to_ascii_lowercase();
    }
    std::str::from_utf8(&buf[..len]).ok()
}

fn wide_category(name: &[u16], size: u64) -> Category {
    match name.iter().rposition(|&c| c == u16::from(b'.')) {
        Some(dot) if dot + 1 < name.len() => {
            let ext = &name[dot + 1..];
            let mut buf = [0u8; 24];
            match lower_ascii(ext.iter().map(|&c| u32::from(c)), ext.len(), &mut buf) {
                Some(e) => classify(e, size, || false),
                None => Category::Other,
            }
        }
        _ => classify("", size, || is_blob_name(name)),
    }
}

/// Size-aware rules on top of the extension table.
fn classify(ext: &str, size: u64, blob: impl FnOnce() -> bool) -> Category {
    match ext {
        "ts" | "mts" if size >= TS_VIDEO => Category::Video,
        "" if size >= BLOB_MODEL && blob() => Category::Model,
        "" => Category::Other,
        e => ext_category(e),
    }
}

/// Content-addressed blob names: 64 hex digits, optionally prefixed "sha256-" / "sha256_" / "sha256:"
/// (Ollama model layers, the Hugging Face hub cache).
fn is_blob_name<T: Copy + Into<u32>>(name: &[T]) -> bool {
    let is_hex = |s: &[T]| {
        s.len() == 64 && s.iter().all(|&c| matches!(char::from_u32(c.into()), Some('0'..='9' | 'a'..='f' | 'A'..='F')))
    };
    if is_hex(name) {
        return true;
    }
    if name.len() == 71 {
        let prefix: String = name[..7].iter().filter_map(|&c| char::from_u32(c.into())).collect();
        return matches!(prefix.to_ascii_lowercase().as_str(), "sha256-" | "sha256_" | "sha256:") && is_hex(&name[7..]);
    }
    false
}

/// The extension table (lowercase, no dot). The compiler rejects duplicate arms, so every extension has
/// exactly one category.
fn ext_category(ext: &str) -> Category {
    use Category::*;
    match ext {
        // Video
        "mp4" | "m4v" | "mkv" | "mk3d" | "mov" | "qt" | "avi" | "webm" | "wmv" | "asf" | "flv" | "f4v" | "m2ts"
        | "m2t" | "3gp" | "3g2" | "mpg" | "mpeg" | "mpe" | "mpv" | "m1v" | "m2v" | "vob" | "ogv" | "rm"
        | "rmvb" | "divx" | "mxf" | "dv" | "hevc" | "h264" | "h265" | "264" | "265" | "y4m" | "yuv" | "braw"
        | "r3d" | "insv" | "lrv" | "bik" | "bk2" | "usm" | "wtv" | "dvr-ms" | "trec" => Video,

        // Pictures (camera raw, layered and vector formats included)
        "jpg" | "jpeg" | "jpe" | "jfif" | "pjpeg" | "png" | "apng" | "gif" | "webp" | "heic" | "heif" | "hif"
        | "avif" | "jxl" | "bmp" | "dib" | "tif" | "tiff" | "raw" | "cr2" | "cr3" | "crw" | "nef" | "nrw" | "arw"
        | "srf" | "sr2" | "dng" | "orf" | "rw2" | "raf" | "pef" | "srw" | "x3f" | "erf" | "kdc" | "mrw" | "3fr"
        | "iiq" | "rwl" | "psd" | "psb" | "svg" | "svgz" | "ico" | "icns" | "cur" | "ani" | "xcf" | "kra" | "ora"
        | "exr" | "hdr" | "tga" | "dds" | "jp2" | "j2k" | "jpf" | "jpx" | "pcx" | "ppm" | "pgm" | "pbm" | "pnm"
        | "wdp" | "jxr" | "hdp" | "emf" | "wmf" | "eps" | "ai" | "afphoto" | "afdesign" | "clip" | "procreate"
        | "sketch" | "xmp" | "thm" => Image,

        // Music & audio (game audio banks included)
        "mp3" | "mp2" | "flac" | "wav" | "wave" | "aac" | "m4a" | "m4b" | "m4p" | "m4r" | "ogg" | "oga" | "opus"
        | "wma" | "aiff" | "aif" | "aifc" | "alac" | "mid" | "midi" | "kar" | "ape" | "wv" | "mka" | "ac3"
        | "eac3" | "dts" | "amr" | "au" | "snd" | "caf" | "dsf" | "dff" | "mpc" | "ra" | "spx" | "tta" | "voc"
        | "mod" | "xm" | "s3m" | "sf2" | "sfz" | "flp" | "als" | "rpp" | "ptx" | "cpr" | "weba" | "gsm" | "wem"
        | "bnk" | "bank" | "fsb" | "xwm" | "xwb" | "acb" | "awb" => Audio,

        // Documents, books, mail stores
        "pdf" | "doc" | "docx" | "docm" | "dot" | "dotx" | "dotm" | "rtf" | "odt" | "ott" | "ods" | "ots" | "odp"
        | "otp" | "odg" | "odf" | "xls" | "xlsx" | "xlsm" | "xlsb" | "xlt" | "xltx" | "xltm" | "csv" | "tsv"
        | "ppt" | "pptx" | "pptm" | "pps" | "ppsx" | "pot" | "potx" | "key" | "numbers" | "pages" | "txt"
        | "text" | "md" | "markdown" | "rst" | "adoc" | "org" | "tex" | "bib" | "epub" | "mobi" | "azw" | "azw3"
        | "kfx" | "fb2" | "djvu" | "djv" | "xps" | "oxps" | "one" | "onepkg" | "pub" | "vsd" | "vsdx" | "msg"
        | "eml" | "emlx" | "mbox" | "pst" | "ost" | "chm" | "ics" | "vcf" | "wpd" | "wps" | "wri" => Document,

        // Archives
        "zip" | "zipx" | "rar" | "7z" | "tar" | "gz" | "gzip" | "tgz" | "bz2" | "tbz" | "tbz2" | "xz" | "txz"
        | "zst" | "zstd" | "tzst" | "lz" | "lzma" | "tlz" | "lz4" | "z" | "cab" | "arj" | "lzh" | "lha" | "ace"
        | "sit" | "sitx" | "cpio" | "br" | "zpaq" | "arc" | "lrz" => Archive,

        // Disk images and virtual machines
        "iso" | "img" | "vhd" | "vhdx" | "avhd" | "avhdx" | "vhdpmem" | "vmdk" | "qcow" | "qcow2" | "vdi" | "wim"
        | "swm" | "esd" | "dmg" | "nrg" | "mdf" | "mds" | "cdi" | "cue" | "ova" | "hdd" | "vmem" | "vmsn"
        | "vmss" | "vfd" | "ffu" => DiskImage,

        // Apps, installers, plug-ins
        "exe" | "dll" | "msi" | "msix" | "msixbundle" | "appx" | "appxbundle" | "appinstaller" | "drv" | "ocx"
        | "cpl" | "scr" | "com" | "apk" | "xapk" | "apks" | "aab" | "ipa" | "appimage" | "deb" | "rpm" | "pkg"
        | "flatpak" | "snap" | "vsix" | "xll" | "vst" | "vst3" | "aax" | "ax" | "asar" => App,

        // Code, build output and developer packages
        "rs" | "c" | "h" | "cc" | "cpp" | "cxx" | "c++" | "hpp" | "hh" | "hxx" | "h++" | "ipp" | "inl" | "tcc"
        | "cs" | "csx" | "fs" | "fsi" | "fsx" | "vb" | "java" | "kt" | "kts" | "scala" | "sc" | "groovy"
        | "gradle" | "clj" | "cljs" | "cljc" | "edn" | "py" | "pyi" | "pyw" | "pyx" | "pxd" | "pyc" | "pyo"
        | "pyd" | "ipynb" | "js" | "mjs" | "cjs" | "jsx" | "ts" | "mts" | "cts" | "tsx" | "vue" | "svelte"
        | "astro" | "go" | "rb" | "erb" | "php" | "swift" | "m" | "mm" | "dart" | "lua" | "r" | "rmd" | "jl"
        | "pl" | "pm" | "hs" | "lhs" | "elm" | "ex" | "exs" | "erl" | "hrl" | "zig" | "nim" | "cr" | "v" | "sv"
        | "svh" | "vhdl" | "sql" | "json" | "json5" | "jsonc" | "jsonl" | "ndjson" | "toml" | "yaml" | "yml"
        | "xml" | "xsd" | "xsl" | "xslt" | "dtd" | "plist" | "html" | "htm" | "xhtml" | "css" | "scss" | "sass"
        | "less" | "styl" | "lock" | "lockb" | "o" | "obj" | "pdb" | "rlib" | "rmeta" | "lib" | "a" | "so"
        | "dylib" | "class" | "jar" | "war" | "ear" | "aar" | "dex" | "wasm" | "wat" | "node" | "d" | "ninja"
        | "cmake" | "mk" | "props" | "targets" | "csproj" | "vcxproj" | "vbproj" | "fsproj" | "sln" | "ilk"
        | "exp" | "idb" | "pch" | "ipch" | "iobj" | "ipdb" | "tlog" | "sh" | "bash" | "zsh" | "fish" | "ps1"
        | "psm1" | "psd1" | "bat" | "cmd" | "vbs" | "asm" | "s" | "proto" | "graphql" | "gql" | "tf" | "tfvars"
        | "hcl" | "patch" | "diff" | "map" | "tsbuildinfo" | "pack" | "idx" | "crate" | "nupkg" | "snupkg"
        | "whl" | "egg" | "gem" | "nuspec" | "tlb" | "winmd" | "ll" | "bc" | "bzl" | "bazel" | "properties"
        | "gitignore" | "gitattributes" | "gitmodules" | "editorconfig" | "dockerfile" => Code,

        // AI / machine-learning models and tensors
        "gguf" | "ggml" | "ggjt" | "safetensors" | "ckpt" | "pt" | "pth" | "onnx" | "ort" | "tflite"
        | "mlmodel" | "keras" | "h5" | "hdf5" | "pb" | "caffemodel" | "npy" | "npz" | "pkl" | "pickle"
        | "joblib" | "llamafile" | "nemo" | "pte" => Model,

        // Games: engine packages, saves, console images
        "pak" | "upk" | "uasset" | "umap" | "ubulk" | "uexp" | "utoc" | "ucas" | "vpk" | "bsa" | "ba2" | "esm"
        | "esp" | "forge" | "unity3d" | "assets" | "resource" | "ress" | "rpf" | "pck" | "xnb" | "wad" | "mpq"
        | "gcf" | "ncf" | "obb" | "sav" | "vdf" | "acf" | "dem" | "nsp" | "xci" | "nes" | "sfc" | "smc" | "gba"
        | "gb" | "gbc" | "n64" | "z64" | "v64" | "nds" | "3ds" | "cia" | "wbfs" | "rvz" | "gcm" | "cso" | "chd"
        | "mcworld" | "mcpack" | "mca" | "lvl" | "bundle" | "iwd" | "ff" | "lotpack" | "ushaderprecache" | "lsv"
        | "civ5save" | "civ6save" | "civ7save" => Game,

        // Windows itself: page/hibernation files, logs (incl. OneDrive .odl), dumps, update packages, fonts, catalogs
        "sys" | "log" | "etl" | "evtx" | "evt" | "dmp" | "mdmp" | "hdmp" | "wer" | "msp" | "msu"
        | "regtrans-ms" | "blf" | "edb" | "jrs" | "jfm" | "chk" | "cat" | "mum" | "manifest" | "pf" | "mui"
        | "nls" | "inf" | "pnf" | "sdb" | "efi" | "ini" | "ttf" | "otf" | "ttc" | "fon" | "fnt" | "woff"
        | "woff2" | "odl" | "odlgz" | "odlsent" | "aodl" | "hprof" => System,

        _ => Other,
    }
}

// ------------------------------------------------------------------ tests

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests share the process-wide side table; run the tree tests one at a time.
    static SERIAL: Mutex<()> = Mutex::new(());

    fn node(name: &str, kind: NodeKind, size: u64, files: u32, parent: NodeId) -> Node {
        Node {
            name: name.into(),
            kind,
            size,
            files,
            dirs: 0,
            parent,
            children: Vec::new(),
            modified: 1_000 + size,
            denied: false,
            removed: false,
        }
    }

    /// root(0) ── a(1) ── movie.mp4(3) 900, notes.pdf(4) 50, small(5) 30×3
    ///        └── b(2) ── c(6) ── big.iso(7) 500
    ///                └── song.mp3(8) 200
    fn synthetic() -> SpaceTree {
        let mut nodes = vec![
            node("R:\\", NodeKind::Dir, 0, 0, NO_NODE),
            node("a", NodeKind::Dir, 0, 0, 0),
            node("b", NodeKind::Dir, 0, 0, 0),
            node("movie.mp4", NodeKind::File, 900, 1, 1),
            node("notes.pdf", NodeKind::File, 50, 1, 1),
            node("3 small files", NodeKind::SmallFiles, 30, 3, 1),
            node("c", NodeKind::Dir, 0, 0, 2),
            node("big.iso", NodeKind::File, 500, 1, 6),
            node("song.mp3", NodeKind::File, 200, 1, 2),
        ];
        nodes[0].children = vec![1, 2];
        nodes[1].children = vec![3, 4, 5];
        nodes[2].children = vec![6, 8];
        nodes[6].children = vec![7];
        let b = Builder {
            chunks: vec![nodes],
            len: 9,
            small: {
                let mut s = SmallChunks::default();
                let mut split = [(0u64, 0u32); NCAT];
                split[Category::Document as usize] = (30, 3);
                s.push(5, &split);
                s
            },
            cats: {
                let mut c = [(0u64, 0u64); NCAT];
                c[Category::Video as usize] = (900, 1);
                c[Category::Document as usize] = (50 + 30, 1 + 3);
                c[Category::DiskImage as usize] = (500, 1);
                c[Category::Audio as usize] = (200, 1);
                c
            },
        };
        finish(b, "R:\\".into(), 0, 0, Instant::now(), &AtomicBool::new(false)).expect("finish")
    }

    #[test]
    fn rollup_and_sort() {
        let _s = lock(&SERIAL);
        let t = synthetic();
        let r = &t.nodes[0];
        assert_eq!(r.size, 1680);
        assert_eq!(r.files, 7);
        assert_eq!(r.dirs, 3);
        assert_eq!(r.children, vec![1, 2]); // a 980, b 700
        assert_eq!(t.nodes[2].children, vec![6, 8]); // c 500, song 200
        assert_eq!(t.largest, vec![3, 7, 8, 4]);
        assert_eq!(t.categories[0], (Category::Video, 900, 1));
        assert_eq!(t.path(7), "R:\\b\\c\\big.iso");
    }

    #[test]
    fn remove_file_updates_everything() {
        let _s = lock(&SERIAL);
        let mut t = synthetic();
        remove(&mut t, 7); // big.iso
        assert!(t.nodes[7].removed);
        assert_eq!(t.nodes[6].size, 0);
        assert_eq!(t.nodes[6].files, 0);
        assert_eq!(t.nodes[2].size, 200);
        assert_eq!(t.nodes[2].children, vec![8, 6]); // re-sorted: song 200 > c 0
        assert_eq!(t.nodes[0].size, 1180);
        assert_eq!(t.nodes[0].files, 6);
        assert_eq!(t.nodes[0].dirs, 3);
        assert!(!t.largest.contains(&7));
        assert!(t.categories.iter().all(|c| c.0 != Category::DiskImage));
        // Removing again is a no-op.
        remove(&mut t, 7);
        assert_eq!(t.nodes[0].size, 1180);
    }

    #[test]
    fn remove_folder_subtracts_subtree() {
        let _s = lock(&SERIAL);
        let mut t = synthetic();
        remove(&mut t, 1); // a: movie + notes + 3 small files
        assert!(t.nodes[1].removed && t.nodes[3].removed && t.nodes[5].removed);
        assert_eq!(t.nodes[0].children, vec![2]);
        assert_eq!(t.nodes[0].size, 700);
        assert_eq!(t.nodes[0].files, 2);
        assert_eq!(t.nodes[0].dirs, 2);
        assert_eq!(t.largest, vec![7, 8]);
        assert!(t.categories.iter().all(|c| c.0 != Category::Video));
        let total: u64 = t.categories.iter().map(|c| c.1).sum();
        assert_eq!(total, 700);
        // Root and bad ids are ignored.
        remove(&mut t, 0);
        remove(&mut t, 999);
        assert_eq!(t.nodes[0].size, 700);
    }

    #[test]
    fn remove_without_side_table_spreads_small_files() {
        let _s = lock(&SERIAL);
        let mut t = synthetic();
        t.scanned_at += 1; // no longer the latest scan: the small-files split is unknown
        remove(&mut t, 1);
        assert_eq!(t.nodes[0].size, 700);
        let bytes: u64 = t.categories.iter().map(|c| c.1).sum();
        let files: u64 = t.categories.iter().map(|c| c.2).sum();
        assert_eq!((bytes, files), (700, 2));
    }

    #[test]
    fn remove_small_files_node() {
        let _s = lock(&SERIAL);
        let mut t = synthetic();
        remove(&mut t, 5);
        assert_eq!(t.nodes[1].size, 950);
        assert_eq!(t.nodes[1].files, 2);
        assert_eq!(t.nodes[0].files, 4);
        let doc = t.categories.iter().find(|c| c.0 == Category::Document).copied();
        assert_eq!(doc, Some((Category::Document, 50, 1)));
    }

    #[test]
    fn largest_refills_after_remove() {
        let _s = lock(&SERIAL);
        let n = LARGEST + 5;
        let mut nodes = vec![node("R:\\", NodeKind::Dir, 0, 0, NO_NODE)];
        for i in 0..n {
            nodes.push(node(&format!("f{i}.iso"), NodeKind::File, BIG_FILE + i as u64, 1, 0));
        }
        nodes[0].children = (1..=n as NodeId).collect();
        let mut cats = [(0u64, 0u64); NCAT];
        cats[Category::DiskImage as usize] = (nodes.iter().map(|n| n.size).sum(), n as u64);
        let b = Builder {
            len: nodes.len(),
            chunks: vec![nodes],
            small: SmallChunks::default(),
            cats,
        };
        let mut t = finish(b, "R:\\".into(), 0, 0, Instant::now(), &AtomicBool::new(false)).expect("finish");
        assert_eq!(t.largest.len(), LARGEST);
        let smallest_kept = *t.largest.last().unwrap_or(&0);
        assert_eq!(t.nodes[smallest_kept as usize].size, BIG_FILE + 5);
        let top = t.largest[0];
        remove(&mut t, top);
        assert_eq!(t.largest.len(), LARGEST);
        assert!(!t.largest.contains(&top));
        assert_eq!(t.nodes[*t.largest.last().unwrap_or(&0) as usize].size, BIG_FILE + 4);
        assert_eq!(t.categories[0].2, n as u64 - 1);
    }

    #[test]
    fn small_chunks_lookup() {
        let mut s = SmallChunks::default();
        let mut split = [(0u64, 0u32); NCAT];
        for (i, v) in split.iter_mut().enumerate() {
            *v = (i as u64 + 1, 1);
        }
        let nodes = SMALL_CHUNK / NCAT * 3; // spans several chunks
        for id in 0..nodes as NodeId {
            s.push(id * 2, &split);
        }
        assert!(s.0.len() >= 3);
        for id in [0, 1, (nodes as NodeId / 2) * 2, (nodes as NodeId - 1) * 2] {
            let e = s.entries(id);
            if id % 2 == 1 {
                assert!(e.is_empty());
            } else {
                assert_eq!(e.len(), NCAT);
                assert!(e.iter().all(|x| x.node == id));
                assert_eq!(e[3].bytes, 4);
            }
        }
        assert!(s.entries(nodes as NodeId * 2 + 10).is_empty());
    }

    #[test]
    fn roots() {
        let (d, l) = normalize_root("C:").expect("C:");
        assert_eq!(d, "C:\\");
        assert_eq!(String::from_utf16_lossy(&l), r"\\?\C:");
        let (d, l) = normalize_root("c:/Users/").expect("users");
        assert_eq!(d, r"c:\Users");
        assert_eq!(String::from_utf16_lossy(&l), r"\\?\c:\Users");
        let (d, l) = normalize_root(r"\\srv\share\x\").expect("unc");
        assert_eq!(d, r"\\srv\share\x");
        assert_eq!(String::from_utf16_lossy(&l), r"\\?\UNC\srv\share\x");
        let (d, _) = normalize_root(r"\\?\D:\data\").expect("long");
        assert_eq!(d, r"D:\data");
        let g = r"\\?\Volume{12345678-1234-1234-1234-123456789abc}";
        let (d, l) = normalize_root(&format!("{g}\\")).expect("guid");
        assert_eq!(d, format!("{g}\\"));
        assert_eq!(String::from_utf16_lossy(&l), g);
        let w: Vec<u16> = format!("{g}\\x").encode_utf16().collect();
        assert_eq!(display_of(&w), format!("{g}\\x"));
        assert!(normalize_root("  ").is_err());
    }

    #[test]
    fn link_roots_resolve_to_their_target() {
        let _s = lock(&SERIAL);
        // Windows' own compatibility junction: only resolved here, never listed or changed.
        let sys = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        let dns = format!(r"{sys}\Documents and Settings");
        if std::fs::symlink_metadata(&dns).is_ok() {
            let (d, l) = resolve_root(normalize_root(&dns).expect("dns")).expect("resolves");
            println!("{dns} -> {d}");
            assert!(d.eq_ignore_ascii_case(&format!(r"{sys}\Users")), "{d}");
            assert!(String::from_utf16_lossy(&l).eq_ignore_ascii_case(&format!(r"\\?\{sys}\Users")));
        }
        // Drive roots and plain folders stay as they are.
        let (d, l) = resolve_root(normalize_root(&sys).expect("root")).expect("root");
        assert_eq!((d.to_ascii_uppercase(), String::from_utf16_lossy(&l).to_ascii_uppercase()), (format!("{sys}\\"), format!(r"\\?\{sys}")));

        // A junction of our own, in a fresh scratch folder.
        let base = crate::storage::actions::test_folder();
        let case = base.join(format!("glassbox-linkroot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&case);
        let target = case.join("target");
        std::fs::create_dir_all(target.join("Documents")).expect("mkdir");
        std::fs::write(target.join(r"Documents\big.bin"), vec![0u8; 2 << 20]).expect("write");
        let mklink = |link: &std::path::Path, to: &std::path::Path| {
            std::process::Command::new("cmd")
                .args(["/d", "/c", "mklink", "/J"])
                .arg(link)
                .arg(to)
                .output()
                .is_ok_and(|o| o.status.success())
        };
        let link = case.join("link");
        let dangling = case.join("dangling");
        if mklink(&link, &target) && mklink(&dangling, &case.join("missing")) {
            let tree = scan(&link.to_string_lossy(), 0, &|_: SpaceProgress| {}, &AtomicBool::new(false)).expect("scan");
            println!("scanned {} as {}", link.display(), tree.root_path);
            assert!(tree.root_path.eq_ignore_ascii_case(&target.to_string_lossy()), "{}", tree.root_path);
            let big = tree.largest.first().copied().expect("big file");
            let path = tree.path(big);
            assert!(path.to_lowercase().starts_with(&target.to_string_lossy().to_lowercase()), "{path}");
            assert_eq!(tree.nodes[0].size, 2 << 20);
            let err = scan(&dangling.to_string_lossy(), 0, &|_: SpaceProgress| {}, &AtomicBool::new(false)).err();
            println!("dangling link: {err:?}");
            assert!(err.is_some());
        }
        let _ = std::fs::remove_dir(&link);
        let _ = std::fs::remove_dir(&dangling);
        let _ = std::fs::remove_dir_all(&case);
    }

    #[test]
    fn blobs() {
        let hex = "0123456789abcdef".repeat(4);
        assert!(is_blob_name(hex.as_bytes()));
        assert!(is_blob_name(format!("sha256-{hex}").as_bytes()));
        assert!(is_blob_name(format!("SHA256_{hex}").as_bytes()));
        assert!(!is_blob_name(format!("sha256-{hex}-partial").as_bytes()));
        assert!(!is_blob_name(b"model"));
        let w: Vec<u16> = format!("sha256-{hex}").encode_utf16().collect();
        assert_eq!(wide_category(&w, 1 << 30), Category::Model);
    }

    #[test]
    fn categories() {
        assert_eq!(category_of("mkv"), Category::Video);
        assert_eq!(category_of(".JPG"), Category::Image);
        assert_eq!(category_of("ts"), Category::Code);
        assert_eq!(category_of_name("capture.ts", 2 << 30), Category::Video);
        assert_eq!(category_of_name("index.d.ts", 4000), Category::Code);
        assert_eq!(category_of_name("00012.MTS", 300 << 20), Category::Video);
        assert_eq!(category_of("mts"), Category::Code);
        assert_eq!(category_of_name("llama3.gguf", 5 << 30), Category::Model);
        assert_eq!(category_of_name("pagefile.sys", 8 << 30), Category::System);
        let blob = format!("sha256-{}", "ab".repeat(32));
        assert_eq!(category_of_name(&blob, 4 << 30), Category::Model);
        assert_eq!(category_of_name(&blob, 1000), Category::Other);
        assert_eq!(category_of_name("README", 10), Category::Other);
        assert_eq!(category_of("bin"), Category::Other);
    }

    #[test]
    fn names_and_paths() {
        assert_eq!(&*small_name(1), "1 small file");
        assert_eq!(&*small_name(1234567), "1,234,567 small files");
        assert_eq!(root_name("C:\\"), "C:\\");
        assert_eq!(root_name("C:\\Users\\me"), "me");
        let w: Vec<u16> = r"\\?\C:".encode_utf16().collect();
        assert_eq!(display_of(&w), "C:\\");
        let w: Vec<u16> = r"\\?\UNC\srv\share\x".encode_utf16().collect();
        assert_eq!(display_of(&w), r"\\srv\share\x");
    }
}
