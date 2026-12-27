//! Background sampler: refreshes system + process stats on its own thread and
//! ships immutable snapshots (and newly-seen exe icons) to the UI.
//!
//! Per-process numbers come from one `NtQuerySystemInformation(SystemProcessInformation)`
//! call per tick (the same data Task Manager uses): CPU times, working set, I/O transfer
//! counts, parent and image name for every process, without opening a single handle.
//! exe / command line / user are looked up once per new process through a single
//! limited-access handle. sysinfo is kept for global/per-core CPU, memory totals,
//! networks, the account list, and as a fallback process sampler.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use sysinfo::{Networks, Pid, ProcessRefreshKind, ProcessesToUpdate, System, Users};
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, LocalFree};
use windows_sys::Win32::System::Threading::{
    IsProcessCritical, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};

#[derive(Clone)]
pub struct ProcInfo {
    pub pid: u32,
    pub ppid: Option<u32>,
    pub name: String,
    pub exe: Option<String>,
    pub cmd: String,
    pub user: Option<String>,
    /// Percent of the whole machine (like Task Manager).
    pub cpu: f32,
    /// Logical cores in use.
    pub cores: f32,
    pub mem: u64,
    pub read_ps: f64,
    pub write_ps: f64,
    pub start_time: u64,
    /// CreateTime as Windows reports it (100 ns ticks since 1601; whole seconds with the
    /// sysinfo fallback). Tells this process apart from a later one that reuses its PID.
    pub create: i64,
    pub cpu_time_ms: u64,
}

pub struct Snapshot {
    pub procs: Vec<ProcInfo>,
    pub cpu_total: f32,
    pub per_core: Vec<f32>,
    pub logical: usize,
    pub physical: Option<usize>,
    pub cpu_brand: String,
    pub mem_used: u64,
    pub mem_total: u64,
    pub net_rx_ps: f64,
    pub net_tx_ps: f64,
    pub io_read_ps: f64,
    pub io_write_ps: f64,
    pub uptime: u64,
}

pub enum Msg {
    Snapshot(Arc<Snapshot>),
    Icon(String, egui::ColorImage),
}

pub struct Control {
    /// 0 = paused.
    pub interval_ms: AtomicU32,
    pub refresh_now: AtomicBool,
    pub live: Live,
}

/// Samples `Live` remembers.
const RECENT: usize = 90;

/// The latest sample and a short history, for readers off the UI thread (AI apps). The sampler writes it.
#[derive(Default)]
pub struct Live(Mutex<Recent>);

#[derive(Default)]
struct Recent {
    latest: Option<(Arc<Snapshot>, Instant)>,
    loads: VecDeque<(Instant, Load)>,
    /// PID -> CreateTime and CPU %, one per sample.
    cpu: HashMap<u32, (i64, VecDeque<f32>)>,
}

/// The whole machine at one sample.
#[derive(Clone, Copy, Debug)]
pub struct Load {
    /// Percent.
    pub cpu: f32,
    /// Bytes per second.
    pub disk: f64,
    pub net: f64,
}

/// A process's CPU use over the samples remembered, percent of the whole machine.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CpuPast {
    pub avg: f32,
    pub peak: f32,
}

impl Live {
    fn lock(&self) -> MutexGuard<'_, Recent> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn push(&self, s: &Arc<Snapshot>) {
        let now = Instant::now();
        let mut r = self.lock();
        while r.loads.len() >= RECENT {
            r.loads.pop_front();
        }
        r.loads.push_back((
            now,
            Load {
                cpu: s.cpu_total,
                disk: s.io_read_ps + s.io_write_ps,
                net: s.net_rx_ps + s.net_tx_ps,
            },
        ));
        for p in &s.procs {
            let h = r.cpu.entry(p.pid).or_insert_with(|| (p.create, VecDeque::new()));
            if h.0 != p.create {
                *h = (p.create, VecDeque::new()); // the PID belongs to another process now
            }
            while h.1.len() >= RECENT {
                h.1.pop_front();
            }
            h.1.push_back(p.cpu);
        }
        if r.cpu.len() > s.procs.len() {
            let alive: HashSet<u32> = s.procs.iter().map(|p| p.pid).collect();
            r.cpu.retain(|pid, _| alive.contains(pid));
        }
        r.latest = Some((s.clone(), now));
    }

    /// The latest sample and how old it is (it gets older while the refresh is paused).
    pub fn latest(&self) -> Option<(Arc<Snapshot>, Duration)> {
        self.lock().latest.as_ref().map(|(s, at)| (s.clone(), at.elapsed()))
    }

    /// The machine's load over the samples remembered, oldest first, and the time they span.
    pub fn loads(&self) -> (Vec<Load>, Duration) {
        let r = self.lock();
        let span = match (r.loads.front(), r.loads.back()) {
            (Some(a), Some(b)) => b.0 - a.0,
            _ => Duration::ZERO,
        };
        (r.loads.iter().map(|l| l.1).collect(), span)
    }

    /// Every process's CPU use over the samples remembered, by PID.
    pub fn cpu_past(&self) -> HashMap<u32, CpuPast> {
        let r = self.lock();
        let past = |h: &VecDeque<f32>| CpuPast { avg: h.iter().sum::<f32>() / h.len().max(1) as f32, peak: h.iter().copied().fold(0.0, f32::max) };
        r.cpu.iter().map(|(pid, (_, h))| (*pid, past(h))).collect()
    }
}

pub fn spawn(ctx: egui::Context, tx: Sender<Msg>, ctl: Arc<Control>) {
    std::thread::Builder::new()
        .name("glassbox-sampler".into())
        .spawn(move || run(ctx, tx, ctl))
        .expect("failed to start sampler thread");
}

// ---------------------------------------------------------------------------------------
// NtQuerySystemInformation(SystemProcessInformation)
// ---------------------------------------------------------------------------------------

// raw-dylib: no ntdll.lib import library needed at link time.
#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    fn NtQuerySystemInformation(class: u32, buf: *mut c_void, len: u32, ret: *mut u32) -> i32;
    fn NtQueryInformationProcess(process: HANDLE, class: u32, buf: *mut c_void, len: u32, ret: *mut u32) -> i32;
}

const SYSTEM_PROCESS_INFORMATION: u32 = 5;
const STATUS_INFO_LENGTH_MISMATCH: u32 = 0xC000_0004;
const STATUS_BUFFER_TOO_SMALL: u32 = 0xC000_0023;

// SYSTEM_PROCESS_INFORMATION field offsets (64-bit layout).
const _: () = assert!(size_of::<usize>() == 8, "SYSTEM_PROCESS_INFORMATION offsets are for 64-bit Windows");
const OFF_NEXT: usize = 0;
const OFF_CREATE: usize = 32;
const OFF_USER: usize = 40;
const OFF_KERNEL: usize = 48;
const OFF_NAME_LEN: usize = 56;
const OFF_NAME_PTR: usize = 64;
const OFF_PID: usize = 80;
const OFF_PPID: usize = 88;
const OFF_WORKING_SET: usize = 144;
const OFF_READ_BYTES: usize = 232;
const OFF_WRITE_BYTES: usize = 240;
/// Bytes of each entry we read (through WriteTransferCount).
const ENTRY_MIN: usize = OFF_WRITE_BYTES + 8;

/// Seconds between 1601-01-01 (FILETIME epoch) and 1970-01-01.
const EPOCH_DIFF_SECS: i64 = 11_644_473_600;
const TICKS_PER_SEC: i64 = 10_000_000;

fn unix_secs(filetime: i64) -> u64 {
    (filetime / TICKS_PER_SEC - EPOCH_DIFF_SECS).max(0) as u64
}

/// One process as sampled this tick (cumulative counters; deltas are taken later).
#[derive(Clone, Copy)]
struct Raw {
    pid: u32,
    ppid: u32,
    /// CreateTime, 100 ns since 1601. Distinguishes a reused PID.
    create: i64,
    /// User + kernel time, 100 ns.
    cpu: i64,
    read: u64,
    write: u64,
    mem: u64,
    /// ImageName as a u16 index range into the sample buffer; empty when unknown.
    name: (u32, u32),
}

/// Counters remembered from the previous tick, for deltas.
#[derive(Clone, Copy)]
struct Prev {
    create: i64,
    cpu: i64,
    read: u64,
    write: u64,
}

/// SAFETY: `p + off .. p + off + size_of::<T>()` must be readable.
unsafe fn rd<T: Copy>(p: *const u8, off: usize) -> T {
    unsafe { p.add(off).cast::<T>().read_unaligned() }
}

/// Reusable buffer for the process snapshot.
struct NtProcs {
    buf: Vec<u64>,
    /// Bytes the kernel wrote on the last successful call.
    len: usize,
}

impl NtProcs {
    fn new() -> Self {
        Self { buf: vec![0; (1 << 20) / 8], len: 0 }
    }

    /// One syscall for every process on the machine. `false` if the call failed or the
    /// result does not look sane (the caller then falls back to sysinfo).
    fn sample(&mut self, out: &mut Vec<Raw>) -> bool {
        out.clear();
        self.len = 0;
        let mut ok = false;
        for _ in 0..8 {
            let cap = self.buf.len() * 8;
            let mut ret = 0u32;
            // SAFETY: the buffer is `cap` writable bytes.
            let status = unsafe {
                NtQuerySystemInformation(SYSTEM_PROCESS_INFORMATION, self.buf.as_mut_ptr().cast(), cap as u32, &mut ret)
            };
            if status >= 0 {
                self.len = (ret as usize).min(cap);
                ok = true;
                break;
            }
            let status = status as u32;
            if status != STATUS_INFO_LENGTH_MISMATCH && status != STATUS_BUFFER_TOO_SMALL {
                return false;
            }
            // Processes and threads come and go between calls: leave headroom.
            let want = if ret as usize > cap { ret as usize + (256 << 10) } else { cap * 2 };
            if want > (512 << 20) {
                return false;
            }
            self.buf = vec![0; want.div_ceil(8)];
        }
        if !ok {
            return false;
        }

        let base = self.buf.as_ptr().cast::<u8>();
        let start = base as usize;
        let end = self.len;
        let mut off = 0usize;
        let mut saw_system = false;
        loop {
            if off + ENTRY_MIN > end {
                out.clear();
                return false; // truncated or malformed chain
            }
            // SAFETY: `off .. off + ENTRY_MIN` lies inside the bytes the kernel wrote.
            let e = unsafe { base.add(off) };
            let (next, pid, raw) = unsafe {
                let next = rd::<u32>(e, OFF_NEXT) as usize;
                let pid = rd::<usize>(e, OFF_PID) as u32;
                let name_len = rd::<u16>(e, OFF_NAME_LEN) as usize;
                let name_ptr = rd::<usize>(e, OFF_NAME_PTR);
                // The name lives inside our buffer; only trust it if it really does.
                let name = if name_len >= 2
                    && name_ptr % 2 == 0
                    && name_ptr >= start
                    && name_ptr - start + name_len <= end
                {
                    let s = (name_ptr - start) / 2;
                    (s as u32, (s + name_len / 2) as u32)
                } else {
                    (0, 0)
                };
                let raw = Raw {
                    pid,
                    ppid: rd::<usize>(e, OFF_PPID) as u32,
                    create: rd::<i64>(e, OFF_CREATE),
                    cpu: rd::<i64>(e, OFF_USER).saturating_add(rd::<i64>(e, OFF_KERNEL)),
                    read: rd::<i64>(e, OFF_READ_BYTES).max(0) as u64,
                    write: rd::<i64>(e, OFF_WRITE_BYTES).max(0) as u64,
                    mem: rd::<usize>(e, OFF_WORKING_SET) as u64,
                    name,
                };
                (next, pid, raw)
            };
            if pid == 4 {
                saw_system = true;
            }
            if pid != 0 {
                out.push(raw); // PID 0 is the System Idle Process
            }
            if next == 0 {
                break;
            }
            off += next;
        }
        // Sanity: the System process must be there, and a real machine has more than a handful.
        if !saw_system || out.len() < 8 {
            out.clear();
            return false;
        }
        true
    }

    /// The ImageName of `r`, from the most recent sample.
    fn name(&self, r: &Raw) -> Option<String> {
        let (s, e) = (r.name.0 as usize, r.name.1 as usize);
        if s >= e || e * 2 > self.len {
            return None;
        }
        // SAFETY: `len` bytes were written by the kernel; u16 alignment <= u64 alignment.
        let words = unsafe { std::slice::from_raw_parts(self.buf.as_ptr().cast::<u16>(), self.len / 2) };
        Some(String::from_utf16_lossy(&words[s..e]))
    }
}

/// Fallback sampler if NtQuerySystemInformation is unusable: the old sysinfo path.
fn sysinfo_sample(sys: &mut System, kind: ProcessRefreshKind, out: &mut Vec<Raw>) {
    out.clear();
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
    for (pid, p) in sys.processes() {
        let pid = pid.as_u32();
        if pid == 0 {
            continue;
        }
        let du = p.disk_usage();
        out.push(Raw {
            pid,
            ppid: p.parent().map_or(0, |pp| pp.as_u32()),
            create: (p.start_time() as i64 + EPOCH_DIFF_SECS) * TICKS_PER_SEC,
            cpu: (p.accumulated_cpu_time() as i64).saturating_mul(TICKS_PER_SEC / 1000),
            read: du.total_read_bytes,
            write: du.total_written_bytes,
            mem: p.memory(),
            name: (0, 0),
        });
    }
}

// ---------------------------------------------------------------------------------------
// Identity: exe, command line and user, once per process lifetime
// ---------------------------------------------------------------------------------------

#[link(name = "advapi32", kind = "raw-dylib")]
unsafe extern "system" {
    fn OpenProcessToken(process: HANDLE, access: u32, token: *mut HANDLE) -> i32;
    fn GetTokenInformation(token: HANDLE, class: i32, info: *mut c_void, len: u32, ret: *mut u32) -> i32;
    fn ConvertSidToStringSidW(sid: *mut c_void, out: *mut *mut u16) -> i32;
}

const PROCESS_COMMAND_LINE_INFORMATION: u32 = 60;
const TOKEN_QUERY: u32 = 0x0008;
const TOKEN_USER: i32 = 1;

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: we own the handle.
        unsafe { CloseHandle(self.0) };
    }
}

/// Scratch buffers reused across lookups.
struct IdBufs {
    exe: Vec<u16>,
    cmd: Vec<u64>,
    token: Vec<u64>,
}

impl IdBufs {
    fn new() -> Self {
        Self { exe: vec![0; 32 * 1024], cmd: vec![0; 1024], token: vec![0; 64] }
    }
}

/// exe path, command line and owner SID of `r`, all through one
/// `PROCESS_QUERY_LIMITED_INFORMATION` handle (no process snapshot, no PEB reads).
/// `None` if the process can't be opened, or the PID now belongs to someone else.
fn query_identity(r: &Raw, b: &mut IdBufs) -> Option<(Option<String>, String, Option<String>)> {
    // SAFETY: plain Win32 calls on a handle we own; buffers are sized as passed.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, r.pid);
        if h.is_null() {
            return None;
        }
        let h = OwnedHandle(h);

        let mut times = [FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 4];
        let [c, x, k, u] = &mut times;
        if GetProcessTimes(h.0, c, x, k, u) != 0 {
            let created = ((c.dwHighDateTime as i64) << 32) | c.dwLowDateTime as i64;
            if (created / TICKS_PER_SEC - r.create / TICKS_PER_SEC).abs() > 1 {
                return None; // PID reused since the sample
            }
        }

        let mut n = b.exe.len() as u32;
        let exe = (QueryFullProcessImageNameW(h.0, 0, b.exe.as_mut_ptr(), &mut n) != 0 && n > 0)
            .then(|| String::from_utf16_lossy(&b.exe[..n as usize]));

        Some((exe, command_line(h.0, &mut b.cmd).unwrap_or_default(), token_sid(h.0, &mut b.token)))
    }
}

/// The raw command line (as Task Manager shows it). Needs only limited query access.
unsafe fn command_line(h: HANDLE, buf: &mut Vec<u64>) -> Option<String> {
    for _ in 0..3 {
        let cap = buf.len() * 8;
        let mut ret = 0u32;
        // SAFETY: the buffer is `cap` writable bytes.
        let status = unsafe {
            NtQueryInformationProcess(h, PROCESS_COMMAND_LINE_INFORMATION, buf.as_mut_ptr().cast(), cap as u32, &mut ret)
        };
        if status >= 0 {
            // UNICODE_STRING { Length: u16, MaximumLength: u16, Buffer: *u16 } + the text.
            let base = buf.as_ptr().cast::<u8>();
            let start = base as usize;
            // SAFETY: at least 16 bytes were written on success.
            let (len, ptr) = unsafe { (rd::<u16>(base, 0) as usize, rd::<usize>(base, 8)) };
            if len == 0 {
                return Some(String::new());
            }
            if ptr % 2 != 0 || ptr < start || ptr - start + len > cap {
                return None;
            }
            // SAFETY: bounds and alignment checked against our buffer just above.
            let text = unsafe { std::slice::from_raw_parts(ptr as *const u16, len / 2) };
            return Some(String::from_utf16_lossy(text).trim().to_string());
        }
        let status = status as u32;
        let grow = matches!(status, STATUS_INFO_LENGTH_MISMATCH | STATUS_BUFFER_TOO_SMALL | 0x8000_0005);
        if !grow || ret as usize <= cap || ret as usize > (1 << 20) {
            return None;
        }
        *buf = vec![0; (ret as usize).div_ceil(8)];
    }
    None
}

/// The process owner's SID as a string ("S-1-5-21-...").
unsafe fn token_sid(h: HANDLE, buf: &mut [u64]) -> Option<String> {
    // SAFETY: handles we own; TOKEN_USER starts with the SID pointer, into `buf`.
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(h, TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        let token = OwnedHandle(token);
        let mut ret = 0u32;
        if GetTokenInformation(token.0, TOKEN_USER, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32, &mut ret) == 0 {
            return None;
        }
        let sid = rd::<*mut c_void>(buf.as_ptr().cast(), 0);
        let mut s: *mut u16 = std::ptr::null_mut();
        if ConvertSidToStringSidW(sid, &mut s) == 0 || s.is_null() {
            return None;
        }
        let mut n = 0;
        while *s.add(n) != 0 {
            n += 1;
        }
        let out = String::from_utf16_lossy(std::slice::from_raw_parts(s, n));
        LocalFree(s.cast());
        Some(out)
    }
}

fn user_label(by_sid: &HashMap<String, String>, sid: &str) -> String {
    match sid {
        "S-1-5-18" => "SYSTEM".into(),
        "S-1-5-19" => "LOCAL SERVICE".into(),
        "S-1-5-20" => "NETWORK SERVICE".into(),
        _ if sid.starts_with("S-1-5-90-") => "DWM".into(),
        _ if sid.starts_with("S-1-5-96-") => "UMFD".into(),
        _ => by_sid.get(sid).cloned().unwrap_or_else(|| sid.to_string()),
    }
}

/// Per-process identity strings, fetched once per process lifetime.
struct Static {
    /// CreateTime of the process these strings belong to.
    create: i64,
    name: String,
    exe: Option<String>,
    cmd: String,
    user: Option<String>,
}

/// Identity, icons and user names, cached for the sampler thread's lifetime.
struct Identities {
    /// Account SID -> account name, from sysinfo's user list.
    users_by_sid: HashMap<String, String>,
    /// SID string -> display name.
    user_cache: HashMap<String, String>,
    by_pid: HashMap<u32, Static>,
    icons_seen: HashSet<String>,
    /// Exe paths whose icon has not been sent yet.
    fresh_icons: Vec<String>,
    bufs: IdBufs,
}

impl Identities {
    fn new() -> Self {
        let users = Users::new_with_refreshed_list();
        Self {
            users_by_sid: users.list().iter().map(|u| (u.id().to_string(), u.name().to_string())).collect(),
            user_cache: HashMap::new(),
            by_pid: HashMap::with_capacity(512),
            icons_seen: HashSet::new(),
            fresh_icons: Vec::new(),
            bufs: IdBufs::new(),
        }
    }

    fn remember(&mut self, r: &Raw, name: Option<String>) {
        let (exe, cmd, sid) = query_identity(r, &mut self.bufs).unwrap_or_default();
        let user = sid.map(|sid| {
            let by_sid = &self.users_by_sid;
            self.user_cache.entry(sid).or_insert_with_key(|sid| user_label(by_sid, sid)).clone()
        });
        if let Some(e) = &exe {
            if self.icons_seen.insert(e.clone()) {
                self.fresh_icons.push(e.clone());
            }
        }
        let name = name.filter(|n| !n.is_empty()).unwrap_or_else(|| match r.pid {
            4 => "System".to_string(),
            pid => format!("PID {pid}"),
        });
        self.by_pid.insert(r.pid, Static { create: r.create, name, exe, cmd, user });
    }
}

// ---------------------------------------------------------------------------------------
// Sampler loop
// ---------------------------------------------------------------------------------------

fn ms(d: Duration) -> String {
    format!("{:.2}ms", d.as_secs_f64() * 1e3)
}

fn append(path: &str, line: &str) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{line}");
    }
}

/// Takes the process sample; on the first NtQuery failure switches to sysinfo for good.
fn take_sample(
    nt: &mut Option<NtProcs>,
    sys: &mut System,
    live: ProcessRefreshKind,
    raws: &mut Vec<Raw>,
    profile: Option<&str>,
) -> Instant {
    if let Some(n) = nt {
        if n.sample(raws) {
            return Instant::now();
        }
        *nt = None;
        if let Some(path) = profile {
            append(path, "NtQuerySystemInformation unusable; falling back to sysinfo");
        }
    }
    sysinfo_sample(sys, live, raws);
    Instant::now()
}

/// Identity for the processes at `fresh` (indexes into `raws`).
fn identify(ids: &mut Identities, nt: Option<&NtProcs>, sys: &System, raws: &[Raw], fresh: &[usize]) {
    for &i in fresh {
        let r = &raws[i];
        let name = match nt {
            Some(n) => n.name(r),
            // sysinfo fallback: its table holds the names.
            None => sys.process(Pid::from_u32(r.pid)).map(|p| p.name().to_string_lossy().into_owned()),
        };
        ids.remember(r, name);
    }
}

fn run(ctx: egui::Context, tx: Sender<Msg>, ctl: Arc<Control>) {
    crate::win::com_init();

    // Only used by the sysinfo fallback.
    let live = ProcessRefreshKind::nothing().with_cpu().with_memory().with_disk_usage();

    let profile = std::env::var("GLASSBOX_PROFILE").ok();
    let dump = std::env::var("GLASSBOX_DUMP").ok();

    let warmup = Instant::now();
    let mut sys = System::new();
    sys.refresh_cpu_all();
    sys.refresh_memory();
    let mut nets = Networks::new_with_refreshed_list();
    let mut last_net = Instant::now();
    let mut ids = Identities::new();
    let brand = sys.cpus().first().map(|c| crate::fmt::cpu_brand(c.brand())).unwrap_or_default();
    let physical = System::physical_core_count();

    let mut nt = Some(NtProcs::new());
    let mut raws: Vec<Raw> = Vec::with_capacity(512);
    let mut prev: HashMap<u32, Prev> = HashMap::with_capacity(512);
    let mut cur: HashMap<u32, Prev> = HashMap::with_capacity(512);
    let mut fresh: Vec<usize> = Vec::new();

    // Baseline sample: counters for the first deltas, identity for everything running.
    let mut last_sample = take_sample(&mut nt, &mut sys, live, &mut raws, profile.as_deref());
    for r in &raws {
        prev.insert(r.pid, Prev { create: r.create, cpu: r.cpu, read: r.read, write: r.write });
    }
    fresh.extend(0..raws.len());
    identify(&mut ids, nt.as_ref(), &sys, &raws, &fresh);
    if let Some(path) = &profile {
        append(path, &format!("warmup={} procs={} nt={}", ms(warmup.elapsed()), raws.len(), nt.is_some()));
    }
    if let Some(path) = &dump {
        let all = ids.by_pid.values();
        let (n, exe, cmd, user) = all.fold((0, 0, 0, 0), |(n, e, c, u), s| {
            (n + 1, e + s.exe.is_some() as usize, c + !s.cmd.is_empty() as usize, u + s.user.is_some() as usize)
        });
        append(path, &format!("identity: procs={n} with exe={exe} cmd={cmd} user={user}"));
        let mut shown: Vec<(&u32, &Static)> = ids.by_pid.iter().collect();
        shown.sort_by_key(|(pid, _)| **pid);
        for (pid, s) in shown {
            append(
                path,
                &format!(
                    "  {pid} {} | user={} | exe={} | cmd={}",
                    s.name,
                    s.user.as_deref().unwrap_or("-"),
                    s.exe.as_deref().unwrap_or("-"),
                    s.cmd.chars().take(90).collect::<String>()
                ),
            );
        }
    }

    // CPU deltas need a short baseline; the identity warm-up above counts toward it.
    if let Some(rest) = Duration::from_millis(350).checked_sub(warmup.elapsed()) {
        std::thread::sleep(rest);
    }

    let (mut net_rx_ps, mut net_tx_ps) = (0.0f64, 0.0f64);
    let mut net_slow = false;
    let mut tick: u64 = 0;
    loop {
        let started = Instant::now();
        sys.refresh_cpu_usage();
        let t_cpu = started.elapsed();
        sys.refresh_memory();
        let t_mem = started.elapsed();
        let at = take_sample(&mut nt, &mut sys, live, &mut raws, profile.as_deref());
        let t_nt = started.elapsed();
        let wall = at.duration_since(last_sample).as_secs_f64().max(0.01);
        last_sample = at;

        // Identity only for processes that appeared since the last tick (or reused a PID).
        fresh.clear();
        for (i, r) in raws.iter().enumerate() {
            if ids.by_pid.get(&r.pid).is_none_or(|s| s.create != r.create) {
                fresh.push(i);
            }
        }
        if !fresh.is_empty() {
            identify(&mut ids, nt.as_ref(), &sys, &raws, &fresh);
        }
        let t_ids = started.elapsed();

        let logical = sys.cpus().len().max(1);
        let wall_ticks = wall * TICKS_PER_SEC as f64;
        let mut procs = Vec::with_capacity(raws.len());
        let (mut io_r, mut io_w) = (0.0f64, 0.0f64);
        cur.clear();
        for r in &raws {
            let Some(st) = ids.by_pid.get(&r.pid) else {
                continue;
            };
            // A changed CreateTime is a new process: no delta on first sight.
            let (cpu_d, rd_d, wr_d) = match prev.get(&r.pid) {
                Some(p) if p.create == r.create => {
                    ((r.cpu - p.cpu).max(0) as f64, r.read.saturating_sub(p.read), r.write.saturating_sub(p.write))
                }
                _ => (0.0, 0, 0),
            };
            let cores = (cpu_d / wall_ticks).min(logical as f64);
            let read_ps = rd_d as f64 / wall;
            let write_ps = wr_d as f64 / wall;
            io_r += read_ps;
            io_w += write_ps;
            procs.push(ProcInfo {
                pid: r.pid,
                ppid: (r.ppid != 0).then_some(r.ppid),
                name: st.name.clone(),
                exe: st.exe.clone(),
                cmd: st.cmd.clone(),
                user: st.user.clone(),
                cpu: (cores / logical as f64 * 100.0) as f32,
                cores: cores as f32,
                mem: r.mem,
                read_ps,
                write_ps,
                start_time: unix_secs(r.create),
                create: r.create,
                cpu_time_ms: (r.cpu.max(0) / 10_000) as u64,
            });
            cur.insert(r.pid, Prev { create: r.create, cpu: r.cpu, read: r.read, write: r.write });
        }
        std::mem::swap(&mut prev, &mut cur);
        if !fresh.is_empty() || ids.by_pid.len() != prev.len() {
            ids.by_pid.retain(|pid, s| prev.get(pid).is_some_and(|p| p.create == s.create));
        }
        let t_build = started.elapsed();

        // Networks: GetIfTable2 walks every interface (filters, virtual adapters) and can
        // cost more than everything else; when it does, refresh every other tick and hold
        // the rate in between. Rates use the real time between refreshes.
        let net_due = !net_slow || tick % 2 == 0;
        let mut t_net = None;
        if net_due {
            let n0 = Instant::now();
            nets.refresh(true);
            let n_at = Instant::now();
            let cost = n_at - n0;
            net_slow = cost > Duration::from_millis(5);
            let el = n_at.duration_since(last_net).as_secs_f64().max(0.05);
            last_net = n_at;
            let (mut rx, mut txb) = (0u64, 0u64);
            for data in nets.list().values() {
                rx += data.received();
                txb += data.transmitted();
            }
            net_rx_ps = rx as f64 / el;
            net_tx_ps = txb as f64 / el;
            t_net = Some(cost);
        }
        tick = tick.wrapping_add(1);

        if let Some(path) = &profile {
            append(
                path,
                &format!(
                    "cpu={} mem={} nt={} ids={}({} new) build={} nets={} total={} procs={}",
                    ms(t_cpu),
                    ms(t_mem - t_cpu),
                    ms(t_nt - t_mem),
                    ms(t_ids - t_nt),
                    fresh.len(),
                    ms(t_build - t_ids),
                    t_net.map_or_else(|| "skip".to_string(), ms),
                    ms(started.elapsed()),
                    procs.len(),
                ),
            );
        }
        if let Some(path) = &dump {
            // Every process above 0.3% of the machine, busiest first.
            let mut top: Vec<&ProcInfo> = procs.iter().filter(|p| p.cpu >= 0.3).collect();
            top.sort_unstable_by(|a, b| b.cpu.total_cmp(&a.cpu));
            let line = top
                .iter()
                .map(|p| format!("{}:{}:{:.2}", p.name, p.pid, p.cpu))
                .collect::<Vec<_>>()
                .join(" | ");
            let unix_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis());
            append(path, &format!("ts={unix_ms} total={:.2} {line}", sys.global_cpu_usage()));
        }

        let snap = Snapshot {
            procs,
            cpu_total: sys.global_cpu_usage(),
            per_core: sys.cpus().iter().map(|c| c.cpu_usage()).collect(),
            logical,
            physical,
            cpu_brand: brand.clone(),
            mem_used: sys.used_memory(),
            mem_total: sys.total_memory(),
            net_rx_ps,
            net_tx_ps,
            io_read_ps: io_r,
            io_write_ps: io_w,
            uptime: System::uptime(),
        };
        let snap = Arc::new(snap);
        ctl.live.push(&snap);
        if tx.send(Msg::Snapshot(snap)).is_err() {
            return; // UI closed
        }
        ctx.request_repaint();

        // Icons for executables seen for the first time (after the snapshot, so the list shows instantly).
        if !ids.fresh_icons.is_empty() {
            for path in ids.fresh_icons.drain(..) {
                if let Some((w, h, rgba)) = crate::win::file_icon(&path) {
                    let img = egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba);
                    if tx.send(Msg::Icon(path, img)).is_err() {
                        return;
                    }
                }
            }
            ctx.request_repaint();
        }

        // Sleep until the next tick, staying responsive to speed changes and "refresh now".
        loop {
            std::thread::sleep(Duration::from_millis(50));
            if ctl.refresh_now.swap(false, Ordering::Relaxed) {
                break;
            }
            let ms = ctl.interval_ms.load(Ordering::Relaxed);
            if ms != 0 && started.elapsed() >= Duration::from_millis(ms as u64) {
                break;
            }
        }
    }
}

/// The process that started `pid` (its number at the time: it may have exited since). None if Windows won't say.
pub fn parent_pid(pid: u32) -> Option<u32> {
    // PROCESS_BASIC_INFORMATION: six pointer-sized fields, the last one InheritedFromUniqueProcessId.
    const PROCESS_BASIC_INFORMATION: u32 = 0;
    let mut info = [0usize; 6];
    // SAFETY: a handle we own, and a buffer of the size passed.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let h = OwnedHandle(h);
        let status = NtQueryInformationProcess(h.0, PROCESS_BASIC_INFORMATION, info.as_mut_ptr().cast(), size_of_val(&info) as u32, std::ptr::null_mut());
        (status >= 0 && info[5] != 0).then_some(info[5] as u32)
    }
}

/// Windows stops with a blue screen when this process ends. (False if Windows won't say; then it can't be ended by
/// us either.)
pub fn is_critical(pid: u32) -> bool {
    // SAFETY: a handle we own, and a flag to write to.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return false;
        }
        let h = OwnedHandle(h);
        let mut yes = 0;
        IsProcessCritical(h.0, &mut yes) != 0 && yes != 0
    }
}

/// The program file `pid` runs. None if it has exited or Windows won't say.
pub fn program_of(pid: u32) -> Option<String> {
    let mut buf = vec![0u16; 32 * 1024];
    // SAFETY: a handle we own, and a buffer of the size passed.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let h = OwnedHandle(h);
        let mut n = buf.len() as u32;
        (QueryFullProcessImageNameW(h.0, 0, buf.as_mut_ptr(), &mut n) != 0 && n > 0).then(|| String::from_utf16_lossy(&buf[..n as usize]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_started_whom() {
        let mut child = std::process::Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let (parent, program) = (parent_pid(child.id()), program_of(child.id()));
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(parent, Some(std::process::id()));
        assert!(program.unwrap().to_ascii_lowercase().ends_with(r"\ping.exe"));
        assert_eq!(parent_pid(0), None);
    }

    #[test]
    fn live_keeps_a_short_history() {
        use crate::tasks::tests::snap;
        let live = Live::default();
        assert!(live.latest().is_none() && live.loads().0.is_empty() && live.cpu_past().is_empty());
        for i in 0..100 {
            let mut s = snap(&[(8, 0, "a.exe", 1), (9, 0, "b.exe", 1)]);
            s.cpu_total = i as f32;
            s.procs[0].cpu = if i == 99 { 50.0 } else { 5.0 };
            live.push(&Arc::new(s));
        }
        let (loads, _) = live.loads();
        assert_eq!((loads.len(), loads[0].cpu, loads[89].cpu), (RECENT, 10.0, 99.0));
        let past = live.cpu_past();
        assert_eq!(past[&8].peak, 50.0);
        assert!((past[&8].avg - 5.5).abs() < 0.01, "{:?}", past[&8]);
        // The PID went to another process, and 9 exited: neither keeps the old history.
        let mut s = snap(&[(8, 0, "c.exe", 7)]);
        s.procs[0].cpu = 1.0;
        live.push(&Arc::new(s));
        assert_eq!(live.cpu_past(), HashMap::from([(8, CpuPast { avg: 1.0, peak: 1.0 })]));
        assert_eq!(live.latest().unwrap().0.procs[0].name, "c.exe");
    }

    /// The CreateTime the sampler records is exactly what GetProcessTimes reports, so
    /// `win::kill`'s identity check matches a live process exactly.
    #[test]
    fn sampled_create_time_matches_get_process_times() {
        let mut child = std::process::Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let mut raws = Vec::new();
        assert!(NtProcs::new().sample(&mut raws));
        let r = raws.iter().find(|r| r.pid == pid).copied();
        let live = unsafe {
            let h = OwnedHandle(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid));
            let mut t = [FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 4];
            let [c, x, k, u] = &mut t;
            assert_ne!(GetProcessTimes(h.0, c, x, k, u), 0);
            ((c.dwHighDateTime as i64) << 32) | c.dwLowDateTime as i64
        };
        let _ = child.kill();
        let _ = child.wait();
        let r = r.expect("own child in the sample");
        assert_eq!(r.create, live);
        assert!(crate::win::same_create(live, r.create));
    }
}
