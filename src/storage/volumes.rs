//! Mounted volumes: letters, labels, file systems, capacity, which physical disk they live on.
//!
//! `list()` runs every 2 s on the storage worker. Enumeration (mount manager) is done inline; the per-volume
//! file-system queries (free space every call, static facts every ~30 s) run on short-lived helper threads:
//! one batch for local volumes (normally < 1 ms) and one thread per network / optical / removable volume
//! (those can block for seconds: sleeping servers, spinning discs, card readers). `list()` waits for them
//! within a shared ~30 ms budget; anything that answers later is served from the cache on the next call.
//!
//! Also hosts the small Win32 helpers (`Handle`, `ioctl`, error-mode guard…) shared with `disks.rs`.

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::mpsc;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_INSUFFICIENT_BUFFER, ERROR_MORE_DATA, ERROR_SHARING_VIOLATION, GetLastError, HANDLE,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, FindFirstVolumeW, FindNextVolumeW, FindVolumeClose,
    GetDiskFreeSpaceExW, GetDiskFreeSpaceW, GetDriveTypeW, GetFileAttributesW, GetLogicalDrives, GetVolumeInformationW,
    GetVolumeNameForVolumeMountPointW, GetVolumePathNameW, GetVolumePathNamesForVolumeNameW, INVALID_FILE_ATTRIBUTES,
    IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, OPEN_EXISTING, QueryDosDeviceW,
};
use windows_sys::Win32::System::Diagnostics::Debug::{
    SEM_FAILCRITICALERRORS, SEM_NOOPENFILEERRORBOX, SetThreadErrorMode,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{DISK_EXTENT, VOLUME_DISK_EXTENTS};
use windows_sys::Win32::System::SystemInformation::GetWindowsDirectoryW;

use super::model::{DriveKind, Volume};

// GetDriveTypeW results (WindowsProgramming feature, not enabled).
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_REMOTE: u32 = 4;
const DRIVE_CDROM: u32 = 5;
const DRIVE_RAMDISK: u32 = 6;
// GetVolumeInformationW flags (SystemServices feature, not enabled).
const FILE_VOLUME_IS_COMPRESSED: u32 = 0x0000_8000;
const FILE_READ_ONLY_VOLUME: u32 = 0x0008_0000;
const ERROR_NOT_READY: u32 = 21;
const ERROR_CONNECTION_UNAVAIL: u32 = 1201;

/// Static facts (label, file system, extents…) are re-read this often.
const FACTS_TTL: Duration = Duration::from_secs(30);
/// How long one `list()` call may wait, in total, for its probes; late answers land in the cache.
const PROBE_BUDGET: Duration = Duration::from_millis(30);

#[link(name = "mpr")]
unsafe extern "system" {
    fn WNetGetConnectionW(lplocalname: *const u16, lpremotename: *mut u16, lpnlength: *mut u32) -> u32;
}

// ------------------------------------------------------------------ shared Win32 helpers

pub(super) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// UTF-16 up to the first NUL.
pub(super) fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// Owned kernel handle, closed on drop.
pub(super) struct Handle(pub(super) HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

/// Open a device ("\\\\.\\PhysicalDrive0", "\\\\?\\Volume{…}", "\\\\.\\C:") for IOCTLs.
/// `access` 0 asks for no data access at all, which unelevated users are allowed for query IOCTLs.
pub(super) fn open_device(path: &str, access: u32) -> Result<Handle, u32> {
    let w = wide(path);
    let h = unsafe {
        CreateFileW(w.as_ptr(), access, FILE_SHARE_READ | FILE_SHARE_WRITE, null(), OPEN_EXISTING, 0, null_mut())
    };
    if h == INVALID_HANDLE_VALUE || h.is_null() { Err(unsafe { GetLastError() }) } else { Ok(Handle(h)) }
}

/// DeviceIoControl; Ok(bytes returned) or Err(win32 error).
pub(super) fn ioctl(
    h: &Handle,
    code: u32,
    input: *const c_void,
    in_len: usize,
    out: *mut c_void,
    out_len: usize,
) -> Result<usize, u32> {
    let mut ret = 0u32;
    let ok = unsafe { DeviceIoControl(h.0, code, input, in_len as u32, out, out_len as u32, &mut ret, null_mut()) };
    if ok == 0 { Err(unsafe { GetLastError() }) } else { Ok(ret as usize) }
}

/// Suppresses "There is no disk in the drive" style system error boxes on this thread while alive.
pub(super) struct ErrorModeGuard(u32);

impl ErrorModeGuard {
    pub(super) fn new() -> Self {
        let mut old = 0u32;
        unsafe {
            SetThreadErrorMode(SEM_FAILCRITICALERRORS | SEM_NOOPENFILEERRORBOX, &mut old);
        }
        ErrorModeGuard(old)
    }
}

impl Drop for ErrorModeGuard {
    fn drop(&mut self) {
        unsafe {
            SetThreadErrorMode(self.0, null_mut());
        }
    }
}

/// One piece of a volume on a physical disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Extent {
    pub disk: u32,
    pub offset: u64,
    pub length: u64,
}

/// IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS. `dev` is "\\\\?\\Volume{…}" (no trailing slash) or "\\\\.\\C:".
pub(super) fn disk_extents(dev: &str) -> Vec<Extent> {
    let Ok(h) = open_device(dev, 0) else {
        return Vec::new();
    };
    let head = std::mem::offset_of!(VOLUME_DISK_EXTENTS, Extents);
    let item = size_of::<DISK_EXTENT>();
    let mut count = 4usize;
    for _ in 0..4 {
        let bytes = head + count * item;
        let mut buf = vec![0u64; bytes.div_ceil(8)];
        match ioctl(&h, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, null(), 0, buf.as_mut_ptr().cast(), bytes) {
            Ok(got) => {
                let base = buf.as_ptr() as *const u8;
                let n = unsafe { std::ptr::read_unaligned(base as *const u32) } as usize;
                let mut out = Vec::with_capacity(n.min(count));
                for i in 0..n {
                    let at = head + i * item;
                    if at + item > got {
                        break;
                    }
                    let e: DISK_EXTENT = unsafe { std::ptr::read_unaligned(base.add(at) as *const DISK_EXTENT) };
                    out.push(Extent {
                        disk: e.DiskNumber,
                        offset: e.StartingOffset.max(0) as u64,
                        length: e.ExtentLength.max(0) as u64,
                    });
                }
                return out;
            }
            Err(ERROR_MORE_DATA) => {
                // The fixed part is filled in: it says how many extents there are.
                let n = unsafe { std::ptr::read_unaligned(buf.as_ptr() as *const u32) } as usize;
                count = if n > count { n.min(4096) } else { count * 4 };
            }
            Err(ERROR_INSUFFICIENT_BUFFER) => count *= 4,
            Err(_) => return Vec::new(),
        }
    }
    Vec::new()
}

// ------------------------------------------------------------------ cache

#[derive(Clone, Debug, Default)]
struct Facts {
    label: String,
    fs: String,
    serial: u32,
    flags: u32,
    cluster: u32,
    extents: Vec<Extent>,
    has_pagefile: bool,
}

#[derive(Default)]
struct Entry {
    facts: Option<Facts>,
    facts_at: Option<Instant>,
    /// (total, free to caller).
    space: Option<(u64, u64)>,
    /// The last probe said "no media" (empty card reader / optical drive).
    no_media: bool,
    /// A helper thread is probing this volume right now.
    probing: bool,
    /// Invalidated while a probe was in flight: whatever it read may predate the change, so re-read again.
    recheck: bool,
}

fn cache() -> MutexGuard<'static, HashMap<String, Entry>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Entry>>> = OnceLock::new();
    CACHE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// What was found mounted this round.
#[derive(Clone)]
struct Found {
    /// Cache key: the volume GUID path, or the root for network drives.
    key: String,
    /// "\\\\?\\Volume{…}\\" (empty for network drives).
    guid: String,
    letter: Option<char>,
    root: String,
    kind: DriveKind,
}

impl Found {
    /// Path for GetVolumeInformationW / GetDiskFreeSpaceExW.
    fn api_path(&self) -> &str {
        if self.guid.is_empty() { &self.root } else { &self.guid }
    }
}

fn kind_of(drive_type: u32) -> DriveKind {
    match drive_type {
        DRIVE_FIXED => DriveKind::Fixed,
        DRIVE_REMOVABLE => DriveKind::Removable,
        DRIVE_REMOTE => DriveKind::Network,
        DRIVE_CDROM => DriveKind::Optical,
        DRIVE_RAMDISK => DriveKind::RamDisk,
        _ => DriveKind::Unknown,
    }
}

/// Kinds whose probes are fast, in-memory file-system queries.
fn is_local(kind: DriveKind) -> bool {
    matches!(kind, DriveKind::Fixed | DriveKind::RamDisk)
}

fn drive_type(path: &str) -> u32 {
    let w = wide(path);
    unsafe { GetDriveTypeW(w.as_ptr()) }
}

/// The volume GUID path of the running Windows installation.
fn system_volume() -> &'static str {
    static SYS: OnceLock<String> = OnceLock::new();
    SYS.get_or_init(|| unsafe {
        let mut win = [0u16; 512];
        let n = GetWindowsDirectoryW(win.as_mut_ptr(), win.len() as u32) as usize;
        if n == 0 || n >= win.len() {
            return String::new();
        }
        let mut mount = [0u16; 512];
        if GetVolumePathNameW(win.as_ptr(), mount.as_mut_ptr(), mount.len() as u32) == 0 {
            return String::new();
        }
        let mut guid = [0u16; 64];
        if GetVolumeNameForVolumeMountPointW(mount.as_ptr(), guid.as_mut_ptr(), guid.len() as u32) == 0 {
            return String::new();
        }
        from_wide(&guid)
    })
}

/// Mount points of a volume ("C:\\", "D:\\mnt\\x\\"), from its GUID path.
fn mount_paths(guid: &str) -> Vec<String> {
    let w = wide(guid);
    let mut len = 512u32;
    for _ in 0..4 {
        let mut buf = vec![0u16; len as usize];
        let mut need = 0u32;
        let ok = unsafe { GetVolumePathNamesForVolumeNameW(w.as_ptr(), buf.as_mut_ptr(), len, &mut need) };
        if ok != 0 {
            return buf.split(|&c| c == 0).take_while(|s| !s.is_empty()).map(String::from_utf16_lossy).collect();
        }
        if unsafe { GetLastError() } != ERROR_MORE_DATA {
            return Vec::new();
        }
        len = need.max(len * 2).min(1 << 20);
    }
    Vec::new()
}

fn letter_of(path: &str) -> Option<char> {
    let b = path.as_bytes();
    (b.len() == 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\')
        .then(|| (b[0] as char).to_ascii_uppercase())
}

/// Everything mounted: volumes from the mount manager plus network (and other letter-only) drives.
fn enumerate() -> Vec<Found> {
    let mut out: Vec<Found> = Vec::new();
    unsafe {
        let mut buf = [0u16; 260];
        let find = FindFirstVolumeW(buf.as_mut_ptr(), buf.len() as u32);
        if find != INVALID_HANDLE_VALUE {
            loop {
                let guid = from_wide(&buf);
                let paths = mount_paths(&guid);
                let letter = paths.iter().find_map(|p| letter_of(p));
                let root = letter.map(|l| format!("{l}:\\")).or_else(|| paths.first().cloned());
                if let Some(root) = root {
                    out.push(Found { key: guid.clone(), kind: kind_of(drive_type(&guid)), guid, letter, root });
                }
                if FindNextVolumeW(find, buf.as_mut_ptr(), buf.len() as u32) == 0 {
                    break;
                }
            }
            FindVolumeClose(find);
        }

        // Network drives (and RAM disks some drivers create) are not mount-manager volumes.
        let mask = GetLogicalDrives();
        for i in 0..26u32 {
            if mask & (1 << i) == 0 {
                continue;
            }
            let letter = (b'A' + i as u8) as char;
            if out.iter().any(|f| f.letter == Some(letter)) {
                continue;
            }
            let root = format!("{letter}:\\");
            let t = drive_type(&root);
            if t != DRIVE_REMOTE {
                // `subst` drives point into another volume ("\??\C:\path"): not a volume of their own.
                let mut target = [0u16; 512];
                let dev = wide(&format!("{letter}:"));
                let n = QueryDosDeviceW(dev.as_ptr(), target.as_mut_ptr(), target.len() as u32);
                if n == 0 || from_wide(&target).starts_with("\\??\\") || t <= 1 {
                    continue;
                }
            }
            out.push(Found { key: root.clone(), guid: String::new(), letter: Some(letter), root, kind: kind_of(t) });
        }
    }
    out
}

/// Remote name of a mapped drive, formatted like Explorer: "share (\\\\server)".
fn network_name(letter: char) -> Option<String> {
    let local = wide(&format!("{letter}:"));
    let mut len = 512u32;
    for _ in 0..3 {
        let mut buf = vec![0u16; len as usize];
        let mut n = len;
        let r = unsafe { WNetGetConnectionW(local.as_ptr(), buf.as_mut_ptr(), &mut n) };
        if r == 0 || r == ERROR_CONNECTION_UNAVAIL {
            let remote = from_wide(&buf);
            if remote.is_empty() {
                return None;
            }
            let t = remote.trim_start_matches('\\');
            return Some(match t.split_once('\\') {
                Some((server, share)) if !share.is_empty() => {
                    format!("{} (\\\\{server})", share.trim_end_matches('\\'))
                }
                _ => remote,
            });
        }
        if r != ERROR_MORE_DATA {
            return None;
        }
        len = n.max(len * 2).min(1 << 16);
    }
    None
}

fn file_exists(path: &str) -> bool {
    let w = wide(path);
    let a = unsafe { GetFileAttributesW(w.as_ptr()) };
    // pagefile.sys is held open exclusively; a sharing violation still proves it is there.
    a != INVALID_FILE_ATTRIBUTES || unsafe { GetLastError() } == ERROR_SHARING_VIOLATION
}

/// Label, file system, serial, flags, cluster size, extents, page file. Err(win32 error) if unreadable.
fn probe_facts(f: &Found) -> Result<Facts, u32> {
    let path = wide(f.api_path());
    let mut label = [0u16; 261];
    let mut fs = [0u16; 261];
    let (mut serial, mut maxlen, mut flags) = (0u32, 0u32, 0u32);
    let ok = unsafe {
        GetVolumeInformationW(
            path.as_ptr(),
            label.as_mut_ptr(),
            label.len() as u32,
            &mut serial,
            &mut maxlen,
            &mut flags,
            fs.as_mut_ptr(),
            fs.len() as u32,
        )
    };
    if ok == 0 {
        return Err(unsafe { GetLastError() });
    }
    let mut facts = Facts { label: from_wide(&label), fs: from_wide(&fs), serial, flags, ..Default::default() };
    let (mut spc, mut bps, mut nfree, mut ntotal) = (0u32, 0u32, 0u32, 0u32);
    if unsafe { GetDiskFreeSpaceW(path.as_ptr(), &mut spc, &mut bps, &mut nfree, &mut ntotal) } != 0 {
        facts.cluster = spc.saturating_mul(bps);
    }
    if f.kind == DriveKind::Network {
        if facts.label.is_empty() {
            if let Some(name) = f.letter.and_then(network_name) {
                facts.label = name;
            }
        }
    } else if !f.guid.is_empty() {
        facts.extents = disk_extents(f.guid.trim_end_matches('\\'));
        if f.letter.is_some() {
            facts.has_pagefile = file_exists(&format!("{}pagefile.sys", f.root));
        }
    }
    Ok(facts)
}

/// (total, free to caller).
fn probe_space(f: &Found) -> Option<(u64, u64)> {
    let path = wide(f.api_path());
    let (mut free_caller, mut total, mut free_all) = (0u64, 0u64, 0u64);
    let ok = unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut free_caller, &mut total, &mut free_all) };
    (ok != 0).then_some((total, free_caller))
}

/// Probe one volume and store the result in the cache.
fn probe_into_cache(f: &Found, want_facts: bool) {
    let facts = want_facts.then(|| probe_facts(f));
    let space = if matches!(facts, Some(Err(_))) { None } else { probe_space(f) };
    let mut c = cache();
    let e = c.entry(f.key.clone()).or_default();
    e.probing = false;
    match facts {
        Some(Ok(x)) => {
            e.facts = Some(x);
            e.facts_at = Some(Instant::now());
            e.no_media = false;
        }
        Some(Err(err)) => {
            // Keep the last good facts of a volume that hiccuped; forget them when the media is gone.
            e.facts_at = Some(Instant::now());
            e.no_media = err == ERROR_NOT_READY;
            if e.no_media {
                e.facts = None;
            }
        }
        None => {}
    }
    match space {
        Some(s) => e.space = Some(s),
        None if want_facts => e.space = None,
        None => {}
    }
    if std::mem::take(&mut e.recheck) {
        e.facts_at = None;
    }
}

/// Forget a volume's cached facts (label, file system, media) so the next `list()` reads them again: after
/// a rename, a format or an eject. `root` is "D:\\" or a folder mount point. When the volume can't be
/// resolved any more (ejected), every volume is re-read; that's cheap and rare.
pub(super) fn invalidate(root: &str) {
    let _quiet = ErrorModeGuard::new();
    let mut path = root.to_owned();
    if !path.ends_with('\\') {
        path.push('\\');
    }
    let w = wide(&path);
    let mut guid = [0u16; 64];
    let ok = unsafe { GetVolumeNameForVolumeMountPointW(w.as_ptr(), guid.as_mut_ptr(), guid.len() as u32) } != 0;
    let guid = if ok { from_wide(&guid) } else { String::new() };
    let mut c = cache();
    // Network drives are keyed by their root, volumes by their GUID path.
    let known = c.keys().any(|k| k.eq_ignore_ascii_case(&path) || (!guid.is_empty() && k.eq_ignore_ascii_case(&guid)));
    for (k, e) in c.iter_mut() {
        if !known || k.eq_ignore_ascii_case(&path) || (!guid.is_empty() && k.eq_ignore_ascii_case(&guid)) {
            e.facts_at = None;
            e.recheck = e.probing;
        }
    }
}

/// Start of the local-volume probe batch in flight (one at a time, unless it looks stuck).
static LOCAL_BATCH: Mutex<Option<Instant>> = Mutex::new(None);

/// Mark a volume as being probed by this thread; false if another thread already is.
fn claim(key: &str) -> bool {
    let mut c = cache();
    let e = c.entry(key.to_owned()).or_default();
    !std::mem::replace(&mut e.probing, true)
}

fn spawn_probe(f: impl FnOnce() + Send + 'static) -> bool {
    std::thread::Builder::new()
        .name("glassbox-volprobe".into())
        .spawn(move || {
            let _quiet = ErrorModeGuard::new();
            f();
        })
        .is_ok()
}

/// All mounted volumes with a drive letter or folder mount point, sorted by letter.
/// Called every 2 s while the Storage tab is visible: must stay cheap and must never hang on a slow
/// network or optical drive.
///
/// Network drives have no volume GUID: their `guid_path` is their root ("Z:\\") so it stays unique.
pub fn list() -> Result<Vec<Volume>, String> {
    let _quiet = ErrorModeGuard::new();
    let deadline = Instant::now() + PROBE_BUDGET;
    let found = enumerate();
    if found.is_empty() {
        return Err("No drives were found.".into());
    }

    // Plan under the cache lock; probe on helper threads; wait for them within the budget.
    let mut local: Vec<(Found, bool)> = Vec::new();
    let mut waits: Vec<mpsc::Receiver<()>> = Vec::new();
    {
        let mut c = cache();
        c.retain(|k, e| e.probing || found.iter().any(|f| f.key == *k));
        for f in &found {
            let e = c.entry(f.key.clone()).or_default();
            if e.probing {
                continue; // still busy from an earlier call: served from the cache, no pile-up
            }
            // An empty card-reader slot is checked every time (it fails fast), so an inserted card shows at once.
            let want_facts = e.facts_at.is_none_or(|t| t.elapsed() >= FACTS_TTL)
                || (f.kind == DriveKind::Removable && e.no_media);
            if is_local(f.kind) {
                local.push((f.clone(), want_facts));
                continue;
            }
            // Network / optical / removable: one thread each, so one hung server can't hold up the rest.
            e.probing = true;
            let (tx, rx) = mpsc::channel();
            let job = f.clone();
            if spawn_probe(move || {
                probe_into_cache(&job, want_facts);
                let _ = tx.send(());
            }) {
                waits.push(rx);
            } else {
                e.probing = false;
            }
        }
    }
    if !local.is_empty() {
        // Local volumes answer from memory in microseconds, but NTFS can stall a query for a few hundred
        // ms under heavy I/O (or while a USB disk spins up): one batch thread, claimed volume by volume, so a
        // stall delays only that volume's numbers. A batch stuck for over a second lets a new one start.
        let mut batch = LOCAL_BATCH.lock().unwrap_or_else(|e| e.into_inner());
        if batch.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
            let me = Instant::now();
            *batch = Some(me);
            let (tx, rx) = mpsc::channel();
            if spawn_probe(move || {
                for (f, want_facts) in &local {
                    if claim(&f.key) {
                        probe_into_cache(f, *want_facts);
                    }
                }
                let mut b = LOCAL_BATCH.lock().unwrap_or_else(|e| e.into_inner());
                if *b == Some(me) {
                    *b = None;
                }
                drop(b);
                let _ = tx.send(());
            }) {
                waits.push(rx);
            } else {
                *batch = None;
            }
        }
    }
    for rx in waits {
        let left = deadline.saturating_duration_since(Instant::now());
        let _ = rx.recv_timeout(left);
    }

    let sys = system_volume();
    let c = cache();
    let mut out = Vec::with_capacity(found.len());
    for f in found {
        let e = c.get(&f.key);
        if f.kind == DriveKind::Removable && e.is_some_and(|e| e.no_media) {
            continue; // empty card-reader slot
        }
        let facts = e.and_then(|e| e.facts.clone()).unwrap_or_default();
        let (total, free) = e.and_then(|e| e.space).unwrap_or((0, 0));
        let mut disks: Vec<u32> = Vec::new();
        for x in &facts.extents {
            if !disks.contains(&x.disk) {
                disks.push(x.disk);
            }
        }
        out.push(Volume {
            letter: f.letter,
            is_system: !f.guid.is_empty() && f.guid.eq_ignore_ascii_case(sys),
            guid_path: if f.guid.is_empty() { f.root.clone() } else { f.guid },
            root: f.root,
            label: facts.label,
            fs: facts.fs,
            kind: f.kind,
            total,
            free: free.min(total),
            cluster: facts.cluster,
            serial: facts.serial,
            read_only: facts.flags & FILE_READ_ONLY_VOLUME != 0,
            compressed: facts.flags & FILE_VOLUME_IS_COMPRESSED != 0,
            has_pagefile: facts.has_pagefile,
            disks,
            ..Default::default()
        });
    }
    out.sort_by(|a, b| match (a.letter, b.letter) {
        (Some(x), Some(y)) => x.cmp(&y),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a.root.to_ascii_lowercase().cmp(&b.root.to_ascii_lowercase()),
    });
    Ok(out)
}

/// Disk extents of a listed volume, for labelling partitions (cached; queried fresh if not cached yet).
pub(super) fn extents_of(v: &Volume) -> Vec<Extent> {
    if let Some(x) = cache().get(&v.guid_path).and_then(|e| e.facts.as_ref()).map(|f| f.extents.clone()) {
        if !x.is_empty() {
            return x;
        }
    }
    if v.guid_path.starts_with("\\\\?\\") && v.kind != DriveKind::Network {
        disk_extents(v.guid_path.trim_end_matches('\\'))
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts_at(key: &str) -> Option<Instant> {
        cache().get(key).and_then(|e| e.facts_at)
    }

    /// Wait (up to 10 s) until no probe is running or queued.
    fn settle() {
        for _ in 0..1000 {
            let idle = LOCAL_BATCH.lock().unwrap_or_else(|e| e.into_inner()).is_none();
            if idle && cache().values().all(|e| !e.probing) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// After a rename / format / eject the volume's facts are re-read on the next `list()`, not up to
    /// 30 s later; a probe that was already running when that happened doesn't count as fresh. Read-only.
    #[test]
    fn invalidate_forces_fresh_facts() {
        let vols = list().expect("volumes");
        let sys = vols.iter().find(|v| v.is_system).expect("system volume").clone();
        settle();
        assert!(facts_at(&sys.guid_path).is_some());
        let others: Vec<String> = cache().keys().filter(|k| **k != sys.guid_path).cloned().collect();
        let others_at: Vec<Option<Instant>> = others.iter().map(|k| facts_at(k)).collect();

        // Found by its root (drive letter), only that volume is invalidated.
        invalidate(&sys.root);
        assert_eq!(facts_at(&sys.guid_path), None);
        assert_eq!(others.iter().map(|k| facts_at(k)).collect::<Vec<_>>(), others_at);

        // The next list() reads its facts again.
        list().expect("volumes");
        settle();
        assert!(facts_at(&sys.guid_path).is_some_and(|t| t.elapsed() < FACTS_TTL));
        let again = list().expect("volumes");
        assert_eq!(again.iter().find(|v| v.is_system).map(|v| v.label.clone()), Some(sys.label.clone()));
        settle();

        // Invalidated while a probe is in flight: that probe's result isn't taken as fresh.
        let f = Found {
            key: sys.guid_path.clone(),
            guid: sys.guid_path.clone(),
            letter: sys.letter,
            root: sys.root.clone(),
            kind: sys.kind,
        };
        assert!(claim(&f.key));
        invalidate(&sys.root);
        probe_into_cache(&f, true);
        assert!(cache().get(&f.key).is_some_and(|e| e.facts.is_some() && e.facts_at.is_none() && !e.recheck));

        // A root that no longer resolves (an ejected drive) invalidates every volume.
        list().expect("volumes");
        settle();
        invalidate(r"Q:\glassbox-no-such-mount\");
        assert!(cache().values().all(|e| e.facts_at.is_none()));
    }
}
