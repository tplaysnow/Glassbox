//! GPU data shared by the backend (`gpu/*`) and the UI (`gpuui/*`, the Processes tab's GPU card).
//!
//! Units: utilization in percent 0..=100, memory in bytes, temperature in °C, power in watts, clocks in MHz.
//! A value the hardware or driver doesn't report is `None` (scalars) or `f32::NAN` (history samples), never 0.

use std::sync::Arc;
use std::time::Instant;

/// Samples kept per history (one per refresh tick, oldest first), the same length as the Processes cards.
pub const HIST: usize = 90;

/// Sub-pages of the GPU tab.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum GPage {
    #[default]
    Overview,
    Processes,
}

impl GPage {
    pub const ALL: [GPage; 2] = [GPage::Overview, GPage::Processes];

    pub fn label(self) -> &'static str {
        match self {
            GPage::Overview => "Overview",
            GPage::Processes => "Processes",
        }
    }

    /// Non-zero code for an atomic ("visible page"); 0 means not visible.
    pub fn code(self) -> u8 {
        match self {
            GPage::Overview => 1,
            GPage::Processes => 2,
        }
    }

    pub fn from_code(c: u8) -> Option<Self> {
        match c {
            1 => Some(GPage::Overview),
            2 => Some(GPage::Processes),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Vendor {
    Nvidia,
    Amd,
    Intel,
    Microsoft,
    Qualcomm,
    Other,
}

impl Vendor {
    pub fn from_pci_id(vendor_id: u32) -> Self {
        match vendor_id {
            0x10DE => Vendor::Nvidia,
            0x1002 | 0x1022 => Vendor::Amd,
            0x8086 => Vendor::Intel,
            0x1414 => Vendor::Microsoft,
            0x5143 | 0x4D4F4351 => Vendor::Qualcomm,
            _ => Vendor::Other,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Vendor::Nvidia => "NVIDIA",
            Vendor::Amd => "AMD",
            Vendor::Intel => "Intel",
            Vendor::Microsoft => "Microsoft",
            Vendor::Qualcomm => "Qualcomm",
            Vendor::Other => "GPU",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GpuKind {
    /// Its own memory on the card (dedicated VRAM).
    Discrete,
    /// Part of the CPU; uses shared system memory.
    Integrated,
    Unknown,
}

impl GpuKind {
    pub fn label(self) -> &'static str {
        match self {
            GpuKind::Discrete => "Discrete",
            GpuKind::Integrated => "Integrated",
            GpuKind::Unknown => "GPU",
        }
    }
}

/// One engine type of a GPU (3D, Copy, Video Decode, Video Encode, Compute…), like Task Manager's small graphs.
#[derive(Clone, Debug)]
pub struct Engine {
    /// Display name, e.g. "3D", "Copy", "Video Decode", "Video Encode", "Compute", "Cuda", "Video Processing".
    pub name: String,
    /// Utilization now: the busiest node of this type.
    pub util: f32,
    /// HIST samples, oldest first (NaN before the first measurement).
    pub hist: Vec<f32>,
}

/// Live sensor readings. NVIDIA cards get them from NVML; others from Windows' own GPU performance data
/// (WDDM 2.7+), when the driver reports them.
#[derive(Clone, Debug, Default)]
pub struct Sensors {
    pub temp_c: Option<f32>,
    /// Board power draw.
    pub power_w: Option<f32>,
    /// The power limit the driver enforces.
    pub power_limit_w: Option<f32>,
    /// Power as a share of the maximum, when only that is known (Windows performance data).
    pub power_pct: Option<f32>,
    pub fan_pct: Option<f32>,
    pub fan_rpm: Option<u32>,
    pub core_mhz: Option<u32>,
    pub core_max_mhz: Option<u32>,
    pub mem_mhz: Option<u32>,
    pub mem_max_mhz: Option<u32>,
    /// Performance state, 0 = P0 (fastest) … 15.
    pub pstate: Option<u8>,
    /// Why clocks are held back right now, in plain words ("Power limit", "Temperature", "Idle"…).
    pub throttle: Vec<String>,
    /// PCI Express link now and at most: (generation, lanes).
    pub pcie: Option<(u8, u8)>,
    pub pcie_max: Option<(u8, u8)>,
    /// Video encoder / decoder utilization (NVIDIA), percent.
    pub encoder_pct: Option<f32>,
    pub decoder_pct: Option<f32>,
}

#[derive(Clone, Debug)]
pub struct Gpu {
    /// Stable id for this session: the adapter LUID as a u64 (high part << 32 | low part).
    pub key: u64,
    /// "NVIDIA GeForce RTX 3090".
    pub name: String,
    pub vendor: Vendor,
    pub kind: GpuKind,
    /// Driver version as Windows shows it ("32.0.16.1692").
    pub driver_version: Option<String>,
    /// Vendor driver version where it differs ("576.92" for NVIDIA).
    pub vendor_driver: Option<String>,
    /// "2026-11-04".
    pub driver_date: Option<String>,
    /// "PCI bus 1, device 0, function 0".
    pub location: Option<String>,
    /// "WDDM 3.2".
    pub wddm: Option<String>,

    /// Overall utilization now: the busiest engine (as Task Manager does).
    pub util: f32,
    pub util_hist: Vec<f32>,
    /// Engines that exist on this GPU, busiest types first is NOT required: keep a stable order
    /// (3D, Copy, Video Decode, Video Encode, Compute…, then others by name).
    pub engines: Vec<Engine>,

    pub dedicated_used: Option<u64>,
    pub dedicated_total: Option<u64>,
    pub shared_used: Option<u64>,
    pub shared_total: Option<u64>,
    /// Memory in use in percent of its total: dedicated for discrete GPUs, shared for integrated ones.
    pub mem_hist: Vec<f32>,

    pub sensors: Sensors,
    pub temp_hist: Vec<f32>,
    /// Watts when known, else percent of max power.
    pub power_hist: Vec<f32>,
    /// Where the sensor readings come from: "NVIDIA driver (NVML)", "Windows", or None when there are none.
    pub sensors_from: Option<&'static str>,
}

impl Gpu {
    /// The memory a user cares about for this GPU: (used, total) of dedicated memory, or of shared memory
    /// for an integrated GPU.
    pub fn main_memory(&self) -> (Option<u64>, Option<u64>) {
        match (self.kind, self.dedicated_total) {
            (GpuKind::Integrated, _) | (_, None) | (_, Some(0)) => (self.shared_used, self.shared_total),
            _ => (self.dedicated_used, self.dedicated_total),
        }
    }

    /// "RTX 3090" from "NVIDIA GeForce RTX 3090", "UHD Graphics 770" from "Intel(R) UHD Graphics 770".
    pub fn short_name(&self) -> String {
        let mut s = self.name.replace("(R)", "").replace("(TM)", "").replace("(tm)", "");
        for p in ["NVIDIA ", "GeForce ", "AMD ", "Radeon(TM) ", "Intel ", "Microsoft "] {
            if let Some(rest) = s.strip_prefix(p) {
                s = rest.to_string();
            }
        }
        let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
        if s.is_empty() { self.name.clone() } else { s }
    }
}

/// A process using a GPU, while the GPU tab's Processes page is visible.
#[derive(Clone, Debug)]
pub struct GpuProc {
    pub pid: u32,
    /// `Gpu::key` of the GPU it uses (a process using two GPUs appears once per GPU).
    pub gpu: u64,
    /// Busiest engine type's utilization by this process, percent.
    pub util: f32,
    /// That engine's display name ("3D", "Video Decode"…).
    pub engine: String,
    pub dedicated: u64,
    pub shared: u64,
}

/// What the UI reads each frame: cheap to clone.
#[derive(Clone, Debug, Default)]
pub struct GpuView {
    /// Real GPUs only (no Basic Render Driver, no display-only or virtual monitor adapters).
    /// Order: discrete GPUs first (largest dedicated memory first), then integrated, then the rest.
    pub gpus: Arc<Vec<Gpu>>,
    /// Filled only while the Processes page is visible; sorted by util, then dedicated memory, descending.
    pub procs: Arc<Vec<GpuProc>>,
    /// The process list has had its first measurement (rates need two samples).
    pub procs_ready: bool,
    /// Why there can be no process list although GPUs are read (Windows' GPU performance counters can't
    /// be opened), in plain words. None when the list works or isn't wanted.
    pub procs_error: Option<String>,
    /// When the last sample was taken; None before the first one.
    pub updated: Option<Instant>,
    /// When utilization was last really measured (`updated` also moves with baseline samples, which only read
    /// memory and sensors).
    pub measured: Option<Instant>,
    /// Samples since measuring last started: the histories may go back to long before that.
    pub run: usize,
    /// Why there is no GPU data, in plain words (None when everything works).
    pub error: Option<String>,
}

impl GpuView {
    /// The GPU the Processes tab's card shows: the first in `gpus` (see its ordering).
    pub fn primary(&self) -> Option<&Gpu> {
        self.gpus.first()
    }

    pub fn gpu(&self, key: u64) -> Option<&Gpu> {
        self.gpus.iter().find(|g| g.key == key)
    }

    /// Plausible fictional data (an RTX-class card plus an integrated GPU), for UI work and screenshots
    /// before real data arrives. `t` animates it (seconds).
    pub fn demo(t: f32) -> Self {
        let wave = |phase: f32, base: f32, amp: f32, i: usize| -> f32 {
            let x = i as f32 * 0.21 + t * 0.9 + phase;
            (base + amp * (x.sin() * 0.6 + (x * 2.7).sin() * 0.4)).clamp(0.0, 100.0)
        };
        let hist = |phase: f32, base: f32, amp: f32| -> Vec<f32> { (0..HIST).map(|i| wave(phase, base, amp, i)).collect() };
        let last = |h: &Vec<f32>| *h.last().unwrap_or(&0.0);
        let eng = |name: &str, phase: f32, base: f32, amp: f32| {
            let h = hist(phase, base, amp);
            Engine { name: name.into(), util: last(&h), hist: h }
        };
        let engines = vec![
            eng("3D", 0.0, 38.0, 30.0),
            eng("Copy", 1.3, 6.0, 5.0),
            eng("Video Decode", 2.1, 12.0, 8.0),
            eng("Video Encode", 0.7, 3.0, 3.0),
            eng("Compute", 3.3, 2.0, 2.0),
        ];
        let util_hist: Vec<f32> = (0..HIST).map(|i| engines.iter().map(|e| e.hist[i]).fold(0.0, f32::max)).collect();
        let gb = 1u64 << 30;
        let temp_hist: Vec<f32> = (0..HIST).map(|i| 52.0 + wave(0.4, 40.0, 20.0, i) * 0.2).collect();
        let power_hist: Vec<f32> = (0..HIST).map(|i| 90.0 + util_hist[i] * 2.4).collect();
        let big = Gpu {
            key: 0xD1C6,
            name: "NVIDIA GeForce RTX 4080".into(),
            vendor: Vendor::Nvidia,
            kind: GpuKind::Discrete,
            driver_version: Some("32.0.15.6614".into()),
            vendor_driver: Some("566.14".into()),
            driver_date: Some("2026-10-21".into()),
            location: Some("PCI bus 1, device 0, function 0".into()),
            wddm: Some("WDDM 3.2".into()),
            util: last(&util_hist),
            util_hist,
            engines,
            dedicated_used: Some(5 * gb + (400 << 20)),
            dedicated_total: Some(16 * gb),
            shared_used: Some(180 << 20),
            shared_total: Some(16 * gb),
            mem_hist: (0..HIST).map(|i| 33.0 + wave(1.0, 50.0, 10.0, i) * 0.05).collect(),
            sensors: Sensors {
                temp_c: Some(*temp_hist.last().unwrap()),
                power_w: Some(*power_hist.last().unwrap()),
                power_limit_w: Some(320.0),
                power_pct: None,
                fan_pct: Some(38.0),
                fan_rpm: None,
                core_mhz: Some(2610),
                core_max_mhz: Some(3105),
                mem_mhz: Some(11201),
                mem_max_mhz: Some(11201),
                pstate: Some(0),
                throttle: vec!["Power limit".into()],
                pcie: Some((4, 16)),
                pcie_max: Some((4, 16)),
                encoder_pct: Some(3.0),
                decoder_pct: Some(12.0),
            },
            temp_hist,
            power_hist,
            sensors_from: Some("NVIDIA driver (NVML)"),
        };
        let small_engines = vec![eng("3D", 0.5, 4.0, 3.0), eng("Copy", 1.8, 1.0, 1.0), eng("Video Decode", 2.6, 0.5, 0.5)];
        let small_util: Vec<f32> = (0..HIST).map(|i| small_engines.iter().map(|e| e.hist[i]).fold(0.0, f32::max)).collect();
        let small = Gpu {
            key: 0xE2A0,
            name: "Intel(R) UHD Graphics 770".into(),
            vendor: Vendor::Intel,
            kind: GpuKind::Integrated,
            driver_version: Some("32.0.101.6299".into()),
            vendor_driver: None,
            driver_date: Some("2026-08-12".into()),
            location: Some("PCI bus 0, device 2, function 0".into()),
            wddm: Some("WDDM 3.1".into()),
            util: last(&small_util),
            util_hist: small_util,
            engines: small_engines,
            dedicated_used: Some(0),
            dedicated_total: Some(128 << 20),
            shared_used: Some(420 << 20),
            shared_total: Some(16 * gb),
            mem_hist: vec![2.6; HIST],
            sensors: Sensors::default(),
            temp_hist: vec![f32::NAN; HIST],
            power_hist: vec![f32::NAN; HIST],
            sensors_from: None,
        };
        let procs = vec![
            GpuProc { pid: 14220, gpu: 0xD1C6, util: 31.0, engine: "3D".into(), dedicated: 2100 << 20, shared: 60 << 20 },
            GpuProc { pid: 9832, gpu: 0xD1C6, util: 12.0, engine: "Video Decode".into(), dedicated: 640 << 20, shared: 22 << 20 },
            GpuProc { pid: 1512, gpu: 0xD1C6, util: 4.2, engine: "3D".into(), dedicated: 410 << 20, shared: 30 << 20 },
            GpuProc { pid: 11308, gpu: 0xD1C6, util: 1.1, engine: "3D".into(), dedicated: 260 << 20, shared: 12 << 20 },
            GpuProc { pid: 6120, gpu: 0xE2A0, util: 0.6, engine: "3D".into(), dedicated: 0, shared: 96 << 20 },
        ];
        GpuView {
            gpus: Arc::new(vec![big, small]),
            procs: Arc::new(procs),
            procs_ready: true,
            procs_error: None,
            updated: Some(Instant::now()),
            measured: Some(Instant::now()),
            run: usize::MAX,
            error: None,
        }
    }
}
