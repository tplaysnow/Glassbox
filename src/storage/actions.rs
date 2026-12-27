//! Drive and file actions: open, properties, optimize, format dialog, rename, eject, Recycle Bin.
//!
//! Everything here is defensive: paths are normalized before any protection check, every handle is closed,
//! "insert a disk" boxes are suppressed while probing drives, and nothing ever deletes permanently except
//! `empty_recycle_bin` (which the UI confirms first).

use std::ffi::c_void;
use std::mem::{offset_of, size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::OnceLock;
use std::time::Duration;

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_Parent, CM_Request_Device_EjectW, SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces,
    SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW, CR_ACCESS_DENIED, CR_SUCCESS, DIGCF_DEVICEINTERFACE,
    DIGCF_PRESENT, PNP_VETO_TYPE, PNP_VetoTypeUnknown, SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
    SP_DEVINFO_DATA,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, GENERIC_READ, GENERIC_WRITE, HANDLE, HWND, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    BusType1394, BusTypeMmc, BusTypeSd, BusTypeUsb, CreateFileW, GetDriveTypeW, GetFileAttributesW, GetFullPathNameW,
    GetLogicalDrives, GetLongPathNameW, GetVolumeInformationW, GetVolumePathNameW, QueryDosDeviceW, SetVolumeLabelW,
    FILE_DEVICE_CD_ROM, FILE_SHARE_READ, FILE_SHARE_WRITE, INVALID_FILE_ATTRIBUTES, OPEN_EXISTING,
};
use windows_sys::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows_sys::Win32::System::Diagnostics::Debug::{SetThreadErrorMode, SEM_FAILCRITICALERRORS, SEM_NOOPENFILEERRORBOX};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    PropertyStandardQuery, StorageDeviceProperty, FSCTL_DISMOUNT_VOLUME, FSCTL_LOCK_VOLUME, GPT_ATTRIBUTE_PLATFORM_REQUIRED,
    GUID_DEVINTERFACE_CDROM, GUID_DEVINTERFACE_DISK, IOCTL_DISK_GET_PARTITION_INFO_EX, IOCTL_STORAGE_EJECT_MEDIA,
    IOCTL_STORAGE_GET_DEVICE_NUMBER, IOCTL_STORAGE_MEDIA_REMOVAL, IOCTL_STORAGE_QUERY_PROPERTY, PARTITION_INFORMATION_EX,
    PARTITION_INFORMATION_GPT, PARTITION_INFORMATION_MBR, PARTITION_STYLE_GPT, PARTITION_STYLE_MBR, PARTITION_STYLE_RAW,
    PREVENT_MEDIA_REMOVAL, STORAGE_DEVICE_NUMBER, STORAGE_PROPERTY_QUERY,
};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_LOCAL_MACHINE, KEY_ENUMERATE_SUB_KEYS,
    KEY_QUERY_VALUE, RRF_RT_REG_MULTI_SZ, RRF_RT_REG_SZ,
};
use windows_sys::Win32::System::SystemInformation::GetWindowsDirectoryW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Shell::{
    GetProfilesDirectoryW, SHEmptyRecycleBinW, SHFileOperationW, SHFormatDrive, SHGetKnownFolderPath,
    SHObjectProperties, SHQueryRecycleBinW, ShellExecuteExW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI,
    FOF_SILENT, FOF_WANTNUKEWARNING, FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Favorites,
    FOLDERID_LocalAppData, FOLDERID_LocalAppDataLow, FOLDERID_Music, FOLDERID_Pictures, FOLDERID_Profile,
    FOLDERID_ProgramData, FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX86, FOLDERID_Public, FOLDERID_RoamingAppData,
    FOLDERID_SavedGames, FOLDERID_SkyDrive, FOLDERID_Videos, FOLDERID_Windows, FO_DELETE, KF_FLAG_DONT_VERIFY,
    SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, SHERB_NOCONFIRMATION, SHERB_NOPROGRESSUI, SHERB_NOSOUND,
    SHFILEOPSTRUCTW, SHFMT_CANCEL, SHFMT_ERROR, SHFMT_ID_DEFAULT, SHFMT_NOFORMAT, SHOP_FILEPATH, SHQUERYRBINFO,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EnumThreadWindows, IsWindowVisible, MsgWaitForMultipleObjects, PeekMessageW, TranslateMessage,
    MSG, PM_REMOVE, QS_ALLINPUT, SW_SHOWNORMAL,
};

// GetDriveTypeW results (WindowsProgramming isn't an enabled windows-sys feature).
const DRIVE_UNKNOWN: u32 = 0;
const DRIVE_NO_ROOT_DIR: u32 = 1;
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_REMOTE: u32 = 4;
const DRIVE_CDROM: u32 = 5;
const DRIVE_RAMDISK: u32 = 6;

const ERROR_ACCESS_DENIED: u32 = 5;
const ERROR_CANCELLED: u32 = 1223;

// ================================================================== small shared helpers

pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// UTF-16 buffer up to its first NUL.
pub(crate) fn from_wide(buf: &[u16]) -> String {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}

/// Suppresses the "There is no disk in the drive" box (and friends) on this thread while alive.
pub(crate) struct QuietErrors(u32);

impl QuietErrors {
    pub(crate) fn new() -> Self {
        let mut old = 0u32;
        unsafe {
            SetThreadErrorMode(SEM_FAILCRITICALERRORS | SEM_NOOPENFILEERRORBOX, &mut old);
        }
        QuietErrors(old)
    }
}

impl Drop for QuietErrors {
    fn drop(&mut self) {
        unsafe {
            SetThreadErrorMode(self.0, null_mut());
        }
    }
}

/// COM (single-threaded apartment) for shell calls on this thread; undone on drop if we initialized it.
pub(crate) struct Com(bool);

impl Com {
    pub(crate) fn init() -> Self {
        let hr = unsafe { CoInitializeEx(null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32) };
        Com(hr >= 0)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// An owned Win32 handle, closed on drop.
pub(crate) struct Handle(pub(crate) HANDLE);

impl Handle {
    /// None for NULL / INVALID_HANDLE_VALUE.
    pub(crate) fn new(h: HANDLE) -> Option<Handle> {
        (!h.is_null() && h != INVALID_HANDLE_VALUE).then_some(Handle(h))
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| &s[prefix.len()..])
}

/// The path without "\\?\" so the shell and Explorer accept it; forward slashes become backslashes.
pub(crate) fn plain_path(p: &str) -> String {
    let p = p.trim().replace('/', "\\");
    if let Some(rest) = strip_prefix_ci(&p, r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    if let Some(rest) = strip_prefix_ci(&p, r"\\?\") {
        let b = rest.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            return rest.to_owned();
        }
    }
    p
}

fn full_path(p: &str) -> Option<String> {
    let w = wide(p);
    let mut cap = 512u32;
    for _ in 0..4 {
        let mut buf = vec![0u16; cap as usize];
        let n = unsafe { GetFullPathNameW(w.as_ptr(), cap, buf.as_mut_ptr(), null_mut()) };
        if n == 0 {
            return None;
        }
        if n < cap {
            return Some(from_wide(&buf));
        }
        cap = n + 1;
    }
    None
}

/// Absolute path in the "\\?\" form (no MAX_PATH limit), without a trailing NUL or trailing backslash
/// (except for a drive root, "\\?\C:\").
pub(crate) fn long_path(p: &str) -> Vec<u16> {
    let t = p.trim();
    let s = if t.starts_with(r"\\?\") || t.starts_with(r"\\.\") {
        t.to_owned()
    } else {
        let full = full_path(t).unwrap_or_else(|| t.replace('/', "\\"));
        if let Some(unc) = full.strip_prefix(r"\\") {
            format!(r"\\?\UNC\{unc}")
        } else {
            format!(r"\\?\{full}")
        }
    };
    let mut s = s.as_str();
    while s.len() > 4 && s.ends_with('\\') && !(s.len() == 7 && s.as_bytes()[5] == b':') {
        s = &s[..s.len() - 1];
    }
    s.encode_utf16().collect()
}

/// The file or folder exists (links are not followed; a link counts as existing).
pub(crate) fn exists(path: &str) -> bool {
    let mut w = long_path(path);
    w.push(0);
    unsafe { GetFileAttributesW(w.as_ptr()) != INVALID_FILE_ATTRIBUTES }
}

/// A Windows known folder ("Downloads"…), even if the user moved it.
pub(crate) fn known_folder(id: &windows_sys::core::GUID) -> Option<String> {
    unsafe {
        let mut p: *mut u16 = null_mut();
        let hr = SHGetKnownFolderPath(id, KF_FLAG_DONT_VERIFY as u32, null_mut(), &mut p);
        let out = if hr >= 0 && !p.is_null() {
            let mut n = 0usize;
            while n < 32_768 && *p.add(n) != 0 {
                n += 1;
            }
            Some(String::from_utf16_lossy(std::slice::from_raw_parts(p, n)))
        } else {
            None
        };
        if !p.is_null() {
            CoTaskMemFree(p as *const c_void);
        }
        out.filter(|s| !s.is_empty())
    }
}

pub(crate) fn windows_dir() -> String {
    let mut buf = [0u16; 512];
    let n = unsafe { GetWindowsDirectoryW(buf.as_mut_ptr(), buf.len() as u32) };
    if n > 0 && (n as usize) < buf.len() {
        return from_wide(&buf);
    }
    std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into())
}

/// The drive letter Windows runs from ('C').
pub(crate) fn system_drive() -> Option<char> {
    let w = windows_dir();
    let b = w.as_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':').then(|| (b[0] as char).to_ascii_uppercase())
}

fn reg_value(root: HKEY, key: &str, value: &str, kind: u32) -> Option<Vec<u16>> {
    let (k, v) = (wide(key), wide(value));
    let mut cb = 0u32;
    unsafe {
        if RegGetValueW(root, k.as_ptr(), v.as_ptr(), kind, null_mut(), null_mut(), &mut cb) != 0 {
            return None;
        }
        for _ in 0..3 {
            let mut buf = vec![0u16; cb as usize / 2 + 2];
            let mut len = (buf.len() * 2) as u32;
            let r = RegGetValueW(root, k.as_ptr(), v.as_ptr(), kind, null_mut(), buf.as_mut_ptr() as *mut c_void, &mut len);
            match r {
                0 => {
                    buf.truncate((len as usize / 2).min(buf.len()));
                    return Some(buf);
                }
                234 => cb = len, // ERROR_MORE_DATA: the value grew meanwhile
                _ => return None,
            }
        }
    }
    None
}

fn reg_string(root: HKEY, key: &str, value: &str) -> Option<String> {
    reg_value(root, key, value, RRF_RT_REG_SZ).map(|b| from_wide(&b))
}

fn reg_multi_sz(root: HKEY, key: &str, value: &str) -> Vec<String> {
    reg_value(root, key, value, RRF_RT_REG_MULTI_SZ)
        .map(|b| b.split(|&c| c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect())
        .unwrap_or_default()
}

pub(crate) fn reg_subkeys(root: HKEY, key: &str) -> Vec<String> {
    let k = wide(key);
    let mut out = Vec::new();
    unsafe {
        let mut h: HKEY = null_mut();
        if RegOpenKeyExW(root, k.as_ptr(), 0, KEY_ENUMERATE_SUB_KEYS | KEY_QUERY_VALUE, &mut h) != 0 {
            return out;
        }
        for i in 0..4096u32 {
            let mut name = [0u16; 256];
            let mut len = name.len() as u32;
            let r = RegEnumKeyExW(h, i, name.as_mut_ptr(), &mut len, null(), null_mut(), null_mut(), null_mut());
            if r != 0 {
                break;
            }
            out.push(String::from_utf16_lossy(&name[..(len as usize).min(name.len())]));
        }
        RegCloseKey(h);
    }
    out
}

// ================================================================== protected paths

/// A path split for comparisons: lowercase root ("c:", "\\server\share", "\\?\volume{…}") + lowercase parts,
/// with "\\?\", forward slashes, ".", "..", doubled separators, trailing dots/spaces and stream names resolved.
#[derive(Clone, Debug, PartialEq)]
struct NPath {
    root: String,
    parts: Vec<String>,
}

impl NPath {
    fn parse(path: &str) -> Option<NPath> {
        let lower = path.trim().replace('/', "\\").to_lowercase();
        if lower.is_empty() {
            return None;
        }
        let is_drive = |s: &str| {
            let b = s.as_bytes();
            b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b.len() == 2 || b[2] == b'\\')
        };
        let (root, rest, verbatim): (String, &str, bool);
        if lower.starts_with(r"\\?\") || lower.starts_with(r"\\.\") || lower.starts_with(r"\??\") {
            let r = &lower[4..];
            if let Some(unc) = r.strip_prefix(r"unc\") {
                let (ro, re) = Self::unc_root(unc)?;
                root = ro;
                rest = re;
            } else if is_drive(r) {
                root = r[..2].to_owned();
                rest = &r[2..];
            } else {
                let (first, re) = r.split_once('\\').unwrap_or((r, ""));
                if first.is_empty() {
                    return None;
                }
                root = format!(r"\\?\{first}");
                rest = re;
            }
            verbatim = true;
        } else if let Some(unc) = lower.strip_prefix(r"\\") {
            let (ro, re) = Self::unc_root(unc)?;
            root = ro;
            rest = re;
            verbatim = false;
        } else if is_drive(&lower) {
            root = lower[..2].to_owned();
            rest = &lower[2..];
            verbatim = false;
        } else {
            // Relative ("foo\bar") or drive-relative ("C:foo"): not something we can reason about.
            return None;
        }
        let mut parts: Vec<String> = Vec::new();
        for comp in rest.split('\\') {
            // Alternate data streams ("file::$DATA", "folder:stream") name the same file or folder.
            let comp = comp.split(':').next().unwrap_or("");
            match comp {
                "" | "." => continue,
                ".." => {
                    parts.pop();
                    continue;
                }
                _ => {}
            }
            // Win32 drops trailing dots and spaces from every component ("Windows. " is "Windows").
            let c = if verbatim { comp } else { comp.trim_end_matches(['.', ' ']) };
            if c.is_empty() || c == "." || c == ".." {
                // "...", ".. " and friends: ambiguous, so not something to reason about.
                return None;
            }
            parts.push(c.to_owned());
        }
        Some(NPath { root, parts })
    }

    /// "server\share\rest" -> ("\\server\share", "rest"). A bare server is a root too.
    fn unc_root(s: &str) -> Option<(String, &str)> {
        let mut it = s.splitn(3, '\\');
        let server = it.next().filter(|x| !x.is_empty())?;
        let share = it.next().unwrap_or("");
        let rest = it.next().unwrap_or("");
        if share.is_empty() {
            Some((format!(r"\\{server}"), ""))
        } else {
            Some((format!(r"\\{server}\{share}"), rest))
        }
    }

    /// `other` is this path or beneath it.
    fn contains(&self, other: &NPath) -> bool {
        self.root == other.root
            && other.parts.len() >= self.parts.len()
            && other.parts[..self.parts.len()] == self.parts[..]
    }
}

/// Folders at the root of any drive that are protected with everything beneath them.
const ROOT_SUBTREE: [&str; 7] = [
    "windows",
    "system volume information",
    "recovery",
    "boot",
    "efi",
    "config.msi",
    "documents and settings",
];

/// Entries at the root of any drive that are protected themselves (their contents may be cleaned).
const ROOT_ITEMS: [&str; 18] = [
    "program files",
    "program files (x86)",
    "programdata",
    "users",
    "pagefile.sys",
    "hiberfil.sys",
    "swapfile.sys",
    "bootmgr",
    "bootnxt",
    "bootsect.bak",
    "boot.ini",
    "ntldr",
    "ntdetect.com",
    "dumpstack.log",
    "dumpstack.log.tmp",
    "perflogs",
    "inetpub",
    "onedrivetemp",
];

/// Top-level entries of a user profile that are protected themselves.
const USER_TOP: [&str; 27] = [
    "desktop",
    "documents",
    "downloads",
    "pictures",
    "videos",
    "music",
    "appdata",
    "favorites",
    "contacts",
    "links",
    "saved games",
    "searches",
    "3d objects",
    "dropbox",
    "google drive",
    "my documents",
    "application data",
    "local settings",
    "cookies",
    "nethood",
    "printhood",
    "recent",
    "sendto",
    "start menu",
    "templates",
    "creative cloud files",
    "box",
];

struct Rules {
    /// The running Windows folder(s): protected with everything beneath, except the contents of its Temp folder.
    windows: Vec<NPath>,
    /// Protected themselves (known folders, Program Files, ProgramData, profile roots…).
    exact: Vec<NPath>,
    /// Protected with everything beneath.
    subtree: Vec<NPath>,
    /// Folders holding user profiles (C:\Users): every child is a profile root.
    profile_dirs: Vec<NPath>,
    /// Every user's profile root, wherever it lives.
    profile_roots: Vec<NPath>,
}

fn rules() -> &'static Rules {
    static R: OnceLock<Rules> = OnceLock::new();
    R.get_or_init(load_rules)
}

fn load_rules() -> Rules {
    let parse_all = |v: Vec<Option<String>>| -> Vec<NPath> {
        let mut out: Vec<NPath> = Vec::new();
        for p in v.into_iter().flatten() {
            if let Some(n) = NPath::parse(&p) {
                if !n.parts.is_empty() && !out.contains(&n) {
                    out.push(n);
                }
            }
        }
        out
    };
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let windows = parse_all(vec![Some(windows_dir()), env("SystemRoot"), env("windir"), known_folder(&FOLDERID_Windows)]);

    let program_files = known_folder(&FOLDERID_ProgramFiles).or_else(|| env("ProgramFiles"));
    let program_files_x86 = known_folder(&FOLDERID_ProgramFilesX86).or_else(|| env("ProgramFiles(x86)"));
    let program_data = known_folder(&FOLDERID_ProgramData).or_else(|| env("ProgramData"));
    let join = |base: &Option<String>, rel: &str| base.as_ref().map(|b| format!(r"{}\{rel}", b.trim_end_matches('\\')));

    let mut exact_src = vec![
        program_files.clone(),
        program_files_x86.clone(),
        env("ProgramW6432"),
        program_data.clone(),
        env("ALLUSERSPROFILE"),
        known_folder(&FOLDERID_Public),
        env("PUBLIC"),
        known_folder(&FOLDERID_Desktop),
        known_folder(&FOLDERID_Documents),
        known_folder(&FOLDERID_Downloads),
        known_folder(&FOLDERID_Pictures),
        known_folder(&FOLDERID_Videos),
        known_folder(&FOLDERID_Music),
        known_folder(&FOLDERID_Favorites),
        known_folder(&FOLDERID_SavedGames),
        known_folder(&FOLDERID_SkyDrive),
        known_folder(&FOLDERID_LocalAppData),
        known_folder(&FOLDERID_LocalAppDataLow),
        known_folder(&FOLDERID_RoamingAppData),
        env("LOCALAPPDATA"),
        env("APPDATA"),
        env("OneDrive"),
        env("OneDriveConsumer"),
        env("OneDriveCommercial"),
        join(&program_files, "Common Files"),
        join(&program_files_x86, "Common Files"),
        join(&program_data, "Microsoft"),
        join(&program_data, r"Microsoft\Windows"),
        join(&program_data, r"Microsoft\Windows\Start Menu"),
        join(&program_data, r"Microsoft\Windows\WER"),
        join(&program_data, "Packages"),
    ];
    let mut profile_dirs_src = Vec::new();
    {
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        if unsafe { GetProfilesDirectoryW(buf.as_mut_ptr(), &mut len) } != 0 {
            profile_dirs_src.push(Some(from_wide(&buf)));
        }
    }
    let profile_list = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList";
    profile_dirs_src.push(reg_string(HKEY_LOCAL_MACHINE, profile_list, "ProfilesDirectory"));
    let mut roots_src = vec![known_folder(&FOLDERID_Profile), env("USERPROFILE")];
    for sid in reg_subkeys(HKEY_LOCAL_MACHINE, profile_list) {
        roots_src.push(reg_string(HKEY_LOCAL_MACHINE, &format!(r"{profile_list}\{sid}"), "ProfileImagePath"));
    }
    for name in ["Default", "Public"] {
        roots_src.push(reg_string(HKEY_LOCAL_MACHINE, profile_list, name));
    }
    exact_src.extend(roots_src.iter().cloned());
    let subtree_src = vec![
        join(&program_files, "WindowsApps"),
        join(&program_files, "Windows Defender"),
        join(&program_files, "Windows Defender Advanced Threat Protection"),
        join(&program_data, r"Microsoft\Crypto"),
        join(&program_data, r"Microsoft\Protect"),
        join(&program_data, r"Microsoft\Windows Defender"),
        join(&program_data, r"Microsoft\Windows Defender Advanced Threat Protection"),
    ];
    Rules {
        windows,
        exact: parse_all(exact_src),
        subtree: parse_all(subtree_src),
        profile_dirs: parse_all(profile_dirs_src),
        profile_roots: parse_all(roots_src),
    }
}

/// `rel` is relative to a user's profile root (non-empty).
fn user_rel_protected(rel: &[String]) -> bool {
    let a = rel[0].as_str();
    match rel.len() {
        1 => {
            USER_TOP.contains(&a)
                || a.starts_with("onedrive")
                || a.starts_with("ntuser")
                || a.starts_with("icloud")
                || a.starts_with("usrclass")
        }
        2 => a == "appdata" && matches!(rel[1].as_str(), "local" | "roaming" | "locallow"),
        3 => {
            a == "appdata"
                && matches!(
                    (rel[1].as_str(), rel[2].as_str()),
                    ("local", "microsoft" | "temp" | "packages" | "programs")
                        | ("roaming", "microsoft")
                        | ("locallow", "microsoft")
                )
        }
        4 => {
            a == "appdata" && matches!(rel[1].as_str(), "local" | "roaming") && rel[2] == "microsoft" && rel[3] == "windows"
        }
        _ => false,
    }
}

/// The part of `n` below its user profile root ("Documents\x"), if it lies inside a profile.
fn profile_relative<'a>(n: &'a NPath, r: &Rules) -> Option<&'a [String]> {
    let p = &n.parts;
    if p.len() >= 2 && p[0] == "users" {
        return Some(&p[2..]);
    }
    if let Some(d) = r.profile_dirs.iter().find(|d| d.contains(n) && p.len() > d.parts.len()) {
        return Some(&p[d.parts.len() + 1..]);
    }
    r.profile_roots.iter().find(|d| d.contains(n)).map(|d| &p[d.parts.len()..])
}

fn protected_np(n: &NPath, r: &Rules) -> bool {
    let p = &n.parts;
    // Roots of drives, shares and volumes.
    if p.is_empty() {
        return true;
    }
    // Device namespace paths other than volumes (\\.\PhysicalDrive0, \\?\GLOBALROOT\…) are never files to delete.
    if n.root.starts_with(r"\\?\") && !n.root.starts_with(r"\\?\volume{") {
        return true;
    }
    // The running Windows: everything beneath, except what's inside Windows\Temp.
    for w in &r.windows {
        if w.contains(n) {
            let rel = &p[w.parts.len()..];
            return !(rel.len() >= 2 && rel[0] == "temp");
        }
    }
    // Well-known entries at the root of any drive.
    let first = p[0].as_str();
    if first.starts_with('$') || ROOT_SUBTREE.contains(&first) {
        return true;
    }
    if p.len() == 1 && ROOT_ITEMS.contains(&first) {
        return true;
    }
    // Profiles: "<any drive>\Users\<name>", the real profiles folder, and every known profile root.
    let profile_rel = |rel: &[String]| rel.len() <= 1 || user_rel_protected(&rel[1..]);
    if first == "users" && profile_rel(&p[1..]) {
        return true;
    }
    if r.profile_dirs.iter().any(|d| d.contains(n) && profile_rel(&p[d.parts.len()..])) {
        return true;
    }
    if r
        .profile_roots
        .iter()
        .any(|d| d.contains(n) && (p.len() == d.parts.len() || user_rel_protected(&p[d.parts.len()..])))
    {
        return true;
    }
    if r.exact.iter().any(|e| e == n) {
        return true;
    }
    r.subtree.iter().any(|s| s.contains(n))
}

/// Expands 8.3 short names ("PROGRA~1") of an existing path.
pub(super) fn long_name(path: &str) -> Option<String> {
    let w = wide(path.trim());
    let mut cap = 1024u32;
    for _ in 0..3 {
        let mut buf = vec![0u16; cap as usize];
        let n = unsafe { GetLongPathNameW(w.as_ptr(), buf.as_mut_ptr(), cap) };
        if n == 0 {
            return None;
        }
        if n < cap {
            return Some(from_wide(&buf));
        }
        cap = n + 1;
    }
    None
}

/// Where tests make their files: GLASSBOX_TEST_SCRATCH if set, else the temp folder. By its long name, because Windows
/// shortens the temp folder of users with long names, and the guards here refuse short names.
#[cfg(test)]
pub fn test_folder() -> std::path::PathBuf {
    let base = std::env::var_os("GLASSBOX_TEST_SCRATCH").map_or_else(std::env::temp_dir, std::path::PathBuf::from);
    long_name(&base.to_string_lossy()).map_or(base, std::path::PathBuf::from)
}

/// On a network share or a mapped network drive. Answered locally (GetDriveTypeW doesn't touch the network,
/// even for a drive whose server is unreachable).
fn is_remote(n: &NPath) -> bool {
    if n.root.starts_with(r"\\") {
        // "\\server\share"; "\\?\Volume{…}" and other "\\?\" roots are local.
        return !n.root.starts_with(r"\\?\");
    }
    let b = n.root.as_bytes();
    b.len() == 2 && b[1] == b':' && b[0].is_ascii_alphabetic() && drive_type(b[0] as char) == DRIVE_REMOTE
}

/// A volume mounted in a folder: GetVolumePathName returns the path itself. Local paths only: for a network
/// path GetVolumePathName queries the server for every prefix (and blocks for ~20 s when it's unreachable).
fn is_mount_point(path: &str, n: &NPath) -> bool {
    if is_remote(n) {
        return false;
    }
    let w = wide(&plain_path(path));
    let mut buf = [0u16; 1024];
    if unsafe { GetVolumePathNameW(w.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } == 0 {
        return false;
    }
    NPath::parse(&from_wide(&buf)).is_some_and(|v| v == *n)
}

fn has_short_name(n: &NPath) -> bool {
    n.parts.iter().any(|c| c.as_bytes().windows(2).any(|w| w[0] == b'~' && w[1].is_ascii_digit()))
}

/// `n` is a critical folder or one of its ancestors (removing `n` would take that folder with it).
fn holds_protected(n: &NPath, r: &Rules) -> bool {
    r.windows
        .iter()
        .chain(&r.exact)
        .chain(&r.subtree)
        .chain(&r.profile_dirs)
        .chain(&r.profile_roots)
        .any(|c| n.contains(c))
}

/// The lexical protection test: `n` itself is protected, or it contains something that is
/// (a known folder or profile moved to "D:\Data\Documents" makes "D:\Data" protected too).
fn protected_by(n: &NPath, r: &Rules) -> bool {
    protected_np(n, r) || holds_protected(n, r)
}

/// True for paths that must never be deleted (drive roots, Windows, Program Files, user profile roots…, and
/// every folder that contains one of them). No network I/O: cheap enough to call while drawing a frame.
pub fn is_protected(path: &str) -> bool {
    let _q = QuietErrors::new();
    let Some(mut n) = NPath::parse(path) else {
        return true;
    };
    // 8.3 aliases ("C:\PROGRA~1") must be compared by their real names.
    if has_short_name(&n) {
        // Resolving a short name on a network drive means a round trip to the server: refuse instead.
        if is_remote(&n) {
            return true;
        }
        match long_name(path).and_then(|l| NPath::parse(&l)) {
            Some(m) => n = m,
            // Can't resolve it (it doesn't exist): refuse rather than guess.
            None => return true,
        }
    }
    protected_by(&n, rules()) || is_mount_point(path, &n)
}

/// True when emptying this folder would be dangerous: drive roots and any folder that is (or contains) Windows,
/// Program Files, the Users folder, a user profile or a user's own folders. Cleanup never works inside such roots.
pub(crate) fn unsafe_to_empty(path: &str) -> bool {
    let Some(n) = NPath::parse(path) else {
        return true;
    };
    if n.parts.is_empty() || has_short_name(&n) || (n.root.starts_with(r"\\?\") && !n.root.starts_with(r"\\?\volume{")) {
        return true;
    }
    let first = n.parts[0].as_str();
    if n.parts.len() == 1 && (ROOT_ITEMS.contains(&first) || ROOT_SUBTREE.contains(&first) || first.starts_with('$')) {
        return true;
    }
    if first == "users" && n.parts.len() <= 2 {
        return true;
    }
    let r = rules();
    // A profile root or one of its own folders (Documents, Desktop, AppData…), except AppData\Local\Temp.
    if let Some(rel) = profile_relative(&n, r) {
        let is_temp = rel.len() == 3 && rel[0] == "appdata" && rel[1] == "local" && rel[2] == "temp";
        if rel.is_empty() || (user_rel_protected(rel) && !is_temp) {
            return true;
        }
    }
    // `n` is a critical folder or one of its ancestors.
    holds_protected(&n, r)
}

// ================================================================== shell launching

/// ShellExecuteEx without error UI (COM initialized on this thread). Blocks until the launch completes.
pub(crate) fn shell_execute(verb: &str, file: &str, params: Option<&str>) -> Result<(), String> {
    let _com = Com::init();
    let (v, f) = (wide(verb), wide(file));
    let p = params.map(wide);
    let mut info: SHELLEXECUTEINFOW = unsafe { zeroed() };
    info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI;
    info.lpVerb = v.as_ptr();
    info.lpFile = f.as_ptr();
    info.lpParameters = p.as_ref().map_or(null(), |p| p.as_ptr());
    info.nShow = SW_SHOWNORMAL;
    if unsafe { ShellExecuteExW(&mut info) } != 0 {
        return Ok(());
    }
    let err = unsafe { GetLastError() };
    Err(match err {
        ERROR_CANCELLED => "Cancelled.".into(),
        2 | 3 => format!("Windows couldn't find \u{201c}{file}\u{201d}."),
        ERROR_ACCESS_DENIED => format!("Access to \u{201c}{file}\u{201d} was denied."),
        1155 => format!("No app is set up to open \u{201c}{file}\u{201d}."),
        e => format!("Windows couldn't open \u{201c}{file}\u{201d} (error {e})."),
    })
}

fn spawn_shell(verb: &'static str, file: String, params: Option<String>) {
    let _ = std::thread::Builder::new().name("glassbox-shell".into()).spawn(move || {
        let _ = shell_execute(verb, &file, params.as_deref());
    });
}

/// Extensions that would run something if "opened"; for those, open() shows the file in Explorer instead.
fn is_runnable(path: &str) -> bool {
    const RUN: [&str; 16] =
        ["exe", "com", "bat", "cmd", "msi", "msp", "ps1", "vbs", "vbe", "js", "jse", "wsf", "wsh", "scr", "pif", "lnk"];
    let name = path.rsplit(['\\', '/']).next().unwrap_or("");
    name.rsplit_once('.').is_some_and(|(_, ext)| RUN.iter().any(|r| r.eq_ignore_ascii_case(ext)))
}

/// Open a folder (or drive root) in Explorer.
pub fn open(path: &str) {
    let p = plain_path(path);
    if p.is_empty() {
        return;
    }
    if is_runnable(&p) {
        reveal(&p);
        return;
    }
    spawn_shell("open", p, None);
}

/// Opens a folder in Explorer, and nothing but a folder: without the backslash at the end, Windows would rather
/// start a program or shortcut of the same name beside it.
pub fn open_folder(path: &str) -> Result<(), String> {
    let p = plain_path(path);
    if !std::path::Path::new(&p).is_dir() {
        return Err(format!("\u{201c}{p}\u{201d} isn't a folder (any more)."));
    }
    shell_execute("open", &format!("{}\\", p.trim_end_matches('\\')), None)
}

/// Open Explorer with the item selected.
pub fn reveal(path: &str) {
    let p = plain_path(path);
    if !p.is_empty() {
        crate::win::open_location(&p);
    }
}

unsafe extern "system" fn visible_window(hwnd: HWND, found: isize) -> windows_sys::core::BOOL {
    unsafe {
        if IsWindowVisible(hwnd) != 0 {
            *(found as *mut bool) = true;
            return 0;
        }
    }
    1
}

fn thread_has_visible_window() -> bool {
    let mut found = false;
    unsafe {
        EnumThreadWindows(GetCurrentThreadId(), Some(visible_window), &mut found as *mut bool as isize);
    }
    found
}

/// Show the Windows Properties dialog for a drive, folder or file.
pub fn properties(hwnd: Option<isize>, path: &str) {
    let p = plain_path(path);
    if p.is_empty() {
        return;
    }
    let owner = hwnd.unwrap_or(0);
    let _ = std::thread::Builder::new().name("glassbox-properties".into()).spawn(move || {
        let _com = Com::init();
        let w = wide(&p);
        let ok = unsafe { SHObjectProperties(owner as HWND, SHOP_FILEPATH as u32, w.as_ptr(), null()) };
        if ok == 0 {
            return;
        }
        // If the sheet lives on this thread, keep pumping messages until it closes (an exiting thread would take
        // the dialog with it). When the shell runs it on a thread of its own, this ends after about a second.
        let started = std::time::Instant::now();
        let mut idle = 0u32;
        loop {
            unsafe {
                MsgWaitForMultipleObjects(0, null(), 0, 250, QS_ALLINPUT);
                let mut msg: MSG = zeroed();
                while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            if thread_has_visible_window() {
                idle = 0;
            } else {
                idle += 1;
                if idle >= 4 && started.elapsed() > Duration::from_secs(1) {
                    break;
                }
            }
        }
    });
}

/// Open "Optimize Drives" (defrag / TRIM).
pub fn optimize() {
    spawn_shell("open", "dfrgui.exe".into(), None);
}

/// Open Disk Management.
pub fn disk_management() {
    spawn_shell("open", "mmc.exe".into(), Some("diskmgmt.msc".into()));
}

/// Open Settings › System › Storage.
pub fn storage_settings() {
    spawn_shell("open", "ms-settings:storagesense".into(), None);
}

// ================================================================== drives: probing helpers

fn drive_letter(c: char) -> Option<char> {
    c.is_ascii_alphabetic().then(|| c.to_ascii_uppercase())
}

fn drive_present(l: char) -> bool {
    let bit = (l as u8 - b'A') as u32;
    unsafe { GetLogicalDrives() & (1 << bit) != 0 }
}

fn drive_type(l: char) -> u32 {
    let root = wide(&format!("{l}:\\"));
    unsafe { GetDriveTypeW(root.as_ptr()) }
}

/// Drive letters holding an active page file (from the memory manager's own list).
fn page_file_drives() -> Vec<char> {
    let key = r"SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management";
    let mut out: Vec<char> = Vec::new();
    for entry in reg_multi_sz(HKEY_LOCAL_MACHINE, key, "ExistingPageFiles") {
        if let Some(l) = letter_of_page_file(&entry) {
            if !out.contains(&l) {
                out.push(l);
            }
        }
    }
    out
}

/// "\??\C:\pagefile.sys" -> 'C'.
fn letter_of_page_file(entry: &str) -> Option<char> {
    let i = entry.find(':')?;
    let c = entry[..i].chars().last()?;
    drive_letter(c)
}

/// The drive holds Windows' page, hibernation or swap file.
fn holds_system_files(l: char) -> bool {
    if page_file_drives().contains(&l) {
        return true;
    }
    ["pagefile.sys", "hiberfil.sys", "swapfile.sys"].iter().any(|f| {
        let w = wide(&format!("{l}:\\{f}"));
        unsafe { GetFileAttributesW(w.as_ptr()) != INVALID_FILE_ATTRIBUTES }
    })
}

fn running_from(l: char) -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.to_str().map(plain_path))
        .and_then(|p| p.chars().next())
        .is_some_and(|c| c.eq_ignore_ascii_case(&l))
}

/// What a volume's partition is, as far as formatting goes.
#[derive(Debug, PartialEq)]
enum PartCheck {
    /// An ordinary data partition (or a disk with no partition table at all).
    Data,
    /// A partition Windows or the firmware needs to start or recover ("EFI system", "recovery"…).
    Special(&'static str),
    /// Windows didn't say.
    Unknown,
}

const GPT_EFI_SYSTEM: u128 = 0xc12a7328_f81f_11d2_ba4b_00a0c93ec93b;
const GPT_MS_RESERVED: u128 = 0xe3c9e316_0b5c_4db8_817d_f92df00215ae;
const GPT_MS_RECOVERY: u128 = 0xde94bba4_06d1_4d40_a16a_bfd50179d6ac;
const MBR_EFI_SYSTEM: u8 = 0xEF;
const MBR_MS_RECOVERY: u8 = 0x27;

fn guid_u128(g: &windows_sys::core::GUID) -> u128 {
    ((g.data1 as u128) << 96) | ((g.data2 as u128) << 80) | ((g.data3 as u128) << 64) | u64::from_be_bytes(g.data4) as u128
}

/// A `T` at byte `at` of `b` (unaligned), if it fits.
fn read_at<T: Copy>(b: &[u8], at: usize) -> Option<T> {
    (at.checked_add(size_of::<T>())? <= b.len()).then(|| unsafe { std::ptr::read_unaligned(b.as_ptr().add(at) as *const T) })
}

/// Classifies the PARTITION_INFORMATION_EX bytes IOCTL_DISK_GET_PARTITION_INFO_EX returned (fields are read one
/// by one: the struct has BOOLEANs, which aren't safe to read as Rust bools).
fn classify_partition(b: &[u8]) -> PartCheck {
    let Some(style) = read_at::<i32>(b, offset_of!(PARTITION_INFORMATION_EX, PartitionStyle)) else {
        return PartCheck::Unknown;
    };
    let u = offset_of!(PARTITION_INFORMATION_EX, Anonymous);
    match style {
        PARTITION_STYLE_GPT => {
            let ty = read_at::<windows_sys::core::GUID>(b, u + offset_of!(PARTITION_INFORMATION_GPT, PartitionType));
            let attrs = read_at::<u64>(b, u + offset_of!(PARTITION_INFORMATION_GPT, Attributes));
            let (Some(ty), Some(attrs)) = (ty, attrs) else {
                return PartCheck::Unknown;
            };
            match guid_u128(&ty) {
                GPT_EFI_SYSTEM => PartCheck::Special("EFI system"),
                GPT_MS_RECOVERY => PartCheck::Special("recovery"),
                GPT_MS_RESERVED => PartCheck::Special("Microsoft reserved"),
                // OEM tools and other partitions the platform says it can't work without.
                _ if attrs & GPT_ATTRIBUTE_PLATFORM_REQUIRED != 0 => PartCheck::Special("system-required"),
                _ => PartCheck::Data,
            }
        }
        PARTITION_STYLE_MBR => match read_at::<u8>(b, u + offset_of!(PARTITION_INFORMATION_MBR, PartitionType)) {
            Some(MBR_EFI_SYSTEM) => PartCheck::Special("EFI system"),
            Some(MBR_MS_RECOVERY) => PartCheck::Special("recovery"),
            Some(_) => PartCheck::Data,
            None => PartCheck::Unknown,
        },
        // No partition table ("superfloppy" media): nothing there can be an EFI or recovery partition.
        PARTITION_STYLE_RAW => PartCheck::Data,
        _ => PartCheck::Unknown,
    }
}

/// The partition behind a volume device ("\\.\E:", "\\?\Volume{…}"). No access rights needed (FILE_ANY_ACCESS).
fn partition_check(device: &str) -> PartCheck {
    let Some(h) = open_device(device, 0) else {
        return PartCheck::Unknown;
    };
    let mut buf = [0u64; size_of::<PARTITION_INFORMATION_EX>().div_ceil(8) + 1];
    let cap = (buf.len() * 8) as u32;
    match ioctl(&h, IOCTL_DISK_GET_PARTITION_INFO_EX, null(), 0, buf.as_mut_ptr() as *mut c_void, cap) {
        Some(n) => {
            let n = (n as usize).min(buf.len() * 8);
            let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, n) };
            classify_partition(bytes)
        }
        None => PartCheck::Unknown,
    }
}

/// The NT device behind a DOS device name ("E:" or "Volume{…}") -> "\Device\HarddiskVolume3".
fn nt_device(dos: &str) -> Option<String> {
    let w = wide(dos);
    let mut buf = [0u16; 1024];
    let n = unsafe { QueryDosDeviceW(w.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
    (n > 0).then(|| from_wide(&buf)).filter(|s| !s.is_empty())
}

/// The volume is the system partition this PC started from (where the boot manager lives: the EFI system
/// partition, or "System Reserved" on BIOS PCs). Windows records it at every boot.
fn is_boot_partition(dos: &str) -> bool {
    let Some(sys) = reg_string(HKEY_LOCAL_MACHINE, r"SYSTEM\Setup", "SystemPartition") else {
        return false;
    };
    nt_device(dos).is_some_and(|d| d.eq_ignore_ascii_case(sys.trim()))
}

/// The drive holds Windows Boot Manager files (a boot partition of this or another Windows installation).
fn holds_boot_files(l: char) -> bool {
    ["bootmgr", r"Boot\BCD", r"EFI\Microsoft\Boot\BCD"].iter().any(|f| {
        let w = wide(&format!("{l}:\\{f}"));
        unsafe { GetFileAttributesW(w.as_ptr()) != INVALID_FILE_ATTRIBUTES }
    })
}

/// Why Glassbox refuses to open the Format dialog for this drive (None = allowed).
pub(crate) fn format_refusal(letter: char) -> Option<String> {
    let Some(l) = drive_letter(letter) else {
        return Some("That isn't a drive letter.".into());
    };
    let _q = QuietErrors::new();
    if !drive_present(l) {
        return Some(format!("Drive {l}: isn't connected."));
    }
    if system_drive() == Some(l) {
        return Some(format!("{l}: holds Windows, so it can't be formatted while Windows is running from it."));
    }
    match drive_type(l) {
        DRIVE_REMOTE => return Some(format!("{l}: is a network drive; it can only be formatted on the PC that shares it.")),
        DRIVE_UNKNOWN | DRIVE_NO_ROOT_DIR => return Some(format!("Drive {l}: isn't connected.")),
        _ => {}
    }
    match partition_check(&format!(r"\\.\{l}:")) {
        PartCheck::Data => {}
        PartCheck::Special(kind) => {
            return Some(format!("{l}: is the {kind} partition your PC needs to start or recover, so Glassbox won't format it."));
        }
        PartCheck::Unknown => {
            return Some(format!("Glassbox couldn't tell what kind of partition {l}: is, so it won't format it."));
        }
    }
    // Boot files on an internal disk mean another Windows can start from it. On USB sticks and SD cards they
    // are normal (every Windows install stick has them), and wiping those sticks is a common, legitimate job.
    let internal = drive_type(l) == DRIVE_FIXED
        && !matches!(bus_type(l), Some(b) if b == BusTypeUsb || b == BusType1394 || b == BusTypeSd || b == BusTypeMmc);
    if is_boot_partition(&format!("{l}:")) || (internal && holds_boot_files(l)) {
        return Some(format!("{l}: holds the files Windows starts from, so Glassbox won't format it."));
    }
    if holds_system_files(l) {
        return Some(format!("{l}: holds the Windows page file, so it can't be formatted."));
    }
    if running_from(l) {
        return Some(format!("Glassbox is running from {l}:, so it can't format it."));
    }
    None
}

/// Windows' own Format dialog for a drive. Refuses the system drive, EFI/recovery partitions, boot partitions
/// and drives holding the page file.
pub fn format_dialog(hwnd: Option<isize>, letter: char) -> Result<(), String> {
    if let Some(why) = format_refusal(letter) {
        return Err(why);
    }
    // The Format dialog must have an owner window.
    let Some(owner) = hwnd.filter(|h| *h != 0) else {
        return Err("The Format dialog needs the Glassbox window; try again.".into());
    };
    let Some(l) = drive_letter(letter) else {
        return Err("That isn't a drive letter.".into());
    };
    let _com = Com::init();
    let r = unsafe { SHFormatDrive(owner as HWND, (l as u8 - b'A') as u32, SHFMT_ID_DEFAULT, 0) };
    match r {
        SHFMT_CANCEL => Ok(()),
        SHFMT_NOFORMAT => Err(format!("Windows can't format {l}:.")),
        SHFMT_ERROR => Err(format!("{l}: wasn't formatted.")),
        _ => Ok(()),
    }
}

/// "E", "E:", "E:\" -> "E:\"; folder mount points and "\\?\Volume{…}\" get a trailing backslash.
fn volume_root(root: &str) -> Option<String> {
    let r = root.trim().replace('/', "\\");
    let b = r.as_bytes();
    let letter_only = !b.is_empty()
        && b[0].is_ascii_alphabetic()
        && (b.len() == 1 || (b[1] == b':' && (b.len() == 2 || (b.len() == 3 && b[2] == b'\\'))));
    if letter_only {
        return Some(format!("{}:\\", (b[0] as char).to_ascii_uppercase()));
    }
    if r.len() > 3 && NPath::parse(&r).is_some() {
        let mut s = r;
        if !s.ends_with('\\') {
            s.push('\\');
        }
        return Some(s);
    }
    None
}

/// (label, file system) of a mounted volume.
fn volume_info(root: &str) -> Option<(String, String)> {
    let w = wide(root);
    let mut name = [0u16; 261];
    let mut fs = [0u16; 261];
    let ok = unsafe {
        GetVolumeInformationW(
            w.as_ptr(),
            name.as_mut_ptr(),
            name.len() as u32,
            null_mut(),
            null_mut(),
            null_mut(),
            fs.as_mut_ptr(),
            fs.len() as u32,
        )
    };
    (ok != 0).then(|| (from_wide(&name), from_wide(&fs)))
}

fn label_limit(fs: &str) -> usize {
    match fs.to_ascii_uppercase().as_str() {
        "FAT" | "FAT32" => 11,
        "EXFAT" => 15,
        _ => 32,
    }
}

/// Rename a volume ("C:\\" -> label).
pub fn set_label(root: &str, label: &str) -> Result<(), String> {
    let _q = QuietErrors::new();
    let Some(root) = volume_root(root) else {
        return Err("That isn't a drive.".into());
    };
    let label = label.trim();
    if label.chars().any(char::is_control) {
        return Err("A drive name can't contain control characters.".into());
    }
    let Some((current, fs)) = volume_info(&root) else {
        let w = wide(&root);
        return Err(match unsafe { GetDriveTypeW(w.as_ptr()) } {
            DRIVE_UNKNOWN | DRIVE_NO_ROOT_DIR => "That drive isn't connected.".into(),
            _ => "The drive isn't ready.".into(),
        });
    };
    let max = label_limit(&fs);
    if label.encode_utf16().count() > max {
        return Err(format!("That name is too long; {fs} drives allow {max} characters."));
    }
    if fs.to_ascii_uppercase().starts_with("FAT") && label.chars().any(|c| "*?./\\|,;:+=<>[]\"".contains(c)) {
        return Err("FAT drive names can't contain * ? . , ; : / \\ | + = < > [ ] or quotes.".into());
    }
    if current == label {
        return Ok(());
    }
    set_label_raw(&root, label)
}

/// SetVolumeLabelW with friendly errors (no "unchanged" shortcut).
pub(crate) fn set_label_raw(root: &str, label: &str) -> Result<(), String> {
    let r = wide(root);
    let l = wide(label);
    let ok = unsafe { SetVolumeLabelW(r.as_ptr(), if label.is_empty() { null() } else { l.as_ptr() }) };
    if ok != 0 {
        return Ok(());
    }
    Err(match unsafe { GetLastError() } {
        ERROR_ACCESS_DENIED => "Renaming this drive needs administrator rights.".into(),
        19 => "This drive is write-protected.".into(),
        21 => "The drive isn't ready.".into(),
        3 | 15 => "That drive wasn't found.".into(),
        123 => "That name contains characters this drive doesn't allow.".into(),
        154 => "That name is too long for this drive.".into(),
        e => format!("Windows couldn't rename the drive (error {e})."),
    })
}

// ================================================================== eject

enum EjectPlan {
    /// Optical drive: open the tray.
    Media,
    /// Removable / USB device: ask Plug and Play to stop it (like "Safely Remove Hardware").
    Device,
}

fn open_device(path: &str, access: u32) -> Option<Handle> {
    let w = wide(path);
    let h = unsafe {
        CreateFileW(w.as_ptr(), access, FILE_SHARE_READ | FILE_SHARE_WRITE, null(), OPEN_EXISTING, 0, null_mut())
    };
    Handle::new(h)
}

fn ioctl(h: &Handle, code: u32, input: *const c_void, in_len: u32, output: *mut c_void, out_len: u32) -> Option<u32> {
    let mut ret = 0u32;
    let ok = unsafe { DeviceIoControl(h.0, code, input, in_len, output, out_len, &mut ret, null_mut()) };
    (ok != 0).then_some(ret)
}

/// The bus a volume's disk hangs off (STORAGE_BUS_TYPE), from the storage stack.
fn bus_type(l: char) -> Option<i32> {
    let h = open_device(&format!(r"\\.\{l}:"), 0)?;
    let q = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut buf = [0u64; 128];
    let n = ioctl(
        &h,
        IOCTL_STORAGE_QUERY_PROPERTY,
        &q as *const _ as *const c_void,
        size_of::<STORAGE_PROPERTY_QUERY>() as u32,
        buf.as_mut_ptr() as *mut c_void,
        (buf.len() * 8) as u32,
    )?;
    // STORAGE_DEVICE_DESCRIPTOR.BusType sits at byte offset 28.
    if n < 32 {
        return None;
    }
    let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, 32) };
    Some(i32::from_le_bytes([bytes[28], bytes[29], bytes[30], bytes[31]]))
}

fn eject_plan(letter: char) -> Result<(char, EjectPlan), String> {
    let Some(l) = drive_letter(letter) else {
        return Err("That isn't a drive letter.".into());
    };
    if !drive_present(l) {
        return Err(format!("Drive {l}: isn't connected."));
    }
    if system_drive() == Some(l) {
        return Err(format!("{l}: holds Windows and can't be ejected."));
    }
    match drive_type(l) {
        DRIVE_CDROM => Ok((l, EjectPlan::Media)),
        DRIVE_REMOVABLE => Ok((l, EjectPlan::Device)),
        DRIVE_FIXED => {
            if holds_system_files(l) {
                return Err(format!("{l}: holds the Windows page file and can't be ejected."));
            }
            match bus_type(l) {
                Some(b) if b == BusTypeUsb || b == BusType1394 || b == BusTypeSd || b == BusTypeMmc => {
                    Ok((l, EjectPlan::Device))
                }
                _ => Err(format!("{l}: is an internal drive. Only removable and USB drives can be ejected.")),
            }
        }
        DRIVE_REMOTE => Err(format!("{l}: is a network drive; disconnect it from File Explorer instead.")),
        DRIVE_RAMDISK => Err(format!("{l}: is a RAM disk and can't be ejected.")),
        _ => Err(format!("Drive {l}: isn't connected.")),
    }
}

/// Why Glassbox won't eject this drive (None = it will try). Test hook; `eject` applies the same checks.
#[cfg(test)]
pub(crate) fn eject_refusal(letter: char) -> Option<String> {
    let _q = QuietErrors::new();
    eject_plan(letter).err()
}

fn device_number(path: &str) -> Option<(u32, u32)> {
    let h = open_device(path, 0)?;
    let mut n: STORAGE_DEVICE_NUMBER = unsafe { zeroed() };
    ioctl(
        &h,
        IOCTL_STORAGE_GET_DEVICE_NUMBER,
        null(),
        0,
        &mut n as *mut _ as *mut c_void,
        size_of::<STORAGE_DEVICE_NUMBER>() as u32,
    )?;
    Some((n.DeviceType, n.DeviceNumber))
}

/// Device instance of the disk (or CD-ROM) whose storage device number is `want`.
fn devinst_for(guid: &windows_sys::core::GUID, want: (u32, u32)) -> Option<u32> {
    unsafe {
        let set = SetupDiGetClassDevsW(guid, null(), null_mut(), DIGCF_PRESENT | DIGCF_DEVICEINTERFACE);
        if set == -1 || set == 0 {
            return None;
        }
        let mut found = None;
        for i in 0..256u32 {
            let mut ifd: SP_DEVICE_INTERFACE_DATA = zeroed();
            ifd.cbSize = size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
            if SetupDiEnumDeviceInterfaces(set, null(), guid, i, &mut ifd) == 0 {
                break;
            }
            let mut need = 0u32;
            SetupDiGetDeviceInterfaceDetailW(set, &ifd, null_mut(), 0, &mut need, null_mut());
            if !(8..=65_536).contains(&need) {
                continue;
            }
            let mut buf = vec![0u64; need as usize / 8 + 2];
            let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            let mut dev: SP_DEVINFO_DATA = zeroed();
            dev.cbSize = size_of::<SP_DEVINFO_DATA>() as u32;
            if SetupDiGetDeviceInterfaceDetailW(set, &ifd, detail, need, null_mut(), &mut dev) == 0 {
                continue;
            }
            // DevicePath follows the u32 cbSize; read it within the buffer we own.
            let path_ptr = (buf.as_ptr() as *const u8).add(4) as *const u16;
            let max = (buf.len() * 8 - 4) / 2;
            let path = from_wide(std::slice::from_raw_parts(path_ptr, max));
            if device_number(&path) == Some(want) {
                found = Some(dev.DevInst);
                break;
            }
        }
        SetupDiDestroyDeviceInfoList(set);
        found
    }
}

fn eject_device(l: char) -> Result<(), String> {
    let Some(num) = device_number(&format!(r"\\.\{l}:")) else {
        return Err(format!("Couldn't find the device behind {l}:."));
    };
    let guid = if num.0 == FILE_DEVICE_CD_ROM { GUID_DEVINTERFACE_CDROM } else { GUID_DEVINTERFACE_DISK };
    let Some(inst) = devinst_for(&guid, num) else {
        return Err(format!("Couldn't find the device behind {l}:."));
    };
    // The ejectable device is the disk's parent (the USB mass-storage device).
    let mut parent = 0u32;
    let target = if unsafe { CM_Get_Parent(&mut parent, inst, 0) } == CR_SUCCESS { parent } else { inst };
    let mut last = (0u32, PNP_VetoTypeUnknown, String::new());
    for attempt in 0..3 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(500));
        }
        let mut veto: PNP_VETO_TYPE = PNP_VetoTypeUnknown;
        let mut name = [0u16; 512];
        let cr = unsafe { CM_Request_Device_EjectW(target, &mut veto, name.as_mut_ptr(), name.len() as u32, 0) };
        if cr == CR_SUCCESS && veto == PNP_VetoTypeUnknown {
            return Ok(());
        }
        last = (cr, veto, from_wide(&name));
        if cr == CR_ACCESS_DENIED {
            break;
        }
    }
    let (cr, veto, name) = last;
    if cr == CR_ACCESS_DENIED {
        return Err(format!("Ejecting {l}: needs administrator rights."));
    }
    if veto != PNP_VetoTypeUnknown {
        // The veto name is often the path of the app holding the drive open.
        let app = name.rsplit('\\').next().filter(|n| n.to_ascii_lowercase().ends_with(".exe"));
        return Err(match app {
            Some(app) => format!("{l}: is in use by {app}. Close it and try again."),
            None => format!("{l}: is in use. Close any files or windows using it and try again."),
        });
    }
    Err(format!("Windows couldn't eject {l}: (error {cr})."))
}

fn eject_media(l: char) -> Result<(), String> {
    let path = format!(r"\\.\{l}:");
    let h = open_device(&path, GENERIC_READ | GENERIC_WRITE)
        .or_else(|| open_device(&path, GENERIC_READ))
        .ok_or_else(|| format!("Couldn't open {l}:."))?;
    let mut locked = false;
    for _ in 0..10 {
        if ioctl(&h, FSCTL_LOCK_VOLUME, null(), 0, null_mut(), 0).is_some() {
            locked = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    if !locked {
        return Err(format!("{l}: is in use. Close any files on it and try again."));
    }
    let _ = ioctl(&h, FSCTL_DISMOUNT_VOLUME, null(), 0, null_mut(), 0);
    let allow = PREVENT_MEDIA_REMOVAL { PreventMediaRemoval: false };
    let _ = ioctl(
        &h,
        IOCTL_STORAGE_MEDIA_REMOVAL,
        &allow as *const _ as *const c_void,
        size_of::<PREVENT_MEDIA_REMOVAL>() as u32,
        null_mut(),
        0,
    );
    if ioctl(&h, IOCTL_STORAGE_EJECT_MEDIA, null(), 0, null_mut(), 0).is_none() {
        return Err(format!("Windows couldn't eject the disc in {l}:."));
    }
    Ok(())
}

/// Safely remove a removable drive.
pub fn eject(letter: char) -> Result<(), String> {
    let _q = QuietErrors::new();
    match eject_plan(letter)? {
        (l, EjectPlan::Media) => eject_media(l),
        (l, EjectPlan::Device) => eject_device(l),
    }
}

// ================================================================== Recycle Bin

fn display_name(path: &str) -> String {
    let p = plain_path(path);
    let t = p.trim_end_matches('\\');
    t.rsplit('\\').next().filter(|s| !s.is_empty()).unwrap_or(t).to_owned()
}

/// Checks that the folder `path` is in really is where the path says, and keeps it there while the result lives.
/// (Swapped for a link after the user looked at it, a harmless path could lead into a protected folder.) Ok(None)
/// where Windows can't tell, on network and some virtual drives.
fn pin_folder_of(path: &str) -> Result<Option<std::fs::File>, String> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{GetFinalPathNameByHandleW, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE};
    let Some(end) = path.rfind('\\') else {
        return Ok(None);
    };
    if path.starts_with(r"\\") || super::analyzer::is_remote_drive(path) {
        return Ok(None);
    }
    let dir = &path[..=end];
    let open = |share: u32| std::fs::OpenOptions::new().read(true).share_mode(share).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(dir);
    let keep = FILE_SHARE_READ | FILE_SHARE_WRITE;
    // Not letting others delete or rename it is what keeps it in place; if one already may, checking has to do.
    let Ok(f) = open(keep).or_else(|_| open(keep | FILE_SHARE_DELETE)) else {
        return Ok(None);
    };
    let mut buf = vec![0u16; 33_000];
    // SAFETY: an open handle, and a buffer of the size passed. (0: normalized name, with the drive letter.)
    let n = unsafe { GetFinalPathNameByHandleW(f.as_raw_handle(), buf.as_mut_ptr(), buf.len() as u32, 0) } as usize;
    if n == 0 || n >= buf.len() {
        return Ok(Some(f));
    }
    let bare = |p: &str| plain_path(p).trim_end_matches('\\').to_lowercase();
    if bare(&String::from_utf16_lossy(&buf[..n])) != bare(dir) {
        return Err(format!("\u{201c}{}\u{201d} is in another place now than when it was looked at, so it wasn't moved. Analyze the folder again.", display_name(path)));
    }
    Ok(Some(f))
}

/// Move files/folders to the Recycle Bin (never a permanent delete). Refuses protected paths.
pub fn recycle(paths: &[String]) -> Result<(), String> {
    let _q = QuietErrors::new();
    if paths.is_empty() {
        return Err("Nothing to move to the Recycle Bin.".into());
    }
    let mut plain: Vec<String> = Vec::new();
    for p in paths {
        let pp = plain_path(p);
        let pp = if pp.len() > 3 { pp.trim_end_matches('\\').to_owned() } else { pp };
        // The shell treats * and ? as wildcards; real names can't contain them.
        if pp.contains(['*', '?']) || NPath::parse(&pp).is_none() {
            return Err(format!("\u{201c}{p}\u{201d} isn't a full path to a file or folder."));
        }
        if is_protected(p) || is_protected(&pp) {
            return Err(format!("\u{201c}{}\u{201d} is protected; Glassbox won't delete it.", display_name(&pp)));
        }
        if !exists(&pp) {
            return Err(format!("\u{201c}{}\u{201d} no longer exists.", display_name(&pp)));
        }
        if !plain.iter().any(|x| x.eq_ignore_ascii_case(&pp)) {
            plain.push(pp);
        }
    }
    let _pins = plain.iter().map(|p| pin_folder_of(p)).collect::<Result<Vec<_>, String>>()?;
    // Double-NUL-terminated list.
    let mut list: Vec<u16> = Vec::new();
    for p in &plain {
        list.extend(p.encode_utf16());
        list.push(0);
    }
    list.push(0);
    let _com = Com::init();
    let mut op: SHFILEOPSTRUCTW = unsafe { zeroed() };
    op.wFunc = FO_DELETE;
    op.pFrom = list.as_ptr();
    op.fFlags = (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_WANTNUKEWARNING | FOF_NOERRORUI | FOF_SILENT) as u16;
    let r = unsafe { SHFileOperationW(&mut op) };
    let first = display_name(&plain[0]);
    if op.fAnyOperationsAborted != 0 {
        return Err("Cancelled; anything not yet moved was left in place.".into());
    }
    if r != 0 {
        return Err(match r as u32 {
            ERROR_CANCELLED => "Cancelled; anything not yet moved was left in place.".into(),
            ERROR_ACCESS_DENIED | 0x78 => format!("Access to \u{201c}{first}\u{201d} was denied."),
            32 | 33 => format!("\u{201c}{first}\u{201d} is open in another app. Close it and try again."),
            2 | 3 | 0x7C => format!("\u{201c}{first}\u{201d} no longer exists."),
            e => format!("Windows couldn't move \u{201c}{first}\u{201d} to the Recycle Bin (error {e:#x})."),
        });
    }
    // Trust but verify: anything still there wasn't recycled.
    if let Some(left) = plain.iter().find(|p| exists(p)) {
        return Err(format!(
            "Couldn't move \u{201c}{}\u{201d} to the Recycle Bin; it may be open in another app.",
            display_name(left)
        ));
    }
    Ok(())
}

/// (bytes, items) in the Recycle Bins of all drives.
pub(crate) fn recycle_bin_size() -> Option<(u64, u64)> {
    let _q = QuietErrors::new();
    let mut info = SHQUERYRBINFO {
        cbSize: size_of::<SHQUERYRBINFO>() as u32,
        ..Default::default()
    };
    let hr = unsafe { SHQueryRecycleBinW(null(), &mut info) };
    (hr >= 0).then(|| (info.i64Size.max(0) as u64, info.i64NumItems.max(0) as u64))
}

/// Empty the Recycle Bin on all drives (permanent).
pub fn empty_recycle_bin() -> Result<(), String> {
    let _q = QuietErrors::new();
    let _com = Com::init();
    let hr = unsafe { SHEmptyRecycleBinW(null_mut(), null(), SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND) };
    if hr >= 0 {
        return Ok(());
    }
    // An already-empty bin reports a failure on some builds.
    if recycle_bin_size().is_some_and(|(_, n)| n == 0) {
        return Ok(());
    }
    Err(format!("Windows couldn't empty the Recycle Bin (error {:#010x}).", hr as u32))
}

// ================================================================== tests

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Storage::FileSystem::{
        DefineDosDeviceW, FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, DDD_EXACT_MATCH_ON_REMOVE,
        DDD_NO_BROADCAST_SYSTEM, DDD_RAW_TARGET_PATH, DDD_REMOVE_DEFINITION,
    };
    use windows_sys::Win32::System::SystemInformation::{FirmwareTypeUefi, GetFirmwareType};

    fn prof() -> String {
        std::env::var("USERPROFILE").unwrap_or_else(|_| r"C:\Users\Default".into())
    }

    /// A folder that was swapped for a link after the user looked at it must not lead somewhere else.
    #[test]
    fn what_is_recycled_is_where_its_path_says() {
        let base = test_folder().join(format!("glassbox-pin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join(r"real\App")).unwrap();
        std::fs::create_dir_all(base.join("t")).unwrap();
        let link = base.join(r"t\x");
        let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&link).arg(base.join("real")).output().unwrap();
        assert!(made.status.success());
        let p = |s: &str| base.join(s).to_string_lossy().into_owned();
        assert!(pin_folder_of(&p(r"real\App")).unwrap().is_some());
        assert!(pin_folder_of(&p(r"t\x\App")).unwrap_err().contains("another place"));
        assert!(recycle(&[p(r"t\x\App")]).unwrap_err().contains("another place") && base.join(r"real\App").is_dir());
        // While it is held, the folder can't be swapped.
        let pin = pin_folder_of(&p(r"real\App")).unwrap();
        assert!(std::fs::rename(base.join("real"), base.join("gone")).is_err());
        drop(pin);
        assert!(std::fs::rename(base.join("real"), base.join("gone")).is_ok());
        std::fs::remove_dir(&link).unwrap();
        std::fs::remove_dir_all(&base).unwrap();
        // Only folders are opened as folders.
        assert!(open_folder(&p("t")).is_err() && open_folder(r"C:\Windows\explorer.exe").is_err());
    }

    #[test]
    fn normalizes_paths() {
        let n = NPath::parse(r"\\?\C:\Users\.\me\..\Me\Docs\").unwrap();
        assert_eq!(n.root, "c:");
        assert_eq!(n.parts, vec!["users", "me", "docs"]);
        assert_eq!(NPath::parse("c:/a//b/"), NPath::parse(r"C:\A\B"));
        assert_eq!(NPath::parse(r"C:\Windows. \x"), NPath::parse(r"c:\windows\X"));
        assert_eq!(NPath::parse(r"\\?\UNC\srv\share\x"), NPath::parse(r"\\SRV\Share\X"));
        assert_eq!(NPath::parse(r"C:\a\b::$DATA"), NPath::parse(r"C:\a\b"));
        assert_eq!(NPath::parse(r"C:\a\..\..\..\b"), NPath::parse(r"C:\b"));
        assert_eq!(NPath::parse(r"C:\a\. \b"), None);
        assert_eq!(NPath::parse(r"C:\a\...\b"), None);
        assert!(is_protected(r"C:\Windows\...\x"));
        assert!(NPath::parse("relative\\path").is_none());
        assert!(NPath::parse("C:foo").is_none());
        assert!(NPath::parse("").is_none());
    }

    #[test]
    fn protected_cases() {
        let p = prof();
        let windir = windows_dir();
        let protected: Vec<String> = vec![
            "C:".into(),
            "C:\\".into(),
            "c:/".into(),
            r"\\?\C:\".into(),
            r"D:\".into(),
            r"C:\..\..".into(),
            windir.clone(),
            format!("{windir}\\"),
            format!(r"{windir}\System32\drivers\etc\hosts"),
            windir.to_uppercase(),
            format!(r"{windir}\Temp"),
            format!(r"{windir}\Temp\..\System32\kernel32.dll"),
            format!(r"{windir}\..\Windows\explorer.exe"),
            r"C:\Windows.".into(),
            r"  C:\Windows  ".into(),
            r"C:\Program Files".into(),
            r"C:\Program Files (x86)\".into(),
            r"C:\ProgramData".into(),
            r"C:\ProgramData\Microsoft".into(),
            r"C:\Users".into(),
            r"C:\Users\Public".into(),
            r"C:\Users\Default".into(),
            p.clone(),
            format!(r"{p}\Documents"),
            format!(r"{p}\Desktop\"),
            format!(r"{p}\Downloads\..\"),
            format!(r"{p}/Pictures"),
            format!(r"{p}\AppData"),
            format!(r"{p}\AppData\Local"),
            format!(r"{p}\AppData\Local\Temp"),
            format!(r"{p}\AppData\Roaming\Microsoft"),
            format!(r"{p}\OneDrive"),
            format!(r"{p}\NTUSER.DAT"),
            format!(r"{p}\Desktop:stream"),
            format!(r"\\?\{p}\Music"),
            r"D:\System Volume Information".into(),
            r"D:\System Volume Information\tracking.log".into(),
            r"E:\$RECYCLE.BIN\S-1-5-21-1\$R123.txt".into(),
            r"C:\Recovery".into(),
            r"C:\pagefile.sys".into(),
            r"c:\HIBERFIL.SYS".into(),
            r"C:\swapfile.sys".into(),
            r"C:\Boot\BCD".into(),
            r"D:\Users\someone".into(),
            r"\\server\share".into(),
            r"\\server".into(),
            r"\\?\UNC\server\share\".into(),
            r"\\.\PhysicalDrive0".into(),
            r"\\?\GLOBALROOT\Device\HarddiskVolume3\x".into(),
            r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\".into(),
            "relative\\file.txt".into(),
            "".into(),
            "C:foo".into(),
            r"C:\PROGRA~1".into(),
        ];
        for path in &protected {
            assert!(is_protected(path), "should be protected: {path:?}");
        }
        let free: Vec<String> = vec![
            format!(r"{windir}\Temp\old-installer.log"),
            format!(r"{windir}\Temp\sub\dir\x.tmp"),
            format!(r"{p}\Documents\notes.txt"),
            format!(r"{p}\AppData\Local\Temp\abc.tmp"),
            format!(r"{p}\AppData\Local\Temp\~DF1234.tmp"),
            format!(r"{p}\AppData\Local\npm-cache\_cacache"),
            format!(r"{p}\Downloads\setup.exe"),
            format!(r"{p}\.cargo\registry\cache"),
            format!(r"{p}\OneDrive\file.docx"),
            r"C:\Program Files\SomeApp".into(),
            r"C:\ProgramData\SomeVendor\cache".into(),
            r"E:\Projects\scratch\cleanup\a.txt".into(),
            r"\\server\share\dir\file.txt".into(),
            r"D:\Games\Steam".into(),
        ];
        for path in &free {
            assert!(!is_protected(path), "should not be protected: {path:?}");
        }
        println!("is_protected: {} protected + {} free cases passed", protected.len(), free.len());
    }

    #[test]
    fn unsafe_roots() {
        let p = prof();
        let bad: Vec<String> = vec![
            r"C:\".into(),
            r"C:\Users".into(),
            r"C:\Users\Someone".into(),
            windows_dir(),
            r"C:\ProgramData".into(),
            r"D:\Program Files".into(),
            r"C:\PROGRA~1".into(),
            p.clone(),
            format!(r"{p}\Documents"),
            format!(r"{p}\AppData\Local"),
            format!(r"{p}\AppData"),
            "relative".into(),
        ];
        for r in &bad {
            assert!(unsafe_to_empty(r), "should be unsafe: {r}");
        }
        let ok: Vec<String> = vec![
            format!(r"{p}\AppData\Local\Temp"),
            format!(r"{p}\AppData\Local\npm-cache"),
            format!(r"{}\Temp", windows_dir()),
        ];
        for r in &ok {
            assert!(!unsafe_to_empty(r), "should be fine: {r}");
        }
    }

    fn np(s: &str) -> NPath {
        NPath::parse(s).unwrap_or_else(|| panic!("unparsable {s}"))
    }

    #[test]
    fn ancestors_of_protected_folders() {
        // Known folders moved with Properties › Location, and a profile living outside C:\Users.
        let r = Rules {
            windows: vec![np(r"C:\Windows")],
            exact: vec![np(r"D:\Data\Documents"), np(r"D:\Data\Pictures"), np(r"C:\Program Files")],
            subtree: vec![np(r"C:\Program Files\WindowsApps")],
            profile_dirs: vec![np(r"C:\Users")],
            profile_roots: vec![np(r"D:\Profiles\bob")],
        };
        for p in [
            r"D:\Data",
            r"d:/data/",
            r"D:\Data\Documents",
            r"D:\Profiles",
            r"D:\Profiles\bob",
            r"D:\Profiles\bob\Desktop",
            r"D:\",
            r"C:\Program Files",
        ] {
            assert!(protected_by(&np(p), &r), "should be protected: {p}");
        }
        for p in [
            r"D:\Data\Documents\notes.txt",
            r"D:\Data\Other",
            r"D:\Dat",
            r"D:\Data2",
            r"E:\Data",
            r"D:\Profiles\bob\Projects\x",
            r"C:\Program Files\SomeApp",
        ] {
            assert!(!protected_by(&np(p), &r), "should not be protected: {p}");
        }
        // This PC's rules: every folder that holds a protected folder is protected itself.
        let real = rules();
        let all = real.windows.iter().chain(&real.exact).chain(&real.subtree).chain(&real.profile_dirs).chain(&real.profile_roots);
        for c in all {
            let mut parent = c.clone();
            while parent.parts.pop().is_some() {
                assert!(protected_by(&parent, real), "{parent:?} holds {c:?}");
            }
        }
    }

    /// Removes a temporary drive letter when dropped (also when an assertion fails).
    struct TempLetter(Vec<u16>, Vec<u16>);

    impl Drop for TempLetter {
        fn drop(&mut self) {
            let flags = DDD_RAW_TARGET_PATH | DDD_REMOVE_DEFINITION | DDD_EXACT_MATCH_ON_REMOVE | DDD_NO_BROADCAST_SYSTEM;
            unsafe { DefineDosDeviceW(flags, self.0.as_ptr(), self.1.as_ptr()) };
        }
    }

    #[test]
    fn network_paths_cost_no_network_io() {
        // A letter for a share on an unreachable address (TEST-NET-1), visible only to this logon session (no
        // broadcast) and removed at the end. Without the DRIVE_REMOTE check, GetVolumePathName on it blocks ~20 s.
        let mask = unsafe { GetLogicalDrives() };
        let Some(l) = ('M'..='Y').rev().find(|c| mask & (1 << (*c as u8 - b'A')) == 0) else {
            return;
        };
        let (dev, target) = (wide(&format!("{l}:")), wide(r"\Device\Mup\192.0.2.1\glassbox-test"));
        if unsafe { DefineDosDeviceW(DDD_RAW_TARGET_PATH | DDD_NO_BROADCAST_SYSTEM, dev.as_ptr(), target.as_ptr()) } == 0 {
            return;
        }
        let _undo = TempLetter(dev, target);
        assert_eq!(drive_type(l), DRIVE_REMOTE);
        println!("{l}: is a network drive for an unreachable server");
        let started = std::time::Instant::now();
        assert!(!is_protected(&format!(r"{l}:\photos\2024")));
        assert!(!is_protected(&format!(r"{l}:\photos\2024\IMG_0001.jpg")));
        assert!(is_protected(&format!(r"{l}:\")));
        // Resolving a short name would ask the server: refused instead.
        assert!(is_protected(&format!(r"{l}:\PROGRA~1\x")));
        assert!(!is_protected(r"\\192.0.2.1\glassbox-test\a\b"));
        assert!(is_protected(r"\\192.0.2.1\glassbox-test\DOCUME~1"));
        let took = started.elapsed();
        println!("6 checks on network paths took {took:?}");
        assert!(took < Duration::from_millis(500), "is_protected took {took:?} on a network drive");
    }

    /// PARTITION_INFORMATION_EX bytes as the IOCTL returns them.
    fn part_info(style: i32, gpt_type: u128, attrs: u64, mbr_type: u8) -> Vec<u8> {
        let mut b = vec![0u8; size_of::<PARTITION_INFORMATION_EX>()];
        let at = offset_of!(PARTITION_INFORMATION_EX, PartitionStyle);
        b[at..at + 4].copy_from_slice(&style.to_le_bytes());
        let u = offset_of!(PARTITION_INFORMATION_EX, Anonymous);
        if style == PARTITION_STYLE_GPT {
            let g = windows_sys::core::GUID::from_u128(gpt_type);
            let at = u + offset_of!(PARTITION_INFORMATION_GPT, PartitionType);
            unsafe { std::ptr::write_unaligned(b.as_mut_ptr().add(at) as *mut windows_sys::core::GUID, g) };
            let at = u + offset_of!(PARTITION_INFORMATION_GPT, Attributes);
            b[at..at + 8].copy_from_slice(&attrs.to_le_bytes());
        } else {
            b[u + offset_of!(PARTITION_INFORMATION_MBR, PartitionType)] = mbr_type;
        }
        b
    }

    #[test]
    fn partition_kinds() {
        const BASIC_DATA: u128 = 0xebd0a0a2_b9e5_4433_87c0_68b6b72699c7;
        let gpt = |t: u128, a: u64| classify_partition(&part_info(PARTITION_STYLE_GPT, t, a, 0));
        let mbr = |t: u8| classify_partition(&part_info(PARTITION_STYLE_MBR, 0, 0, t));
        assert_eq!(gpt(GPT_EFI_SYSTEM, 0), PartCheck::Special("EFI system"));
        assert_eq!(gpt(GPT_MS_RECOVERY, 0x8000_0000_0000_0001), PartCheck::Special("recovery"));
        assert_eq!(gpt(GPT_MS_RESERVED, 0), PartCheck::Special("Microsoft reserved"));
        assert_eq!(gpt(BASIC_DATA, GPT_ATTRIBUTE_PLATFORM_REQUIRED), PartCheck::Special("system-required"));
        assert_eq!(gpt(BASIC_DATA, 0), PartCheck::Data);
        assert_eq!(mbr(0xEF), PartCheck::Special("EFI system"));
        assert_eq!(mbr(0x27), PartCheck::Special("recovery"));
        assert_eq!(mbr(0x07), PartCheck::Data);
        assert_eq!(classify_partition(&part_info(PARTITION_STYLE_RAW, 0, 0, 0)), PartCheck::Data);
        assert_eq!(classify_partition(&part_info(7, 0, 0, 0)), PartCheck::Unknown);
        assert_eq!(classify_partition(&part_info(PARTITION_STYLE_GPT, GPT_EFI_SYSTEM, 0, 0)[..20]), PartCheck::Unknown);
        assert_eq!(classify_partition(&[]), PartCheck::Unknown);
    }

    #[test]
    fn finds_efi_and_boot_partitions() {
        // Read-only: asks every volume what partition it is; assigns no letters, writes nothing.
        let mut name = [0u16; 128];
        let find = unsafe { FindFirstVolumeW(name.as_mut_ptr(), name.len() as u32) };
        assert!(find != INVALID_HANDLE_VALUE);
        let mut seen: Vec<(PartCheck, bool)> = Vec::new();
        loop {
            let guid = from_wide(&name);
            let dev = guid.trim_end_matches('\\');
            let check = partition_check(dev);
            let boot = dev.strip_prefix(r"\\?\").is_some_and(is_boot_partition);
            println!("{dev}: {check:?}{}", if boot { " (the partition this PC booted through)" } else { "" });
            seen.push((check, boot));
            if unsafe { FindNextVolumeW(find, name.as_mut_ptr(), name.len() as u32) } == 0 {
                break;
            }
        }
        unsafe { FindVolumeClose(find) };
        let mut fw = 0;
        if unsafe { GetFirmwareType(&mut fw) } != 0 && fw == FirmwareTypeUefi {
            assert!(seen.iter().any(|(k, _)| *k == PartCheck::Special("EFI system")), "a UEFI PC has an EFI system partition");
            assert!(seen.iter().any(|(_, b)| *b), "the boot partition was found");
            assert!(seen.iter().filter(|(_, b)| *b).all(|(k, _)| *k == PartCheck::Special("EFI system")));
        }
        // What format_refusal says about every drive on this PC (it never formats anything).
        let mask = unsafe { GetLogicalDrives() };
        for l in ('A'..='Z').filter(|c| mask & (1 << (*c as u8 - b'A')) != 0) {
            println!("{l}: {:?} -> {:?}", partition_check(&format!(r"\\.\{l}:")), format_refusal(l));
        }
    }

    #[test]
    fn page_file_entries() {
        assert_eq!(letter_of_page_file(r"\??\C:\pagefile.sys"), Some('C'));
        assert_eq!(letter_of_page_file(r"d:\pagefile.sys"), Some('D'));
        assert_eq!(letter_of_page_file("garbage"), None);
    }

    #[test]
    fn format_and_eject_refusals() {
        // Never calls SHFormatDrive or ejects anything: only the refusal logic.
        assert!(format_refusal('1').is_some());
        assert!(eject_refusal('#').is_some());
        let sys = system_drive().unwrap_or('C');
        assert!(format_refusal(sys).is_some_and(|m| m.contains("Windows")));
        assert!(eject_refusal(sys).is_some());
        let mask = unsafe { GetLogicalDrives() };
        if let Some(free) = ('D'..='Z').find(|c| mask & (1 << (*c as u8 - b'A')) == 0) {
            assert!(format_refusal(free).is_some_and(|m| m.contains("isn't connected")));
            assert!(eject_refusal(free).is_some());
        }
        for l in page_file_drives() {
            assert!(format_refusal(l).is_some());
            assert!(eject_refusal(l).is_some());
        }
    }

    #[test]
    fn roots_and_names() {
        assert_eq!(volume_root("e").as_deref(), Some("E:\\"));
        assert_eq!(volume_root("E:").as_deref(), Some("E:\\"));
        assert_eq!(volume_root("e:/").as_deref(), Some("E:\\"));
        assert_eq!(volume_root(r"D:\Mount\Disk2").as_deref(), Some("D:\\Mount\\Disk2\\"));
        assert_eq!(volume_root("12"), None);
        assert_eq!(plain_path(r"\\?\C:\x\y"), r"C:\x\y");
        assert_eq!(plain_path(r"\\?\UNC\srv\share\f"), r"\\srv\share\f");
        assert_eq!(display_name(r"C:\a\b\c.txt"), "c.txt");
        assert!(is_runnable(r"C:\x\setup.EXE"));
        assert!(!is_runnable(r"C:\x\photos"));
        assert_eq!(String::from_utf16_lossy(&long_path(r"C:\a\b\")), r"\\?\C:\a\b");
        assert_eq!(String::from_utf16_lossy(&long_path(r"C:\")), r"\\?\C:\");
        assert_eq!(String::from_utf16_lossy(&long_path(r"\\srv\share\x")), r"\\?\UNC\srv\share\x");
        assert!(recycle(&[]).is_err());
        assert!(recycle(&[r"C:\Windows".into()]).is_err());
        assert!(recycle(&[r"E:\Projects\scratch\cleanup\*".into()]).is_err());
        assert!(recycle(&["relative.txt".into()]).is_err());
    }
}
