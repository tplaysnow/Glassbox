//! Glassbox itself: what it shows and how, things it opens for the user, and requests that wait for them.

use std::sync::mpsc;
use std::time::Duration;

use super::system::program_file;
use super::{drive_letter, local_path, sample};
use crate::gpu::GPage;
use crate::mcp::json::{json, Json};
use crate::mcp::tool::{int, one_of, reason, text, Args, Kind, Arg, Output, Reply, Risk, Tool};
use crate::mcp::{Ask, Cost, Ctx, LookChange, Show, UiCmd, WindowCmd};
use crate::net::Page;
use crate::storage::{actions, SPage};
use crate::win;

const PAGES: &[&str] = &[
    "processes", "network", "devices", "connections", "interfaces", "storage", "disks", "space", "cleanup", "gpu", "gpu_processes", "ai",
];
const SPEEDS: [(&str, u32); 4] = [("0.5s", 500), ("1s", 1000), ("2s", 2000), ("paused", 0)];
const OPEN: &[&str] = &[
    "file_location", "folder", "drive_properties", "optimize_drives", "disk_management", "format_drive", "storage_settings", "location_settings", "device_page",
];

/// "1s", "paused".
pub fn speed_word(ms: u32) -> &'static str {
    SPEEDS.iter().find(|s| s.1 == ms).map_or("1s", |s| s.0)
}

fn percent(name: &'static str, max: i64, about: &'static str) -> Arg {
    Arg { name, about, kind: Kind::Int(0, max), required: false }
}

pub fn tools() -> Vec<Tool> {
    vec![
        Tool {
            name: "show_in_glassbox",
            title: "Show in Glassbox",
            about: "Opens a page in the Glassbox window and picks what you name there, so the user sees what you are talking about: a process, a device, a drive, a folder in the space analysis. Brings the window back if it is minimized.",
            risk: Risk::App,
            destroys: false,
            outside: false,
            args: vec![
                one_of("page", PAGES, "The page to open. Left out, it follows from what you pick."),
                int("pid", 1, u32::MAX as i64, "Select this process."),
                text("search", "Put this in the page's search field (processes, devices, connections, gpu_processes)."),
                one_of("view", &["list", "tree"], "How to list processes."),
                text("device", "Select this network device: its name or IP address."),
                text("drive", "Select this drive, for example C."),
                int("disk", 0, 255, "Select this physical disk by its number."),
                text("folder", "Go to this folder in the space analysis (analyze_space has to cover it first)."),
            ],
            doing: |a| match a.text("page") {
                Some(p) => format!("Opened {} in Glassbox", page_label(p)),
                None => "Showed something in Glassbox".into(),
            },
            run: show,
        },
        Tool {
            name: "change_glassbox",
            title: "Change Glassbox",
            about: "Changes Glassbox itself, not the PC: how often it refreshes, its glass look (see-through, glow, shine, ambient light, frosted or clear), or the window (minimize, restore, maximize, close). Closing it also ends your access.",
            risk: Risk::App,
            destroys: false,
            outside: false,
            args: vec![
                one_of("refresh", &["0.5s", "1s", "2s", "paused"], "How often readings refresh."),
                percent("transparency", 100, "How much of the desktop shows through, in percent."),
                percent("glow", 200, "How much graphs glow, in percent. 100 is normal."),
                percent("shine", 200, "How much the glass shines, in percent. 100 is normal."),
                percent("ambient", 200, "How strong the colored light in the background is, in percent. 100 is normal."),
                one_of("backdrop", &["frosted", "clear"], "Blur what is behind the window, or not."),
                one_of("appearance", &["reset"], "Put the look back to how it came."),
                one_of("window", &["minimize", "restore", "maximize", "close"], "What to do with the window."),
            ],
            doing: |_| "Changed how Glassbox looks or refreshes".into(),
            run: change,
        },
        Tool {
            name: "take_screenshot",
            title: "Picture of Glassbox",
            about: "A picture of the Glassbox window as the user sees it now. The other tools give you the numbers; use this to check how something looks or what is on their screen. Doesn't show other windows.",
            risk: Risk::Look,
            destroys: false,
            outside: false,
            args: vec![],
            doing: |_| "Took a picture of the Glassbox window".into(),
            run: picture,
        },
        Tool {
            name: "open_in_windows",
            title: "Open in Windows",
            about: "Opens something outside Glassbox on the user's screen: a file's place in Explorer (file_location, with path or pid), a folder, a drive's properties, Windows' own tools (optimize_drives, disk_management, storage_settings, location_settings), the Format window of a drive (the user has to start the formatting there), or the web page of a device on the network.",
            risk: Risk::Change,
            destroys: false,
            outside: false,
            args: vec![
                one_of("what", OPEN, "What to open.").required(),
                text("path", "For file_location and folder: the full path."),
                int("pid", 1, u32::MAX as i64, "For file_location: show this process's program file."),
                text("drive", "For drive_properties and format_drive: the drive letter."),
                text("device", "For device_page: the device's name or IP address."),
                reason().required(),
            ],
            doing: |a| format!("Asked to open {}", open_label(a.text("what").unwrap_or(""))),
            run: open,
        },
        Tool {
            name: "restart_as_admin",
            title: "Restart as administrator",
            about: "Restarts Glassbox with administrator rights, which closing network connections, some cleanups and full details about system processes need. Windows asks the user to confirm. Your access comes back by itself after a few seconds.",
            risk: Risk::Change,
            destroys: false,
            outside: false,
            args: vec![reason().required()],
            doing: |_| "Asked to restart Glassbox as administrator".into(),
            run: elevate,
        },
        Tool {
            name: "stop_task",
            title: "Stop a scan",
            about: "Stops something long that Glassbox is doing: the network scan, port scans, or the space analysis. What was found so far stays.",
            risk: Risk::App,
            destroys: false,
            outside: false,
            args: vec![one_of("what", &["network_scan", "port_scans", "space_analysis"], "What to stop.").required()],
            doing: |a| format!("Stopped the {}", a.text("what").unwrap_or("").replace('_', " ")),
            run: stop,
        },
        Tool {
            name: "check_request",
            title: "Check on a request",
            about: "The outcome of something you asked for that was still \"waiting_for_user\" or \"running\". Waits up to 25 seconds for it. Tell the user to look at the Glassbox window before you call this.",
            risk: Risk::Look,
            destroys: false,
            outside: false,
            args: vec![int("request", 1, i64::MAX, "The request number you were given.").required()],
            doing: |_| "Waited for your answer".into(),
            run: |cx, a| cx.collect(a.int("request").unwrap_or(0) as u64),
        },
    ]
}

// ------------------------------------------------------------------ the window

fn page_label(p: &str) -> &'static str {
    match p {
        "network" => "Network",
        "devices" => "Network \u{203a} Devices",
        "connections" => "Network \u{203a} Connections",
        "interfaces" => "Network \u{203a} Interfaces",
        "storage" => "Storage",
        "disks" => "Storage \u{203a} Disks",
        "space" => "Storage \u{203a} Space",
        "cleanup" => "Storage \u{203a} Cleanup",
        "gpu" => "GPU",
        "gpu_processes" => "GPU \u{203a} Processes",
        "ai" => "AI",
        _ => "Processes",
    }
}

fn show(cx: &Ctx, a: &Args) -> Reply {
    let mut s = Show::default();
    // What is picked says which page it is on, unless one is named.
    let page = a.text("page").unwrap_or_else(|| {
        if a.has("device") {
            "devices"
        } else if a.has("folder") {
            "space"
        } else if a.has("disk") {
            "disks"
        } else if a.has("drive") {
            "storage"
        } else {
            "processes"
        }
    });
    match page {
        "network" => (s.tab, s.net) = (Some("network"), Some(Page::Overview)),
        "devices" => (s.tab, s.net) = (Some("network"), Some(Page::Devices)),
        "connections" => (s.tab, s.net) = (Some("network"), Some(Page::Connections)),
        "interfaces" => (s.tab, s.net) = (Some("network"), Some(Page::Interfaces)),
        "storage" => (s.tab, s.stor) = (Some("storage"), Some(SPage::Overview)),
        "disks" => (s.tab, s.stor) = (Some("storage"), Some(SPage::Disks)),
        "space" => (s.tab, s.stor) = (Some("storage"), Some(SPage::Space)),
        "cleanup" => (s.tab, s.stor) = (Some("storage"), Some(SPage::Cleanup)),
        "gpu" => (s.tab, s.gpu) = (Some("gpu"), Some(GPage::Overview)),
        "gpu_processes" => (s.tab, s.gpu) = (Some("gpu"), Some(GPage::Processes)),
        "ai" => s.tab = Some("ai"),
        _ => s.tab = Some("processes"),
    }
    let mut picked = None;
    if let Some(pid) = a.int("pid") {
        let (snap, _) = sample(cx)?;
        let p = snap.procs.iter().find(|p| i64::from(p.pid) == pid).ok_or_else(|| format!("No process has PID {pid} (any more)."))?;
        s.pid = Some(p.pid);
        picked = Some(format!("{} (PID {pid})", p.name));
    }
    if let Some(d) = a.text("device") {
        let d = super::network::find_device(cx, d)?;
        picked = Some(d.display_name());
        s.device = Some(d.key);
    }
    if let Some(d) = a.text("drive") {
        let l = drive_letter(d)?;
        s.drive = Some(l);
        picked = Some(format!("{l}:"));
    }
    if let Some(n) = a.int("disk") {
        s.disk = Some(n as u32);
        picked = Some(format!("disk {n}"));
    }
    if let Some(f) = a.text("folder") {
        let f = local_path(f)?;
        super::storage::covered(cx, &f)?;
        picked = Some(f.clone());
        s.folder = Some(f);
    }
    s.search = a.text("search").map(str::to_owned);
    s.tree = a.text("view").map(|v| v == "tree");
    cx.ui(UiCmd::Show(Box::new(s)));
    let done = match picked {
        Some(p) => format!("Glassbox shows {p} on {}", page_label(page)),
        None => format!("Glassbox shows {}", page_label(page)),
    };
    Ok(json!({"done": done}).into())
}

fn change(cx: &Ctx, a: &Args) -> Reply {
    let mut did = Vec::new();
    if let Some((word, ms)) = a.text("refresh").and_then(|r| SPEEDS.iter().find(|s| s.0 == r)) {
        cx.ui(UiCmd::Speed(*ms));
        did.push(if *ms == 0 { "paused the refresh".to_owned() } else { format!("readings refresh every {word}") });
    }
    let part = |k: &str| a.int(k).map(|v| v as f32 / 100.0);
    let look = LookChange {
        reset: a.has("appearance"),
        transparency: part("transparency"),
        glow: part("glow"),
        shine: part("shine"),
        ambient: part("ambient"),
        frosted: a.text("backdrop").map(|b| b == "frosted"),
    };
    if look != LookChange::default() {
        cx.ui(UiCmd::Look(look));
        did.push(if look.reset { "put the look back".to_owned() } else { "changed the look".to_owned() });
    }
    if let Some(w) = a.text("window") {
        let cmd = match w {
            "minimize" => WindowCmd::Minimize,
            "maximize" => WindowCmd::Maximize,
            "close" => WindowCmd::Close,
            _ => WindowCmd::Restore,
        };
        cx.ui(UiCmd::Window(cmd));
        did.push(format!("window: {w}"));
    }
    if did.is_empty() {
        return Err("Say what to change: refresh, transparency, glow, shine, ambient, backdrop, appearance or window.".into());
    }
    Ok(json!({"done": (did.join(", "))}).into())
}

fn picture(cx: &Ctx, _: &Args) -> Reply {
    if cx.window().minimized {
        return Err("The Glassbox window is minimized, so there is nothing to take a picture of. change_glassbox can restore it.".into());
    }
    let (tx, rx) = mpsc::channel();
    cx.ui(UiCmd::Shot(tx));
    let png = cx.wait(Duration::from_secs(8), || match rx.try_recv() {
        Ok(r) => Some(r),
        Err(mpsc::TryRecvError::Empty) => None,
        Err(mpsc::TryRecvError::Disconnected) => Some(Err("The window couldn't be captured.".into())),
    });
    let png = png.unwrap_or_else(|| Err("The window didn't answer in time.".into()))?;
    let w = cx.window();
    let page = if w.page.is_empty() { w.tab.to_owned() } else { format!("{} > {}", w.tab, w.page) };
    Ok(Output { data: json!({"showing": page}).with_some("selected", w.selected), image: Some(png) })
}

// ------------------------------------------------------------------ outside Glassbox

fn open_label(what: &str) -> &'static str {
    match what {
        "file_location" => "a file's location",
        "folder" => "a folder",
        "drive_properties" => "a drive's properties",
        "optimize_drives" => "Optimize Drives",
        "disk_management" => "Disk Management",
        "format_drive" => "the Format window",
        "storage_settings" => "Storage settings",
        "location_settings" => "Location settings",
        _ => "a device's web page",
    }
}

fn open(cx: &Ctx, a: &Args) -> Reply {
    let what = a.text("what").unwrap_or("");
    let drive = || drive_letter(a.text("drive").ok_or_else(|| format!("{what} needs a drive."))?);
    let hwnd = cx.back.hwnd;
    type Act = Box<dyn FnOnce() -> Result<(), String> + Send>;
    fn plain(f: impl FnOnce() + Send + 'static) -> Act {
        Box::new(move || {
            f();
            Ok(())
        })
    }
    let (title, detail, cost, act): (String, String, Cost, Act) = match what {
        "file_location" => {
            let path = match (a.text("path"), a.int("pid")) {
                (Some(p), _) => local_path(p)?,
                (None, Some(pid)) => program_file(cx, pid)?,
                _ => return Err("file_location needs a path or a pid.".into()),
            };
            if !std::path::Path::new(&path).exists() {
                return Err(format!("There is nothing at {path}."));
            }
            ("Show a file in Explorer".into(), path.clone(), Cost::Free, plain(move || actions::reveal(&path)))
        }
        "folder" => {
            let path = local_path(a.text("path").ok_or("folder needs a path.")?)?;
            if !std::path::Path::new(&path).is_dir() {
                return Err(format!("{path} isn't a folder."));
            }
            ("Open a folder in Explorer".into(), path.clone(), Cost::Free, Box::new(move || actions::open_folder(&path)))
        }
        "drive_properties" => {
            let l = drive()?;
            super::storage::volume(cx, l)?;
            (format!("Open the properties of {l}:"), String::new(), Cost::Free, plain(move || actions::properties(hwnd, &format!("{l}:\\"))))
        }
        "format_drive" => {
            let l = drive()?;
            let v = super::storage::volume(cx, l)?;
            if let Some(why) = actions::format_refusal(l) {
                return Err(why);
            }
            let stor = cx.back.stor.clone();
            (
                format!("Open Windows' Format window for {l}:"),
                v.display_name(),
                Cost::Care("Formatting erases the drive. Nothing happens until you start it in that window.".into()),
                plain(move || stor.format_dialog(hwnd, l)),
            )
        }
        "optimize_drives" => ("Open Windows' Optimize Drives".into(), String::new(), Cost::Free, plain(actions::optimize)),
        "disk_management" => ("Open Windows' Disk Management".into(), String::new(), Cost::Free, plain(actions::disk_management)),
        "storage_settings" => ("Open Windows' Storage settings".into(), String::new(), Cost::Free, plain(actions::storage_settings)),
        "location_settings" => ("Open Windows' Location settings".into(), "Wi-Fi names need location access".into(), Cost::Free, plain(|| {
            let _ = actions::shell_execute("open", crate::net::info::LOCATION_SETTINGS_URI, None);
        })),
        _ => {
            let d = super::network::find_device(cx, a.text("device").ok_or("device_page needs a device.")?)?;
            let url = crate::netui::devices::web_url(&d).ok_or_else(|| format!("{} has no web page that Glassbox knows of. scan_ports may find one.", d.display_name()))?;
            (format!("Open the web page of {}", d.display_name()), url.clone(), Cost::Free, plain(move || crate::netui::devices::open_url(url)))
        }
    };
    let done = format!("Opened {}", open_label(what));
    cx.ask(Ask { title, detail, items: vec![], cost, always: true }, move || {
        act()?;
        Ok(json!({"done": done, "note": "It opened on the user's screen; you can't see it."}).into())
    })
}

fn elevate(cx: &Ctx, _: &Args) -> Reply {
    if cx.back.admin {
        return Err("Glassbox already runs as administrator.".into());
    }
    let hub = cx.hub.clone();
    let ask = Ask { title: "Restart Glassbox as administrator".into(), detail: "Windows asks you to confirm it".into(), items: vec![], cost: Cost::Free, always: false };
    cx.ask(ask, move || {
        if !win::relaunch_as_admin() {
            return Err("The user didn't confirm it with Windows, so Glassbox goes on without administrator rights.".into());
        }
        // The new window is on its way; this one closes once the answer is out.
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(900));
            hub.ui(UiCmd::Window(WindowCmd::Close));
        });
        Ok(json!({"done": "Glassbox is restarting as administrator", "note": "Wait about 5 seconds before the next call."}).into())
    })
}

fn stop(cx: &Ctx, a: &Args) -> Reply {
    let b = cx.back;
    let (was, what) = match a.text("what").unwrap_or("") {
        "network_scan" => {
            let on = b.net.is_scanning();
            b.net.cancel_scan();
            (on, "network scan")
        }
        "port_scans" => {
            b.net.cancel_ports();
            (true, "port scans")
        }
        _ => {
            let on = b.stor.is_analyzing();
            b.stor.cancel_analyze();
            (on, "space analysis")
        }
    };
    let done: Json = if was { format!("Stopping the {what}").into() } else { format!("No {what} was running").into() };
    Ok(json!({"done": done}).into())
}
