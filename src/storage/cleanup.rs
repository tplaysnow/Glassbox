//! Cleanup opportunities: Recycle Bin, temp files, caches, Downloads, AI models… and the actions that free them.
//!
//! How "delete old files" stays safe:
//! - Only files whose creation, last-write and last-access times are all more than a day old are removed.
//! - Each file is opened exclusively (no sharing) without following reparse points, re-checked through that handle
//!   and deleted through it: files any app has open are skipped, and a file swapped for a link meanwhile is never
//!   followed.
//! - Folders are pinned open (no delete sharing) while their contents are processed, so no folder on the way down
//!   can be renamed or deleted mid-walk. Links (junctions, symlinks, mount points, cloud folders) are never
//!   entered, measured through or deleted.
//! - A pinned folder can still be emptied and turned into a mount point by someone else, and a path through it
//!   would then lead elsewhere. So below the root nothing is opened by path: folders are listed through their
//!   pinned handle, every entry is opened inside its pinned folder itself (NtCreateFile relative to the handle),
//!   and before anything is deleted or entered its real path is checked to be exactly that entry of that folder.
//! - Every path goes through `actions::is_protected`; roots that are, or contain, anything critical are refused;
//!   the item's own root folders are never removed. Empty subfolders go only if untouched for a day too.

use std::ffi::c_void;
use std::mem::{offset_of, size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};

use windows_sys::Win32::Foundation::{GetLastError, FILETIME, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FileBasicInfo, FileDispositionInfo, FileDispositionInfoEx, FileFullDirectoryInfo, FindClose,
    FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW, GetFileAttributesW,
    GetFileInformationByHandle, GetFileInformationByHandleEx, GetFinalPathNameByHandleW, SetFileInformationByHandle,
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_OFFLINE,
    FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_BASIC_INFO, FILE_DISPOSITION_FLAG_DELETE,
    FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO,
    FILE_DISPOSITION_INFO_EX, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_FULL_DIR_INFO,
    FILE_LIST_DIRECTORY, FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_WRITE_ATTRIBUTES, FIND_FIRST_EX_LARGE_FETCH, INVALID_FILE_ATTRIBUTES, OPEN_EXISTING, SYNCHRONIZE,
    VOLUME_NAME_NT, WIN32_FIND_DATAW,
};
use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows_sys::Win32::UI::Shell::{
    FOLDERID_Downloads, FOLDERID_LocalAppData, FOLDERID_LocalAppDataLow, FOLDERID_Profile, FOLDERID_ProgramData,
    FOLDERID_RoamingAppData,
};

use super::actions::{self, Handle, QuietErrors};
use super::model::{CleanAction, CleanItem, Safety};
use crate::fmt;

/// One day in FILETIME units (100 ns).
const DAY: u64 = 24 * 3600 * 10_000_000;
/// Pseudo error: the folder turned out to be a link.
const IS_LINK: u32 = u32::MAX;
/// Pseudo error: what was opened isn't the entry of the pinned folder that was asked for (a link redirected it).
const REDIRECTED: u32 = u32::MAX - 1;
/// What an open inside a pinned folder fails with once that folder has been turned into a link: Windows won't
/// follow a reparse point on the folder a relative open starts from.
const ERROR_CANT_RESOLVE_FILENAME: u32 = 1921;
/// How deep "delete old files" goes below an item's folder (deeper folders are left alone).
const MAX_DEPTH: usize = 512;

// ================================================================== discovery

struct Env {
    /// %LOCALAPPDATA%
    local: Option<String>,
    /// %USERPROFILE%\AppData\LocalLow
    local_low: Option<String>,
    /// %APPDATA%
    roaming: Option<String>,
    /// %USERPROFILE%
    home: Option<String>,
    windir: String,
    program_data: Option<String>,
    downloads: Option<String>,
}

fn env_var(k: &str) -> Option<String> {
    std::env::var(k).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

impl Env {
    fn load() -> Env {
        let home = actions::known_folder(&FOLDERID_Profile).or_else(|| env_var("USERPROFILE"));
        Env {
            local: actions::known_folder(&FOLDERID_LocalAppData).or_else(|| env_var("LOCALAPPDATA")),
            local_low: actions::known_folder(&FOLDERID_LocalAppDataLow),
            roaming: actions::known_folder(&FOLDERID_RoamingAppData).or_else(|| env_var("APPDATA")),
            windir: actions::windows_dir(),
            program_data: actions::known_folder(&FOLDERID_ProgramData).or_else(|| env_var("ProgramData")),
            downloads: actions::known_folder(&FOLDERID_Downloads).or_else(|| under(&home, "Downloads")),
            home,
        }
    }
}

fn join(base: &str, rel: &str) -> String {
    format!(r"{}\{rel}", base.trim_end_matches(['\\', '/']))
}

fn under(base: &Option<String>, rel: &str) -> Option<String> {
    base.as_deref().map(|b| join(b, rel))
}

fn attributes(path: &str) -> Option<u32> {
    let mut w = actions::long_path(path);
    w.push(0);
    let a = unsafe { GetFileAttributesW(w.as_ptr()) };
    (a != INVALID_FILE_ATTRIBUTES).then_some(a)
}

fn is_dir(path: &str) -> bool {
    attributes(path).is_some_and(|a| a & FILE_ATTRIBUTE_DIRECTORY != 0)
}

/// A folder exists, or something on its way is off limits to us (system areas when not elevated).
fn exists_or_denied(path: &str) -> bool {
    let mut w = actions::long_path(path);
    w.push(0);
    let a = unsafe { GetFileAttributesW(w.as_ptr()) };
    if a != INVALID_FILE_ATTRIBUTES {
        return a & FILE_ATTRIBUTE_DIRECTORY != 0;
    }
    unsafe { GetLastError() == 5 }
}

fn same_or_inside(child: &str, parent: &str) -> bool {
    let (c, p) = (child.to_lowercase(), parent.to_lowercase());
    c == p || c.starts_with(&format!("{p}\\"))
}

/// Existing folders only, without duplicates or folders nested inside another one of the list.
fn existing(paths: impl IntoIterator<Item = Option<String>>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in paths.into_iter().flatten() {
        let p = p.trim_end_matches(['\\', '/']).replace('/', "\\");
        if p.len() < 3 || !is_dir(&p) || out.iter().any(|o| same_or_inside(&p, o)) {
            continue;
        }
        out.retain(|o| !same_or_inside(o, &p));
        out.push(p);
    }
    out
}

fn item(
    id: &str,
    title: &str,
    detail: impl Into<String>,
    paths: Vec<String>,
    action: CleanAction,
    safety: Safety,
    needs_admin: bool,
) -> CleanItem {
    CleanItem {
        id: id.into(),
        title: title.into(),
        detail: detail.into(),
        paths,
        size: None,
        files: 0,
        action,
        safety,
        needs_admin,
        busy: false,
        result: None,
        result_ok: false,
    }
}

struct List(Vec<CleanItem>);

impl List {
    #[allow(clippy::too_many_arguments)]
    fn add(
        &mut self,
        id: &str,
        title: &str,
        detail: impl Into<String>,
        paths: Vec<Option<String>>,
        action: CleanAction,
        safety: Safety,
        needs_admin: bool,
    ) {
        let paths = existing(paths);
        if !paths.is_empty() && !self.0.iter().any(|i| i.id == id) {
            self.0.push(item(id, title, detail, paths, action, safety, needs_admin));
        }
    }
}

/// "Chrome", "Chrome and Edge", "Chrome, Edge and Firefox".
fn and_list(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [init @ .., last] => format!("{} and {last}", init.join(", ")),
    }
}

/// Subfolders of `dir` that are real folders (never links).
fn subdirs(dir: &str) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    rd.flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path().to_string_lossy().into_owned())
        .collect()
}

/// Cache folders of every Chromium-based browser profile, plus Firefox's cache2 folders.
fn browser_caches(e: &Env) -> (Vec<Option<String>>, Vec<&'static str>) {
    const CHROMIUM: [(&str, &str); 10] = [
        ("Chrome", r"Google\Chrome\User Data"),
        ("Chrome", r"Google\Chrome Beta\User Data"),
        ("Chrome", r"Google\Chrome SxS\User Data"),
        ("Edge", r"Microsoft\Edge\User Data"),
        ("Edge", r"Microsoft\Edge Beta\User Data"),
        ("Edge", r"Microsoft\Edge Dev\User Data"),
        ("Brave", r"BraveSoftware\Brave-Browser\User Data"),
        ("Vivaldi", r"Vivaldi\User Data"),
        ("Chromium", r"Chromium\User Data"),
        ("Opera", r"Opera Software\Opera Stable"),
    ];
    const PROFILE_CACHES: [&str; 5] = [r"Cache\Cache_Data", "Code Cache", "GPUCache", "DawnGraphiteCache", "DawnWebGPUCache"];
    const ROOT_CACHES: [&str; 4] = ["GrShaderCache", "ShaderCache", "GraphiteDawnCache", "Cache"];
    let mut paths = Vec::new();
    let mut names: Vec<&'static str> = Vec::new();
    let found = |name: &'static str, names: &mut Vec<&'static str>| {
        if !names.contains(&name) {
            names.push(name);
        }
    };
    for (name, rel) in CHROMIUM {
        let Some(root) = under(&e.local, rel) else { continue };
        let mut any = false;
        for profile in subdirs(&root) {
            for c in PROFILE_CACHES {
                let p = join(&profile, c);
                if is_dir(&p) {
                    paths.push(Some(p));
                    any = true;
                }
            }
        }
        for c in ROOT_CACHES {
            let p = join(&root, c);
            if is_dir(&p) {
                paths.push(Some(p));
                any = true;
            }
        }
        if any {
            found(name, &mut names);
        }
    }
    if let Some(root) = under(&e.local, r"Mozilla\Firefox\Profiles") {
        for profile in subdirs(&root) {
            let p = join(&profile, "cache2");
            if is_dir(&p) {
                paths.push(Some(p));
                found("Firefox", &mut names);
            }
        }
    }
    (paths, names)
}

/// Web caches of popular Electron apps (VS Code, Discord, Slack…), which rebuild them on demand.
fn app_caches(e: &Env) -> (Vec<Option<String>>, Vec<&'static str>) {
    const APPS: [(&str, &str); 10] = [
        ("VS Code", "Code"),
        ("VS Code Insiders", "Code - Insiders"),
        ("Cursor", "Cursor"),
        ("Discord", "discord"),
        ("Slack", "Slack"),
        ("Teams", r"Microsoft\Teams"),
        ("Postman", "Postman"),
        ("Obsidian", "obsidian"),
        ("Notion", "Notion"),
        ("GitHub Desktop", "GitHub Desktop"),
    ];
    const CACHES: [&str; 8] =
        ["Cache", "Code Cache", "GPUCache", "DawnCache", "DawnGraphiteCache", "DawnWebGPUCache", "CachedData", "CachedExtensionVSIXs"];
    let mut paths = Vec::new();
    let mut names = Vec::new();
    for (name, rel) in APPS {
        let Some(root) = under(&e.roaming, rel) else { continue };
        let mut any = false;
        for c in CACHES {
            let p = join(&root, c);
            if is_dir(&p) {
                paths.push(Some(p));
                any = true;
            }
        }
        if any {
            names.push(name);
        }
    }
    (paths, names)
}

/// %TEMP%, only if it really is a temp folder (never a profile, drive root or user folder by misconfiguration).
fn user_temp(e: &Env) -> Option<String> {
    let t = std::env::temp_dir().to_string_lossy().into_owned();
    // Windows shortens it for users with long names ("ALEXAN~1"), and the guards refuse short names.
    let t = actions::long_name(&t).unwrap_or(t).trim_end_matches('\\').to_owned();
    let looks_temp = t.split('\\').any(|c| c.eq_ignore_ascii_case("temp") || c.eq_ignore_ascii_case("tmp"));
    let is_windows_temp = t.eq_ignore_ascii_case(&join(&e.windir, "Temp"));
    (looks_temp && !is_windows_temp && !actions::unsafe_to_empty(&t)).then_some(t)
}

/// Packages\<WSL distro>\LocalState folders holding a virtual disk.
fn wsl_disks(e: &Env) -> Vec<Option<String>> {
    let mut out = vec![under(&e.local, r"Docker\wsl"), under(&e.local, "wsl")];
    if let Some(pkgs) = under(&e.local, "Packages") {
        for p in subdirs(&pkgs) {
            let state = join(&p, "LocalState");
            if attributes(&join(&state, "ext4.vhdx")).is_some() {
                out.push(Some(state));
            }
        }
    }
    out
}

/// The list of things that can be cleaned or reviewed on this PC (sizes not measured yet: `size: None`).
/// Fast: only checks which folders exist.
pub fn discover() -> Vec<CleanItem> {
    use CleanAction::*;
    use Safety::*;
    let _q = QuietErrors::new();
    let e = Env::load();
    let mut l = List(Vec::new());
    let home = &e.home;
    let local = &e.local;

    l.0.push(item(
        "recycle-bin",
        "Recycle Bin",
        "Files you deleted. Emptying the Recycle Bin removes them for good.",
        vec!["shell:RecycleBinFolder".into()],
        EmptyRecycleBin,
        Safe,
        false,
    ));

    // ---- temporary files and caches that Windows and apps rebuild
    l.add(
        "temp",
        "Temporary files",
        "Leftovers from apps and installers. Only files untouched for a day are removed; anything in use is skipped.",
        vec![user_temp(&e)],
        DeleteOld,
        Safe,
        false,
    );
    l.add(
        "windows-temp",
        "Windows temporary files",
        "Temporary files from Windows and its services. Needs administrator rights; files in use are skipped.",
        vec![Some(join(&e.windir, "Temp"))],
        DeleteOld,
        Safe,
        true,
    );
    let (paths, names) = browser_caches(&e);
    l.add(
        "browser-cache",
        "Browser caches",
        format!("Cached pages and images from {}. Sites load a little slower the first time.", and_list(&names)),
        paths,
        DeleteOld,
        Safe,
        false,
    );
    l.add(
        "thumbnails",
        "Thumbnail cache",
        "Picture and icon previews File Explorer rebuilds when needed. Files Explorer is using are skipped.",
        vec![under(local, r"Microsoft\Windows\Explorer")],
        DeleteOld,
        Safe,
        false,
    );
    l.add(
        "shader-cache",
        "Shader caches",
        "Precompiled graphics shaders. Games and apps rebuild them, so a first launch may stutter briefly.",
        vec![
            under(local, "D3DSCache"),
            under(local, r"NVIDIA\DXCache"),
            under(local, r"NVIDIA\GLCache"),
            under(&e.local_low, r"NVIDIA\PerDriverVersion\DXCache"),
            under(&e.local_low, r"NVIDIA\PerDriverVersion\GLCache"),
            under(local, r"AMD\DxCache"),
            under(local, r"AMD\DxcCache"),
            under(local, r"AMD\GLCache"),
            under(local, r"AMD\VkCache"),
            under(local, r"Intel\ShaderCache"),
        ],
        DeleteOld,
        Safe,
        false,
    );
    let (paths, names) = app_caches(&e);
    l.add(
        "app-caches",
        "App caches",
        format!("Web caches of {}. The apps rebuild them when needed.", and_list(&names)),
        paths,
        DeleteOld,
        Safe,
        false,
    );
    l.add(
        "error-reports",
        "Error reports",
        "Problem reports Windows has already sent or queued. Reports less than a day old are kept.",
        vec![
            under(local, r"Microsoft\Windows\WER"),
            under(&e.program_data, r"Microsoft\Windows\WER\ReportArchive"),
            under(&e.program_data, r"Microsoft\Windows\WER\ReportQueue"),
        ],
        DeleteOld,
        Safe,
        false,
    );
    l.add(
        "crash-dumps",
        "Crash dumps",
        "Memory dumps apps left behind when they crashed; only useful for debugging those crashes.",
        vec![under(local, "CrashDumps")],
        DeleteOld,
        Safe,
        false,
    );

    // ---- developer caches that re-download when needed
    l.add(
        "npm-cache",
        "npm cache",
        "Packages npm downloaded before. npm downloads them again when a project needs them.",
        vec![env_var("npm_config_cache").or_else(|| under(local, "npm-cache"))],
        DeleteOld,
        Safe,
        false,
    );
    l.add(
        "pip-cache",
        "pip cache",
        "Python packages pip downloaded before. pip downloads them again when needed.",
        vec![env_var("PIP_CACHE_DIR").or_else(|| under(local, r"pip\Cache"))],
        DeleteOld,
        Safe,
        false,
    );
    l.add(
        "yarn-cache",
        "Yarn cache",
        "Packages Yarn downloaded before. Yarn downloads them again when needed.",
        vec![env_var("YARN_CACHE_FOLDER").or_else(|| under(local, r"Yarn\Cache")), under(local, r"Yarn\Berry\cache")],
        DeleteOld,
        Safe,
        false,
    );
    l.add(
        "nuget-cache",
        "NuGet HTTP cache",
        "NuGet's download cache. Packages are downloaded again when a restore needs them.",
        vec![
            env_var("NUGET_HTTP_CACHE_PATH").or_else(|| under(local, r"NuGet\v3-cache")),
            under(local, r"NuGet\plugins-cache"),
        ],
        DeleteOld,
        Safe,
        false,
    );
    l.add(
        "cargo-registry",
        "Cargo downloads",
        "Downloaded .crate archives. Cargo downloads them again when a build needs them.",
        vec![under(home, r".cargo\registry\cache")],
        DeleteOld,
        Safe,
        false,
    );
    l.add(
        "go-build",
        "Go build cache",
        "Go's compiled build cache. Go rebuilds what it needs (the next build is slower).",
        vec![env_var("GOCACHE").or_else(|| under(local, "go-build"))],
        DeleteOld,
        Safe,
        false,
    );

    // ---- big folders worth a look (Glassbox only opens them)
    l.add(
        "downloads",
        "Downloads",
        "Files you downloaded. Review them and delete what you no longer need.",
        vec![e.downloads.clone()],
        Open,
        Review,
        false,
    );
    let models: [(&str, Option<String>); 6] = [
        ("Ollama", env_var("OLLAMA_MODELS").or_else(|| under(home, r".ollama\models"))),
        ("LM Studio", under(home, r".lmstudio\models")),
        ("LM Studio", under(home, r".cache\lm-studio\models")),
        (
            "Hugging Face",
            env_var("HF_HUB_CACHE")
                .or_else(|| env_var("HF_HOME").map(|h| join(&h, "hub")))
                .or_else(|| under(home, r".cache\huggingface")),
        ),
        ("GPT4All", under(local, r"nomic.ai\GPT4All")),
        ("Jan", under(home, r"jan\models")),
    ];
    let mut model_apps: Vec<&str> = Vec::new();
    for (app, p) in &models {
        if p.as_deref().is_some_and(is_dir) && !model_apps.contains(app) {
            model_apps.push(app);
        }
    }
    l.add(
        "ai-models",
        "AI models",
        format!("Models downloaded by {}. Remove the ones you don't use from inside each app.", and_list(&model_apps)),
        models.into_iter().map(|(_, p)| p).collect(),
        Open,
        Review,
        false,
    );
    l.add(
        "virtual-disks",
        "WSL & Docker disks",
        "Virtual disks of WSL distros and Docker. They grow but never shrink on their own; compact them from WSL or Docker Desktop.",
        wsl_disks(&e),
        Open,
        Review,
        false,
    );
    l.add(
        "gradle-caches",
        "Gradle caches",
        "Gradle's dependency and build caches. Large, but Gradle rebuilds them (the next build is slower).",
        vec![env_var("GRADLE_USER_HOME").map(|h| join(&h, "caches")).or_else(|| under(home, r".gradle\caches"))],
        Open,
        Review,
        false,
    );
    l.add(
        "android",
        "Android emulators",
        "Android emulator images. Delete the ones you don't use in Android Studio's Device Manager.",
        vec![env_var("ANDROID_AVD_HOME").or_else(|| under(home, r".android\avd"))],
        Open,
        Review,
        false,
    );
    l.add(
        "nuget-packages",
        "NuGet packages",
        "NuGet's global packages folder. Projects restore what they need on their next build.",
        vec![env_var("NUGET_PACKAGES").or_else(|| under(home, r".nuget\packages"))],
        Open,
        Review,
        false,
    );
    l.add(
        "pnpm-store",
        "pnpm store",
        "Packages shared with your projects through hard links. Clean it with \u{201c}pnpm store prune\u{201d}.",
        vec![under(local, r"pnpm\store"), under(home, ".pnpm-store")],
        Open,
        Review,
        false,
    );

    // ---- system areas: Windows' own Disk Cleanup handles them
    l.add(
        "windows-update",
        "Windows Update files",
        "Update files Windows no longer needs. Disk Cleanup removes them safely.",
        vec![Some(join(&e.windir, r"SoftwareDistribution\Download"))],
        DiskCleanup,
        System,
        true,
    );
    let delivery = join(&e.windir, r"ServiceProfiles\NetworkService\AppData\Local\Microsoft\Windows\DeliveryOptimization\Cache");
    if exists_or_denied(&delivery) {
        l.0.push(item(
            "delivery-optimization",
            "Delivery Optimization",
            "Update files cached to share with other PCs. Disk Cleanup removes them safely.",
            vec![delivery],
            DiskCleanup,
            System,
            true,
        ));
    }
    let sys_drive = actions::system_drive().unwrap_or('C');
    l.add(
        "windows-old",
        "Previous Windows installation",
        "Kept after an upgrade so you can go back. Removing it with Disk Cleanup means you can't roll back.",
        vec![Some(format!(r"{sys_drive}:\Windows.old"))],
        DiskCleanup,
        System,
        true,
    );
    l.0
}

// ================================================================== walking

/// Which files of an item's folders count.
#[derive(Clone, Copy)]
struct Scope {
    recursive: bool,
    filter: Option<fn(&str) -> bool>,
}

impl Scope {
    fn of(id: &str) -> Scope {
        match id {
            // Explorer's caches live next to other Explorer files: only thumbcache_*.db / iconcache_*.db.
            "thumbnails" => Scope {
                recursive: false,
                filter: Some(is_thumb_cache),
            },
            _ => Scope {
                recursive: true,
                filter: None,
            },
        }
    }

    fn wants(&self, name: &[u16]) -> bool {
        self.filter.is_none_or(|f| f(&String::from_utf16_lossy(name)))
    }
}

fn is_thumb_cache(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    (n.starts_with("thumbcache_") || n.starts_with("iconcache_")) && n.ends_with(".db")
}

fn ft(t: &FILETIME) -> u64 {
    ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64
}

fn now_ft() -> u64 {
    let mut t: FILETIME = unsafe { zeroed() };
    unsafe { GetSystemTimeAsFileTime(&mut t) };
    ft(&t)
}

/// Cloud-file reparse tags (IO_REPARSE_TAG_CLOUD, CLOUD_1…F): real folders of OneDrive & co, not links.
fn is_cloud_tag(tag: u32) -> bool {
    tag & 0xFFFF_0FFF == 0x9000_001A
}

struct Entry {
    name: Vec<u16>,
    attrs: u32,
    tag: u32,
    size: u64,
    created: u64,
    written: u64,
    accessed: u64,
}

impl Entry {
    fn from(fd: &WIN32_FIND_DATAW) -> Entry {
        let n = fd.cFileName.iter().position(|&c| c == 0).unwrap_or(fd.cFileName.len());
        Entry {
            name: fd.cFileName[..n].to_vec(),
            attrs: fd.dwFileAttributes,
            tag: if fd.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 { fd.dwReserved0 } else { 0 },
            size: ((fd.nFileSizeHigh as u64) << 32) | fd.nFileSizeLow as u64,
            created: ft(&fd.ftCreationTime),
            written: ft(&fd.ftLastWriteTime),
            accessed: ft(&fd.ftLastAccessTime),
        }
    }

    fn is_dir(&self) -> bool {
        self.attrs & FILE_ATTRIBUTE_DIRECTORY != 0
    }

    fn is_reparse(&self) -> bool {
        self.attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }

    /// A junction, symlink or mount point (cloud folders are real folders).
    fn is_link(&self) -> bool {
        self.is_reparse() && !is_cloud_tag(self.tag)
    }

    /// Would reading it download it from the cloud?
    fn is_cloud_only(&self) -> bool {
        self.attrs & (FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_OFFLINE) != 0
    }

    /// Bytes on this PC (cloud placeholders count as 0).
    fn local_size(&self) -> u64 {
        if self.is_cloud_only() { 0 } else { self.size }
    }

    fn newest(&self) -> u64 {
        self.created.max(self.written).max(self.accessed)
    }
}

fn nul(path: &[u16]) -> Vec<u16> {
    let mut w = Vec::with_capacity(path.len() + 1);
    w.extend_from_slice(path);
    w.push(0);
    w
}

fn join_w(dir: &[u16], name: &[u16]) -> Vec<u16> {
    let mut p = Vec::with_capacity(dir.len() + name.len() + 1);
    p.extend_from_slice(dir);
    if p.last() != Some(&(b'\\' as u16)) {
        p.push(b'\\' as u16);
    }
    p.extend_from_slice(name);
    p
}

/// Find data of the path itself (not its contents).
fn stat(path: &[u16]) -> Option<Entry> {
    let w = nul(path);
    let mut fd: WIN32_FIND_DATAW = unsafe { zeroed() };
    let h = unsafe {
        FindFirstFileExW(
            w.as_ptr(),
            FindExInfoBasic,
            &mut fd as *mut _ as *mut c_void,
            FindExSearchNameMatch,
            null(),
            0,
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return None;
    }
    unsafe { FindClose(h) };
    Some(Entry::from(&fd))
}

/// Calls `f` for every entry of `dir` (no "." / ".."); `f` returns false to stop. Err(win32 error) if unreadable.
fn list_dir(dir: &[u16], mut f: impl FnMut(Entry) -> bool) -> Result<(), u32> {
    let mut pat = dir.to_vec();
    if pat.last() != Some(&(b'\\' as u16)) {
        pat.push(b'\\' as u16);
    }
    pat.extend_from_slice(&[b'*' as u16, 0]);
    let mut fd: WIN32_FIND_DATAW = unsafe { zeroed() };
    let h = unsafe {
        FindFirstFileExW(
            pat.as_ptr(),
            FindExInfoBasic,
            &mut fd as *mut _ as *mut c_void,
            FindExSearchNameMatch,
            null(),
            FIND_FIRST_EX_LARGE_FETCH,
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return Err(unsafe { GetLastError() });
    }
    loop {
        let name = &fd.cFileName;
        let dot = name[0] == b'.' as u16 && (name[1] == 0 || (name[1] == b'.' as u16 && name[2] == 0));
        if !dot && !f(Entry::from(&fd)) {
            break;
        }
        if unsafe { FindNextFileW(h, &mut fd) } == 0 {
            break;
        }
    }
    unsafe { FindClose(h) };
    Ok(())
}

/// (bytes, files) beneath `root`, iteratively, never through links below the root.
/// With `old_before` (a cutoff), only what `delete_old` would remove: files whose times are all older than the
/// cutoff, never a reparse point (links, cloud files, dedup files…), nothing inside one, nothing deeper than
/// `delete_old` goes, and nothing at all when the root itself isn't a plain folder.
fn walk_size(root: &str, scope: Scope, follow_root_link: bool, old_before: Option<u64>, cancel: &AtomicBool) -> (u64, u64) {
    let root_w = actions::long_path(root);
    let Some(top) = stat(&root_w) else {
        return (0, 0);
    };
    if !top.is_dir() {
        return if old_before.is_some() { (0, 0) } else { (top.local_size(), 1) };
    }
    if (top.is_link() && !follow_root_link) || top.attrs & FILE_ATTRIBUTE_RECALL_ON_OPEN != 0 {
        return (0, 0);
    }
    if old_before.is_some() && top.is_reparse() {
        return (0, 0);
    }
    let (mut bytes, mut files, mut seen) = (0u64, 0u64, 0u64);
    // (folder, depth): the root is at depth 1, as in `delete_old`'s stack.
    let mut stack = vec![(root_w, 1usize)];
    while let Some((dir, depth)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let _ = list_dir(&dir, |e| {
            seen += 1;
            if seen % 4096 == 0 && cancel.load(Ordering::Relaxed) {
                return false;
            }
            if e.is_dir() {
                // Never enter links, and never make the cloud download a folder's listing.
                let enter = scope.recursive
                    && !e.is_link()
                    && e.attrs & FILE_ATTRIBUTE_RECALL_ON_OPEN == 0
                    && old_before.is_none_or(|_| !e.is_reparse() && depth <= MAX_DEPTH);
                if enter {
                    stack.push((join_w(&dir, &e.name), depth + 1));
                }
            } else if scope.wants(&e.name) && old_before.is_none_or(|cutoff| !e.is_reparse() && e.newest() < cutoff) {
                bytes += e.local_size();
                files += 1;
            }
            true
        });
    }
    (bytes, files)
}

/// Measure an item: (bytes, files). Blocking; honours `cancel`.
///
/// "Delete old files" items count only what `run` would delete right now (same root, age, link and depth rules
/// as `delete_old`). Two things `run` also skips can't be seen without opening every file, so they are still
/// counted: files another app has open (Explorer's thumbcache_*.db while it runs), and hard-linked files (their
/// data stays under the other names). Files `is_protected` refuses don't occur inside the vetted roots.
pub fn measure(item: &CleanItem, cancel: &AtomicBool) -> (u64, u64) {
    let _q = QuietErrors::new();
    if item.action == CleanAction::EmptyRecycleBin {
        return actions::recycle_bin_size().unwrap_or((0, 0));
    }
    let scope = Scope::of(&item.id);
    // Review items may live behind a link the user made on purpose (models moved to another drive);
    // everything Glassbox deletes from is measured without following any link.
    let follow_root = item.action == CleanAction::Open;
    let old_before = (item.action == CleanAction::DeleteOld).then(|| now_ft().saturating_sub(DAY));
    let (mut bytes, mut files) = (0u64, 0u64);
    for p in &item.paths {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        if old_before.is_some() && actions::unsafe_to_empty(p) {
            continue; // delete_old refuses these roots
        }
        let (b, f) = walk_size(p, scope, follow_root, old_before, cancel);
        bytes += b;
        files += f;
    }
    (bytes, files)
}

// ================================================================== deleting old files

#[derive(Default, Debug)]
struct Tally {
    freed: u64,
    deleted: u64,
    dirs_removed: u64,
    in_use: u64,
    denied: u64,
    recent: u64,
    links: u64,
    protected: u64,
    failed: u64,
    refused_roots: u64,
    /// Entries whose open landed somewhere other than the pinned folder (a link was put in the way).
    redirected: u64,
}

fn file_info(h: &Handle) -> Result<BY_HANDLE_FILE_INFORMATION, u32> {
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { zeroed() };
    if unsafe { GetFileInformationByHandle(h.0, &mut info) } == 0 {
        return Err(unsafe { GetLastError() });
    }
    Ok(info)
}

/// Opens a folder for listing, pinned: nobody can rename or delete it (or anything above it) while we hold it.
/// Err(IS_LINK) if it is a link (or not a folder).
fn pin_dir(path: &[u16]) -> Result<Handle, u32> {
    let w = nul(path);
    let h = unsafe {
        CreateFileW(
            w.as_ptr(),
            FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            null_mut(),
        )
    };
    let Some(h) = Handle::new(h) else {
        return Err(unsafe { GetLastError() });
    };
    let attrs = file_info(&h)?.dwFileAttributes;
    if attrs & FILE_ATTRIBUTE_DIRECTORY == 0 || attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(IS_LINK);
    }
    Ok(h)
}

/// A pinned folder and its real path, as the file system names the open folder
/// ("\Device\HarddiskVolume3\Windows\Temp\x": 8.3 names expanded, no drive-letter lookup).
struct Pinned {
    h: Handle,
    real: Vec<u16>,
}

/// The real path of an open file or folder (see `Pinned`), without a trailing separator.
fn real_path(h: &Handle) -> Option<Vec<u16>> {
    let mut buf = vec![0u16; 512];
    for _ in 0..4 {
        let n = unsafe {
            GetFinalPathNameByHandleW(h.0, buf.as_mut_ptr(), buf.len() as u32, FILE_NAME_NORMALIZED | VOLUME_NAME_NT)
        } as usize;
        if n == 0 {
            return None;
        }
        if n < buf.len() {
            buf.truncate(n);
            while buf.last() == Some(&(b'\\' as u16)) {
                buf.pop();
            }
            return (!buf.is_empty()).then_some(buf);
        }
        buf.resize(n + 1, 0);
    }
    None
}

/// Equal names, ignoring ASCII case (anything else must match exactly).
fn same_name(a: &[u16], b: &[u16]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(&x, &y)| x == y || (x < 0x80 && y < 0x80 && (x as u8).eq_ignore_ascii_case(&(y as u8))))
}

/// `real` is exactly the entry `name` of the folder whose real path is `parent`.
fn is_child_path(real: &[u16], parent: &[u16], name: &[u16]) -> bool {
    let n = parent.len();
    !parent.is_empty()
        && real.len() == n + 1 + name.len()
        && same_name(&real[..n], parent)
        && real[n] == b'\\' as u16
        && same_name(&real[n + 1..], name)
}

// Opening an entry inside a pinned folder: Win32 has no "open relative to a folder handle", NT does.
#[repr(C)]
struct NtName {
    len: u16,
    max: u16,
    buf: *const u16,
}

#[repr(C)]
struct NtObjectAttributes {
    len: u32,
    root: HANDLE,
    name: *const NtName,
    attrs: u32,
    security: *const c_void,
    qos: *const c_void,
}

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    fn NtCreateFile(
        handle: *mut HANDLE,
        access: u32,
        attributes: *const NtObjectAttributes,
        io_status: *mut [usize; 2],
        allocation: *const i64,
        file_attributes: u32,
        share: u32,
        disposition: u32,
        options: u32,
        ea: *const c_void,
        ea_len: u32,
    ) -> i32;
    fn RtlNtStatusToDosError(status: i32) -> u32;
}

const OBJ_CASE_INSENSITIVE: u32 = 0x40;
const NT_FILE_OPEN: u32 = 1;
const NT_DIRECTORY_FILE: u32 = 0x1;
const NT_SYNCHRONOUS_IO_NONALERT: u32 = 0x20;
const NT_OPEN_FOR_BACKUP_INTENT: u32 = 0x4000;
const NT_OPEN_REPARSE_POINT: u32 = 0x20_0000;

fn is_dot(name: &[u16]) -> bool {
    const DOT: u16 = b'.' as u16;
    matches!(name, [DOT] | [DOT, DOT])
}

/// Opens the entry `name` of the pinned folder `dir` (a reparse point is opened itself, not followed). The name
/// is looked up in the open folder, not along a path, so a link put on the folder's path (or on the folder, once
/// emptied) after it was pinned can't send the open anywhere else. Synchronous I/O, like CreateFileW.
fn open_in(dir: &Handle, name: &[u16], access: u32, share: u32, options: u32) -> Result<Handle, u32> {
    // One plain component only: a separator or stream name would reach past the entry itself.
    const BAD: [u16; 4] = [0, b'\\' as u16, b'/' as u16, b':' as u16];
    if name.is_empty() || name.len() > 32_767 || is_dot(name) || name.iter().any(|c| BAD.contains(c)) {
        return Err(123); // ERROR_INVALID_NAME
    }
    let bytes = (name.len() * 2) as u16;
    let nt_name = NtName { len: bytes, max: bytes, buf: name.as_ptr() };
    let attributes = NtObjectAttributes {
        len: size_of::<NtObjectAttributes>() as u32,
        root: dir.0,
        name: &nt_name,
        attrs: OBJ_CASE_INSENSITIVE,
        security: null(),
        qos: null(),
    };
    let mut h: HANDLE = null_mut();
    let mut io_status = [0usize; 2];
    let status = unsafe {
        NtCreateFile(
            &mut h,
            access | SYNCHRONIZE,
            &attributes,
            &mut io_status,
            null(),
            0,
            share,
            NT_FILE_OPEN,
            options | NT_OPEN_REPARSE_POINT | NT_SYNCHRONOUS_IO_NONALERT,
            null(),
            0,
        )
    };
    if status < 0 {
        return Err(unsafe { RtlNtStatusToDosError(status) });
    }
    Handle::new(h).ok_or(6) // ERROR_INVALID_HANDLE
}

/// Pins the subfolder `name` of a pinned folder: like `pin_dir`, but opened inside `dir` and checked to really be
/// that subfolder. Err(IS_LINK) for links, Err(REDIRECTED) if the open landed anywhere else.
fn pin_child(dir: &Pinned, name: &[u16]) -> Result<Pinned, u32> {
    let h = open_in(
        &dir.h,
        name,
        FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ | FILE_SHARE_WRITE,
        NT_DIRECTORY_FILE | NT_OPEN_FOR_BACKUP_INTENT,
    )?;
    let attrs = file_info(&h)?.dwFileAttributes;
    if attrs & FILE_ATTRIBUTE_DIRECTORY == 0 || attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(IS_LINK);
    }
    match real_path(&h) {
        Some(real) if is_child_path(&real, &dir.real, name) => Ok(Pinned { h, real }),
        _ => Err(REDIRECTED),
    }
}

/// `h` (opened by `open_in`) really is the entry `name` of the pinned folder `dir`.
fn is_entry_of(h: &Handle, dir: &Pinned, name: &[u16]) -> bool {
    real_path(h).is_some_and(|real| is_child_path(&real, &dir.real, name))
}

fn rd_u32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

fn rd_u64(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(at..at.checked_add(8)?)?.try_into().ok()?))
}

/// The FILE_FULL_DIR_INFO records of one GetFileInformationByHandleEx buffer (no "." / ".."), bounds-checked.
fn parse_full_dir(b: &[u8], out: &mut Vec<Entry>) {
    let mut at = 0usize;
    loop {
        let field = |off: usize| at.checked_add(off);
        let rec = (|| {
            let next = rd_u32(b, field(offset_of!(FILE_FULL_DIR_INFO, NextEntryOffset))?)?;
            let attrs = rd_u32(b, field(offset_of!(FILE_FULL_DIR_INFO, FileAttributes))?)?;
            let name_len = rd_u32(b, field(offset_of!(FILE_FULL_DIR_INFO, FileNameLength))?)? as usize;
            let tag = rd_u32(b, field(offset_of!(FILE_FULL_DIR_INFO, EaSize))?)?;
            let created = rd_u64(b, field(offset_of!(FILE_FULL_DIR_INFO, CreationTime))?)?;
            let accessed = rd_u64(b, field(offset_of!(FILE_FULL_DIR_INFO, LastAccessTime))?)?;
            let written = rd_u64(b, field(offset_of!(FILE_FULL_DIR_INFO, LastWriteTime))?)?;
            let size = rd_u64(b, field(offset_of!(FILE_FULL_DIR_INFO, EndOfFile))?)?;
            let from = field(offset_of!(FILE_FULL_DIR_INFO, FileName))?;
            let raw = b.get(from..from.checked_add(name_len)?)?;
            let name: Vec<u16> = raw.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            Some((next, Entry {
                name,
                attrs,
                // For a reparse point the EA size field holds its reparse tag (as in WIN32_FIND_DATAW).
                tag: if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 { tag } else { 0 },
                size,
                created,
                written,
                accessed,
            }))
        })();
        let Some((next, e)) = rec else {
            return;
        };
        if !e.name.is_empty() && !is_dot(&e.name) {
            out.push(e);
        }
        if next == 0 {
            return;
        }
        match at.checked_add(next as usize) {
            Some(n) => at = n,
            None => return,
        }
    }
}

/// The entries of a pinned folder, listed through its handle (a path could lead elsewhere by now).
fn read_pinned(h: &Handle) -> Result<Vec<Entry>, u32> {
    let mut buf = vec![0u64; 8 * 1024]; // 64 KiB, 8-byte aligned as the records are
    let cap = buf.len() * 8;
    let mut out = Vec::new();
    loop {
        let ok = unsafe { GetFileInformationByHandleEx(h.0, FileFullDirectoryInfo, buf.as_mut_ptr() as *mut c_void, cap as u32) };
        if ok == 0 {
            return match unsafe { GetLastError() } {
                2 | 18 => Ok(out), // ERROR_FILE_NOT_FOUND (empty), ERROR_NO_MORE_FILES
                e => Err(e),
            };
        }
        let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, cap) };
        parse_full_dir(bytes, &mut out);
    }
}

/// Marks an exclusively opened file or folder for deletion (it goes when the handle closes).
fn mark_delete(h: &Handle, attrs: u32) -> Result<(), u32> {
    let ex = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_FLAG_DELETE
            | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS
            | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
    };
    let ok = unsafe {
        SetFileInformationByHandle(
            h.0,
            FileDispositionInfoEx,
            &ex as *const _ as *const c_void,
            size_of::<FILE_DISPOSITION_INFO_EX>() as u32,
        )
    };
    if ok != 0 {
        return Ok(());
    }
    let err = unsafe { GetLastError() };
    // Older file systems (FAT, some network shares) only know the classic form, which refuses read-only files.
    if !matches!(err, 1 | 50 | 87) {
        return Err(err);
    }
    let set_attrs = |a: u32| {
        let basic = FILE_BASIC_INFO {
            CreationTime: 0,
            LastAccessTime: 0,
            LastWriteTime: 0,
            ChangeTime: 0,
            FileAttributes: if a == 0 { FILE_ATTRIBUTE_NORMAL } else { a },
        };
        unsafe {
            SetFileInformationByHandle(h.0, FileBasicInfo, &basic as *const _ as *const c_void, size_of::<FILE_BASIC_INFO>() as u32)
        }
    };
    let readonly = attrs & FILE_ATTRIBUTE_READONLY != 0;
    if readonly {
        set_attrs(attrs & !FILE_ATTRIBUTE_READONLY);
    }
    let d = FILE_DISPOSITION_INFO { DeleteFile: true };
    let ok = unsafe {
        SetFileInformationByHandle(h.0, FileDispositionInfo, &d as *const _ as *const c_void, size_of::<FILE_DISPOSITION_INFO>() as u32)
    };
    if ok != 0 {
        return Ok(());
    }
    let err = unsafe { GetLastError() };
    if readonly {
        set_attrs(attrs);
    }
    Err(err)
}

/// Deletes the old file `name` of the pinned folder `dir` (`path` is its full path, for the protection check).
fn delete_file(dir: &Pinned, name: &[u16], path: &[u16], e: &Entry, cutoff: u64, t: &mut Tally) {
    if e.is_reparse() {
        // Symlinks, cloud placeholders (deleting those would delete the cloud copy too), dedup files…
        t.links += 1;
        return;
    }
    if e.newest() >= cutoff {
        t.recent += 1;
        return;
    }
    if actions::is_protected(&String::from_utf16_lossy(path)) {
        t.protected += 1;
        return;
    }
    // No sharing at all: fails if any app has the file open, which is exactly what we want.
    let h = match open_in(&dir.h, name, DELETE | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES, 0, 0) {
        Ok(h) => h,
        Err(err) => {
            match err {
                32 | 33 => t.in_use += 1,
                5 => t.denied += 1,
                2 | 3 => {}
                ERROR_CANT_RESOLVE_FILENAME => t.redirected += 1,
                _ => t.failed += 1,
            }
            return;
        }
    };
    let Ok(info) = file_info(&h) else {
        t.failed += 1;
        return;
    };
    // Re-check through the handle: it may have been replaced since it was listed.
    if info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        t.links += 1;
        return;
    }
    // And make sure the file we hold really is this entry of the pinned folder, wherever links point now.
    if !is_entry_of(&h, dir, name) {
        t.redirected += 1;
        return;
    }
    let newest = ft(&info.ftCreationTime).max(ft(&info.ftLastWriteTime)).max(ft(&info.ftLastAccessTime));
    if newest >= cutoff {
        t.recent += 1;
        return;
    }
    let size = ((info.nFileSizeHigh as u64) << 32) | info.nFileSizeLow as u64;
    match mark_delete(&h, info.dwFileAttributes) {
        Ok(()) => {
            t.deleted += 1;
            // A hard-linked file keeps its data under its other names.
            if info.nNumberOfLinks <= 1 {
                t.freed += size;
            }
        }
        Err(32 | 33) => t.in_use += 1,
        Err(5) => t.denied += 1,
        Err(_) => t.failed += 1,
    }
}

/// Removes the empty subfolder `name` of the pinned folder `dir` if it hasn't changed for a day. Silently keeps
/// anything else.
fn remove_dir(dir: &Pinned, name: &[u16], path: &[u16], cutoff: u64, t: &mut Tally) {
    if actions::is_protected(&String::from_utf16_lossy(path)) {
        return;
    }
    let flags = NT_DIRECTORY_FILE | NT_OPEN_FOR_BACKUP_INTENT;
    let Ok(h) = open_in(&dir.h, name, DELETE | FILE_READ_ATTRIBUTES, 0, flags) else {
        return;
    };
    let Ok(info) = file_info(&h) else {
        return;
    };
    if info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0
        || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || ft(&info.ftCreationTime) >= cutoff
    {
        return;
    }
    if !is_entry_of(&h, dir, name) {
        t.redirected += 1;
        return;
    }
    // Fails with "directory not empty" unless it is.
    if mark_delete(&h, info.dwFileAttributes).is_ok() {
        t.dirs_removed += 1;
    }
}

struct Frame {
    /// "\\?\" path: for the protection checks and the entries' paths (never opened as a path below the root).
    path: Vec<u16>,
    /// Its name in the parent folder (empty for the root).
    name: Vec<u16>,
    dir: Pinned,
    entries: Vec<Entry>,
    is_root: bool,
    /// Creation and last-write times as listed before we touched anything inside.
    created: u64,
    written: u64,
}

#[cfg(test)]
type PinHook = Box<dyn FnMut(&[u16])>;

#[cfg(test)]
thread_local! {
    /// Called with a subfolder's name right after it was pinned and listed (tests act out attacks here).
    static AFTER_PIN: std::cell::RefCell<Option<PinHook>> = const { std::cell::RefCell::new(None) };
}

/// Permanently deletes old, unused files beneath `root` (never `root` itself).
fn delete_old(root: &str, scope: Scope, cutoff: u64, t: &mut Tally) {
    if actions::unsafe_to_empty(root) {
        t.refused_roots += 1;
        return;
    }
    let root_w = actions::long_path(root);
    let pin = match pin_dir(&root_w) {
        Ok(h) => h,
        Err(IS_LINK) => {
            // A root that is a link may point anywhere: refuse it.
            t.refused_roots += 1;
            return;
        }
        Err(5) => {
            t.denied += 1;
            return;
        }
        Err(_) => return,
    };
    let Some(real) = real_path(&pin) else {
        // Without its real path nothing inside could be verified.
        t.failed += 1;
        return;
    };
    let dir = Pinned { h: pin, real };
    let entries = match read_pinned(&dir.h) {
        Ok(v) => v,
        Err(5) => {
            t.denied += 1;
            return;
        }
        Err(_) => return,
    };
    let mut stack = vec![Frame {
        path: root_w,
        name: Vec::new(),
        dir,
        entries,
        is_root: true,
        created: 0,
        written: 0,
    }];
    loop {
        let depth = stack.len();
        let Some(top) = stack.last_mut() else { break };
        let Some(e) = top.entries.pop() else {
            let Some(done) = stack.pop() else { break };
            if !done.is_root {
                let Frame { dir, name, path, created, written, .. } = done;
                // Unpin it, so it can be opened exclusively and removed through its parent's pin.
                drop(dir);
                if created < cutoff && written < cutoff {
                    if let Some(parent) = stack.last() {
                        remove_dir(&parent.dir, &name, &path, cutoff, t);
                    }
                }
            }
            continue;
        };
        let child = join_w(&top.path, &e.name);
        if e.is_dir() {
            if e.is_reparse() {
                t.links += 1;
                continue;
            }
            if !scope.recursive || depth > MAX_DEPTH {
                continue;
            }
            let pinned = pin_child(&top.dir, &e.name).and_then(|d| read_pinned(&d.h).map(|entries| (d, entries)));
            match pinned {
                Ok((dir, entries)) => {
                    stack.push(Frame {
                        path: child,
                        name: e.name,
                        dir,
                        entries,
                        is_root: false,
                        created: e.created,
                        written: e.written,
                    });
                    #[cfg(test)]
                    if let Some(f) = stack.last() {
                        AFTER_PIN.with(|hook| {
                            if let Some(hook) = hook.borrow_mut().as_mut() {
                                hook(&f.name)
                            }
                        });
                    }
                }
                Err(IS_LINK) => t.links += 1,
                Err(REDIRECTED | ERROR_CANT_RESOLVE_FILENAME) => t.redirected += 1,
                Err(5) => t.denied += 1,
                Err(32) => t.in_use += 1,
                Err(_) => t.failed += 1,
            }
        } else if scope.wants(&e.name) {
            delete_file(&top.dir, &e.name, &child, &e, cutoff, t);
        }
    }
}

fn plural(n: u64, one: &str, many: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {many}") }
}

fn summary(t: &Tally, needs_admin: bool) -> String {
    let mut parts = Vec::new();
    if t.deleted > 0 {
        parts.push(format!("Freed {}", fmt::bytes(t.freed)));
    } else {
        parts.push("Nothing to remove right now".to_owned());
    }
    if t.in_use > 0 {
        parts.push(plural(t.in_use, "file in use was skipped", "files in use were skipped"));
    }
    if t.denied > 0 {
        parts.push(if needs_admin && !crate::win::is_admin() {
            plural(t.denied, "item needs administrator rights", "items need administrator rights")
        } else {
            plural(t.denied, "item couldn't be accessed", "items couldn't be accessed")
        });
    }
    if t.deleted == 0 && t.recent > 0 {
        parts.push(plural(t.recent, "file is less than a day old", "files are less than a day old"));
    }
    parts.join(" \u{b7} ")
}

fn delete_old_item(item: &CleanItem) -> Result<(u64, String), String> {
    let cutoff = now_ft().saturating_sub(DAY);
    let scope = Scope::of(&item.id);
    let mut t = Tally::default();
    for root in &item.paths {
        delete_old(root, scope, cutoff, &mut t);
    }
    if t.deleted == 0 && t.refused_roots > 0 && t.refused_roots == item.paths.len() as u64 {
        return Err("Glassbox won't clean this folder: it is a link or holds files that must never be deleted.".into());
    }
    if t.deleted == 0 && t.denied > 0 && item.needs_admin && !crate::win::is_admin() {
        return Err("Needs administrator rights. Restart Glassbox as administrator to clean this.".into());
    }
    Ok((t.freed, summary(&t, item.needs_admin)))
}

// ================================================================== other actions

fn empty_bin() -> Result<(u64, String), String> {
    let before = actions::recycle_bin_size();
    if before.is_some_and(|(_, n)| n == 0) {
        return Ok((0, "The Recycle Bin is already empty".into()));
    }
    actions::empty_recycle_bin()?;
    let after = actions::recycle_bin_size().unwrap_or((0, 0));
    let freed = before.map_or(0, |(b, _)| b.saturating_sub(after.0));
    let mut s = format!("Freed {} from the Recycle Bin", fmt::bytes(freed));
    if after.1 > 0 {
        s.push_str(&format!(" \u{b7} {}", plural(after.1, "item couldn't be removed", "items couldn't be removed")));
    }
    Ok((freed, s))
}

/// Moves the contents of the item's folders (not the folders) to the Recycle Bin.
fn recycle_contents(item: &CleanItem) -> Result<(u64, String), String> {
    let never = AtomicBool::new(false);
    let before = measure(item, &never).0;
    let mut targets: Vec<String> = Vec::new();
    for root in &item.paths {
        if actions::unsafe_to_empty(root) {
            continue;
        }
        let w = actions::long_path(root);
        if stat(&w).is_none_or(|e| e.is_link() || !e.is_dir()) {
            continue;
        }
        let base = actions::plain_path(root);
        let _ = list_dir(&w, |e| {
            if !e.is_link() {
                let p = join(&base, &String::from_utf16_lossy(&e.name));
                if !actions::is_protected(&p) {
                    targets.push(p);
                }
            }
            true
        });
    }
    if targets.is_empty() {
        return Ok((0, "Nothing to move to the Recycle Bin".into()));
    }
    actions::recycle(&targets)?;
    let moved = before.saturating_sub(measure(item, &never).0);
    Ok((moved, format!("Moved {} to the Recycle Bin", fmt::bytes(moved))))
}

fn disk_cleanup(item: &CleanItem) -> Result<(u64, String), String> {
    let drive = actions::system_drive().unwrap_or('C');
    // System categories only appear when Disk Cleanup runs elevated.
    let verb = if crate::win::is_admin() { "open" } else { "runas" };
    actions::shell_execute(verb, "cleanmgr.exe", Some(&format!("/d {drive}:"))).map_err(|e| {
        if e.starts_with("Cancelled") {
            "Disk Cleanup needs administrator approval, which was declined.".to_owned()
        } else {
            e
        }
    })?;
    let what = match item.id.as_str() {
        "windows-update" => Some("Windows Update Cleanup"),
        "delivery-optimization" => Some("Delivery Optimization Files"),
        "windows-old" => Some("Previous Windows installation(s)"),
        _ => None,
    };
    Ok((
        0,
        match what {
            Some(w) => format!("Disk Cleanup is open: tick \u{201c}{w}\u{201d} and press OK"),
            None => "Disk Cleanup is open: choose what to remove and press OK".into(),
        },
    ))
}

/// Perform the item's action. Ok((bytes freed, one-line summary for the user)).
pub fn run(item: &CleanItem) -> Result<(u64, String), String> {
    let _q = QuietErrors::new();
    match item.action {
        CleanAction::EmptyRecycleBin => empty_bin(),
        CleanAction::DeleteOld => delete_old_item(item),
        CleanAction::Recycle => recycle_contents(item),
        CleanAction::Open => {
            let Some(p) = item.paths.first() else {
                return Err("There's no folder to open.".into());
            };
            actions::open(p);
            Ok((0, format!("Opened {} in File Explorer", item.title)))
        }
        CleanAction::DiskCleanup => disk_cleanup(item),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_lists() {
        assert_eq!(and_list(&["Chrome"]), "Chrome");
        assert_eq!(and_list(&["Chrome", "Edge"]), "Chrome and Edge");
        assert_eq!(and_list(&["Chrome", "Edge", "Firefox"]), "Chrome, Edge and Firefox");
        assert!(is_thumb_cache("thumbcache_256.db"));
        assert!(is_thumb_cache("IconCache_idx.db"));
        assert!(!is_thumb_cache("thumbcache_256.db-wal"));
        assert!(!is_thumb_cache("NotifyIcon"));
        assert!(same_or_inside(r"C:\a\B", r"c:\A"));
        assert!(!same_or_inside(r"C:\ab", r"C:\a"));
        assert!(is_cloud_tag(0x9000_001A));
        assert!(is_cloud_tag(0x9000_701A));
        assert!(!is_cloud_tag(0xA000_0003)); // mount point / junction
        assert!(!is_cloud_tag(0xA000_000C)); // symlink
    }

    #[test]
    fn summaries() {
        let t = Tally { freed: 3 << 30, deleted: 10, in_use: 37, ..Default::default() };
        assert_eq!(summary(&t, false), "Freed 3.0 GB \u{b7} 37 files in use were skipped");
        let t = Tally { recent: 1, ..Default::default() };
        assert_eq!(summary(&t, false), "Nothing to remove right now \u{b7} 1 file is less than a day old");
    }

    // ---- tests that create and delete files: only inside a fresh folder of their own

    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::FileTimesExt;
    use std::path::{Path, PathBuf};
    use windows_sys::Win32::Foundation::GENERIC_WRITE;
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::FSCTL_SET_REPARSE_POINT;

    /// A new empty folder for one test: under GLASSBOX_TEST_SCRATCH if set, else the temp folder.
    fn scratch(case: &str) -> PathBuf {
        let base = actions::test_folder();
        let p = base.join(format!("glassbox-{case}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).expect("scratch folder");
        p
    }

    fn w(p: &Path) -> Vec<u16> {
        p.as_os_str().encode_wide().collect()
    }

    fn name(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    /// Sets a file's creation, write and access times to two days ago (handle with attribute access only).
    fn age(p: &Path) {
        use std::os::windows::fs::OpenOptionsExt;
        let then = std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 86_400);
        let f = std::fs::OpenOptions::new().access_mode(FILE_WRITE_ATTRIBUTES).open(p).expect("open");
        f.set_times(std::fs::FileTimes::new().set_accessed(then).set_modified(then).set_created(then)).expect("times");
    }

    /// A file of `bytes` bytes, created, written and read two days ago.
    fn old_file(p: &Path, bytes: usize) {
        std::fs::write(p, vec![b'x'; bytes]).expect("write");
        age(p);
    }

    /// An antivirus scan of a new file can read it after `old_file` aged it, which makes it "accessed now".
    /// Ages the files again until they stay old.
    fn keep_old(files: &[PathBuf]) {
        let day_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(86_400);
        for _ in 0..30 {
            std::thread::sleep(std::time::Duration::from_millis(200));
            let fresh: Vec<&PathBuf> =
                files.iter().filter(|f| std::fs::metadata(f).and_then(|m| m.accessed()).map_or(true, |a| a > day_ago)).collect();
            if fresh.is_empty() {
                return;
            }
            fresh.into_iter().for_each(|f| age(f));
        }
        panic!("something keeps reading the test files");
    }

    /// Turns the empty folder `dir` into a mount point (junction) to `target` through a handle of its own, the way
    /// another process can while `delete_old` holds `dir` pinned.
    fn set_mount_point(dir: &Path, target: &Path) {
        let sub = name(&format!(r"\??\{}", target.display()));
        let print = name(&target.display().to_string());
        let mut b: Vec<u8> = Vec::new();
        b.extend(0xA000_0003u32.to_le_bytes()); // IO_REPARSE_TAG_MOUNT_POINT
        b.extend(((8 + (sub.len() + print.len() + 2) * 2) as u16).to_le_bytes());
        b.extend(0u16.to_le_bytes());
        b.extend(0u16.to_le_bytes());
        b.extend(((sub.len() * 2) as u16).to_le_bytes());
        b.extend((((sub.len() + 1) * 2) as u16).to_le_bytes());
        b.extend(((print.len() * 2) as u16).to_le_bytes());
        for c in sub.iter().chain(&[0]).chain(&print).chain(&[0]) {
            b.extend(c.to_le_bytes());
        }
        let path = nul(&w(dir));
        let h = unsafe {
            CreateFileW(
                path.as_ptr(),
                GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                null_mut(),
            )
        };
        let h = Handle::new(h).expect("open the pinned folder for writing");
        let mut ret = 0u32;
        let ok = unsafe {
            DeviceIoControl(h.0, FSCTL_SET_REPARSE_POINT, b.as_ptr() as *const c_void, b.len() as u32, null_mut(), 0, &mut ret, null_mut())
        };
        assert!(ok != 0, "FSCTL_SET_REPARSE_POINT failed: {}", unsafe { GetLastError() });
    }

    /// Where a plain path-based open of `p` lands (read attributes only).
    fn lands_at(p: &Path) -> String {
        open_path(p).and_then(|h| real_path(&h)).map(|r| String::from_utf16_lossy(&r)).unwrap_or_default()
    }

    /// A path-based open of `p` (read attributes only), the way the old code opened entries.
    fn open_path(p: &Path) -> Option<Handle> {
        let path = nul(&w(p));
        let h = unsafe {
            CreateFileW(
                path.as_ptr(),
                FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE | windows_sys::Win32::Storage::FileSystem::FILE_SHARE_DELETE,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                null_mut(),
            )
        };
        Handle::new(h)
    }

    #[test]
    fn child_paths_and_listings() {
        let parent = name(r"\Device\HarddiskVolume3\Windows\Temp\x");
        assert!(is_child_path(&name(r"\Device\HarddiskVolume3\Windows\Temp\x\app.exe"), &parent, &name("app.exe")));
        assert!(is_child_path(&name(r"\Device\HarddiskVolume3\WINDOWS\temp\X\App.EXE"), &parent, &name("app.exe")));
        assert!(!is_child_path(&name(r"\Device\HarddiskVolume3\Program Files\SomeApp\app.exe"), &parent, &name("app.exe")));
        assert!(!is_child_path(&name(r"\Device\HarddiskVolume3\Windows\Temp\x\y\app.exe"), &parent, &name("app.exe")));
        assert!(!is_child_path(&name(r"\Device\HarddiskVolume3\Windows\Temp\xx\app.exe"), &parent, &name("app.exe")));
        assert!(!is_child_path(&name(r"\Device\HarddiskVolume3\Windows\Temp\x\app.exe2"), &parent, &name("app.exe")));
        assert!(!is_child_path(&name(r"\Device\HarddiskVolume3\Windows\Temp\x"), &parent, &name("")));
        assert!(!is_child_path(&name(r"\a"), &[], &name("a")));
        // FILE_FULL_DIR_INFO records: ".", a file, a junction; then a truncated record that must be ignored.
        let rec = |next: u32, attrs: u32, ea: u32, nm: &str, size: u64| {
            let n = name(nm);
            let mut b = vec![0u8; offset_of!(FILE_FULL_DIR_INFO, FileName) + n.len() * 2];
            b[0..4].copy_from_slice(&next.to_le_bytes());
            let put = |b: &mut Vec<u8>, at: usize, v: &[u8]| b[at..at + v.len()].copy_from_slice(v);
            put(&mut b, offset_of!(FILE_FULL_DIR_INFO, FileAttributes), &attrs.to_le_bytes());
            put(&mut b, offset_of!(FILE_FULL_DIR_INFO, FileNameLength), &((n.len() * 2) as u32).to_le_bytes());
            put(&mut b, offset_of!(FILE_FULL_DIR_INFO, EaSize), &ea.to_le_bytes());
            put(&mut b, offset_of!(FILE_FULL_DIR_INFO, EndOfFile), &size.to_le_bytes());
            put(&mut b, offset_of!(FILE_FULL_DIR_INFO, LastWriteTime), &7u64.to_le_bytes());
            for (i, c) in n.iter().enumerate() {
                put(&mut b, offset_of!(FILE_FULL_DIR_INFO, FileName) + i * 2, &c.to_le_bytes());
            }
            b.resize(b.len().div_ceil(8) * 8, 0);
            b
        };
        let a = rec(0, FILE_ATTRIBUTE_DIRECTORY, 0, ".", 0);
        let a = rec(a.len() as u32, FILE_ATTRIBUTE_DIRECTORY, 0, ".", 0);
        let b = rec(0, 0x20, 99, "cache.bin", 4096);
        let b = rec(b.len() as u32, 0x20, 99, "cache.bin", 4096);
        let c = rec(0, FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT, 0xA000_0003, "link", 0);
        let mut buf = [a, b, c.clone()].concat();
        let mut out = Vec::new();
        parse_full_dir(&buf, &mut out);
        assert_eq!(out.len(), 2);
        assert_eq!((out[0].name.clone(), out[0].size, out[0].written, out[0].tag), (name("cache.bin"), 4096, 7, 0));
        assert!(out[1].is_link() && out[1].tag == 0xA000_0003);
        // A record whose name runs past the end of the buffer: stop without reading out of bounds.
        buf.truncate(buf.len() - 10);
        let mut out = Vec::new();
        parse_full_dir(&buf, &mut out);
        assert_eq!(out.len(), 1);
        parse_full_dir(&[0u8; 7], &mut out);
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn delete_old_is_not_redirected_by_a_mount_point() {
        // root\x is pinned and listed; then "another process" empties x and makes it a mount point to `outside`.
        let case = scratch("redirect");
        let root = case.join("item");
        let x = root.join("x");
        let outside = case.join("outside");
        std::fs::create_dir_all(x.join("sub")).expect("mkdir");
        std::fs::create_dir_all(outside.join("sub")).expect("mkdir");
        for f in ["victim.txt", r"sub\deep.txt"] {
            old_file(&x.join(f), 100);
            old_file(&outside.join(f), 100);
        }
        old_file(&root.join("plain.txt"), 100);
        let attacked = std::rc::Rc::new(std::cell::Cell::new(false));
        let (hx, hout, done) = (x.clone(), outside.clone(), attacked.clone());
        AFTER_PIN.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |pinned: &[u16]| {
                if pinned != name("x").as_slice() || done.get() {
                    return;
                }
                // Removing x's contents works while it is pinned; renaming or deleting x doesn't.
                std::fs::remove_file(hx.join("victim.txt")).expect("empty x");
                std::fs::remove_file(hx.join(r"sub\deep.txt")).expect("empty x");
                std::fs::remove_dir(hx.join("sub")).expect("empty x");
                assert!(std::fs::rename(&hx, hx.with_file_name("x2")).is_err());
                set_mount_point(&hx, &hout);
                // The attack is real: opening x\victim.txt by path now reaches outside\victim.txt.
                let lands = lands_at(&hx.join("victim.txt"));
                assert!(lands.ends_with(r"\outside\victim.txt"), "{lands}");
                done.set(true);
            }));
        });
        let mut t = Tally::default();
        // A cutoff in the future: every file counts as old, so only the guards can keep `outside` safe.
        delete_old(&root.to_string_lossy(), Scope::of("temp"), now_ft() + DAY, &mut t);
        AFTER_PIN.with(|hook| *hook.borrow_mut() = None);
        println!("{t:?}");
        assert!(attacked.get(), "the attack ran");
        assert_eq!(t.redirected, 2, "the file and the subfolder listed in x were both refused");
        assert!(outside.join("victim.txt").exists(), "a file outside the item was deleted");
        assert!(outside.join(r"sub\deep.txt").exists(), "a file outside the item was deleted");
        assert!(!root.join("plain.txt").exists(), "ordinary old files are still deleted");
        assert_eq!(t.deleted, 1);
        let _ = std::fs::remove_dir(&x); // the junction only
        let _ = std::fs::remove_dir_all(&case);
    }

    #[test]
    fn pinned_lookups_stay_in_the_pinned_folder() {
        let case = scratch("pinned");
        let x = case.join("x");
        let outside = case.join("outside");
        std::fs::create_dir_all(&x).expect("mkdir");
        std::fs::create_dir_all(outside.join("sub")).expect("mkdir");
        old_file(&x.join("victim.txt"), 10);
        old_file(&outside.join("victim.txt"), 10);
        let pin = pin_dir(&actions::long_path(&case.to_string_lossy())).expect("pin case");
        let real = real_path(&pin).expect("real path");
        let top = Pinned { h: pin, real };
        let xp = pin_child(&top, &name("x")).expect("pin x");
        let listed: Vec<String> = read_pinned(&xp.h).expect("list x").iter().map(|e| String::from_utf16_lossy(&e.name)).collect();
        assert_eq!(listed, ["victim.txt"]);
        // Entries open fine before the attack, and are recognized as x's own.
        let h = open_in(&xp.h, &name("victim.txt"), FILE_READ_ATTRIBUTES, FILE_SHARE_READ, 0).expect("open");
        assert!(is_entry_of(&h, &xp, &name("victim.txt")));
        drop(h);
        assert!(matches!(open_in(&xp.h, &name(r"..\outside\victim.txt"), FILE_READ_ATTRIBUTES, 0, 0), Err(123)));
        std::fs::remove_file(x.join("victim.txt")).expect("empty x");
        set_mount_point(&x, &outside);
        assert!(lands_at(&x.join("victim.txt")).ends_with(r"\outside\victim.txt"));
        match open_in(&xp.h, &name("victim.txt"), FILE_READ_ATTRIBUTES, FILE_SHARE_READ, 0) {
            Err(e) => println!("open inside the pinned folder: not found (error {e})"),
            Ok(h) => {
                println!("open inside the pinned folder reached {:?}", real_path(&h).map(|r| String::from_utf16_lossy(&r)));
                assert!(!is_entry_of(&h, &xp, &name("victim.txt")), "a redirected open must not pass the check");
            }
        }
        // The second guard: a handle that did go through the link (opened by path here) fails the check.
        let via_path = open_path(&x.join("victim.txt")).expect("path-based open");
        assert!(!is_entry_of(&via_path, &xp, &name("victim.txt")));
        drop(via_path);
        let sub = pin_child(&xp, &name("sub"));
        println!("pin of sub inside the pinned folder: {:?}", sub.as_ref().err());
        assert!(sub.is_err());
        // x itself is now a link: removing it through its parent's pin is refused too.
        drop(xp);
        let mut t = Tally::default();
        remove_dir(&top, &name("x"), &w(&x), now_ft() + DAY, &mut t);
        assert!(std::fs::symlink_metadata(&x).is_ok() && outside.join("sub").exists());
        drop(top);
        let _ = std::fs::remove_dir(&x);
        let _ = std::fs::remove_dir_all(&case);
    }

    #[test]
    fn measure_counts_what_delete_old_removes() {
        let case = scratch("measure");
        let root = case.join("item");
        let outside = case.join("outside");
        std::fs::create_dir_all(root.join("sub")).expect("mkdir");
        std::fs::create_dir_all(root.join("link")).expect("mkdir");
        std::fs::create_dir_all(&outside).expect("mkdir");
        old_file(&root.join("old.bin"), 1000);
        old_file(&root.join(r"sub\old2.bin"), 300);
        std::fs::write(root.join("new.bin"), vec![b'y'; 500]).expect("write");
        old_file(&outside.join("far.bin"), 700);
        keep_old(&[root.join("old.bin"), root.join(r"sub\old2.bin"), outside.join("far.bin")]);
        set_mount_point(&root.join("link"), &outside);
        let root_s = root.to_string_lossy().into_owned();
        let never = AtomicBool::new(false);
        let clean = item("temp", "Temporary files", "", vec![root_s.clone()], CleanAction::DeleteOld, Safety::Safe, false);
        // Old files only; not the new one, not through the link.
        assert_eq!(measure(&clean, &never), (1300, 2));
        // Review items still show everything that is there.
        let review = item("downloads", "Downloads", "", vec![root_s], CleanAction::Open, Safety::Review, false);
        assert_eq!(measure(&review, &never), (1800, 3));
        // What "You can free up" promised is what a run frees, and nothing is left to promise afterwards.
        let (freed, summary) = delete_old_item(&clean).expect("run");
        println!("{summary}");
        assert_eq!(freed, 1300);
        assert_eq!(measure(&clean, &never), (0, 0));
        assert!(root.join("new.bin").exists() && outside.join("far.bin").exists());
        let _ = std::fs::remove_dir(root.join("link"));
        let _ = std::fs::remove_dir_all(&case);
    }

    #[test]
    fn discovered_roots_are_safe() {
        // Pure check (deletes nothing): every folder Glassbox would delete from passes the root guard,
        // and nothing it offers to delete from is a protected folder's parent.
        for it in discover() {
            if it.action == CleanAction::DeleteOld {
                for p in &it.paths {
                    assert!(!actions::unsafe_to_empty(p), "{}: {p} would be refused", it.id);
                }
            }
        }
    }
}
