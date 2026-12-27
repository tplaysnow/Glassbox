//! NVIDIA's management library (nvml.dll, installed with the driver), loaded at run time for the sensors
//! Windows doesn't report for NVIDIA cards: temperature, power, fan, clocks, P-state, why clocks are held
//! back, the PCIe link and the video engines. Every reading is optional: a call that fails leaves None.
//! Lives on the GPU worker thread only (initialized there, shut down when the worker ends, or restarted
//! when a driver restart leaves its session dead).

use std::ffi::c_void;

use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};

use super::model::Sensors;

type Ret = i32;
type Dev = *mut c_void;
const OK: Ret = 0;

// nvmlClockType_t.
const CLOCK_GRAPHICS: u32 = 0;
const CLOCK_MEM: u32 = 2;
const TEMPERATURE_GPU: u32 = 0;

/// nvmlPciInfo_t (as used by nvmlDeviceGetPciInfo_v3).
#[repr(C)]
struct PciInfo {
    bus_id_legacy: [u8; 16],
    domain: u32,
    bus: u32,
    device: u32,
    pci_device_id: u32,
    pci_subsystem_id: u32,
    bus_id: [u8; 32],
}

type FnVoid = unsafe extern "C" fn() -> Ret;
type FnU32 = unsafe extern "C" fn(Dev, *mut u32) -> Ret;
type FnU64 = unsafe extern "C" fn(Dev, *mut u64) -> Ret;
type FnArgU32 = unsafe extern "C" fn(Dev, u32, *mut u32) -> Ret;
type FnUtil = unsafe extern "C" fn(Dev, *mut u32, *mut u32) -> Ret;

/// The entry points used; any but init/shutdown/device lookup may be missing in an old driver.
struct Api {
    lib: HMODULE,
    shutdown: FnVoid,
    temperature: Option<FnArgU32>,
    power: Option<FnU32>,
    power_limit: Option<FnU32>,
    fan: Option<FnU32>,
    clock: Option<FnArgU32>,
    max_clock: Option<FnArgU32>,
    pstate: Option<FnU32>,
    reasons: Option<FnU64>,
    pcie_gen: Option<FnU32>,
    pcie_width: Option<FnU32>,
    pcie_max_gen: Option<FnU32>,
    pcie_max_width: Option<FnU32>,
    encoder: Option<FnUtil>,
    decoder: Option<FnUtil>,
}

/// Facts read once per device.
struct Device {
    handle: Dev,
    /// PCI bus, device, function.
    address: (u32, u32, u32),
    core_max: Option<u32>,
    mem_max: Option<u32>,
    pcie_max: Option<(u8, u8)>,
}

pub struct Nvml {
    api: Api,
    devices: Vec<Device>,
    /// "616.92".
    pub driver: Option<String>,
}

unsafe fn sym<T: Copy>(lib: HMODULE, name: &[u8]) -> Option<T> {
    debug_assert!(name.ends_with(b"\0") && size_of::<T>() == size_of::<usize>());
    let p = unsafe { GetProcAddress(lib, name.as_ptr()) }?;
    // SAFETY: T is the documented signature of this NVML entry point (a plain function pointer).
    Some(unsafe { std::mem::transmute_copy::<unsafe extern "system" fn() -> isize, T>(&p) })
}

fn load_library() -> HMODULE {
    let w = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    // System32 only (no current-directory or PATH lookup); older drivers kept it under Program Files.
    let lib = unsafe { LoadLibraryExW(w("nvml.dll").as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if !lib.is_null() {
        return lib;
    }
    let pf = std::env::var("ProgramW6432").or_else(|_| std::env::var("ProgramFiles")).unwrap_or_default();
    if pf.is_empty() {
        return std::ptr::null_mut();
    }
    let path = format!("{pf}\\NVIDIA Corporation\\NVSMI\\nvml.dll");
    unsafe { LoadLibraryExW(w(&path).as_ptr(), std::ptr::null_mut(), 0) }
}

impl Nvml {
    /// Loads and initializes NVML, or None (no NVIDIA driver, or it refused). Slow (tens of ms): call once.
    pub fn load() -> Option<Nvml> {
        let lib = load_library();
        if lib.is_null() {
            return None;
        }
        let nvml = unsafe { Self::init(lib) };
        if nvml.is_none() {
            unsafe {
                FreeLibrary(lib);
            }
        }
        nvml
    }

    unsafe fn init(lib: HMODULE) -> Option<Nvml> {
        unsafe {
            let init: FnVoid = sym(lib, b"nvmlInit_v2\0")?;
            let shutdown: FnVoid = sym(lib, b"nvmlShutdown\0")?;
            let count: unsafe extern "C" fn(*mut u32) -> Ret = sym(lib, b"nvmlDeviceGetCount_v2\0")?;
            let by_index: unsafe extern "C" fn(u32, *mut Dev) -> Ret = sym(lib, b"nvmlDeviceGetHandleByIndex_v2\0")?;
            let pci: unsafe extern "C" fn(Dev, *mut PciInfo) -> Ret = sym(lib, b"nvmlDeviceGetPciInfo_v3\0")?;
            if init() != OK {
                return None;
            }
            let api = Api {
                lib,
                shutdown,
                temperature: sym(lib, b"nvmlDeviceGetTemperature\0"),
                power: sym(lib, b"nvmlDeviceGetPowerUsage\0"),
                power_limit: sym(lib, b"nvmlDeviceGetEnforcedPowerLimit\0"),
                fan: sym(lib, b"nvmlDeviceGetFanSpeed\0"),
                clock: sym(lib, b"nvmlDeviceGetClockInfo\0"),
                max_clock: sym(lib, b"nvmlDeviceGetMaxClockInfo\0"),
                pstate: sym(lib, b"nvmlDeviceGetPerformanceState\0"),
                reasons: sym(lib, b"nvmlDeviceGetCurrentClocksEventReasons\0")
                    .or_else(|| sym(lib, b"nvmlDeviceGetCurrentClocksThrottleReasons\0")),
                pcie_gen: sym(lib, b"nvmlDeviceGetCurrPcieLinkGeneration\0"),
                pcie_width: sym(lib, b"nvmlDeviceGetCurrPcieLinkWidth\0"),
                pcie_max_gen: sym(lib, b"nvmlDeviceGetMaxPcieLinkGeneration\0"),
                pcie_max_width: sym(lib, b"nvmlDeviceGetMaxPcieLinkWidth\0"),
                encoder: sym(lib, b"nvmlDeviceGetEncoderUtilization\0"),
                decoder: sym(lib, b"nvmlDeviceGetDecoderUtilization\0"),
            };
            let mut nvml = Nvml { api, devices: Vec::new(), driver: None };

            if let Some(f) = sym::<unsafe extern "C" fn(*mut u8, u32) -> Ret>(lib, b"nvmlSystemGetDriverVersion\0") {
                let mut buf = [0u8; 96];
                if f(buf.as_mut_ptr(), buf.len() as u32) == OK {
                    nvml.driver = Some(c_str(&buf)).filter(|s| !s.is_empty());
                }
            }

            let mut n = 0u32;
            if count(&mut n) != OK {
                n = 0;
            }
            for i in 0..n.min(64) {
                let mut h: Dev = std::ptr::null_mut();
                if by_index(i, &mut h) != OK || h.is_null() {
                    continue;
                }
                let mut p: PciInfo = std::mem::zeroed();
                if pci(h, &mut p) != OK {
                    continue;
                }
                let function = bus_id_function(&c_str(&p.bus_id)).unwrap_or(0);
                let mut d = Device { handle: h, address: (p.bus, p.device, function), core_max: None, mem_max: None, pcie_max: None };
                d.core_max = nvml.arg_u32(nvml.api.max_clock, h, CLOCK_GRAPHICS).filter(|&v| v > 0);
                d.mem_max = nvml.arg_u32(nvml.api.max_clock, h, CLOCK_MEM).filter(|&v| v > 0);
                d.pcie_max = link(nvml.get_u32(nvml.api.pcie_max_gen, h), nvml.get_u32(nvml.api.pcie_max_width, h));
                nvml.devices.push(d);
            }
            Some(nvml)
        }
    }

    /// The NVML device at this PCI bus/device/function.
    pub fn find(&self, address: (u32, u32, u32)) -> Option<usize> {
        self.devices.iter().position(|d| d.address == address)
    }

    fn get_u32(&self, f: Option<FnU32>, h: Dev) -> Option<u32> {
        let mut v = 0u32;
        (unsafe { f?(h, &mut v) } == OK).then_some(v)
    }

    fn arg_u32(&self, f: Option<FnArgU32>, h: Dev, arg: u32) -> Option<u32> {
        let mut v = 0u32;
        (unsafe { f?(h, arg, &mut v) } == OK).then_some(v)
    }

    fn util(&self, f: Option<FnUtil>, h: Dev) -> Option<f32> {
        let (mut v, mut period) = (0u32, 0u32);
        (unsafe { f?(h, &mut v, &mut period) } == OK).then_some((v as f32).clamp(0.0, 100.0))
    }

    /// Fresh readings of device `i` into `s` (a reading NVML can't give is set to None). `full` = everything
    /// the GPU tab shows; otherwise only the cheap readings a summary card needs (temperature, power), and
    /// the rest keep their last values. The fan speed alone can take ~0.2 ms. False if every reading failed
    /// (the device is gone, or NVML's session died with a driver restart).
    pub fn read(&self, i: usize, s: &mut Sensors, full: bool) -> bool {
        let Some(d) = self.devices.get(i) else {
            return false;
        };
        let h = d.handle;
        let a = &self.api;
        s.temp_c = self.arg_u32(a.temperature, h, TEMPERATURE_GPU).map(|v| v as f32);
        s.power_w = self.get_u32(a.power, h).map(|mw| mw as f32 / 1000.0);
        s.power_limit_w = self.get_u32(a.power_limit, h).filter(|&mw| mw > 0).map(|mw| mw as f32 / 1000.0);
        s.power_pct = None;
        s.fan_rpm = None;
        s.core_max_mhz = d.core_max;
        s.mem_max_mhz = d.mem_max;
        s.pcie_max = d.pcie_max;
        let ok = s.temp_c.is_some() || s.power_w.is_some() || s.power_limit_w.is_some();
        // Not short-circuited: a full read refreshes everything.
        ok | (full && self.read_extra(i, s))
    }

    /// The readings only the GPU tab shows (fan, clocks, P-state, why clocks are held back, the PCIe link,
    /// the video engines); the card's own readings stay as they are. False if every one failed.
    pub fn read_extra(&self, i: usize, s: &mut Sensors) -> bool {
        let Some(d) = self.devices.get(i) else {
            return false;
        };
        let h = d.handle;
        let a = &self.api;
        s.fan_pct = self.get_u32(a.fan, h).map(|v| (v as f32).clamp(0.0, 100.0));
        s.core_mhz = self.arg_u32(a.clock, h, CLOCK_GRAPHICS);
        s.mem_mhz = self.arg_u32(a.clock, h, CLOCK_MEM);
        // nvmlPstates_t: 0..=15, 32 = unknown.
        s.pstate = self.get_u32(a.pstate, h).filter(|&p| p <= 15).map(|p| p as u8);
        let bits = a.reasons.and_then(|f| {
            let mut bits = 0u64;
            (unsafe { f(h, &mut bits) } == OK).then_some(bits)
        });
        s.throttle = bits.map(reasons).unwrap_or_default();
        s.pcie = link(self.get_u32(a.pcie_gen, h), self.get_u32(a.pcie_width, h));
        s.encoder_pct = self.util(a.encoder, h);
        s.decoder_pct = self.util(a.decoder, h);
        s.fan_pct.is_some() || s.core_mhz.is_some() || s.mem_mhz.is_some() || bits.is_some() || s.pcie.is_some() || s.encoder_pct.is_some()
    }
}

impl Drop for Nvml {
    fn drop(&mut self) {
        unsafe {
            (self.api.shutdown)();
            FreeLibrary(self.api.lib);
        }
    }
}

fn c_str(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).trim().to_string()
}

fn link(generation: Option<u32>, width: Option<u32>) -> Option<(u8, u8)> {
    match (generation, width) {
        (Some(g), Some(w)) if (1..=32).contains(&g) && (1..=64).contains(&w) => Some((g as u8, w as u8)),
        _ => None,
    }
}

/// The PCI function from an NVML bus id ("00000000:01:00.0" -> 0).
pub fn bus_id_function(bus_id: &str) -> Option<u32> {
    let (_, f) = bus_id.rsplit_once('.')?;
    u32::from_str_radix(f.trim(), 16).ok()
}

/// Why clocks are held back, in plain words, from NVML's clock event (throttle) reason bits.
pub fn reasons(bits: u64) -> Vec<String> {
    const NAMES: [(u64, &str); 9] = [
        (0x001, "Idle"),
        (0x002, "Application clock setting"),
        (0x004, "Power limit"),
        (0x008, "Hardware slowdown"),
        (0x010, "Sync boost"),
        (0x020, "Temperature"),
        (0x040, "Temperature (hardware)"),
        (0x080, "Power brake"),
        (0x100, "Display clock setting"),
    ];
    NAMES.iter().filter(|(b, _)| bits & b != 0).map(|(_, n)| n.to_string()).collect()
}
