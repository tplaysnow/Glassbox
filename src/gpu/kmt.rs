//! Windows' kernel graphics interface (D3DKMT, the calls Task Manager and System Informer use): which GPUs
//! exist and their fixed facts, how long each engine has been busy, memory in use, and the sensor data
//! newer drivers report. Everything here is a plain kernel call, no COM and no performance counters.

use std::ffi::c_void;
use std::mem::{size_of, zeroed};

use windows_sys::Wdk::Graphics::Direct3D::*;
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_DevNode_PropertyW, CM_LOCATE_DEVNODE_NORMAL, CM_Locate_DevNodeW, CR_SUCCESS,
};
use windows_sys::Win32::Devices::Properties::{DEVPROP_TYPE_FILETIME, DEVPROP_TYPE_STRING, DEVPROPTYPE};
use windows_sys::Win32::Foundation::{DEVPROPKEY, LUID};
use windows_sys::core::GUID;

use super::model::GpuKind;

// D3DKMT_ADAPTERTYPE bits (d3dkmthk.h).
const AT_RENDER: u32 = 1 << 0;
const AT_SOFTWARE: u32 = 1 << 2;
const AT_HYBRID_DISCRETE: u32 = 1 << 4;
const AT_HYBRID_INTEGRATED: u32 = 1 << 5;
const AT_INDIRECT_DISPLAY: u32 = 1 << 6;
const AT_COMPUTE_ONLY: u32 = 1 << 11;

// D3DKMT_QUERYSTATISTICS_SEGMENT_INFORMATION::SegmentProperties bits.
const SEG_SYSTEM_MEMORY: u64 = 1 << 0;
const SEG_FIRMWARE_RESERVED: u64 = 1 << 1;

/// Device properties of the adapter's driver ({a8b865dd-2e3d-4094-ad97-e593a70c75d6}).
const DRIVER_PROPS: GUID = GUID::from_u128(0xa8b865dd_2e3d_4094_ad97_e593a70c75d6);
const DEVPKEY_DRIVER_DATE: DEVPROPKEY = DEVPROPKEY { fmtid: DRIVER_PROPS, pid: 2 };
const DEVPKEY_DRIVER_VERSION: DEVPROPKEY = DEVPROPKEY { fmtid: DRIVER_PROPS, pid: 3 };
const DEVPKEY_DRIVER_DESC: DEVPROPKEY = DEVPROPKEY { fmtid: DRIVER_PROPS, pid: 4 };

/// One engine node of an adapter.
#[derive(Clone, Debug)]
pub struct Node {
    /// Node index: the `eng_N` of performance-counter instance names.
    pub index: u32,
    /// Display name ("3D", "Video Decode", "Compute_0"…); empty for nameless nodes, which aren't shown.
    pub name: String,
}

/// One memory segment of an adapter.
#[derive(Clone, Copy, Debug)]
pub struct Segment {
    pub id: u32,
    /// An aperture segment maps system memory: it counts as shared GPU memory.
    pub aperture: bool,
}

/// The fixed facts of one real GPU, read once when it is first seen.
#[derive(Clone, Debug)]
pub struct Adapter {
    pub key: u64,
    pub name: String,
    pub vendor_id: u32,
    pub kind: GpuKind,
    /// Memory sizes (GETSEGMENTSIZE): None when the driver doesn't say.
    pub dedicated_total: Option<u64>,
    pub shared_total: Option<u64>,
    /// PCI bus, device, function.
    pub address: Option<(u32, u32, u32)>,
    pub wddm: Option<String>,
    pub driver_version: Option<String>,
    pub driver_date: Option<String>,
    pub nodes: Vec<Node>,
    pub segments: Vec<Segment>,
    /// The driver supports Windows' adapter performance data (temperature, fan, power, memory clock).
    pub perf_data: bool,
}

pub fn key_of(l: LUID) -> u64 {
    ((l.HighPart as u32 as u64) << 32) | l.LowPart as u64
}

fn luid_of(key: u64) -> LUID {
    LUID { LowPart: key as u32, HighPart: (key >> 32) as u32 as i32 }
}

/// Lists the real GPUs. Adapters already in `known` (by key) are reused as they are, so fixed facts are read
/// only for new ones. Software renderers, display-only and indirect-display (virtual monitor) adapters and
/// adapters without engines are left out. Err when Windows can't list adapters at all.
pub fn enumerate(known: &[Adapter]) -> Result<Vec<Adapter>, String> {
    let infos = unsafe { enum_adapters() }.ok_or_else(|| "Windows didn't report any GPUs.".to_string())?;
    let mut out = Vec::new();
    for info in &infos {
        let key = key_of(info.AdapterLuid);
        if let Some(a) = known.iter().find(|a| a.key == key) {
            out.push(a.clone());
        } else if let Some(a) = unsafe { read_adapter(info.hAdapter, key) } {
            out.push(a);
        }
    }
    for info in &infos {
        unsafe {
            D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER { hAdapter: info.hAdapter });
        }
    }
    Ok(out)
}

/// The keys (LUIDs) of every adapter, real or not: a cheap check whether the list changed.
pub fn adapter_keys() -> Option<Vec<u64>> {
    let infos = unsafe { enum_adapters() }?;
    let keys = infos.iter().map(|i| key_of(i.AdapterLuid)).collect();
    for info in &infos {
        unsafe {
            D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER { hAdapter: info.hAdapter });
        }
    }
    Some(keys)
}

/// D3DKMTEnumAdapters2 (count, then fill; retried if adapters appear in between). The caller closes the
/// returned handles.
unsafe fn enum_adapters() -> Option<Vec<D3DKMT_ADAPTERINFO>> {
    for _ in 0..4 {
        let mut e = D3DKMT_ENUMADAPTERS2 { NumAdapters: 0, pAdapters: std::ptr::null_mut() };
        if unsafe { D3DKMTEnumAdapters2(&mut e) } != 0 {
            return None;
        }
        let mut buf: Vec<D3DKMT_ADAPTERINFO> = vec![unsafe { zeroed() }; e.NumAdapters as usize + 1];
        e.NumAdapters = buf.len() as u32;
        e.pAdapters = buf.as_mut_ptr();
        let st = unsafe { D3DKMTEnumAdapters2(&mut e) };
        if st == 0 {
            buf.truncate(e.NumAdapters as usize);
            return Some(buf);
        }
        // STATUS_BUFFER_TOO_SMALL: an adapter appeared between the two calls.
        if st as u32 != 0xC000_0023 {
            return None;
        }
    }
    None
}

unsafe fn query<T>(h: u32, ty: KMTQUERYADAPTERINFOTYPE, v: &mut T) -> bool {
    let mut q = D3DKMT_QUERYADAPTERINFO {
        hAdapter: h,
        Type: ty,
        pPrivateDriverData: v as *mut T as *mut c_void,
        PrivateDriverDataSize: size_of::<T>() as u32,
    };
    unsafe { D3DKMTQueryAdapterInfo(&mut q) == 0 }
}

/// D3DKMTQueryStatistics of one kind; `set` fills the query part of the request.
fn stats(key: u64, ty: D3DKMT_QUERYSTATISTICS_TYPE, set: impl FnOnce(&mut D3DKMT_QUERYSTATISTICS)) -> Option<D3DKMT_QUERYSTATISTICS_RESULT> {
    let mut q: D3DKMT_QUERYSTATISTICS = unsafe { zeroed() };
    q.Type = ty;
    q.AdapterLuid = luid_of(key);
    set(&mut q);
    // The kernel writes QueryResult: a mutable pointer, though the binding takes *const.
    (unsafe { D3DKMTQueryStatistics(&raw mut q) } == 0).then_some(q.QueryResult)
}

fn wide_str(w: &[u16]) -> String {
    let end = w.iter().position(|&c| c == 0).unwrap_or(w.len());
    String::from_utf16_lossy(&w[..end]).trim().to_string()
}

unsafe fn read_adapter(h: u32, key: u64) -> Option<Adapter> {
    let mut ty: D3DKMT_ADAPTERTYPE = unsafe { zeroed() };
    let flags = unsafe { query(h, KMTQAITYPE_ADAPTERTYPE, &mut ty) }.then(|| unsafe { ty.Anonymous.Value });
    let mut ids: D3DKMT_QUERY_DEVICE_IDS = unsafe { zeroed() };
    let vendor_id = if unsafe { query(h, KMTQAITYPE_PHYSICALADAPTERDEVICEIDS, &mut ids) } { ids.DeviceIds.VendorID } else { 0 };
    let ai = unsafe { stats(key, D3DKMT_QUERYSTATISTICS_ADAPTER, |_| {})?.AdapterInformation };
    if !is_real_gpu(flags, vendor_id, ai.NodeCount) {
        return None;
    }

    let mut seg: D3DKMT_SEGMENTSIZEINFO = unsafe { zeroed() };
    let (dedicated_total, shared_total) = if unsafe { query(h, KMTQAITYPE_GETSEGMENTSIZE, &mut seg) } {
        (Some(seg.DedicatedVideoMemorySize), Some(seg.SharedSystemMemorySize))
    } else {
        (None, None)
    };
    let mut addr: D3DKMT_ADAPTERADDRESS = unsafe { zeroed() };
    let address = unsafe { query(h, KMTQAITYPE_ADAPTERADDRESS, &mut addr) }.then_some((addr.BusNumber, addr.DeviceNumber, addr.FunctionNumber));
    let mut wddm: D3DKMT_DRIVERVERSION = 0;
    let wddm = unsafe { query(h, KMTQAITYPE_DRIVERVERSION, &mut wddm) }.then(|| wddm_label(wddm)).flatten();
    let mut umd: D3DKMT_UMD_DRIVER_VERSION = unsafe { zeroed() };
    let umd = unsafe { query(h, KMTQAITYPE_UMD_DRIVER_VERSION, &mut umd) }.then_some(umd.DriverVersion).filter(|&v| v > 0);

    let mut nodes = Vec::with_capacity(ai.NodeCount as usize);
    for i in 0..ai.NodeCount {
        let mut m: D3DKMT_NODEMETADATA = unsafe { zeroed() };
        // Node ordinal in the low 16 bits, physical adapter 0 in the high 16 bits.
        m.NodeOrdinalAndAdapterIndex = i & 0xFFFF;
        let (engine_type, name) = if unsafe { query(h, KMTQAITYPE_NODEMETADATA, &mut m) } {
            // A packed struct: copy the fields out before borrowing them.
            let (ty, friendly) = (m.NodeData.EngineType, m.NodeData.FriendlyName);
            (ty, wide_str(&friendly))
        } else {
            (DXGK_ENGINE_TYPE_OTHER, String::new())
        };
        nodes.push(Node { index: i, name: engine_name(&name, engine_type) });
    }

    let mut segments = Vec::with_capacity(ai.NbSegments as usize);
    let mut carved = false;
    for id in 0..ai.NbSegments {
        let Some(r) = stats(key, D3DKMT_QUERYSTATISTICS_SEGMENT, |q| q.Anonymous.QuerySegment.SegmentId = id) else {
            continue;
        };
        let s = unsafe { r.SegmentInformation };
        let aperture = s.Aperture != 0;
        if !aperture && s.SegmentProperties._bitfield & (SEG_SYSTEM_MEMORY | SEG_FIRMWARE_RESERVED) != 0 && s.CommitLimit > 0 {
            carved = true;
        }
        segments.push(Segment { id, aperture });
    }

    let mut caps: D3DKMT_ADAPTER_PERFDATACAPS = unsafe { zeroed() };
    let perf_data = unsafe { query(h, KMTQAITYPE_ADAPTERPERFDATA_CAPS, &mut caps) };

    // Name and driver facts from the device node (Device Manager's values), with D3DKMT fallbacks.
    let dev = unsafe { device_instance(h) }.and_then(|id| dev_node(&id));
    let prop_str = |k: &DEVPROPKEY| dev.and_then(|d| dev_string(d, k)).filter(|s| !s.is_empty());
    let name = prop_str(&DEVPKEY_DRIVER_DESC).or_else(|| unsafe { registry_name(h) }).unwrap_or_else(|| "GPU".into());
    let driver_version = prop_str(&DEVPKEY_DRIVER_VERSION).or_else(|| umd.map(version_label));
    let driver_date = dev.and_then(dev_date);

    let kind = gpu_kind(flags, vendor_id, address, dedicated_total, carved);
    Some(Adapter {
        key,
        name,
        vendor_id,
        kind,
        dedicated_total,
        shared_total,
        address,
        wddm,
        driver_version,
        driver_date,
        nodes,
        segments,
        perf_data,
    })
}

/// A render-capable hardware adapter with engines: not the Basic Render Driver, not a display-only adapter,
/// not an indirect display (virtual monitor) and not a compute-only accelerator (NPU).
pub fn is_real_gpu(flags: Option<u32>, vendor_id: u32, nodes: u32) -> bool {
    if nodes == 0 {
        return false;
    }
    match flags {
        Some(f) => f & AT_RENDER != 0 && f & (AT_SOFTWARE | AT_INDIRECT_DISPLAY | AT_COMPUTE_ONLY) == 0,
        // Drivers older than WDDM 1.2 don't say: only Microsoft's own adapters are software ones.
        None => vendor_id != 0x1414,
    }
}

/// Discrete or integrated. Hybrid-graphics laptops say so outright; otherwise a GPU whose "dedicated" memory
/// is carved out of system RAM by the firmware (or is tiny) is part of the CPU.
pub fn gpu_kind(flags: Option<u32>, vendor_id: u32, address: Option<(u32, u32, u32)>, dedicated: Option<u64>, carved_from_ram: bool) -> GpuKind {
    let f = flags.unwrap_or(0);
    if f & AT_HYBRID_DISCRETE != 0 {
        return GpuKind::Discrete;
    }
    if f & AT_HYBRID_INTEGRATED != 0 {
        return GpuKind::Integrated;
    }
    // Qualcomm GPUs are always part of the SoC; Intel's integrated GPU always sits at PCI 0:2.0.
    if matches!(vendor_id, 0x5143 | 0x4D4F_4351) || (vendor_id == 0x8086 && matches!(address, Some((0, 2, _)))) {
        return GpuKind::Integrated;
    }
    if carved_from_ram {
        return GpuKind::Integrated;
    }
    // A small "dedicated" amount is the stolen memory of an integrated GPU.
    match dedicated {
        None => GpuKind::Unknown,
        Some(d) if d < 512 << 20 => GpuKind::Integrated,
        Some(_) => GpuKind::Discrete,
    }
}

/// "WDDM 3.2" from 3200 (KMT_DRIVERVERSION_WDDM_3_2).
pub fn wddm_label(v: i32) -> Option<String> {
    (v >= 1000).then(|| format!("WDDM {}.{}", v / 1000, (v % 1000) / 100))
}

/// "32.0.16.1692" from the four 16-bit parts of a driver version.
pub fn version_label(v: i64) -> String {
    let p = |s: u32| (v >> s) & 0xFFFF;
    format!("{}.{}.{}.{}", p(48), p(32), p(16), p(0))
}

/// Display name of a node: the driver's friendly name made readable ("VideoDecode" -> "Video Decode"), or the
/// engine type's name when the driver gives none. Nameless "other" nodes stay empty (hidden, as in Task Manager).
pub fn engine_name(friendly: &str, engine_type: i32) -> String {
    let f = friendly.trim();
    if f.is_empty() {
        return match engine_type {
            DXGK_ENGINE_TYPE_3D => "3D",
            DXGK_ENGINE_TYPE_VIDEO_DECODE => "Video Decode",
            DXGK_ENGINE_TYPE_VIDEO_ENCODE => "Video Encode",
            DXGK_ENGINE_TYPE_VIDEO_PROCESSING => "Video Processing",
            DXGK_ENGINE_TYPE_SCENE_ASSEMBLY => "Scene Assembly",
            DXGK_ENGINE_TYPE_COPY => "Copy",
            DXGK_ENGINE_TYPE_OVERLAY => "Overlay",
            DXGK_ENGINE_TYPE_CRYPTO => "Crypto",
            _ => "",
        }
        .to_string();
    }
    // Split CamelCase words: "VideoProcessing" -> "Video Processing", "LegacyOverlay" -> "Legacy Overlay".
    // Abbreviations and suffixes ("3D", "OFA_0", "Compute_1", "VR") stay as they are.
    let mut out = String::with_capacity(f.len() + 4);
    let mut prev: Option<char> = None;
    for c in f.chars() {
        if let Some(p) = prev {
            if c.is_ascii_uppercase() && p.is_ascii_lowercase() {
                out.push(' ');
            }
        }
        out.push(c);
        prev = Some(c);
    }
    out
}

/// Where an engine name goes in the stable order: 3D, Copy, Video Decode, Video Encode, Video Processing,
/// Compute…, Cuda, then the rest by name.
pub fn engine_rank(name: &str) -> u8 {
    match name {
        "3D" => 0,
        "Copy" => 1,
        "Video Decode" => 2,
        "Video Encode" => 3,
        "Video Processing" => 4,
        n if n.starts_with("Compute") => 5,
        "Cuda" => 6,
        _ => 7,
    }
}

// ------------------------------------------------------------------ live readings

/// Total busy time of one node so far (100 ns units), and its clock now and at most (Hz, 0 = unknown).
pub fn node_time(key: u64, node: u32) -> Option<(i64, u64, u64)> {
    let r = stats(key, D3DKMT_QUERYSTATISTICS_NODE, |q| q.Anonymous.QueryNode.NodeId = node)?;
    let n = unsafe { r.NodeInformation };
    Some((n.GlobalInformation.RunningTime, n.NodePerfData.Frequency, n.NodePerfData.MaxFrequency))
}

/// Memory in use (bytes resident) in one segment.
pub fn segment_used(key: u64, seg: u32) -> Option<u64> {
    let r = stats(key, D3DKMT_QUERYSTATISTICS_SEGMENT, |q| q.Anonymous.QuerySegment.SegmentId = seg)?;
    Some(unsafe { r.SegmentInformation.BytesResident })
}

/// Windows' adapter performance data (WDDM 2.7+): temperature (tenths of °C), fan (RPM), power (tenths of a
/// percent of the maximum) and memory clock (Hz), 0 where the driver doesn't report a value.
pub fn adapter_perf(key: u64) -> Option<D3DKMT_ADAPTER_PERFDATA> {
    let r = stats(key, D3DKMT_QUERYSTATISTICS_PHYSICAL_ADAPTER, |q| q.Anonymous.QueryPhysAdapter.PhysicalAdapterIndex = 0)?;
    Some(unsafe { r.PhysAdapterInformation.AdapterPerfData })
}

/// Delta of a node's busy time over the wall-clock time between two samples, in percent. None when the counter
/// went backwards (driver restart, GPU reset) or no time passed.
pub fn busy_pct(prev: i64, now: i64, wall_100ns: i64) -> Option<f32> {
    if wall_100ns <= 0 || now < prev {
        return None;
    }
    Some(((now - prev) as f64 * 100.0 / wall_100ns as f64).clamp(0.0, 100.0) as f32)
}

// ------------------------------------------------------------------ device node (driver date, name)

/// The adapter's device instance id ("PCI\VEN_10DE&DEV_2204&...\4&209E2803&0&0008").
unsafe fn device_instance(h: u32) -> Option<Vec<u16>> {
    let mut buf = vec![0u16; 512];
    let mut cch = buf.len() as u32;
    let mut q: D3DKMT_QUERY_PHYSICAL_ADAPTER_PNP_KEY = unsafe { zeroed() };
    q.PhysicalAdapterIndex = 0;
    q.PnPKeyType = D3DKMT_PNP_KEY_HARDWARE;
    q.pDest = buf.as_mut_ptr();
    q.pCchDest = &mut cch;
    if !unsafe { query(h, KMTQAITYPE_PHYSICALADAPTERPNPKEY, &mut q) } {
        return None;
    }
    let path = wide_str(&buf[..(cch as usize).min(buf.len())]);
    let id = instance_from_key(&path)?;
    let mut w: Vec<u16> = id.encode_utf16().collect();
    w.push(0);
    Some(w)
}

/// The instance id from a hardware key path
/// ("\REGISTRY\MACHINE\SYSTEM\ControlSet001\Enum\PCI\VEN_…\…\Device Parameters").
pub fn instance_from_key(path: &str) -> Option<&str> {
    let lower = path.to_ascii_lowercase();
    let mut id = match lower.find("\\enum\\") {
        Some(i) => &path[i + 6..],
        None => path,
    };
    let tail = "\\device parameters";
    if id.len() >= tail.len() && id[id.len() - tail.len()..].eq_ignore_ascii_case(tail) {
        id = &id[..id.len() - tail.len()];
    }
    let id = id.trim_matches('\\');
    (!id.is_empty()).then_some(id)
}

fn dev_node(id: &[u16]) -> Option<u32> {
    let mut dn = 0u32;
    (unsafe { CM_Locate_DevNodeW(&mut dn, id.as_ptr(), CM_LOCATE_DEVNODE_NORMAL) } == CR_SUCCESS).then_some(dn)
}

fn dev_prop(dn: u32, key: &DEVPROPKEY, want: DEVPROPTYPE, buf: &mut [u8]) -> Option<usize> {
    let mut ty: DEVPROPTYPE = 0;
    let mut size = buf.len() as u32;
    let r = unsafe { CM_Get_DevNode_PropertyW(dn, key, &mut ty, buf.as_mut_ptr(), &mut size, 0) };
    (r == CR_SUCCESS && ty == want).then_some((size as usize).min(buf.len()))
}

fn dev_string(dn: u32, key: &DEVPROPKEY) -> Option<String> {
    let mut buf = [0u8; 1024];
    let n = dev_prop(dn, key, DEVPROP_TYPE_STRING, &mut buf)?;
    let w: Vec<u16> = buf[..n].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    Some(wide_str(&w))
}

fn dev_date(dn: u32) -> Option<String> {
    let mut buf = [0u8; 8];
    let n = dev_prop(dn, &DEVPKEY_DRIVER_DATE, DEVPROP_TYPE_FILETIME, &mut buf)?;
    (n == 8).then(|| filetime_date(u64::from_le_bytes(buf))).flatten()
}

/// "2026-09-04" from a FILETIME (100 ns since 1601, UTC; driver dates are midnight UTC).
pub fn filetime_date(ft: u64) -> Option<String> {
    let secs = (ft / 10_000_000) as i64 - 11_644_473_600;
    if ft == 0 || secs < 0 {
        return None;
    }
    // Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    Some(format!("{y:04}-{m:02}-{d:02}"))
}

/// The adapter string the driver wrote to the registry (fallback name).
unsafe fn registry_name(h: u32) -> Option<String> {
    let mut r: D3DKMT_ADAPTERREGISTRYINFO = unsafe { zeroed() };
    if !unsafe { query(h, KMTQAITYPE_ADAPTERREGISTRYINFO, &mut r) } {
        return None;
    }
    Some(wide_str(&r.AdapterString)).filter(|s| !s.is_empty())
}
