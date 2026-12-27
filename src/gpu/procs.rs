//! Windows' GPU performance counters (the data behind Task Manager's per-process GPU columns): how long each
//! process kept each engine busy ("GPU Engine" Running Time) and the memory it uses ("GPU Process Memory").
//! Read as raw values for every instance through PerfLib V2 (what PDH uses underneath, at about half the
//! cost); busy percentages are computed here from two samples. Queries are open only while they are needed.

use std::collections::HashMap;
use std::ptr::null;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Performance::{
    PERF_COUNTER_DATA, PERF_COUNTER_HEADER, PERF_COUNTER_IDENTIFIER, PERF_DATA_HEADER, PERF_INSTANCE_HEADER,
    PERF_MULTI_INSTANCES, PERF_MULTIPLE_INSTANCES, PERF_REG_COUNTER_ENGLISH_NAMES, PERF_REG_COUNTERSET_ENGLISH_NAME,
    PERF_STRING_BUFFER_HEADER, PERF_STRING_COUNTER_HEADER, PERF_WILDCARD_COUNTER, PerfAddCounters, PerfCloseQueryHandle,
    PerfEnumerateCounterSet, PerfOpenQueryHandle, PerfQueryCounterData, PerfQueryCounterSetRegistrationInfo,
};
use windows_sys::core::GUID;

use super::model::{Engine, GpuProc};

/// A parsed counter instance name: "pid_1234_luid_0x00000000_0x0000D1C6_phys_0_eng_3_engtype_Copy".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Instance {
    pub pid: u32,
    /// Adapter LUID as `Gpu::key`.
    pub key: u64,
    pub phys: u32,
    /// Node index (engine counters only).
    pub node: Option<u32>,
}

/// Parses a GPU counter instance name; None for names of another shape.
#[cfg(test)]
pub fn parse_instance(s: &str) -> Option<Instance> {
    parse_units(&s.encode_utf16().collect::<Vec<u16>>())
}

/// Parses a GPU counter instance name in UTF-16, as Windows hands it over (one pass, no copies: this runs for
/// every one of ~1000 instances each sample).
pub fn parse_units(s: &[u16]) -> Option<Instance> {
    let mut c = Cursor { s, i: 0 };
    c.lit(b"pid_")?;
    let pid = c.dec()?;
    c.lit(b"_luid_0x")?;
    let hi = c.hex()?;
    c.lit(b"_0x")?;
    let lo = c.hex()?;
    c.lit(b"_phys_")?;
    let phys = c.dec()?;
    let node = if c.lit(b"_eng_").is_some() { Some(c.dec()?) } else { None };
    Some(Instance { pid, key: ((hi as u64) << 32) | lo as u64, phys, node })
}

struct Cursor<'a> {
    s: &'a [u16],
    i: usize,
}

impl Cursor<'_> {
    /// Skips `p` (ASCII, any case).
    fn lit(&mut self, p: &[u8]) -> Option<()> {
        let w = self.s.get(self.i..self.i + p.len())?;
        if w.iter().zip(p).all(|(&c, &b)| c < 0x80 && (c as u8).eq_ignore_ascii_case(&b)) {
            self.i += p.len();
            Some(())
        } else {
            None
        }
    }

    fn digits(&mut self, radix: u32, max: usize) -> Option<u32> {
        let start = self.i;
        let mut v: u32 = 0;
        while let Some(d) = self.s.get(self.i).and_then(|&c| char::from_u32(c as u32)).and_then(|c| c.to_digit(radix)) {
            v = v.checked_mul(radix)?.checked_add(d)?;
            self.i += 1;
            if self.i - start > max {
                return None;
            }
        }
        (self.i > start).then_some(v)
    }

    fn dec(&mut self) -> Option<u32> {
        self.digits(10, 10)
    }

    fn hex(&mut self) -> Option<u32> {
        self.digits(16, 8)
    }
}

/// How busy one process kept one node of one GPU since the previous sample, in percent.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Busy {
    pub pid: u32,
    pub key: u64,
    pub node: u32,
    pub pct: f32,
}

/// Memory one process uses on one GPU, in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcMem {
    pub pid: u32,
    pub key: u64,
    pub dedicated: u64,
    pub shared: u64,
    /// Resident in the GPU's own (local) memory: the fallback when "dedicated" is implausible.
    pub local: u64,
}

/// Busy percentages from two samples of cumulative running time (100 ns units), matched by instance id.
/// `prev` and `cur` must be sorted by id. An instance that appeared in between (a new process or device) ran
/// at most for the whole interval, so its total counts if it fits; counters that went backwards count 0.
pub fn busy_from(prev: &[(u128, i64)], cur: &[(u128, i64)], wall_100ns: i64, out: &mut Vec<Busy>) {
    out.clear();
    if wall_100ns <= 0 {
        return;
    }
    let mut j = 0;
    for &(id, now) in cur {
        while j < prev.len() && prev[j].0 < id {
            j += 1;
        }
        let delta = match prev.get(j) {
            Some(&(pid, before)) if pid == id => now - before,
            _ if now <= wall_100ns => now,
            _ => 0,
        };
        if delta > 0 {
            let (pid, key, node) = split_id(id);
            let pct = (delta as f64 * 100.0 / wall_100ns as f64).min(100.0) as f32;
            out.push(Busy { pid, key, node, pct });
        }
    }
}

pub fn make_id(pid: u32, key: u64, node: u32) -> u128 {
    ((pid as u128) << 96) | ((key as u128) << 32) | node as u128
}

fn split_id(id: u128) -> (u32, u64, u32) {
    ((id >> 96) as u32, (id >> 32) as u64, id as u32)
}

/// How to name a GPU's engines for its processes: node index -> index into `engines`.
pub struct GpuEngines<'a> {
    pub key: u64,
    pub node_group: &'a [usize],
    pub engines: &'a [Engine],
    pub dedicated_total: Option<u64>,
}

/// Per process and GPU: the busiest engine type (summing the nodes of one type) and the memory in use.
/// GPUs not in `gpus` are ignored; processes using nothing are left out; sorted busiest first.
pub fn aggregate(gpus: &[GpuEngines<'_>], busy: &[Busy], mem: &[ProcMem]) -> Vec<GpuProc> {
    struct Acc {
        busy: Vec<f32>,
        mem: ProcMem,
    }
    fn slot<'m>(acc: &'m mut HashMap<(u32, u64), Acc>, pid: u32, g: &GpuEngines<'_>) -> &'m mut Acc {
        acc.entry((pid, g.key)).or_insert_with(|| Acc { busy: vec![0.0; g.engines.len()], mem: ProcMem { pid, key: g.key, ..Default::default() } })
    }
    let gpu = |key: u64| gpus.iter().find(|g| g.key == key);
    let mut acc: HashMap<(u32, u64), Acc> = HashMap::new();
    for b in busy {
        let Some(g) = gpu(b.key) else { continue };
        let Some(&group) = g.node_group.get(b.node as usize) else { continue };
        if b.pid == 0 || group >= g.engines.len() {
            continue;
        }
        slot(&mut acc, b.pid, g).busy[group] += b.pct;
    }
    for m in mem {
        let Some(g) = gpu(m.key) else { continue };
        if m.pid == 0 {
            continue;
        }
        let a = slot(&mut acc, m.pid, g);
        a.mem.dedicated += m.dedicated;
        a.mem.shared += m.shared;
        a.mem.local += m.local;
    }

    let mut out: Vec<GpuProc> = acc
        .into_values()
        .filter_map(|a| {
            let g = gpu(a.mem.key)?;
            let (best, util) = a.busy.iter().enumerate().fold((None, 0.0f32), |(bi, bv), (i, &v)| if v > bv { (Some(i), v) } else { (bi, bv) });
            let util = util.clamp(0.0, 100.0);
            // Some processes report more "dedicated" memory than the card has (reserved address space, shared
            // allocations): then what is resident in the card's memory is the honest number.
            let dedicated = match g.dedicated_total {
                Some(t) if a.mem.dedicated > t => a.mem.local.min(t),
                _ => a.mem.dedicated,
            };
            // Rounded away: a process at 0.0 % with no memory isn't using the GPU.
            if util < 0.05 && dedicated == 0 && a.mem.shared == 0 {
                return None;
            }
            let engine = best.filter(|_| util >= 0.05).map_or_else(String::new, |i| g.engines[i].name.clone());
            Some(GpuProc { pid: a.mem.pid, gpu: a.mem.key, util, engine, dedicated, shared: a.mem.shared })
        })
        .collect();
    sort_procs(&mut out);
    out
}

/// Busiest first, then by dedicated memory; ties by pid so rows don't jump around.
pub fn sort_procs(v: &mut [GpuProc]) {
    v.sort_by(|a, b| {
        b.util
            .partial_cmp(&a.util)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(b.dedicated.cmp(&a.dedicated))
            .then(b.shared.cmp(&a.shared))
            .then(a.pid.cmp(&b.pid))
            .then(a.gpu.cmp(&b.gpu))
    });
}

// ------------------------------------------------------------------ PerfLib V2

/// The "GPU Engine" and "GPU Process Memory" counter sets of Windows' GPU performance counters (dxgmms2).
const ENGINE_SET: (GUID, &str) = (GUID::from_u128(0x978c167d_4764_4d9c_9824_14747351dc81), "GPU Engine");
const MEMORY_SET: (GUID, &str) = (GUID::from_u128(0xf802502b_77b4_4713_81b3_3be05759da5d), "GPU Process Memory");
const ERROR_NOT_ENOUGH_MEMORY: u32 = 8;
const ERROR_MORE_DATA: u32 = 234;

/// Counters of one counter set, every instance, read straight from Windows' performance library (PerfLib
/// V2): what PDH does underneath, at about half the cost for a thousand instances.
struct CounterSet {
    h: HANDLE,
    /// Reused result buffer (u64 for alignment).
    buf: Vec<u64>,
    /// Bytes of valid data in `buf`.
    len: usize,
}

/// A registration-info query into a byte buffer (grown as needed).
fn reg_info(set: &GUID, request: i32) -> Option<Vec<u64>> {
    let mut buf = vec![0u64; 512];
    for _ in 0..4 {
        let mut actual = 0u32;
        let r = unsafe { PerfQueryCounterSetRegistrationInfo(null(), set, request, 0, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32, &mut actual) };
        match r {
            0 => return Some(buf),
            ERROR_NOT_ENOUGH_MEMORY | ERROR_MORE_DATA => buf.resize((actual as usize).div_ceil(8) + 8, 0),
            _ => return None,
        }
    }
    None
}

/// A null-terminated UTF-16 string at byte offset `off` of `buf`, if it fits.
fn wide_at(buf: &[u64], off: usize) -> Option<String> {
    let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, buf.len() * 8) };
    let mut w = Vec::new();
    let mut i = off;
    while i + 1 < bytes.len() {
        let c = u16::from_le_bytes([bytes[i], bytes[i + 1]]);
        if c == 0 {
            return Some(String::from_utf16_lossy(&w));
        }
        w.push(c);
        i += 2;
    }
    None
}

/// (counter id, English name) of every counter in a set.
fn counter_names(set: &GUID) -> Vec<(u32, String)> {
    let Some(buf) = reg_info(set, PERF_REG_COUNTER_ENGLISH_NAMES) else { return Vec::new() };
    let hdr = unsafe { &*(buf.as_ptr() as *const PERF_STRING_BUFFER_HEADER) };
    let first = size_of::<PERF_STRING_BUFFER_HEADER>();
    let n = (hdr.dwCounters as usize).min((buf.len() * 8 - first) / size_of::<PERF_STRING_COUNTER_HEADER>());
    let items = unsafe { (buf.as_ptr() as *const u8).add(first) as *const PERF_STRING_COUNTER_HEADER };
    (0..n)
        .filter_map(|i| {
            let it = unsafe { &*items.add(i) };
            Some((it.dwCounterId, wide_at(&buf, it.dwOffset as usize)?))
        })
        .collect()
}

/// The counter set's id: the known one, or looked up by English name (should another Windows build use
/// another id).
fn find_set(known: GUID, name: &str) -> Option<GUID> {
    if !counter_names(&known).is_empty() {
        return Some(known);
    }
    let mut ids = vec![GUID::from_u128(0); 512];
    let mut n = 0u32;
    if unsafe { PerfEnumerateCounterSet(null(), ids.as_mut_ptr(), ids.len() as u32, &mut n) } != 0 {
        return None;
    }
    ids.truncate(n as usize);
    ids.into_iter().find(|g| reg_info(g, PERF_REG_COUNTERSET_ENGLISH_NAME).and_then(|b| wide_at(&b, 0)).is_some_and(|s| s.eq_ignore_ascii_case(name)))
}

impl CounterSet {
    /// Opens a query for these counters (English names) of every instance; None if any is missing.
    fn open(set: (GUID, &str), counters: &[&str]) -> Option<CounterSet> {
        let guid = find_set(set.0, set.1)?;
        let names = counter_names(&guid);
        let mut h: HANDLE = std::ptr::null_mut();
        if unsafe { PerfOpenQueryHandle(null(), &mut h) } != 0 || h.is_null() {
            return None;
        }
        let cs = CounterSet { h, buf: Vec::new(), len: 0 };
        for want in counters {
            let id = names.iter().find(|(_, n)| n.eq_ignore_ascii_case(want))?.0;
            // The identifier is followed by the instance name to match: "*" (all).
            #[repr(C)]
            struct Request {
                ident: PERF_COUNTER_IDENTIFIER,
                name: [u16; 4],
            }
            let mut req = Request {
                ident: PERF_COUNTER_IDENTIFIER {
                    CounterSetGuid: guid,
                    Status: 0,
                    Size: size_of::<Request>() as u32,
                    CounterId: id,
                    InstanceId: PERF_WILDCARD_COUNTER,
                    Index: 0,
                    Reserved: 0,
                },
                name: ['*' as u16, 0, 0, 0],
            };
            if unsafe { PerfAddCounters(h, &mut req.ident, req.ident.Size) } != 0 || req.ident.Status != 0 {
                return None;
            }
        }
        Some(cs)
    }

    /// Reads every counter now.
    fn query(&mut self) -> bool {
        for _ in 0..4 {
            let mut actual = 0u32;
            let ptr = if self.buf.is_empty() { std::ptr::null_mut() } else { self.buf.as_mut_ptr().cast() };
            let r = unsafe { PerfQueryCounterData(self.h, ptr, (self.buf.len() * 8) as u32, &mut actual) };
            match r {
                0 => {
                    self.len = (actual as usize).min(self.buf.len() * 8);
                    return true;
                }
                // Leave headroom for instances that appear meanwhile.
                ERROR_NOT_ENOUGH_MEMORY | ERROR_MORE_DATA => {
                    let want = (actual as usize + 16384).div_ceil(8);
                    self.buf.resize(want.max(self.buf.len() * 2).min(16 << 20), 0);
                }
                _ => break,
            }
        }
        self.len = 0;
        false
    }

    /// Calls `f(instance name, value)` for every instance of the `slot`-th counter of the last query.
    fn for_each(&self, slot: usize, mut f: impl FnMut(&[u16], u64)) {
        let bytes = unsafe { std::slice::from_raw_parts(self.buf.as_ptr() as *const u8, self.len) };
        let u32_at = |o: usize| bytes.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
        let Some(count) = u32_at(4) else { return };
        // PERF_DATA_HEADER, then one block per counter: PERF_COUNTER_HEADER (status, type, size) + data.
        let mut off = size_of::<PERF_DATA_HEADER>();
        for i in 0..count as usize {
            let (Some(status), Some(ty), Some(size)) = (u32_at(off), u32_at(off + 4), u32_at(off + 8)) else { return };
            let end = (off + size as usize).min(bytes.len());
            if i == slot {
                if status != 0 || ty as i32 != PERF_MULTIPLE_INSTANCES {
                    return;
                }
                // PERF_MULTI_INSTANCES (total size, count), then per instance: PERF_INSTANCE_HEADER (size including
                // the name that follows), PERF_COUNTER_DATA (data size, block size), the value.
                let mut p = off + size_of::<PERF_COUNTER_HEADER>();
                let Some(instances) = u32_at(p + 4) else { return };
                p += size_of::<PERF_MULTI_INSTANCES>();
                for _ in 0..instances {
                    let Some(head) = u32_at(p).map(|v| v as usize) else { return };
                    let (Some(dsize), Some(dblock)) = (u32_at(p + head), u32_at(p + head + 4)) else { return };
                    let (dsize, dblock) = (dsize as usize, dblock as usize);
                    let data = p + head + size_of::<PERF_COUNTER_DATA>();
                    if head < size_of::<PERF_INSTANCE_HEADER>() || dblock < size_of::<PERF_COUNTER_DATA>() || data + dsize > end || p % 2 != 0 {
                        return;
                    }
                    let value = match dsize {
                        8 => u64::from_le_bytes(bytes[data..data + 8].try_into().unwrap_or_default()),
                        4 => u32_at(data).unwrap_or(0) as u64,
                        _ => 0,
                    };
                    // The instance name (UTF-16, null-terminated) fills the rest of the instance header.
                    let units = (head - size_of::<PERF_INSTANCE_HEADER>()) / 2;
                    // SAFETY: in bounds (checked above: p + head <= data <= end <= len) and 2-aligned (p is even).
                    let name = unsafe { std::slice::from_raw_parts(bytes.as_ptr().add(p + size_of::<PERF_INSTANCE_HEADER>()) as *const u16, units) };
                    let len = name.iter().position(|&c| c == 0).unwrap_or(units);
                    f(&name[..len], value);
                    p += head + dblock;
                }
                return;
            }
            off = end;
        }
    }
}

impl Drop for CounterSet {
    fn drop(&mut self) {
        unsafe {
            PerfCloseQueryHandle(self.h);
        }
    }
}

/// Busy percentages over a shorter time than this are mostly noise: such a sample is skipped.
const MIN_WINDOW: Duration = Duration::from_millis(150);

/// Per-process engine running times: open while GPU busy times or the process list are needed.
pub struct EngineTimes {
    q: CounterSet,
    prev: Vec<(u128, i64)>,
    cur: Vec<(u128, i64)>,
    last: Option<Instant>,
}

impl EngineTimes {
    /// Opens the query and takes the baseline sample; None if Windows' GPU counters aren't available.
    pub fn open() -> Option<EngineTimes> {
        let q = CounterSet::open(ENGINE_SET, &["Running Time"])?;
        let mut e = EngineTimes { q, prev: Vec::new(), cur: Vec::new(), last: None };
        e.sample(&mut Vec::new());
        Some(e)
    }

    /// Takes a sample; `out` gets every (process, GPU, node) that was busy since the previous one.
    /// False (and `out` empty) for the first sample, one too soon after the previous (that one stays the
    /// baseline), or when the counters couldn't be read.
    pub fn sample(&mut self, out: &mut Vec<Busy>) -> bool {
        out.clear();
        let now = Instant::now();
        if self.last.is_some_and(|t| now.duration_since(t) < MIN_WINDOW) {
            return false;
        }
        if !self.q.query() {
            self.last = None;
            return false;
        }
        let cur = &mut self.cur;
        cur.clear();
        self.q.for_each(0, |name, v| {
            if let Some(Instance { pid, key, phys: 0, node: Some(node) }) = parse_units(name) {
                cur.push((make_id(pid, key, node), v.min(i64::MAX as u64) as i64));
            }
        });
        cur.sort_unstable_by_key(|e| e.0);
        let ok = match self.last {
            Some(t) => {
                busy_from(&self.prev, &self.cur, now.duration_since(t).as_nanos() as i64 / 100, out);
                true
            }
            None => false,
        };
        self.last = Some(now);
        std::mem::swap(&mut self.prev, &mut self.cur);
        ok
    }
}

/// Per-process GPU memory: open only while the Processes page is on screen.
pub struct Memory {
    q: CounterSet,
}

impl Memory {
    pub fn open() -> Option<Memory> {
        let q = CounterSet::open(MEMORY_SET, &["Dedicated Usage", "Shared Usage", "Local Usage"])?;
        Some(Memory { q })
    }

    pub fn sample(&mut self) -> Vec<ProcMem> {
        if !self.q.query() {
            return Vec::new();
        }
        let mut rows: HashMap<(u32, u64), ProcMem> = HashMap::new();
        for slot in 0..3 {
            self.q.for_each(slot, |name, v| {
                let Some(Instance { pid, key, phys: 0, node: None }) = parse_units(name) else { return };
                let r = rows.entry((pid, key)).or_insert(ProcMem { pid, key, ..Default::default() });
                match slot {
                    0 => r.dedicated += v,
                    1 => r.shared += v,
                    _ => r.local += v,
                }
            });
        }
        rows.into_values().collect()
    }
}

#[cfg(test)]
impl EngineTimes {
    /// (query, walk + parse) times of one sample, microseconds.
    pub fn bench(&mut self) -> (f64, f64) {
        let t = Instant::now();
        self.q.query();
        let q = t.elapsed();
        let t = Instant::now();
        let mut n = 0usize;
        self.q.for_each(0, |name, v| {
            if parse_units(name).is_some() && v < u64::MAX {
                n += 1;
            }
        });
        assert!(n > 0);
        (q.as_secs_f64() * 1e6, t.elapsed().as_secs_f64() * 1e6)
    }
}
