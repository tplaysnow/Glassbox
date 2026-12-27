//! Physical disks: model, bus, SSD/HDD, partition map, temperature and health (best effort without admin).
//!
//! Disks are found through the disk device interface (SetupDi + IOCTL_STORAGE_GET_DEVICE_NUMBER), so gaps in
//! PhysicalDriveN numbering are handled; probing PhysicalDrive0..63 is the fallback. Every query uses a
//! handle opened with no data access, which unelevated users may do. Health comes from the NVMe
//! SMART/Health log or ATA SMART data (IOCTL_STORAGE_PREDICT_FAILURE, or SMART_RCV_DRIVE_DATA when
//! elevated). A spun-down hard disk is never woken for temperature or SMART: its last reading is reused.

use std::collections::HashMap;
use std::mem::{offset_of, size_of};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, mpsc};
use std::time::{Duration, Instant};

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
};
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_INSUFFICIENT_BUFFER, ERROR_MORE_DATA, GENERIC_READ, GENERIC_WRITE, HANDLE,
};
use windows_sys::Win32::Storage::FileSystem::{
    BusTypeAta, BusTypeAtapi, BusTypeFibre, BusTypeFileBackedVirtual, BusTypeMmc, BusTypeNvme, BusTypeRAID, BusTypeSas,
    BusTypeSata, BusTypeScsi, BusTypeSd, BusTypeSpaces, BusTypeUsb, BusTypeVirtual, BusTypeiScsi,
};
use windows_sys::Win32::System::Ioctl::{
    DEVICE_SEEK_PENALTY_DESCRIPTOR, DEVICE_TRIM_DESCRIPTOR, DISK_GEOMETRY_EX, DRIVE_LAYOUT_INFORMATION_EX,
    DRIVE_LAYOUT_INFORMATION_GPT, GUID_DEVINTERFACE_DISK, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX,
    IOCTL_DISK_GET_DRIVE_LAYOUT_EX, IOCTL_DISK_GET_PARTITION_INFO_EX, IOCTL_STORAGE_GET_DEVICE_NUMBER,
    IOCTL_STORAGE_PREDICT_FAILURE, IOCTL_STORAGE_QUERY_PROPERTY, NVMeDataTypeLogPage, PARTITION_INFORMATION_EX,
    PARTITION_INFORMATION_GPT, PARTITION_STYLE_GPT, PARTITION_STYLE_MBR, PARTITION_STYLE_RAW, PropertyStandardQuery,
    ProtocolTypeNvme, SMART_RCV_DRIVE_DATA, STORAGE_DEVICE_DESCRIPTOR, STORAGE_DEVICE_NUMBER, STORAGE_PROPERTY_ID,
    STORAGE_PROPERTY_QUERY, STORAGE_PROTOCOL_DATA_DESCRIPTOR, STORAGE_PROTOCOL_SPECIFIC_DATA,
    STORAGE_TEMPERATURE_DATA_DESCRIPTOR, STORAGE_TEMPERATURE_INFO, StorageDeviceProperty,
    StorageDeviceProtocolSpecificProperty, StorageDeviceSeekPenaltyProperty, StorageDeviceTemperatureProperty,
    StorageDeviceTrimProperty,
};

use super::model::{Bus, Disk, DriveKind, Health, HealthStatus, Media, PartKind, PartStyle, Partition, Volume};
use super::volumes::{ErrorModeGuard, Extent, Handle, extents_of, from_wide, ioctl, open_device};

#[link(name = "kernel32")]
unsafe extern "system" {
    /// Reports whether a disk is spun up, without waking it.
    fn GetDevicePowerState(hdevice: HANDLE, pfon: *mut i32) -> i32;
}

const FILE_DEVICE_DISK: u32 = 7;
const MIB: u64 = 1 << 20;
/// Free gaps smaller than this are alignment slack, not "unallocated space".
const MIN_GAP: u64 = 16 * MIB;
const NVME_LOG_PAGE_HEALTH_INFO: u32 = 2;
const NVME_HEALTH_LOG_LEN: usize = 512;
/// SMART / NVMe health is re-read this often; temperature on every call.
const HEALTH_TTL: Duration = Duration::from_secs(60);
/// How long `list()` waits for the telemetry thread.
const TELEMETRY_BUDGET: Duration = Duration::from_millis(200);

// ------------------------------------------------------------------ small readers

/// Plain-old-data read (integers, GUIDs) at a byte offset; None if out of range.
fn rd<T: Copy>(b: &[u8], at: usize) -> Option<T> {
    (at.checked_add(size_of::<T>())? <= b.len())
        .then(|| unsafe { std::ptr::read_unaligned(b.as_ptr().add(at) as *const T) })
}

fn u128_le(b: &[u8], at: usize) -> Option<u128> {
    rd::<[u8; 16]>(b, at).map(u128::from_le_bytes)
}

fn sat64(v: u128) -> u64 {
    u64::try_from(v).unwrap_or(u64::MAX)
}

/// NUL-terminated ASCII at `off` (0 = absent), trimmed.
fn cstr(b: &[u8], off: u32) -> String {
    let off = off as usize;
    if off == 0 || off >= b.len() {
        return String::new();
    }
    let end = b[off..].iter().position(|&c| c == 0).map_or(b.len(), |p| off + p);
    String::from_utf8_lossy(&b[off..end]).trim().to_owned()
}

fn guid_u128(g: &windows_sys::core::GUID) -> u128 {
    ((g.data1 as u128) << 96)
        | ((g.data2 as u128) << 80)
        | ((g.data3 as u128) << 64)
        | u64::from_be_bytes(g.data4) as u128
}

/// IOCTL into a zeroed buffer of `cap` bytes; returns the buffer cut to the bytes returned.
fn ioctl_buf(h: &Handle, code: u32, input: &[u8], cap: usize) -> Result<Vec<u8>, u32> {
    let mut buf = vec![0u8; cap];
    let got = ioctl(h, code, input.as_ptr().cast(), input.len(), buf.as_mut_ptr().cast(), cap)?;
    buf.truncate(got.min(cap));
    Ok(buf)
}

fn query_property(h: &Handle, id: STORAGE_PROPERTY_ID, cap: usize) -> Result<Vec<u8>, u32> {
    let q = STORAGE_PROPERTY_QUERY { PropertyId: id, QueryType: PropertyStandardQuery, AdditionalParameters: [0] };
    let input = unsafe {
        std::slice::from_raw_parts(
            &q as *const STORAGE_PROPERTY_QUERY as *const u8,
            size_of::<STORAGE_PROPERTY_QUERY>(),
        )
    };
    ioctl_buf(h, IOCTL_STORAGE_QUERY_PROPERTY, input, cap)
}

// ------------------------------------------------------------------ enumeration

fn device_number(h: &Handle) -> Option<u32> {
    let b = ioctl_buf(h, IOCTL_STORAGE_GET_DEVICE_NUMBER, &[], size_of::<STORAGE_DEVICE_NUMBER>()).ok()?;
    let kind: u32 = rd(&b, offset_of!(STORAGE_DEVICE_NUMBER, DeviceType))?;
    let n: u32 = rd(&b, offset_of!(STORAGE_DEVICE_NUMBER, DeviceNumber))?;
    (kind == FILE_DEVICE_DISK).then_some(n)
}

/// PhysicalDrive numbers present right now, sorted.
fn enumerate() -> Vec<u32> {
    let mut nums: Vec<u32> = Vec::new();
    unsafe {
        let set =
            SetupDiGetClassDevsW(&GUID_DEVINTERFACE_DISK, null(), null_mut(), DIGCF_PRESENT | DIGCF_DEVICEINTERFACE);
        if set != -1 && set != 0 {
            for index in 0..512u32 {
                let mut d: SP_DEVICE_INTERFACE_DATA = std::mem::zeroed();
                d.cbSize = size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
                if SetupDiEnumDeviceInterfaces(set, null(), &GUID_DEVINTERFACE_DISK, index, &mut d) == 0 {
                    break; // ERROR_NO_MORE_ITEMS
                }
                let mut need = 0u32;
                SetupDiGetDeviceInterfaceDetailW(set, &d, null_mut(), 0, &mut need, null_mut());
                let path_at = offset_of!(SP_DEVICE_INTERFACE_DETAIL_DATA_W, DevicePath);
                if (need as usize) <= path_at || need > 65_536 {
                    continue;
                }
                let mut buf = vec![0u64; (need as usize).div_ceil(8) + 1];
                let det = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
                // cbSize is the size of the fixed part (8 on x64), not of the buffer.
                (*det).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
                if SetupDiGetDeviceInterfaceDetailW(set, &d, det, need, null_mut(), null_mut()) == 0 {
                    continue;
                }
                let chars = (need as usize - path_at) / 2;
                let p = (buf.as_ptr() as *const u8).add(path_at) as *const u16;
                let path = from_wide(std::slice::from_raw_parts(p, chars));
                if let Ok(h) = open_device(&path, 0) {
                    if let Some(n) = device_number(&h) {
                        if !nums.contains(&n) {
                            nums.push(n);
                        }
                    }
                }
            }
            SetupDiDestroyDeviceInfoList(set);
        }
    }
    if nums.is_empty() {
        for n in 0..64u32 {
            if open_device(&format!("\\\\.\\PhysicalDrive{n}"), 0).is_ok() {
                nums.push(n);
            }
        }
    }
    nums.sort_unstable();
    nums
}

// ------------------------------------------------------------------ identity

struct Identity {
    model: String,
    serial: String,
    firmware: String,
    bus: Bus,
    removable: bool,
}

fn bus_of(t: i32) -> Bus {
    match t {
        x if x == BusTypeNvme => Bus::Nvme,
        x if x == BusTypeSata || x == BusTypeAta || x == BusTypeAtapi => Bus::Sata,
        x if x == BusTypeUsb => Bus::Usb,
        x if x == BusTypeSas => Bus::Sas,
        x if x == BusTypeScsi || x == BusTypeiScsi || x == BusTypeFibre => Bus::Scsi,
        x if x == BusTypeRAID => Bus::Raid,
        x if x == BusTypeSd || x == BusTypeMmc => Bus::SdCard,
        x if x == BusTypeVirtual || x == BusTypeFileBackedVirtual || x == BusTypeSpaces => Bus::Virtual,
        _ => Bus::Unknown,
    }
}

fn identity(h: &Handle) -> Option<Identity> {
    let mut b = query_property(h, StorageDeviceProperty, 1024).ok()?;
    let size: u32 = rd(&b, offset_of!(STORAGE_DEVICE_DESCRIPTOR, Size))?;
    if size as usize > b.len() && size <= 65_536 {
        b = query_property(h, StorageDeviceProperty, size as usize).ok()?;
    }
    let off = |field: usize| rd::<u32>(&b, field).unwrap_or(0);
    let vendor = cstr(&b, off(offset_of!(STORAGE_DEVICE_DESCRIPTOR, VendorIdOffset)));
    let product = cstr(&b, off(offset_of!(STORAGE_DEVICE_DESCRIPTOR, ProductIdOffset)));
    let firmware = cstr(&b, off(offset_of!(STORAGE_DEVICE_DESCRIPTOR, ProductRevisionOffset)));
    let mut serial = cstr(&b, off(offset_of!(STORAGE_DEVICE_DESCRIPTOR, SerialNumberOffset)));
    // NVMe EUI-64 style serials come back as "0025_38B5_…_1234." — the trailing dot is Windows formatting.
    if serial.contains('_') {
        serial = serial.trim_end_matches('.').to_owned();
    }
    let bus = bus_of(rd::<i32>(&b, offset_of!(STORAGE_DEVICE_DESCRIPTOR, BusType)).unwrap_or(0));
    let removable = rd::<u8>(&b, offset_of!(STORAGE_DEVICE_DESCRIPTOR, RemovableMedia)).unwrap_or(0) != 0;
    // The product id is the model. USB/SAS devices split "SanDisk" / "Ultra": put the vendor back.
    let generic = ["", "ATA", "NVME", "SCSI", "USB", "GENERIC", "(STANDARD DISK DRIVES)"];
    let model = if !generic.contains(&vendor.to_ascii_uppercase().as_str())
        && !product.to_ascii_lowercase().starts_with(&vendor.to_ascii_lowercase())
    {
        format!("{vendor} {product}").trim().to_owned()
    } else if product.is_empty() {
        vendor
    } else {
        product
    };
    Some(Identity { model, serial, firmware, bus, removable })
}

fn seek_penalty(h: &Handle) -> Option<bool> {
    let b = query_property(h, StorageDeviceSeekPenaltyProperty, 32).ok()?;
    rd::<u8>(&b, offset_of!(DEVICE_SEEK_PENALTY_DESCRIPTOR, IncursSeekPenalty)).map(|v| v != 0)
}

fn trim(h: &Handle) -> Option<bool> {
    let b = query_property(h, StorageDeviceTrimProperty, 32).ok()?;
    rd::<u8>(&b, offset_of!(DEVICE_TRIM_DESCRIPTOR, TrimEnabled)).map(|v| v != 0)
}

fn plausible_temp(c: i16) -> Option<f32> {
    (1..=150).contains(&c).then_some(c as f32)
}

/// (current °C, warning threshold °C).
fn temperature(h: &Handle) -> Option<(f32, Option<f32>)> {
    let info = size_of::<STORAGE_TEMPERATURE_INFO>();
    let base = offset_of!(STORAGE_TEMPERATURE_DATA_DESCRIPTOR, TemperatureInfo);
    let b = query_property(h, StorageDeviceTemperatureProperty, base + 16 * info).ok()?;
    let count: u16 = rd(&b, offset_of!(STORAGE_TEMPERATURE_DATA_DESCRIPTOR, InfoCount))?;
    // Sensor index 0 is the device's composite temperature.
    let mut pick = None;
    for i in 0..(count as usize).min(16) {
        let at = base + i * info;
        let idx: u16 = rd(&b, at + offset_of!(STORAGE_TEMPERATURE_INFO, Index))?;
        if pick.is_none() || idx == 0 {
            pick = Some(at);
        }
        if idx == 0 {
            break;
        }
    }
    let at = pick?;
    let t = plausible_temp(rd(&b, at + offset_of!(STORAGE_TEMPERATURE_INFO, Temperature))?)?;
    let warn = rd::<i16>(&b, offset_of!(STORAGE_TEMPERATURE_DATA_DESCRIPTOR, WarningTemperature))
        .and_then(plausible_temp)
        .or_else(|| rd::<i16>(&b, at + offset_of!(STORAGE_TEMPERATURE_INFO, OverThreshold)).and_then(plausible_temp));
    Some((t, warn))
}

fn disk_size(h: &Handle) -> Option<u64> {
    let b = ioctl_buf(h, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &[], 256).ok()?;
    rd::<i64>(&b, offset_of!(DISK_GEOMETRY_EX, DiskSize)).filter(|&s| s > 0).map(|s| s as u64)
}

/// Spun down? (Never wakes the disk.) None if the driver doesn't say.
fn is_asleep(h: &Handle) -> Option<bool> {
    let mut on = 1i32;
    (unsafe { GetDevicePowerState(h.0, &mut on) } != 0).then_some(on == 0)
}

// ------------------------------------------------------------------ partitions

struct RawPart {
    number: u32,
    offset: u64,
    length: u64,
    kind: PartKind,
    /// GPT partition name.
    name: String,
}

struct Layout {
    style: PartStyle,
    parts: Vec<RawPart>,
    /// Usable byte range for partitions.
    usable: (u64, u64),
    /// Partitions are complete (gaps can be computed).
    complete: bool,
}

fn style_of(s: i32) -> PartStyle {
    match s {
        PARTITION_STYLE_GPT => PartStyle::Gpt,
        PARTITION_STYLE_MBR => PartStyle::Mbr,
        PARTITION_STYLE_RAW => PartStyle::Raw,
        _ => PartStyle::Unknown,
    }
}

fn gpt_kind(t: u128) -> Option<PartKind> {
    Some(match t {
        0 => return None,
        0xc12a7328_f81f_11d2_ba4b_00a0c93ec93b => PartKind::Efi,
        0xe3c9e316_0b5c_4db8_817d_f92df00215ae => PartKind::Msr,
        0xebd0a0a2_b9e5_4433_87c0_68b6b72699c7 => PartKind::Data,
        0xde94bba4_06d1_4d40_a16a_bfd50179d6ac => PartKind::Recovery,
        0x5808c8aa_7e8f_42e0_85d2_e1e90434cfb3 => PartKind::Other("Dynamic disk metadata".into()),
        0xaf9b60a0_1431_4f62_bc68_3311714a69ad => PartKind::Other("Dynamic disk data".into()),
        0xe75caf8f_f680_4cee_afa3_b001e56efc2d => PartKind::Other("Storage Spaces".into()),
        0x558d43c5_a1ac_43c0_aac8_d1472b2923d1 => PartKind::Other("Storage Replica".into()),
        0x0fc63daf_8483_4772_8e79_3d69d8477de4 => PartKind::Other("Linux".into()),
        0x0657fd6d_a4ab_43c4_84e5_0933c84b4f4f => PartKind::Other("Linux swap".into()),
        0xe6d6d379_f507_44c2_a23c_238f2a3df928 => PartKind::Other("Linux LVM".into()),
        0x21686148_6449_6e6f_744e_656564454649 => PartKind::Other("BIOS boot".into()),
        0x7c3457ef_0000_11aa_aa11_00306543ecac => PartKind::Other("Apple APFS".into()),
        0x48465300_0000_11aa_aa11_00306543ecac => PartKind::Other("Apple HFS+".into()),
        _ => PartKind::Other("Other".into()),
    })
}

fn mbr_kind(t: u8) -> Option<PartKind> {
    Some(match t {
        // Unused slots and extended-partition containers (their logical drives are listed separately).
        0x00 | 0x05 | 0x0f | 0x85 => return None,
        0x01 | 0x04 | 0x06 | 0x07 | 0x0b | 0x0c | 0x0e => PartKind::Data,
        0x27 => PartKind::Recovery,
        0xef => PartKind::Efi,
        0x42 => PartKind::Other("Dynamic disk".into()),
        0x12 | 0x17 | 0x1b | 0x1c | 0x1e => PartKind::Other("Hidden".into()),
        0x82 => PartKind::Other("Linux swap".into()),
        0x83 => PartKind::Other("Linux".into()),
        0x8e => PartKind::Other("Linux LVM".into()),
        0xee => PartKind::Other("GPT protective".into()),
        t => PartKind::Other(format!("Type {t:02X}h")),
    })
}

/// One PARTITION_INFORMATION_EX at `at` (fields read individually: it contains BOOLEANs).
fn parse_entry(b: &[u8], at: usize) -> Option<(PartStyle, RawPart)> {
    if at + size_of::<PARTITION_INFORMATION_EX>() > b.len() {
        return None;
    }
    let style = style_of(rd(b, at + offset_of!(PARTITION_INFORMATION_EX, PartitionStyle))?);
    let offset: i64 = rd(b, at + offset_of!(PARTITION_INFORMATION_EX, StartingOffset))?;
    let length: i64 = rd(b, at + offset_of!(PARTITION_INFORMATION_EX, PartitionLength))?;
    let number: u32 = rd(b, at + offset_of!(PARTITION_INFORMATION_EX, PartitionNumber))?;
    if length <= 0 || offset < 0 {
        return None;
    }
    let u = at + offset_of!(PARTITION_INFORMATION_EX, Anonymous);
    let (kind, name) = match style {
        PartStyle::Gpt => {
            let t: windows_sys::core::GUID = rd(b, u + offset_of!(PARTITION_INFORMATION_GPT, PartitionType))?;
            let raw: [u16; 36] = rd(b, u + offset_of!(PARTITION_INFORMATION_GPT, Name))?;
            (gpt_kind(guid_u128(&t))?, from_wide(&raw).trim().to_owned())
        }
        PartStyle::Mbr => (mbr_kind(rd::<u8>(b, u)?)?, String::new()),
        _ => return None,
    };
    Some((style, RawPart { number, offset: offset as u64, length: length as u64, kind, name }))
}

/// IOCTL_DISK_GET_DRIVE_LAYOUT_EX (FILE_ANY_ACCESS, works unelevated).
fn layout(h: &Handle, size: u64) -> Result<Layout, u32> {
    let head = offset_of!(DRIVE_LAYOUT_INFORMATION_EX, PartitionEntry);
    let item = size_of::<PARTITION_INFORMATION_EX>();
    let mut n = 16usize;
    for _ in 0..5 {
        let b = match ioctl_buf(h, IOCTL_DISK_GET_DRIVE_LAYOUT_EX, &[], head + n * item) {
            Ok(b) => b,
            Err(ERROR_INSUFFICIENT_BUFFER | ERROR_MORE_DATA) => {
                n = (n * 4).min(4096);
                continue;
            }
            Err(e) => return Err(e),
        };
        let style = style_of(rd(&b, offset_of!(DRIVE_LAYOUT_INFORMATION_EX, PartitionStyle)).ok_or(0u32)?);
        let count: u32 = rd(&b, offset_of!(DRIVE_LAYOUT_INFORMATION_EX, PartitionCount)).ok_or(0u32)?;
        let mut usable = (0, size);
        if style == PartStyle::Gpt {
            let g = offset_of!(DRIVE_LAYOUT_INFORMATION_EX, Anonymous);
            let start: i64 = rd(&b, g + offset_of!(DRIVE_LAYOUT_INFORMATION_GPT, StartingUsableOffset)).unwrap_or(0);
            let len: i64 = rd(&b, g + offset_of!(DRIVE_LAYOUT_INFORMATION_GPT, UsableLength)).unwrap_or(0);
            if start > 0 && len > 0 {
                usable = (start as u64, (start as u64).saturating_add(len as u64).min(size.max(1)));
            }
        }
        let parts = (0..count as usize).filter_map(|i| parse_entry(&b, head + i * item).map(|(_, p)| p)).collect();
        return Ok(Layout { style, parts, usable, complete: true });
    }
    Err(ERROR_INSUFFICIENT_BUFFER)
}

/// Partitions known from the mounted volumes on a disk, when the layout can't be read.
fn layout_from_volumes(number: u32, vols: &[(Volume, Vec<Extent>)], size: u64) -> Layout {
    let mut out = Layout { style: PartStyle::Unknown, parts: Vec::new(), usable: (0, size), complete: false };
    for (v, exts) in vols {
        if !exts.iter().any(|e| e.disk == number) || !v.guid_path.starts_with("\\\\?\\") {
            continue;
        }
        let Ok(h) = open_device(v.guid_path.trim_end_matches('\\'), 0) else {
            continue;
        };
        let Ok(b) = ioctl_buf(&h, IOCTL_DISK_GET_PARTITION_INFO_EX, &[], size_of::<PARTITION_INFORMATION_EX>()) else {
            continue;
        };
        if let Some((style, p)) = parse_entry(&b, 0) {
            out.style = style;
            if !out.parts.iter().any(|x| x.offset == p.offset) {
                out.parts.push(p);
            }
        }
    }
    out
}

/// Ordered partitions with labels and unallocated gaps.
fn partitions(number: u32, lay: Layout, vols: &[(Volume, Vec<Extent>)]) -> Vec<Partition> {
    let mut parts = lay.parts;
    parts.sort_by_key(|p| p.offset);
    let generic = ["basic data partition", "microsoft reserved partition", "efi system partition"];
    let mut out: Vec<Partition> = Vec::with_capacity(parts.len() + 2);
    let mut cur = lay.usable.0;
    let gap = |from: u64, to: u64, out: &mut Vec<Partition>| {
        if to > from && to - from >= MIN_GAP {
            out.push(Partition {
                number: 0,
                offset: from,
                length: to - from,
                kind: PartKind::Unallocated,
                letter: None,
                label: String::new(),
            });
        }
    };
    for p in parts {
        if lay.complete {
            gap(cur, p.offset, &mut out);
        }
        cur = cur.max(p.offset.saturating_add(p.length));
        let end = p.offset.saturating_add(p.length);
        let vol = vols
            .iter()
            .find(|(_, exts)| exts.iter().any(|e| e.disk == number && e.offset >= p.offset && e.offset < end));
        let (letter, label) = match vol {
            Some((v, _)) => {
                let label = if !v.label.is_empty() {
                    v.label.clone()
                } else if v.is_system {
                    "Windows".to_owned()
                } else if v.letter.is_none() {
                    v.root.clone()
                } else {
                    String::new()
                };
                (v.letter, label)
            }
            None => {
                let generic_name = generic.contains(&p.name.to_ascii_lowercase().as_str());
                (None, if generic_name { String::new() } else { p.name.clone() })
            }
        };
        out.push(Partition { number: p.number, offset: p.offset, length: p.length, kind: p.kind, letter, label });
    }
    if lay.complete {
        gap(cur, lay.usable.1, &mut out);
    }
    out
}

// ------------------------------------------------------------------ health

/// Raw NVMe SMART / Health Information log (log page 02h).
fn nvme_health_log(h: &Handle) -> Result<Vec<u8>, u32> {
    let head = offset_of!(STORAGE_PROPERTY_QUERY, AdditionalParameters);
    let psd = size_of::<STORAGE_PROTOCOL_SPECIFIC_DATA>();
    let total = head + psd + NVME_HEALTH_LOG_LEN;
    let mut buf = vec![0u8; total];
    let q = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceProtocolSpecificProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let spec = STORAGE_PROTOCOL_SPECIFIC_DATA {
        ProtocolType: ProtocolTypeNvme,
        DataType: NVMeDataTypeLogPage as u32,
        ProtocolDataRequestValue: NVME_LOG_PAGE_HEALTH_INFO,
        ProtocolDataRequestSubValue: 0,
        ProtocolDataOffset: psd as u32,
        ProtocolDataLength: NVME_HEALTH_LOG_LEN as u32,
        FixedProtocolReturnData: 0,
        ProtocolDataRequestSubValue2: 0,
        ProtocolDataRequestSubValue3: 0,
        ProtocolDataRequestSubValue4: 0,
    };
    unsafe {
        std::ptr::copy_nonoverlapping(&q as *const _ as *const u8, buf.as_mut_ptr(), head);
        std::ptr::copy_nonoverlapping(&spec as *const _ as *const u8, buf.as_mut_ptr().add(head), psd);
    }
    let got = ioctl(h, IOCTL_STORAGE_QUERY_PROPERTY, buf.as_ptr().cast(), total, buf.as_mut_ptr().cast(), total)?;
    let b = &buf[..got.min(total)];
    let desc = size_of::<STORAGE_PROTOCOL_DATA_DESCRIPTOR>() as u32;
    let version: u32 = rd(b, offset_of!(STORAGE_PROTOCOL_DATA_DESCRIPTOR, Version)).ok_or(0u32)?;
    let size: u32 = rd(b, offset_of!(STORAGE_PROTOCOL_DATA_DESCRIPTOR, Size)).ok_or(0u32)?;
    if version != desc || size != desc {
        return Err(0);
    }
    let sd = offset_of!(STORAGE_PROTOCOL_DATA_DESCRIPTOR, ProtocolSpecificData);
    let off: u32 = rd(b, sd + offset_of!(STORAGE_PROTOCOL_SPECIFIC_DATA, ProtocolDataOffset)).ok_or(0u32)?;
    let len: u32 = rd(b, sd + offset_of!(STORAGE_PROTOCOL_SPECIFIC_DATA, ProtocolDataLength)).ok_or(0u32)?;
    let start = sd + off as usize;
    if (off as usize) < psd || (len as usize) < NVME_HEALTH_LOG_LEN || start + NVME_HEALTH_LOG_LEN > b.len() {
        return Err(0);
    }
    Ok(b[start..start + NVME_HEALTH_LOG_LEN].to_vec())
}

/// Interpret the NVMe health log. Returns (health, composite temperature °C).
fn nvme_health(log: &[u8]) -> (Health, Option<f32>) {
    let cw = log[0];
    let temp_k = u16::from_le_bytes([log[1], log[2]]);
    let spare = log[3];
    let spare_thresh = log[4];
    let used = log[5];
    let units = |at: usize| u128_le(log, at).map(|u| sat64(u.saturating_mul(512_000)));
    let count = |at: usize| u128_le(log, at).map(sat64);
    let mut h = Health {
        wear_percent: Some(used),
        available_spare: Some(spare),
        data_read: units(32),
        data_written: units(48),
        power_cycles: count(112),
        power_on_hours: count(128),
        unsafe_shutdowns: count(144),
        media_errors: count(160),
        ..Default::default()
    };
    let media_errors = h.media_errors.unwrap_or(0);
    let (status, note) = if cw & 0x01 != 0 || (spare_thresh > 0 && spare < spare_thresh) {
        (HealthStatus::Failing, Some("Spare capacity is below the safe threshold. Back up this drive."))
    } else if cw & 0x04 != 0 {
        (HealthStatus::Failing, Some("The drive reports degraded reliability. Back up this drive."))
    } else if cw & 0x08 != 0 {
        (HealthStatus::Failing, Some("The drive has switched to read-only mode. Back up this drive."))
    } else if cw & 0x10 != 0 {
        (HealthStatus::Failing, Some("The drive's power-loss protection has failed."))
    } else if cw & 0x02 != 0 {
        (HealthStatus::Warning, Some("The drive is outside its safe temperature range."))
    } else if cw & 0x20 != 0 {
        (HealthStatus::Warning, Some("Persistent memory region is read-only."))
    } else if used >= 90 {
        (HealthStatus::Warning, Some("The drive is near the end of its rated write endurance."))
    } else if media_errors > 0 {
        (HealthStatus::Warning, Some("The drive has recorded unrecovered data errors."))
    } else {
        (HealthStatus::Healthy, None)
    };
    h.status = status;
    h.note = note.map(str::to_owned);
    let temp = (temp_k > 200).then(|| temp_k as i32 - 273).and_then(|c| plausible_temp(c as i16));
    (h, temp)
}

/// One row of the ATA SMART attribute table.
#[derive(Clone, Copy)]
struct Attr {
    id: u8,
    /// Pre-failure attribute (crossing its threshold means imminent failure, not just age).
    prefail: bool,
    value: u8,
    raw: u64,
}

/// Parse the 512-byte SMART READ DATA block: 30 attributes of 12 bytes from offset 2.
fn smart_attrs(data: &[u8]) -> Vec<Attr> {
    let mut out = Vec::new();
    for i in 0..30 {
        let at = 2 + i * 12;
        if at + 12 > data.len() {
            break;
        }
        let a = &data[at..at + 12];
        if a[0] == 0 {
            continue;
        }
        let mut raw = [0u8; 8];
        raw[..6].copy_from_slice(&a[5..11]);
        out.push(Attr { id: a[0], prefail: a[1] & 1 != 0, value: a[3], raw: u64::from_le_bytes(raw) });
    }
    out
}

/// (id, threshold) pairs from a SMART READ THRESHOLDS block.
fn smart_thresholds(data: &[u8]) -> Vec<(u8, u8)> {
    (0..30)
        .filter_map(|i| {
            let at = 2 + i * 12;
            (at + 2 <= data.len() && data[at] != 0).then(|| (data[at], data[at + 1]))
        })
        .collect()
}

/// IOCTL_STORAGE_PREDICT_FAILURE: (failure predicted, SMART attribute data).
fn predict_failure(h: &Handle) -> Result<(bool, Vec<u8>), u32> {
    let b = ioctl_buf(h, IOCTL_STORAGE_PREDICT_FAILURE, &[], 4 + 512)?;
    let flag: u32 = rd(&b, 0).ok_or(0u32)?;
    Ok((flag != 0, b.get(4..).map(<[u8]>::to_vec).unwrap_or_default()))
}

/// SMART_RCV_DRIVE_DATA (needs a read/write handle, i.e. administrator). `feature` 0xD0 = attributes,
/// 0xD1 = thresholds.
fn smart_read(h: &Handle, drive: u32, feature: u8) -> Result<Vec<u8>, u32> {
    // SENDCMDINPARAMS (pack 1): cBufferSize u32, IDEREGS[8], bDriveNumber, bReserved[3], dwReserved[4], bBuffer.
    let mut input = [0u8; 32];
    input[0..4].copy_from_slice(&512u32.to_le_bytes());
    input[4] = feature; // bFeaturesReg
    input[5] = 1; // bSectorCountReg
    input[6] = 1; // bSectorNumberReg
    input[7] = 0x4f; // bCylLowReg (SMART_CYL_LOW)
    input[8] = 0xc2; // bCylHighReg (SMART_CYL_HI)
    input[9] = 0xa0; // bDriveHeadReg (SATA ignores the legacy slave bit)
    input[10] = 0xb0; // bCommandReg (SMART_CMD)
    input[12] = drive as u8; // bDriveNumber
    // SENDCMDOUTPARAMS (pack 1): cBufferSize u32, DRIVERSTATUS[12], bBuffer[512].
    let b = ioctl_buf(h, SMART_RCV_DRIVE_DATA, &input, 16 + 512)?;
    if b.len() < 16 + 362 || b[4] != 0 {
        return Err(0);
    }
    Ok(b[16..].to_vec())
}

/// Bytes per unit of an ATA lifetime-writes/reads attribute (241/242, or Crucial/Micron's 246), or None
/// when this drive family's unit isn't known. Makers disagree (smartmontools' drivedb): Samsung, Crucial /
/// Micron and hard disks count 512-byte sectors, Intel 32 MiB, Kingston / SanDisk / WD SSDs (Phison,
/// SandForce, Marvell designs) whole GiB. A wrong guess is off by a factor of up to two million, so
/// anything else shows nothing.
fn lifetime_unit(model: &str, media: Media, attr: u8) -> Option<u64> {
    const GIB: u64 = 1 << 30;
    let m = model.to_ascii_uppercase().split_whitespace().collect::<Vec<_>>().join(" ");
    let crucial = m.contains("CRUCIAL") || m.contains("MICRON") || m.starts_with("CT") || m.starts_with("MTFD");
    if attr == 246 {
        // Crucial / Micron "Total_LBAs_Written"; other makers use 246 for unrelated counters.
        return crucial.then_some(512);
    }
    if m.contains("INTEL") {
        return Some(32 * MIB);
    }
    let wd_ssd = m.starts_with("WDC WDS")
        || m.starts_with("WDS")
        || m.starts_with("WD BLUE")
        || m.starts_with("WD GREEN")
        || m.starts_with("WD RED SA");
    if media != Media::Hdd && (m.contains("KINGSTON") || m.contains("SANDISK") || wd_ssd) {
        return Some(GIB);
    }
    // Seagate hard disks ("ST2000DM008…") even when the media type wasn't reported.
    let seagate_hdd = m.starts_with("ST") && m.as_bytes().get(2).is_some_and(u8::is_ascii_digit) && media != Media::Ssd;
    (m.contains("SAMSUNG") || media == Media::Hdd || seagate_hdd).then_some(512)
}

fn ata_health(
    attrs: &[Attr],
    thresholds: &[(u8, u8)],
    predicted: bool,
    media: Media,
    model: &str,
) -> (Health, Option<f32>) {
    let get = |id: u8| attrs.iter().find(|a| a.id == id);
    let raw32 = |id: u8| get(id).map(|a| a.raw & 0xffff_ffff);
    let mut h = Health {
        power_on_hours: raw32(9),
        power_cycles: raw32(12),
        unsafe_shutdowns: raw32(174).or_else(|| raw32(192)),
        media_errors: raw32(187).or_else(|| raw32(198)),
        ..Default::default()
    };
    // Lifetime host writes/reads, in whatever unit this drive family uses (none shown when it isn't known).
    let bytes = |id: u8| get(id).and_then(|a| lifetime_unit(model, media, id).map(|u| a.raw.saturating_mul(u)));
    h.data_written = bytes(241).or_else(|| bytes(246));
    h.data_read = bytes(242);
    if media == Media::Ssd {
        // Normalized "life remaining" attributes, most specific first.
        h.wear_percent = [231u8, 202, 177, 233, 173]
            .iter()
            .find_map(|&id| get(id))
            .filter(|a| a.value <= 100)
            .map(|a| 100 - a.value);
    }
    let realloc = raw32(5).unwrap_or(0);
    let pending = raw32(197).unwrap_or(0);
    let uncorrect = raw32(198).unwrap_or(0);
    // Attributes at or below their threshold (thresholds need administrator rights to read).
    let past = |prefail: bool| {
        attrs.iter().any(|a| {
            a.prefail == prefail
                && thresholds.iter().any(|&(id, t)| id == a.id && t > 0 && t != 0xff && a.value > 0 && a.value <= t)
        })
    };
    let (status, note) = if predicted || past(true) {
        (HealthStatus::Failing, "The drive predicts it will fail soon. Back up this drive now.".to_owned())
    } else if pending > 0 || uncorrect > 0 || realloc > 0 {
        let mut parts = Vec::new();
        if pending > 0 {
            parts.push(format!("{pending} sectors couldn't be read and are waiting to be remapped"));
        } else if uncorrect > 0 {
            parts.push(format!("{uncorrect} sectors couldn't be read"));
        }
        if realloc > 0 {
            parts.push(format!("{realloc} bad sectors have been replaced with spares"));
        }
        let advice = if pending > 0 || uncorrect > 0 { " Back up important files." } else { "" };
        (HealthStatus::Warning, format!("{}.{advice}", parts.join("; ")))
    } else if h.wear_percent.is_some_and(|w| w >= 90) {
        (HealthStatus::Warning, "The drive is near the end of its rated write endurance.".to_owned())
    } else if past(false) {
        (HealthStatus::Warning, "A wear indicator has passed the maker's threshold.".to_owned())
    } else {
        (HealthStatus::Healthy, String::new())
    };
    h.status = status;
    h.note = (!note.is_empty()).then_some(note);
    let temp = [194u8, 190].iter().find_map(|&id| get(id)).and_then(|a| plausible_temp((a.raw & 0xff) as i16));
    (h, temp)
}

const ADMIN_NOTE: &str = "Run Glassbox as administrator to read this drive's health.";

/// Health for one disk, trying the unelevated route first. Returns (health, temperature from health data).
fn health(h: &Handle, number: u32, bus: Bus, media: Media, model: &str) -> (Health, Option<f32>) {
    let rw = || open_device(&format!("\\\\.\\PhysicalDrive{number}"), GENERIC_READ | GENERIC_WRITE);
    if bus == Bus::Nvme {
        let res = match nvme_health_log(h) {
            Err(ERROR_ACCESS_DENIED) => rw().and_then(|h2| nvme_health_log(&h2)),
            r => r,
        };
        return match res {
            Ok(log) => nvme_health(&log),
            Err(ERROR_ACCESS_DENIED) => (needs_admin(), None),
            Err(_) => (unavailable("This drive doesn't share its health log."), None),
        };
    }
    if matches!(bus, Bus::Virtual) {
        return (unavailable("Virtual disks have no health data."), None);
    }
    let rw_handle = rw().ok();
    let thresholds = rw_handle
        .as_ref()
        .and_then(|h2| smart_read(h2, number, 0xd1).ok())
        .map(|d| smart_thresholds(&d))
        .unwrap_or_default();
    match predict_failure(h) {
        Ok((predicted, data)) => {
            let mut attrs = smart_attrs(&data);
            if attrs.is_empty() {
                if let Some(d) = rw_handle.as_ref().and_then(|h2| smart_read(h2, number, 0xd0).ok()) {
                    attrs = smart_attrs(&d);
                }
            }
            ata_health(&attrs, &thresholds, predicted, media, model)
        }
        Err(e) => {
            if let Some(d) = rw_handle.as_ref().and_then(|h2| smart_read(h2, number, 0xd0).ok()) {
                return ata_health(&smart_attrs(&d), &thresholds, false, media, model);
            }
            if e == ERROR_ACCESS_DENIED {
                (needs_admin(), None)
            } else if bus == Bus::Usb {
                (unavailable("This USB enclosure doesn't pass health data through."), None)
            } else {
                (unavailable("This drive doesn't report health data."), None)
            }
        }
    }
}

fn needs_admin() -> Health {
    Health { needs_admin: true, note: Some(ADMIN_NOTE.to_owned()), ..Default::default() }
}

fn unavailable(why: &str) -> Health {
    Health { note: Some(why.to_owned()), ..Default::default() }
}

// ------------------------------------------------------------------ telemetry (health + temperature)

/// Last device readings of one disk.
#[derive(Clone)]
struct Reading {
    serial: String,
    health: Health,
    /// Temperature found in the health data (drives without a temperature property).
    health_temp: Option<f32>,
    /// When `health` was read from the device (None: placeholder, read again as soon as possible).
    health_at: Option<Instant>,
    temp: Option<f32>,
    warn: Option<f32>,
}

fn readings() -> MutexGuard<'static, HashMap<u32, Reading>> {
    static READINGS: OnceLock<Mutex<HashMap<u32, Reading>>> = OnceLock::new();
    READINGS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// A telemetry thread is running.
static REFRESHING: AtomicBool = AtomicBool::new(false);
/// New health readings finished after the last `list()` collected them.
static FRESH: AtomicBool = AtomicBool::new(false);

struct Job {
    number: u32,
    serial: String,
    bus: Bus,
    media: Media,
    model: String,
}

/// Read temperature (every run) and health (when older than `HEALTH_TTL`) of each disk, one at a time.
fn refresh(jobs: Vec<Job>) {
    let _quiet = ErrorModeGuard::new();
    // Only new health data raises FRESH: temperature-only runs never make the hub call `list()` again, so a
    // slow temperature read can't turn into a polling loop.
    let mut news = false;
    for j in jobs {
        let Ok(h) = open_device(&format!("\\\\.\\PhysicalDrive{}", j.number), 0) else {
            continue;
        };
        let old = readings().get(&j.number).filter(|r| r.serial == j.serial).cloned();
        // A spun-down hard disk keeps its last readings rather than being woken up.
        if j.media != Media::Ssd && is_asleep(&h) == Some(true) {
            if old.is_none() {
                let placeholder = Reading {
                    serial: j.serial.clone(),
                    health: Health { unread: true, ..unavailable("The drive is asleep; its health is read when it wakes up.") },
                    health_temp: None,
                    health_at: None,
                    temp: None,
                    warn: None,
                };
                readings().insert(j.number, placeholder);
                news = true;
            }
            continue;
        }
        let (health, health_temp, health_at) = match old {
            Some(Reading { health, health_temp, health_at: Some(at), .. }) if at.elapsed() < HEALTH_TTL => {
                (health, health_temp, Some(at))
            }
            _ => {
                news = true;
                let (health, t) = health(&h, j.number, j.bus, j.media, &j.model);
                (health, t, Some(Instant::now()))
            }
        };
        let (temp, warn) = match temperature(&h) {
            Some((t, w)) => (Some(t), w),
            None => (health_temp, None),
        };
        let r = Reading { serial: j.serial, health, health_temp, health_at, temp, warn };
        readings().insert(j.number, r);
    }
    if news {
        FRESH.store(true, Ordering::Release);
    }
    REFRESHING.store(false, Ordering::Release);
}

// ------------------------------------------------------------------ list

/// Identity, size and partition map of one disk: all served from driver caches, no device commands.
fn read_disk(number: u32, vols: &[(Volume, Vec<Extent>)]) -> Option<Disk> {
    let h = open_device(&format!("\\\\.\\PhysicalDrive{number}"), 0).ok()?;
    let id = identity(&h)?;
    let size = disk_size(&h).unwrap_or(0);
    if size == 0 {
        // An empty card reader, or a ghost device left behind by a port (Disk Management hides these too).
        return None;
    }
    let media = match seek_penalty(&h) {
        Some(true) => Media::Hdd,
        Some(false) => Media::Ssd,
        None if id.bus == Bus::Nvme => Media::Ssd,
        None => Media::Unknown,
    };
    let lay = match layout(&h, size) {
        Ok(l) => l,
        Err(_) => layout_from_volumes(number, vols, size),
    };
    let style = lay.style;
    Some(Disk {
        number,
        model: id.model,
        serial: id.serial,
        firmware: id.firmware,
        bus: id.bus,
        media,
        size,
        removable: id.removable,
        trim: trim(&h),
        style,
        partitions: partitions(number, lay, vols),
        ..Default::default()
    })
}

/// Every physical disk (PhysicalDriveN), sorted by number. Live fields (active, rates, hist) are left default;
/// the hub fills them from `perf`. `volumes` helps label partitions with their drive letters.
/// Called every 15–60 s; may take up to a few hundred ms.
///
/// Identity and partitions are read here. Temperature and health need commands sent to the drives, and a
/// SMART read on an old hard disk takes 100–800 ms, so those are read by one background thread
/// ("glassbox-smart"); this call waits for it for at most `TELEMETRY_BUDGET`, then serves the latest
/// readings. Readings that land later are picked up by the next call (see `readings_pending`).
pub fn list(volumes: &[Volume]) -> Vec<Disk> {
    let start = Instant::now();
    let _quiet = ErrorModeGuard::new();
    let vols: Vec<(Volume, Vec<Extent>)> =
        volumes.iter().filter(|v| v.kind != DriveKind::Network).map(|v| (v.clone(), extents_of(v))).collect();
    let nums = enumerate();
    let mut disks: Vec<Disk> = nums.iter().filter_map(|&n| read_disk(n, &vols)).collect();

    if !REFRESHING.swap(true, Ordering::AcqRel) {
        let mut jobs: Vec<Job> = disks
            .iter()
            .map(|d| Job {
                number: d.number,
                serial: d.serial.clone(),
                bus: d.bus,
                media: d.media,
                model: d.model.clone(),
            })
            .collect();
        // Quick solid-state drives first, so they make the budget even when a hard disk is slow.
        jobs.sort_by_key(|j| (j.media != Media::Ssd, j.number));
        let (tx, rx) = mpsc::channel::<()>();
        let spawned = std::thread::Builder::new().name("glassbox-smart".into()).spawn(move || {
            refresh(jobs);
            let _ = tx.send(());
        });
        match spawned {
            Ok(_) => {
                let _ = rx.recv_timeout(TELEMETRY_BUDGET.saturating_sub(start.elapsed()));
            }
            Err(_) => REFRESHING.store(false, Ordering::Release),
        }
    }

    // Clear before reading: anything that finishes after this point raises the flag again.
    FRESH.store(false, Ordering::Release);
    let mut r = readings();
    for d in &mut disks {
        match r.get(&d.number).filter(|x| x.serial == d.serial) {
            Some(x) => {
                d.health = x.health.clone();
                d.temperature_c = x.temp;
                d.temperature_warn_c = x.warn;
            }
            None => d.health = Health { unread: true, ..unavailable("Reading drive health\u{2026}") },
        }
    }
    r.retain(|n, _| nums.contains(n));
    disks
}

/// True when new health readings finished after the last `list()` returned (a slow hard disk answered
/// late). Cheap (an atomic load); the hub may poll it and call `list()` again to show them right away.
/// Raised at most once per health refresh (first read, then once a minute), never by temperature alone.
pub fn readings_pending() -> bool {
    FRESH.load(Ordering::Acquire)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A SMART table holding only these (id, raw) attributes.
    fn attrs(list: &[(u8, u64)]) -> Vec<Attr> {
        list.iter().map(|&(id, raw)| Attr { id, prefail: false, value: 100, raw }).collect()
    }

    fn written(model: &str, media: Media, list: &[(u8, u64)]) -> (Option<u64>, Option<u64>) {
        let (h, _) = ata_health(&attrs(list), &[], false, media, model);
        (h.data_written, h.data_read)
    }

    #[test]
    fn lifetime_units_by_family() {
        const GIB: u64 = 1 << 30;
        // Kingston A400 (Phison) and WD Blue / SanDisk count GiB: 20 TiB written is raw 20480, not 10 MB.
        assert_eq!(written("KINGSTON SA400S37240G", Media::Ssd, &[(241, 20480), (242, 100)]), (Some(20480 * GIB), Some(100 * GIB)));
        assert_eq!(written("WDC  WDS500G2B0A-00SM50", Media::Ssd, &[(241, 1212), (242, 2003)]), (Some(1212 * GIB), Some(2003 * GIB)));
        assert_eq!(written("SanDisk SDSSDA240G", Media::Unknown, &[(241, 5)]).0, Some(5 * GIB));
        // Samsung and hard disks count 512-byte sectors; Intel 32 MiB.
        assert_eq!(written("Samsung SSD 870 EVO 1TB", Media::Ssd, &[(241, 1000), (242, 10)]), (Some(512_000), Some(5120)));
        assert_eq!(written("ST2000DM008-2FR102", Media::Unknown, &[(241, 2)]).0, Some(1024));
        assert_eq!(written("TOSHIBA DT01ACA100", Media::Hdd, &[(241, 2)]).0, Some(1024));
        assert_eq!(written("INTEL SSDSC2BW240A4", Media::Ssd, &[(241, 3)]).0, Some(3 * 32 * MIB));
        // Crucial / Micron keep host writes in 246 (sectors); 246 means something else elsewhere.
        assert_eq!(written("CT500MX500SSD1", Media::Ssd, &[(246, 4)]).0, Some(2048));
        assert_eq!(written("Micron_1100_MTFDDAK512TBN", Media::Ssd, &[(246, 4)]).0, Some(2048));
        assert_eq!(written("Some OEM SSD", Media::Ssd, &[(246, 4)]).0, None);
        // Unknown families show nothing rather than a guess.
        assert_eq!(written("TOSHIBA THNSNK256GVN8", Media::Ssd, &[(241, 7), (242, 7)]), (None, None));
        assert_eq!(written("Some OEM SSD", Media::Unknown, &[(241, 7)]).0, None);
    }
}
