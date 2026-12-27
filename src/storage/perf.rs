//! Live disk activity from Windows performance counters (PhysicalDisk / LogicalDisk).
//!
//! One PDH query with wildcard instances; `sample()` collects it once and reads every counter as a
//! formatted array. Rates are averages since the previous sample, so the first sample (and the first one
//! after a long pause, e.g. when the Storage tab was hidden) reports zero rates instead of a stale average.

use std::ptr::null;
use std::time::{Duration, Instant};

use windows_sys::Win32::System::Performance::{
    PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER,
    PDH_HQUERY, PDH_MORE_DATA, PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
    PdhOpenQueryW,
};

use super::volumes::{from_wide, wide};

/// Not exported by windows-sys: don't clamp percentages to 100 (we clamp ourselves).
const PDH_FMT_NOCAP100: u32 = 0x0000_8000;
/// A gap longer than this between samples makes the averages meaningless as "now".
const MAX_GAP: Duration = Duration::from_secs(5);
/// How often to retry opening the counters if they couldn't be opened.
const RETRY: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, Default)]
pub struct DiskPerf {
    /// PhysicalDriveN.
    pub number: u32,
    /// Busy time 0..=100.
    pub active: f32,
    pub read_ps: f64,
    pub write_ps: f64,
    pub queue: f32,
    pub latency_ms: f32,
}

#[derive(Clone, Debug, Default)]
pub struct VolPerf {
    pub letter: char,
    pub active: f32,
    pub read_ps: f64,
    pub write_ps: f64,
}

#[derive(Clone, Debug, Default)]
pub struct PerfSample {
    pub disks: Vec<DiskPerf>,
    pub volumes: Vec<VolPerf>,
    /// The rates are real: there was a recent sample to compare with.
    pub rates: bool,
}

// Counter slots.
const P_IDLE: usize = 0;
const P_READ: usize = 1;
const P_WRITE: usize = 2;
const P_QUEUE: usize = 3;
const P_LAT: usize = 4;
const L_IDLE: usize = 5;
const L_READ: usize = 6;
const L_WRITE: usize = 7;
const PATHS: [&str; 8] = [
    "\\PhysicalDisk(*)\\% Idle Time",
    "\\PhysicalDisk(*)\\Disk Read Bytes/sec",
    "\\PhysicalDisk(*)\\Disk Write Bytes/sec",
    "\\PhysicalDisk(*)\\Current Disk Queue Length",
    "\\PhysicalDisk(*)\\Avg. Disk sec/Transfer",
    "\\LogicalDisk(*)\\% Idle Time",
    "\\LogicalDisk(*)\\Disk Read Bytes/sec",
    "\\LogicalDisk(*)\\Disk Write Bytes/sec",
];

/// Holds the counter query between samples.
pub struct Perf {
    query: PDH_HQUERY,
    counters: [PDH_HCOUNTER; 8],
    /// Reused formatted-array buffer (u64 for alignment).
    buf: Vec<u64>,
    last: Option<Instant>,
    /// Last attempt to (re)open the query, when it couldn't be opened.
    retried: Option<Instant>,
}

impl Perf {
    pub fn new() -> Self {
        let mut p = Perf {
            query: std::ptr::null_mut(),
            counters: [std::ptr::null_mut(); 8],
            buf: Vec::new(),
            last: None,
            retried: None,
        };
        unsafe {
            let mut q: PDH_HQUERY = std::ptr::null_mut();
            if PdhOpenQueryW(null(), 0, &mut q) != 0 || q.is_null() {
                return p;
            }
            p.query = q;
            for (i, path) in PATHS.iter().enumerate() {
                let w = wide(path);
                let mut c: PDH_HCOUNTER = std::ptr::null_mut();
                if PdhAddEnglishCounterW(q, w.as_ptr(), 0, &mut c) == 0 {
                    p.counters[i] = c;
                }
            }
        }
        p
    }

    /// Called once a second while the Overview or Disks page is visible. Must be cheap (< 2 ms).
    pub fn sample(&mut self) -> PerfSample {
        let now = Instant::now();
        if self.query.is_null() || self.counters.iter().all(|c| c.is_null()) {
            // Counters unavailable (e.g. damaged performance-counter registrations): retry now and then.
            if self.retried.is_some_and(|t| now.duration_since(t) < RETRY) {
                return PerfSample::default();
            }
            *self = Perf::new();
            self.retried = Some(now);
            if self.query.is_null() {
                return PerfSample::default();
            }
        }
        let rates_ok = self.last.is_some_and(|t| now.duration_since(t) <= MAX_GAP);
        self.last = Some(now);
        if unsafe { PdhCollectQueryData(self.query) } != 0 {
            return PerfSample::default();
        }

        let mut vals: [Vec<(String, Option<f64>)>; 8] = Default::default();
        for (i, v) in vals.iter_mut().enumerate() {
            *v = self.read_array(self.counters[i]);
        }
        let get = |slot: usize, name: &str| -> Option<f64> {
            if !rates_ok && slot != P_QUEUE {
                return None;
            }
            vals[slot].iter().find(|(n, _)| n == name).and_then(|(_, v)| *v).filter(|v| v.is_finite())
        };
        let busy = |idle: Option<f64>| idle.map_or(0.0, |i| (100.0 - i).clamp(0.0, 100.0) as f32);

        let mut out = PerfSample { rates: rates_ok, ..Default::default() };
        // Instances come from whichever counter listed them (the throughput ones are always there).
        let mut names: Vec<&str> = Vec::new();
        for slot in [P_READ, P_IDLE, P_WRITE] {
            for (n, _) in &vals[slot] {
                if !names.contains(&n.as_str()) {
                    names.push(n);
                }
            }
        }
        for name in names {
            // "0 C:", "1 D: E:", "2" (no letter); skip "_Total".
            let digits: String = name.chars().take_while(|c| c.is_ascii_digit()).collect();
            let Ok(number) = digits.parse::<u32>() else {
                continue;
            };
            if out.disks.iter().any(|d| d.number == number) {
                continue;
            }
            out.disks.push(DiskPerf {
                number,
                active: busy(get(P_IDLE, name)),
                read_ps: get(P_READ, name).unwrap_or(0.0).max(0.0),
                write_ps: get(P_WRITE, name).unwrap_or(0.0).max(0.0),
                queue: get(P_QUEUE, name).unwrap_or(0.0).max(0.0) as f32,
                latency_ms: (get(P_LAT, name).unwrap_or(0.0).max(0.0) * 1000.0) as f32,
            });
        }
        out.disks.sort_by_key(|d| d.number);

        let mut lnames: Vec<&str> = Vec::new();
        for slot in [L_READ, L_IDLE, L_WRITE] {
            for (n, _) in &vals[slot] {
                if !lnames.contains(&n.as_str()) {
                    lnames.push(n);
                }
            }
        }
        for name in lnames {
            // "C:"; letterless volumes show up as "HarddiskVolume7" and are skipped.
            let b = name.as_bytes();
            if b.len() != 2 || b[1] != b':' || !b[0].is_ascii_alphabetic() {
                continue;
            }
            out.volumes.push(VolPerf {
                letter: (b[0] as char).to_ascii_uppercase(),
                active: busy(get(L_IDLE, name)),
                read_ps: get(L_READ, name).unwrap_or(0.0).max(0.0),
                write_ps: get(L_WRITE, name).unwrap_or(0.0).max(0.0),
            });
        }
        out.volumes.sort_by_key(|v| v.letter);
        out
    }

    /// (instance, value) for every instance of a wildcard counter; value None if not valid this round.
    fn read_array(&mut self, counter: PDH_HCOUNTER) -> Vec<(String, Option<f64>)> {
        if counter.is_null() {
            return Vec::new();
        }
        let item = size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>();
        for _ in 0..4 {
            let mut size = (self.buf.len() * 8) as u32;
            let mut count = 0u32;
            let ptr = if self.buf.is_empty() { std::ptr::null_mut() } else { self.buf.as_mut_ptr().cast() };
            let r = unsafe {
                PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE | PDH_FMT_NOCAP100, &mut size, &mut count, ptr)
            };
            if r == PDH_MORE_DATA {
                // `size` is the required byte count; leave headroom for instances that appear meanwhile.
                let want = (size as usize + 512).div_ceil(8);
                self.buf.resize(want.max(self.buf.len() * 2).min(1 << 20), 0);
                continue;
            }
            if r != 0 {
                return Vec::new();
            }
            let n = (count as usize).min(self.buf.len() * 8 / item);
            let items = self.buf.as_ptr() as *const PDH_FMT_COUNTERVALUE_ITEM_W;
            let mut out = Vec::with_capacity(n);
            for i in 0..n {
                let it = unsafe { &*items.add(i) };
                if it.szName.is_null() {
                    continue;
                }
                // The name strings live in the same buffer, after the item array.
                let name = unsafe {
                    let mut len = 0usize;
                    while *it.szName.add(len) != 0 && len < 1024 {
                        len += 1;
                    }
                    from_wide(std::slice::from_raw_parts(it.szName, len))
                };
                let ok = it.FmtValue.CStatus == PDH_CSTATUS_VALID_DATA || it.FmtValue.CStatus == PDH_CSTATUS_NEW_DATA;
                let v = ok.then(|| unsafe { it.FmtValue.Anonymous.doubleValue });
                out.push((name, v));
            }
            return out;
        }
        Vec::new()
    }
}

impl Drop for Perf {
    fn drop(&mut self) {
        if !self.query.is_null() {
            unsafe {
                PdhCloseQuery(self.query);
            }
        }
    }
}
