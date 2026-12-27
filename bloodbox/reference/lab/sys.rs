//! The made-up processes and what they do over time, their icons, and the sampler that hands them to the app.
//! `demo/sys.blood` is the same in Blood: change both.

use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use super::data::{Seed, PROCS, UNIX, UP};
use super::{lock, noise, now, wave};
use crate::collector::{Control, Msg, ProcInfo, Snapshot};

pub const LOGICAL: usize = 24;
pub const PHYSICAL: usize = 12;
const MEM_TOTAL: u64 = 64 << 30;
/// Memory in use that belongs to no process.
const MEM_REST: u64 = 5 << 30;
/// "This app" in the process list.
pub const MY_PID: u32 = 7788;

/// Bytes per second through the network at `t`.
pub fn net_rx(t: f64) -> f64 {
    let burst = if noise(901, (t / 4.0).floor() as i64) > 0.86 { 9.5e6 } else { 0.0 };
    (3.1e6 * (0.62 + 0.38 * wave(t * 0.043)) + 6.0e5 * wave(t * 0.31) + burst).max(0.0).round()
}

pub fn net_tx(t: f64) -> f64 {
    let burst = if noise(902, (t / 5.0).floor() as i64) > 0.9 { 2.2e6 } else { 0.0 };
    (4.2e5 * (0.6 + 0.4 * wave(t * 0.061 + 0.2)) + 9.0e4 * wave(t * 0.37) + burst).max(0.0).round()
}

fn proc_at(s: &Seed, t: f64) -> ProcInfo {
    let id = s.pid as u64;
    let phase = noise(id, 0);
    let rate = 0.03 + 0.05 * noise(id, 1);
    let mut cpu = s.cpu + s.swing * (0.6 * wave(t * rate + phase) + 0.4 * wave(t * rate * 2.7 + phase * 5.0));
    if noise(id, 10 + (t / 3.0).floor() as i64) > 0.94 {
        cpu += s.swing * 2.0;
    }
    let cpu = if s.cpu + s.swing == 0.0 { 0.0 } else { (cpu.max(0.0) * 100.0).round() / 100.0 };
    let grow = (s.grow as f64 * (0.5 + 0.5 * wave(t * 0.021 + phase))) as u64;
    let busy = |k: f64| (0.45 + 0.55 * wave(t * (rate * k) + phase * k)).max(0.0);
    let (every, age) = (s.every as f64, s.age);
    // One that comes and goes is a new process every time: started when its turn began.
    let start = if s.every == 0 { UNIX - age } else { UNIX.wrapping_add_signed(((t / every).floor() * every) as i64) };
    ProcInfo {
        pid: s.pid,
        ppid: s.ppid,
        name: s.name.into(),
        exe: s.exe.map(str::to_owned),
        cmd: s.cmd.into(),
        user: s.user.map(str::to_owned),
        cpu: cpu as f32,
        cores: (cpu / 100.0 * LOGICAL as f64) as f32,
        mem: (s.mem + grow) & !4095,
        read_ps: (s.read * busy(1.7)).round(),
        write_ps: (s.write * busy(2.3)).round(),
        start_time: start,
        create: (start as i64 + 11_644_473_600) * 10_000_000 + s.pid as i64 * 1000,
        cpu_time_ms: s.spent + ((t + 100.0).max(0.0) * s.cpu * LOGICAL as f64 * 10.0) as u64,
    }
}

/// Running at `t`? The ones with `every` run for the first 60 % of each turn.
fn runs(s: &Seed, t: f64) -> bool {
    s.every == 0 || t - (t / s.every as f64).floor() * (s.every as f64) < s.every as f64 * 0.6
}

/// The PC at `t` seconds on the lab's clock.
pub fn snapshot(t: f64) -> Snapshot {
    let procs: Vec<ProcInfo> = PROCS.iter().filter(|s| runs(s, t)).map(|s| proc_at(s, t)).collect();
    let (mut cpu, mut mem, mut read, mut write) = (0.6, MEM_REST, 0.0, 0.0);
    for p in &procs {
        cpu += p.cpu as f64;
        mem += p.mem;
        read += p.read_ps;
        write += p.write_ps;
    }
    let core = |i: usize| (cpu * (0.35 + 1.3 * noise(500 + i as u64, 0)) + 14.0 * wave(t * 0.09 + i as f64 * 0.37)).clamp(0.0, 100.0) as f32;
    Snapshot {
        procs,
        cpu_total: cpu.min(100.0) as f32,
        per_core: (0..LOGICAL).map(core).collect(),
        logical: LOGICAL,
        physical: Some(PHYSICAL),
        cpu_brand: "Marlin 9 7900 12-Core Processor".into(),
        mem_used: mem,
        mem_total: MEM_TOTAL,
        net_rx_ps: net_rx(t),
        net_tx_ps: net_tx(t),
        io_read_ps: read,
        io_write_ps: write,
        uptime: UP.wrapping_add_signed(t.floor() as i64),
    }
}

// ------------------------------------------------------------------ icons

/// Icons are this wide and high.
pub const ICON: usize = 32;
/// Colours of icon `n`: the plate (top, bottom) and the sign on it.
const COLOURS: [[u32; 3]; 19] = [
    [0x2B1B5A, 0x0E7C9B, 0xFFE9A8], [0xFFD34D, 0xE59A1C, 0x2F6FD0], [0xF4F1EA, 0xCFC8BC, 0x3A3A44], [0x3FA7FF, 0x1553C8, 0xFFFFFF], [0x26304A, 0x101728, 0x5AD1FF],
    [0x2A4B8D, 0x142A57, 0xFFFFFF], [0x5BB65B, 0x2F7D32, 0xF2FFF0], [0xF0583A, 0xB02A18, 0xFFF3E8], [0x7A5CFF, 0x4A2BD0, 0xFFFFFF], [0x1ED7A0, 0x0B8A66, 0x06281F],
    [0x30465C, 0x16222E, 0xB8D8F0], [0x9AD8FF, 0x5B7CFF, 0xFFFFFF], [0x5C97D6, 0x2C5F9E, 0xEAF4FF], [0x2FB7E8, 0x1173B0, 0xFFFFFF], [0xE8EEF5, 0xB9C6D6, 0x2E6FB8],
    [0xFFB05C, 0xD9641E, 0xFFFFFF], [0x3C7A9E, 0x1D4660, 0xFFD27A], [0xE8916B, 0xC4623C, 0xFFF6EF], [0x3A3A3A, 0x161616, 0xF5C542],
];

/// How much of the pixel's 4 x 4 samples `inside` covers, 0 to 16. Positions are in eighths of a pixel, from the centre.
fn cover(x: usize, y: usize, inside: impl Fn(i32, i32) -> bool) -> i32 {
    let mut n = 0;
    for sy in 0..4 {
        for sx in 0..4 {
            let (px, py) = ((x as i32 * 8 + sx * 2 + 1) - 128, (y as i32 * 8 + sy * 2 + 1) - 128);
            n += i32::from(inside(px, py));
        }
    }
    n
}

/// Icon `n`, drawn in code: a rounded plate with a simple sign. Whole numbers only. RGBA, not premultiplied.
pub fn icon(n: usize) -> Vec<u8> {
    let [top, bottom, sign] = COLOURS[n % COLOURS.len()];
    let part = |c: u32, i: u32| (c >> (16 - 8 * i) & 255) as i32;
    let plate = |x: i32, y: i32| {
        let (dx, dy) = ((x.abs() - 76).max(0), (y.abs() - 76).max(0));
        x.abs() < 116 && y.abs() < 116 && dx * dx + dy * dy < 1600
    };
    let mark = |x: i32, y: i32| match n % 7 {
        0 => x * x + y * y < 2900,
        1 => x.abs() < 60 && y > -44 && y < 48 && !(y < -20 && x > 0),
        2 => x.abs() < 52 && (y + 34).rem_euclid(34) < 14 && y.abs() < 50,
        3 => (x * x + y * y < 3900) && (x * x + y * y > 1300),
        4 => x.abs() + y.abs() < 66 && x.abs() + y.abs() > 26,
        5 => y < 48 && y > -52 && x.abs() * 2 < y + 60,
        _ => (x.abs() < 13 && y.abs() < 58) || (y.abs() < 13 && x.abs() < 58),
    };
    let mut out = Vec::with_capacity(ICON * ICON * 4);
    for y in 0..ICON {
        for x in 0..ICON {
            let (a, m) = (cover(x, y, plate), cover(x, y, mark));
            for i in 0..3 {
                let base = part(top, i) + (part(bottom, i) - part(top, i)) * y as i32 / 31;
                out.push((base + (part(sign, i) - base) * m / 16) as u8);
            }
            out.push((a * 255 / 16) as u8);
        }
    }
    out
}

/// Every program with its icon, in the order of the list.
pub fn icons() -> Vec<(&'static str, Vec<u8>)> {
    let mut out: Vec<(&str, Vec<u8>)> = Vec::new();
    for s in &PROCS {
        if let Some(exe) = s.exe {
            if out.iter().all(|(e, _)| *e != exe) {
                out.push((exe, icon(s.icon as usize)));
            }
        }
    }
    out
}

// ------------------------------------------------------------------ the sampler

/// Samples of the past the app starts with: its graphs are full.
const PAST: i32 = 90;

struct Feed {
    tx: Sender<Msg>,
    ctl: Arc<Control>,
    /// When the next sample is due; None before the first.
    next: Option<f64>,
}

static FEED: Mutex<Option<Feed>> = Mutex::new(None);

/// In place of the sampler's thread.
pub fn spawn(tx: Sender<Msg>, ctl: Arc<Control>) {
    *lock(&FEED) = Some(Feed { tx, ctl, next: None });
}

/// At the start of every frame: the samples that are due.
pub fn tick() {
    let mut feed = lock(&FEED);
    let Some(f) = feed.as_mut() else { return };
    if super::data_is("empty") {
        return;
    }
    let send = |t: f64| {
        let s = Arc::new(snapshot(t));
        f.ctl.live.push(&s);
        let _ = f.tx.send(Msg::Snapshot(s));
    };
    let (t, every) = (now(), f.ctl.interval_ms.load(Ordering::Relaxed) as f64 / 1000.0);
    let asked = f.ctl.refresh_now.swap(false, Ordering::Relaxed);
    match f.next {
        None => {
            for (path, rgba) in icons() {
                let _ = f.tx.send(Msg::Icon(path.into(), egui::ColorImage::from_rgba_unmultiplied([ICON, ICON], &rgba)));
            }
            let past = if super::data_is("fresh") { 1 } else { PAST };
            for k in (0..past).rev() {
                send(-f64::from(k));
            }
            f.next = Some(1.0);
        }
        Some(_) if asked => {
            send(t);
            f.next = Some(t + every);
        }
        Some(due) if every > 0.0 && t >= due => {
            send(due);
            f.next = Some(due + every);
        }
        _ => {}
    }
}
