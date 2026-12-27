//! Thin Win32 helpers: acrylic backdrop, exe icons, ending processes, elevation.

use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::time::{SystemTime, UNIX_EPOCH};

use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, FILETIME, HWND, SYSTEMTIME};
use windows_sys::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HBITMAP,
};
use windows_sys::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, TerminateProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
};
use windows_sys::Win32::System::Time::FileTimeToSystemTime;
use windows_sys::Win32::UI::Controls::MARGINS;
use windows_sys::Win32::UI::Shell::{
    IsUserAnAdmin, SHGetFileInfoW, ShellExecuteW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, GetIconInfo, IsIconic, SetWindowPos, ShowWindow, HICON, HWND_NOTOPMOST, HWND_TOPMOST, ICONINFO, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SW_SHOWNOACTIVATE, SW_SHOWNORMAL,
};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn set_attr(hwnd: HWND, attr: i32, value: i32) -> bool {
    let hr = unsafe {
        DwmSetWindowAttribute(hwnd, attr as u32, &value as *const i32 as *const c_void, size_of::<i32>() as u32)
    };
    hr >= 0
}

/// Dark mode + rounded corners + the Windows 11 acrylic system backdrop.
/// Returns true if the blurred backdrop was accepted by DWM.
pub fn apply_glass(hwnd: HWND) -> bool {
    set_attr(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, 1);
    set_attr(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND);
    // Extending the frame makes DWM paint ghost caption buttons over our custom title bar,
    // so it is opt-in (GLASSBOX_EXTEND=1) for experiments only.
    if std::env::var_os("GLASSBOX_EXTEND").is_some() {
        let margins = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        unsafe {
            DwmExtendFrameIntoClientArea(hwnd, &margins);
        }
    }
    set_attr(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, DWMSBT_TRANSIENTWINDOW)
}

/// Switch between frosted acrylic and clear (unblurred) glass at runtime.
pub fn set_backdrop(hwnd: isize, frosted: bool) -> bool {
    const DWMSBT_NONE: i32 = 1;
    set_attr(
        hwnd as HWND,
        DWMWA_SYSTEMBACKDROP_TYPE,
        if frosted { DWMSBT_TRANSIENTWINDOW } else { DWMSBT_NONE },
    )
}

pub fn com_init() {
    unsafe {
        CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
    }
}

pub fn is_admin() -> bool {
    unsafe { IsUserAnAdmin() != 0 }
}

pub fn relaunch_as_admin() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let file = wide(&exe.to_string_lossy());
    let verb = wide("runas");
    let r = unsafe { ShellExecuteW(null_mut(), verb.as_ptr(), file.as_ptr(), null(), null(), SW_SHOWNORMAL) };
    r as isize > 32
}

/// Brings the window up where the user can see it, without taking the keyboard from what they are typing in.
pub fn bring_up(hwnd: isize) {
    let h = hwnd as HWND;
    unsafe {
        if IsIconic(h) != 0 {
            ShowWindow(h, SW_SHOWNOACTIVATE);
        }
        // On top of everything for an instant, then an ordinary window again: that leaves it in front.
        for after in [HWND_TOPMOST, HWND_NOTOPMOST] {
            SetWindowPos(h, after, 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE);
        }
    }
}

pub fn open_location(path: &str) {
    use std::os::windows::process::CommandExt;
    let _ = std::process::Command::new("explorer.exe")
        .raw_arg(format!("/select,\"{path}\""))
        .spawn();
}

/// Ends `pid`, but only if it is still the process the sampler saw: its CreateTime must be
/// `created` (FILETIME ticks, see `ProcInfo::create`). Windows hands freed PIDs to new processes
/// quickly; the check and the kill use one handle, so the PID can't change hands in between.
pub fn kill(pid: u32, created: i64) -> Result<(), String> {
    unsafe {
        let h = OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return Err(describe(GetLastError()));
        }
        let mut t = [FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 4];
        let [c, x, k, u] = &mut t;
        let res = if GetProcessTimes(h, c, x, k, u) == 0 {
            Err(describe(GetLastError()))
        } else if !same_create(((c.dwHighDateTime as i64) << 32) | c.dwLowDateTime as i64, created) {
            Err(describe(87)) // the PID now belongs to a different process
        } else if TerminateProcess(h, 1) == 0 {
            Err(describe(GetLastError()))
        } else {
            Ok(())
        };
        CloseHandle(h);
        res
    }
}

/// Is `actual` (a live process's CreateTime) the `recorded` one? Both are FILETIME ticks.
/// The sysinfo fallback sampler only knows whole seconds, so a whole-second record
/// matches any time within that second.
pub fn same_create(actual: i64, recorded: i64) -> bool {
    const TICKS_PER_SEC: i64 = 10_000_000;
    actual == recorded
        || (recorded % TICKS_PER_SEC == 0 && actual.div_euclid(TICKS_PER_SEC) == recorded.div_euclid(TICKS_PER_SEC))
}

#[link(name = "user32", kind = "raw-dylib")]
unsafe extern "system" {
    fn GetDoubleClickTime() -> u32;
}

/// The system double-click time (Control Panel > Mouse), in seconds.
pub fn double_click_secs() -> f32 {
    unsafe { GetDoubleClickTime() as f32 / 1000.0 }
}

fn describe(code: u32) -> String {
    match code {
        5 => "Access denied. Try Run as administrator.".into(),
        87 => "That process has already exited.".into(),
        c => format!("Windows error {c}"),
    }
}

/// The exe's own icon as straight-alpha RGBA.
pub fn file_icon(path: &str) -> Option<(usize, usize, Vec<u8>)> {
    let w = wide(path);
    unsafe {
        let mut info: SHFILEINFOW = zeroed();
        let r = SHGetFileInfoW(
            w.as_ptr(),
            0,
            &mut info,
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        );
        if r == 0 || info.hIcon.is_null() {
            return None;
        }
        let out = hicon_rgba(info.hIcon);
        DestroyIcon(info.hIcon);
        out
    }
}

fn bitmap_bits(bmp: HBITMAP, w: i32, h: i32) -> Option<Vec<u8>> {
    unsafe {
        let mut bmi: BITMAPINFO = zeroed();
        bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = w;
        bmi.bmiHeader.biHeight = -h; // top-down
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB;
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let dc = CreateCompatibleDC(null_mut());
        let lines = GetDIBits(dc, bmp, 0, h as u32, buf.as_mut_ptr() as *mut c_void, &mut bmi, DIB_RGB_COLORS);
        DeleteDC(dc);
        (lines == h).then_some(buf)
    }
}

fn hicon_rgba(icon: HICON) -> Option<(usize, usize, Vec<u8>)> {
    unsafe {
        let mut ii: ICONINFO = zeroed();
        if GetIconInfo(icon, &mut ii) == 0 {
            return None;
        }
        let mut result = None;
        if !ii.hbmColor.is_null() {
            let mut bm: BITMAP = zeroed();
            if GetObjectW(ii.hbmColor, size_of::<BITMAP>() as i32, &mut bm as *mut BITMAP as *mut c_void) != 0 {
                let (w, h) = (bm.bmWidth, bm.bmHeight);
                if (1..=256).contains(&w) && (1..=256).contains(&h) {
                    if let Some(mut px) = bitmap_bits(ii.hbmColor, w, h) {
                        let has_alpha = px.chunks_exact(4).any(|p| p[3] != 0);
                        let mask = if has_alpha { None } else { bitmap_bits(ii.hbmMask, w, h) };
                        for (i, p) in px.chunks_exact_mut(4).enumerate() {
                            p.swap(0, 2); // BGRA -> RGBA
                            if !has_alpha {
                                // Legacy icon: AND-mask black means opaque.
                                p[3] = match &mask {
                                    Some(m) if m[i * 4] != 0 => 0,
                                    _ => 255,
                                };
                            }
                        }
                        result = Some((w as usize, h as usize, px));
                    }
                }
            }
        }
        if !ii.hbmColor.is_null() {
            DeleteObject(ii.hbmColor);
        }
        if !ii.hbmMask.is_null() {
            DeleteObject(ii.hbmMask);
        }
        result
    }
}

fn to_local(unix: u64) -> Option<SYSTEMTIME> {
    let t = (unix + 11_644_473_600) * 10_000_000;
    let ft = FILETIME {
        dwLowDateTime: t as u32,
        dwHighDateTime: (t >> 32) as u32,
    };
    unsafe {
        let mut lft: FILETIME = zeroed();
        let mut st: SYSTEMTIME = zeroed();
        if FileTimeToLocalFileTime(&ft, &mut lft) == 0 || FileTimeToSystemTime(&lft, &mut st) == 0 {
            return None;
        }
        Some(st)
    }
}

pub fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// "Today 7:23 AM", "Yesterday 7:01 PM", "Dec 12, 9:15 AM".
pub fn format_start(unix: u64) -> String {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    if unix == 0 {
        return "Unknown".into();
    }
    let now = now_unix();
    let (Some(st), Some(today), Some(yday)) = (to_local(unix), to_local(now), to_local(now.saturating_sub(86_400)))
    else {
        return "Unknown".into();
    };
    let same = |a: &SYSTEMTIME, b: &SYSTEMTIME| a.wYear == b.wYear && a.wMonth == b.wMonth && a.wDay == b.wDay;
    let h12 = match st.wHour % 12 {
        0 => 12,
        h => h,
    };
    let ampm = if st.wHour < 12 { "AM" } else { "PM" };
    let hm = format!("{h12}:{:02} {ampm}", st.wMinute);
    if same(&st, &today) {
        format!("Today {hm}")
    } else if same(&st, &yday) {
        format!("Yesterday {hm}")
    } else {
        let m = MONTHS[(st.wMonth.clamp(1, 12) - 1) as usize];
        format!("{m} {}, {hm}", st.wDay)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    const SEC: i64 = 10_000_000;

    fn create_time(pid: u32) -> i64 {
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            assert!(!h.is_null());
            let mut t = [FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 4];
            let [c, x, k, u] = &mut t;
            assert_ne!(GetProcessTimes(h, c, x, k, u), 0);
            CloseHandle(h);
            ((c.dwHighDateTime as i64) << 32) | c.dwLowDateTime as i64
        }
    }

    /// A harmless process of our own to end (never anything else).
    fn spawn_own() -> std::process::Child {
        Command::new("ping").args(["-n", "60", "127.0.0.1"]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap()
    }

    #[test]
    fn same_create_is_exact_unless_recorded_in_whole_seconds() {
        let t = 134_100_000_001_234_567i64;
        assert!(same_create(t, t));
        assert!(!same_create(t, t + 1));
        assert!(!same_create(t + SEC, t));
        let whole = t - t % SEC;
        assert!(same_create(t, whole)); // sysinfo fallback: same second
        assert!(!same_create(t + SEC, whole));
        assert!(!same_create(whole - 1, whole));
    }

    #[test]
    fn kill_refuses_a_different_process_on_the_same_pid() {
        let mut child = spawn_own();
        let pid = child.id();
        let created = create_time(pid);
        // As if the PID had been reused: the recorded CreateTime is someone else's.
        for wrong in [created + 1, created - SEC, created - created % SEC - SEC, 0] {
            assert_eq!(kill(pid, wrong), Err("That process has already exited.".to_string()));
            assert!(child.try_wait().unwrap().is_none(), "process was ended despite the mismatch");
        }
        // The right identity ends it.
        assert_eq!(kill(pid, created), Ok(()));
        assert_eq!(child.wait().unwrap().code(), Some(1));
        // Exited and reaped: refused, nothing else is touched.
        assert!(kill(pid, created).is_err());

        // A whole-second record (sysinfo fallback) still matches within that second.
        let mut child = spawn_own();
        let created = create_time(child.id());
        assert_eq!(kill(child.id(), created - created % SEC), Ok(()));
        assert_eq!(child.wait().unwrap().code(), Some(1));
    }
}
