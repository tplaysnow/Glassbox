//! Drives and disks, what fills them, and cleaning up.

use std::sync::Arc;
use std::time::{Duration, Instant};

use super::{drive_letter, gb, local_path, mb, mb_per_s, more, moves, pct};
use crate::mcp::json::{json, round, Json};
use crate::mcp::tool::{flag, int, one_of, reason, text, texts, Args, Reply, Risk, Tool};
use crate::mcp::{plain, Ask, Cost, Ctx};
use crate::storage::model::*;
use crate::storage::{actions, analyzer, SPage, StorHub};
use crate::{fmt, win};

pub fn tools() -> Vec<Tool> {
    vec![
        Tool {
            name: "list_drives",
            title: "Drives and disks",
            about: "The drives (C:, D: ...) with free space and activity, and the physical disks behind them with model, health, temperature and wear. detail adds partitions and all health counters.",
            risk: Risk::Look,
            destroys: false,
            outside: false,
            args: vec![flag("detail", "Also partitions, serial numbers and every health counter."), text("drive", "Only this drive and its disk, for example C.")],
            doing: |a| match a.text("drive") {
                Some(d) => format!("Looked at drive {}", d.to_uppercase()),
                None => "Looked at the drives".into(),
            },
            run: drives,
        },
        Tool {
            name: "eject_drive",
            title: "Eject a drive",
            about: "Safely removes a USB drive or memory card, so it can be unplugged. Every drive on the same device goes with it. The user is asked first.",
            risk: Risk::Change,
            destroys: false,
            outside: false,
            args: vec![text("drive", "The drive letter, for example E.").required(), reason().required()],
            doing: |a| format!("Asked to eject drive {}", a.text("drive").unwrap_or("").to_uppercase()),
            run: eject,
        },
        Tool {
            name: "analyze_space",
            title: "What takes up space",
            about: "What fills a drive or folder: its biggest folders and files, largest first. The first look at a drive reads all of it, which takes from seconds to a few minutes; then every folder in it is answered at once, so go deeper by calling it again with a folder. view \"largest_files\" lists the biggest files anywhere below, \"types\" adds up by kind (videos, games, AI models...). The result also shows in Glassbox under Storage > Space.",
            risk: Risk::Look,
            destroys: false,
            outside: false,
            args: vec![
                text("path", "The drive or folder, for example C:\\ or C:\\Users\\name\\Videos.").required(),
                one_of("view", &["folders", "largest_files", "types"], "Default: folders."),
                flag("rescan", "Read it again instead of using what was found last time."),
                flag("even_if_failing", "Read a disk that reports problems anyway. Reading all of it can make them worse, so Glassbox asks the user first."),
                int("limit", 1, 100, "How many to list. Default: 25."),
            ],
            doing: |a| format!("Looked at what fills {}", a.text("path").unwrap_or("a drive")),
            run: space,
        },
        Tool {
            name: "move_to_recycle_bin",
            title: "Move to the Recycle Bin",
            about: "Moves files or folders to the Recycle Bin; the user can restore them from there. Only things analyze_space has shown, and never what Windows or the user's profile needs. The space is free once the Recycle Bin is emptied. The user is asked first.",
            risk: Risk::Change,
            destroys: false,
            outside: false,
            args: vec![texts("paths", 50, "Full paths, as analyze_space gave them.").required(), reason().required()],
            doing: |a| match a.texts("paths").len() {
                1 => "Asked to move something to the Recycle Bin".into(),
                n => format!("Asked to move {n} items to the Recycle Bin"),
            },
            run: recycle,
        },
        Tool {
            name: "list_cleanup",
            title: "Cleanup suggestions",
            about: "What could be cleaned up and how much space it takes: Recycle Bin, temporary files, browser and app caches, developer and AI model caches, old Windows files. Each has an id for run_cleanup. \"safe\" ones rebuild themselves or are junk; \"review\" ones may matter to the user. Also shows the Storage Sense settings.",
            risk: Risk::Look,
            destroys: false,
            outside: false,
            args: vec![flag("rescan", "Measure everything again first.")],
            doing: |_| "Looked at cleanup suggestions".into(),
            run: cleanup,
        },
        Tool {
            name: "run_cleanup",
            title: "Clean up",
            about: "Cleans items from list_cleanup for good: empties the Recycle Bin, deletes temporary files and caches older than a day (files in use are skipped). This can't be undone. The user is asked first. \"review\" items can't be cleaned this way: look into them with analyze_space.",
            risk: Risk::Change,
            destroys: true,
            outside: false,
            args: vec![texts("ids", 20, "The ids from list_cleanup, for example temp, browser-cache.").required(), reason().required()],
            doing: |a| format!("Asked to clean up {}", a.texts("ids").join(", ")),
            run: clean,
        },
        Tool {
            name: "set_storage_sense",
            title: "Change Storage Sense",
            about: "Changes Windows' Storage Sense, which cleans up by itself. Only what you name changes. Days: 0 means never. The user is asked first.",
            risk: Risk::Change,
            destroys: false,
            outside: false,
            args: vec![
                flag("on", "Whether it runs by itself."),
                one_of("runs", &["daily", "weekly", "monthly", "when_low_on_space"], "How often."),
                flag("temporary_files", "Delete temporary files that apps aren't using."),
                int("recycle_bin_days", 0, 365, "Delete what has been in the Recycle Bin longer than this."),
                int("downloads_days", 0, 365, "Delete files in Downloads that weren't opened for this long."),
                int("onedrive_days", 0, 365, "Make OneDrive files online-only that weren't opened for this long."),
                reason().required(),
            ],
            doing: |_| "Asked to change Storage Sense".into(),
            run: sense,
        },
    ]
}

/// Waits without a call to report to (for work that goes on after the call has returned).
fn until(time: Duration, mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + time;
    while !done() {
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

// ------------------------------------------------------------------ drives and disks

/// The drives and disks, read just now.
fn fresh(cx: &Ctx, rates: bool) -> Arc<Drives> {
    let hub = &cx.back.stor;
    let asked = Instant::now();
    hub.want(SPage::Disks, Duration::from_secs(5));
    let ok = |t: Option<Instant>| t.is_some_and(|t| t >= asked);
    cx.wait(Duration::from_millis(4000), || {
        let d = hub.view().drives.clone();
        (ok(d.updated) && d.disks_updated.is_some() && (!rates || ok(d.rates_updated))).then_some(())
    });
    hub.view().drives.clone()
}

/// The drive with letter `l`.
pub fn volume(cx: &Ctx, l: char) -> Result<Volume, String> {
    let d = fresh(cx, false);
    d.volumes.iter().find(|v| v.letter == Some(l)).cloned().ok_or_else(|| {
        let have: Vec<String> = d.volumes.iter().filter_map(|v| v.letter).map(|l| format!("{l}:")).collect();
        format!("There is no drive {l}:. This PC has {}.", have.join(", "))
    })
}

fn health(h: &Health) -> &'static str {
    match h.status {
        HealthStatus::Unknown if h.unread => "Not read yet",
        HealthStatus::Healthy => "Healthy",
        HealthStatus::Warning => "Needs attention: it reports problems",
        HealthStatus::Failing => "Failing: back up what is on it now",
        HealthStatus::Unknown => "Not reported",
    }
}

fn disk_row(d: &Disk, all: &[Volume], detail: bool) -> Json {
    let on: Vec<String> = all.iter().filter(|v| v.disks.contains(&d.number)).map(Volume::short_name).collect();
    let mut j = json!({"disk": (d.number), "model": (&d.model), "kind": (d.kind_label()), "size_gb": (gb(d.size)), "drives": on, "health": (health(&d.health))})
        .with_some("temperature_c", d.temperature_c.map(|t| round(f64::from(t), 0)))
        .with_some("wear_percent", d.health.wear_percent)
        .with("busy_percent", pct(d.active))
        .with("read_mb_per_s", mb_per_s(d.read_ps))
        .with("write_mb_per_s", mb_per_s(d.write_ps));
    if d.health.needs_admin && d.health.status == HealthStatus::Unknown {
        j = j.with("note", "Reading its health needs administrator rights.");
    } else {
        j = j.with_some("note", d.health.note.as_deref());
    }
    if !detail {
        return j;
    }
    let h = &d.health;
    let parts: Vec<Json> = d
        .partitions
        .iter()
        .map(|p| {
            let kind = match &p.kind {
                PartKind::Efi => "EFI system",
                PartKind::Msr => "Microsoft reserved",
                PartKind::Data => "Data",
                PartKind::Recovery => "Recovery",
                PartKind::Unallocated => "Unallocated",
                PartKind::Other(s) => s,
            };
            json!({"kind": kind, "size_gb": (gb(p.length))}).with_some("drive", p.letter.map(|l| format!("{l}:"))).with_some("name", (!p.label.is_empty()).then_some(&p.label))
        })
        .collect();
    let some = |s: &str| (!s.trim().is_empty()).then(|| s.trim().to_owned());
    j.with_some("serial", some(&d.serial))
        .with_some("firmware", some(&d.firmware))
        .with_some("trim", d.trim)
        .with("response_ms", round(f64::from(d.latency_ms), 2))
        .with("queue", round(f64::from(d.queue), 1))
        .with_some("warns_at_c", d.temperature_warn_c.map(|t| round(f64::from(t), 0)))
        .with_some("spare_percent", h.available_spare)
        .with_some("powered_on_hours", h.power_on_hours)
        .with_some("power_cycles", h.power_cycles)
        .with_some("unsafe_shutdowns", h.unsafe_shutdowns)
        .with_some("media_errors", h.media_errors)
        .with_some("lifetime_read_tb", h.data_read.map(|b| round(b as f64 / (1u64 << 40) as f64, 1)))
        .with_some("lifetime_written_tb", h.data_written.map(|b| round(b as f64 / (1u64 << 40) as f64, 1)))
        .with("partitions", parts)
}

fn drives(cx: &Ctx, a: &Args) -> Reply {
    let only = a.text("drive").map(drive_letter).transpose()?;
    if let Some(l) = only {
        volume(cx, l)?;
    }
    let d = fresh(cx, true);
    if let (Some(e), true) = (&d.error, d.volumes.is_empty()) {
        return Err(e.clone());
    }
    let vols: Vec<&Volume> = d.volumes.iter().filter(|v| only.is_none() || v.letter == only).collect();
    let rows: Vec<Json> = vols
        .iter()
        .map(|v| {
            let mut j = json!({"drive": (v.short_name()), "name": (v.display_name()), "kind": (v.kind.label())});
            if v.total == 0 {
                return j.with("note", "Empty, or it can't be read.");
            }
            j = j.with("free_gb", gb(v.free)).with("total_gb", gb(v.total)).with("percent_full", pct(v.fill() * 100.0)).with("file_system", &v.fs);
            if moves(v.read_ps + v.write_ps) {
                j = j.with("read_mb_per_s", mb_per_s(v.read_ps)).with("write_mb_per_s", mb_per_s(v.write_ps));
            }
            if v.is_system {
                j = j.with("windows", true);
            }
            if v.read_only {
                j = j.with("read_only", true);
            }
            if !v.disks.is_empty() { j.with("on_disks", v.disks.clone()) } else { j }
        })
        .collect();
    let disks: Vec<Json> =
        d.disks.iter().filter(|k| only.is_none() || vols.iter().any(|v| v.disks.contains(&k.number))).map(|k| disk_row(k, &d.volumes, a.flag("detail"))).collect();
    Ok(json!({"drives": rows, "disks": disks}).into())
}

fn eject(cx: &Ctx, a: &Args) -> Reply {
    let l = drive_letter(a.text("drive").unwrap_or(""))?;
    let v = volume(cx, l)?;
    if v.is_system {
        return Err(format!("{l}: holds Windows; it can't be ejected."));
    }
    let hub = cx.back.stor.clone();
    let also: Vec<String> = hub.view().drives.volumes.iter().filter(|o| o.root != v.root && o.disks.iter().any(|d| v.disks.contains(d))).map(Volume::display_name).collect();
    let detail = if also.is_empty() { "So it can be unplugged safely" } else { "What else is on the same device goes with it:" };
    let ask = Ask { title: format!("Eject {}", v.display_name()), detail: detail.into(), items: also, cost: Cost::Free, always: false };
    cx.ask(ask, move || {
        hub.eject_now(l)?;
        Ok(json!({"done": (format!("{l}: can be unplugged now"))}).into())
    })
}

// ------------------------------------------------------------------ space

/// `path` is `root` or somewhere below it.
fn within(root: &str, path: &str) -> bool {
    let r = root.trim_end_matches('\\');
    path.len() >= r.len() && path.is_char_boundary(r.len()) && path[..r.len()].eq_ignore_ascii_case(r) && matches!(path.as_bytes().get(r.len()), None | Some(b'\\'))
}

/// The folder or file at `path` in the analyzed tree.
fn locate(t: &SpaceTree, path: &str) -> Option<NodeId> {
    if !within(&t.root_path, path) {
        return None;
    }
    let mut id = t.root;
    for part in path[t.root_path.trim_end_matches('\\').len()..].split('\\').filter(|p| !p.is_empty()) {
        let low = part.to_lowercase();
        id = t.node(id)?.children.iter().copied().find(|&c| t.node(c).is_some_and(|n| !n.removed && n.kind != NodeKind::SmallFiles && n.name.to_lowercase() == low))?;
    }
    Some(id)
}

/// The analysis covers `path`; Err says what to do if not.
pub fn covered(cx: &Ctx, path: &str) -> Result<(), String> {
    match cx.back.stor.space_tree() {
        Some((t, _)) if locate(&t, path).is_some() => Ok(()),
        _ => Err(format!("The space analysis doesn't cover {path}. Run analyze_space on it first.")),
    }
}

fn space(cx: &Ctx, a: &Args) -> Reply {
    let path = local_path(a.text("path").unwrap_or(""))?;
    let hub = &cx.back.stor;
    let known = hub.space_tree().filter(|(t, _)| !a.flag("rescan") && locate(t, &path).is_some());
    let tree = match known {
        Some((t, _)) => t,
        None => match scan(cx, hub, &path, a)? {
            Ok(t) => t,
            Err(j) => return Ok(j.into()),
        },
    };
    let Some(id) = locate(&tree, &path) else {
        return Err(format!("{path} isn't in the analysis: it was removed, or it is a small file (those are added up per folder)."));
    };
    let node = tree.node(id).ok_or("The analysis just changed. Try again.")?;
    let limit = a.int("limit").unwrap_or(25) as usize;
    let mut j = json!({"path": (tree.path(id)), "size_gb": (gb(node.size)), "files": (node.files), "folders": (node.dirs), "read": (fmt::ago(tree.scanned_at))});
    if node.denied {
        j = j.with("note", "Windows didn't let Glassbox read all of this folder.");
    }
    if id == tree.root && tree.denied_dirs > 0 {
        j = j.with("unreadable_folders", tree.denied_dirs);
    }
    match a.text("view").unwrap_or("folders") {
        "types" => {
            if id != tree.root {
                return Err(format!("Types are added up for everything that was read: use path {}, or rescan this folder on its own.", tree.root_path));
            }
            let rows: Vec<Json> = tree.categories.iter().filter(|c| c.1 > 0).map(|(c, b, n)| json!({"type": (c.label()), "size_gb": (gb(*b)), "files": (*n)})).collect();
            j = j.with("types", rows);
        }
        "largest_files" => {
            let (v, total) = biggest(&tree, id, limit);
            let rows: Vec<Json> = v
                .iter()
                .filter_map(|&f| {
                    let n = tree.node(f)?;
                    let kind = analyzer::category_of_name(&n.name, n.size).label();
                    Some(json!({"path": (tree.path(f)), "size_mb": (mb(n.size)), "type": kind, "changed": (win::format_start(n.modified))}))
                })
                .collect();
            j = j.with_some("more", more(total, rows.len())).with("files_found", rows).with("left_out", "Files under 1 MB");
        }
        _ => {
            if node.kind != NodeKind::Dir {
                return Ok(j.with("changed", win::format_start(node.modified)).with("type", analyzer::category_of_name(&node.name, node.size).label()).into());
            }
            let kids: Vec<&Node> = node.children.iter().filter_map(|&c| tree.node(c)).filter(|n| !n.removed).collect();
            let rows: Vec<Json> = kids
                .iter()
                .take(limit)
                .map(|n| {
                    let share = if node.size > 0 { n.size as f64 / node.size as f64 * 100.0 } else { 0.0 };
                    let (name, kind) = match n.kind {
                        NodeKind::SmallFiles => (format!("({} files under 1 MB)", n.files), "small files"),
                        NodeKind::File => (n.name.to_string(), "file"),
                        NodeKind::Dir => (n.name.to_string(), "folder"),
                    };
                    let r = json!({"name": name, "kind": kind, "size_mb": (mb(n.size)), "percent": (round(share, 1))});
                    let r = if n.kind == NodeKind::Dir { r.with("files", n.files) } else { r };
                    if n.denied { r.with("partly_unreadable", true) } else { r }
                })
                .collect();
            j = j.with_some("more", more(kids.len(), rows.len())).with("contents", rows);
        }
    }
    Ok(j.into())
}

/// The biggest files anywhere in folder `id`, at most `most`, and how many files there are to choose from. (The
/// analysis keeps a list of the biggest of all it has read, but none of those may be in here.)
fn biggest(t: &SpaceTree, id: NodeId, most: usize) -> (Vec<NodeId>, usize) {
    let (mut files, mut todo) = (Vec::new(), vec![id]);
    while let Some(i) = todo.pop() {
        match t.node(i).filter(|n| !n.removed) {
            Some(n) if n.kind == NodeKind::File => files.push((n.size, std::cmp::Reverse(i))),
            Some(n) if n.kind == NodeKind::Dir => todo.extend(n.children.iter().copied()),
            _ => {}
        }
    }
    files.sort_unstable_by(|a, b| b.cmp(a));
    (files.iter().take(most).map(|f| f.1.0).collect(), files.len())
}

/// The disk under `v` that shouldn't be read from end to end without a good reason, if there is one.
fn weak<'a>(disks: &'a [Disk], v: &Volume) -> Option<&'a Disk> {
    disks.iter().find(|d| v.disks.contains(&d.number) && (d.health.unread || matches!(d.health.status, HealthStatus::Failing | HealthStatus::Warning)))
}

/// Reads `path`. Ok(Err(json)) when it is still going after a while.
#[allow(clippy::type_complexity)]
fn scan(cx: &Ctx, hub: &StorHub, path: &str, a: &Args) -> Result<Result<Arc<SpaceTree>, Json>, String> {
    let busy = |target: Option<String>, p: &SpaceProgress| {
        let done = if p.expected_bytes > 0 { format!("{:.0}%", (p.bytes as f64 / p.expected_bytes as f64 * 100.0).min(99.0)) } else { format!("{} files", p.files) };
        json!({
            "status": "still_reading",
            "path": (target.unwrap_or_default()),
            "progress": done,
            "message": "Call analyze_space with the same path again in a while; it goes on in the background.",
            "biggest_so_far": (p.top.iter().take(12).map(|(n, b)| json!({"name": n, "size_gb": (gb(*b))})).collect::<Vec<_>>()),
        })
    };
    if hub.is_analyzing() {
        let s = hub.view().space.clone();
        if !s.target.as_deref().is_some_and(|t| within(t, path)) {
            return Err(format!("Glassbox is reading {} right now. Wait for it, or stop it with stop_task if the user agrees.", s.target.as_deref().unwrap_or("another folder")));
        }
    } else {
        if !std::path::Path::new(path).is_dir() {
            return Err(format!("{path} isn't a folder or drive on this PC."));
        }
        let l = drive_letter(&path[..2])?;
        let v = volume(cx, l)?;
        // A sick disk is slow to say how it is; until it has, nothing else is read from it.
        hub.want(SPage::Disks, Duration::from_secs(12));
        cx.wait(Duration::from_secs(10), || {
            let d = hub.view().drives.clone();
            (d.disks_updated.is_some() && !d.disks.iter().any(|k| v.disks.contains(&k.number) && k.health.unread)).then_some(())
        });
        let d = hub.view().drives.clone();
        if d.disks_updated.is_none() {
            return Err("Glassbox is still checking the health of this PC's disks. Try again in a few seconds.".into());
        }
        if let Some(k) = weak(&d.disks, &v) {
            let about = format!("disk {} ({})", k.number, k.model);
            if !a.flag("even_if_failing") {
                let note = k.health.note.as_deref().unwrap_or("It reports problems.");
                return Err(format!(
                    "Drive {l}: is on {about}, which {}: {note} Reading all of a sick disk can finish it off, so nothing was read. Tell the user, and that what is on it should be backed up. If they want the analysis anyway, call again with even_if_failing.",
                    if k.health.unread { "may not be healthy" } else { "isn't healthy" }
                ));
            }
            let ask = Ask {
                title: format!("Read all of {path}"),
                detail: format!("On {about}"),
                items: vec![],
                cost: Cost::Care(if k.health.unread { "The health of this disk isn't known yet. If it is failing, this could make it worse." } else { "This disk reports problems. Reading all of it could make them worse." }.into()),
                always: false,
            };
            let (hub, path) = (hub.clone(), path.to_owned());
            let out = cx.ask(ask, move || {
                hub.analyze(path.clone());
                Ok(json!({"done": (format!("Reading {path}")), "message": "Call analyze_space with the same path again for the result."}).into())
            })?;
            // Still waiting for the user.
            if out.data.get("done").is_none() {
                return Ok(Err(out.data));
            }
        } else {
            // The drive's own size is known by now, so the progress can say how far along it is.
            hub.analyze(path.to_owned());
        }
    }
    let mut said = Instant::now();
    let end = cx.wait(Duration::from_secs(25), || {
        if said.elapsed() > Duration::from_secs(3) {
            said = Instant::now();
            let p = &hub.view().space.progress;
            let total = (p.expected_bytes > 0).then_some(p.expected_bytes as f64);
            cx.progress(p.bytes as f64, total, &format!("{} files, {} read", p.files, fmt::bytes(p.bytes)));
        }
        (!hub.is_analyzing()).then_some(())
    });
    let s = hub.view().space.clone();
    if end.is_none() {
        return Ok(Err(busy(s.target.clone(), &s.progress)));
    }
    match (&s.error, hub.space_tree()) {
        (Some(e), _) => Err(if e == "Cancelled" { "The analysis was stopped.".into() } else { e.clone() }),
        // A folder that is a link was read where it leads.
        (None, Some((t, _))) if locate(&t, path).is_some() => Ok(Ok(t)),
        (None, Some((t, _))) => Err(format!("{path} leads to {}. Use that path.", t.root_path)),
        _ => Err("The analysis gave no result.".into()),
    }
}

fn recycle(cx: &Ctx, a: &Args) -> Reply {
    let (tree, scan) = cx.back.stor.space_tree().ok_or("Look at the folder with analyze_space first; only what it has shown can go to the Recycle Bin.")?;
    let mut picked: Vec<(NodeId, String, u64)> = Vec::new();
    for p in a.texts("paths") {
        let path = local_path(p)?;
        let id = locate(&tree, &path).ok_or_else(|| format!("analyze_space hasn't shown {path}. Analyze its folder first. (Files under 1 MB are added up per folder and can't be picked.)"))?;
        let path = tree.path(id);
        if id == tree.root {
            return Err(format!("{path} is the folder that was analyzed. Pick things inside it."));
        }
        if actions::is_protected(&path) {
            return Err(format!("Windows or the user's profile needs {path}. Glassbox won't remove it."));
        }
        // Something inside a folder that goes anyway needs no turn of its own.
        if picked.iter().any(|(_, q, _)| within(q, &path)) {
            continue;
        }
        picked.retain(|(_, q, _)| !within(&path, q));
        picked.push((id, path, tree.node(id).map_or(0, |n| n.size)));
    }
    let total: u64 = picked.iter().map(|p| p.2).sum();
    let n = picked.len();
    let name = |p: &str| p.rsplit('\\').next().unwrap_or(p).to_owned();
    let title = if n == 1 { format!("Move {} to the Recycle Bin", name(&picked[0].1)) } else { format!("Move {n} items to the Recycle Bin") };
    let items = picked.iter().map(|(_, p, b)| format!("{p} ({})", fmt::bytes(*b))).collect();
    let ask = Ask { title, detail: format!("{} \u{b7} You can restore it from there", fmt::bytes(total)), items, cost: Cost::Free, always: true };
    let hub = cx.back.stor.clone();
    cx.ask(ask, move || {
        let (mut moved, mut bytes, mut failed) = (Vec::new(), 0, Vec::new());
        for (id, path, size) in picked {
            match hub.recycle_now(scan, id, path.clone()) {
                Ok(()) => {
                    moved.push(path);
                    bytes += size;
                }
                Err(e) => failed.push(json!({"path": path, "problem": e})),
            }
        }
        hub.remeasure_bin();
        if moved.is_empty() {
            return Err(failed.first().and_then(|f| f.get("problem")).and_then(Json::as_str).unwrap_or("Nothing was moved.").to_owned());
        }
        let done = match moved.as_slice() {
            [one] => format!("Moved {} to the Recycle Bin", name(one)),
            many => format!("Moved {} items to the Recycle Bin", many.len()),
        };
        let mut j = json!({"done": done, "size_gb": (gb(bytes)), "moved": moved, "note": "The space is free once the Recycle Bin is emptied (run_cleanup with recycle-bin)."});
        if !failed.is_empty() {
            j = j.with("not_moved", failed);
        }
        Ok(j.into())
    })
}

// ------------------------------------------------------------------ cleanup

fn safety(i: &CleanItem) -> &'static str {
    match i.safety {
        Safety::Safe => "safe",
        Safety::Review => "review",
        Safety::System => "windows",
    }
}

/// The cleanup items, measured. The flag says whether that has finished.
fn items(cx: &Ctx, rescan: bool) -> (Arc<CleanupState>, bool) {
    let hub = &cx.back.stor;
    let asked = Instant::now();
    let first = hub.view().cleanup.updated.is_none();
    if rescan || first {
        hub.scan_cleanup();
    }
    let ready = cx.wait(Duration::from_secs(if rescan || first { 25 } else { 2 }), || {
        let c = hub.view().cleanup.clone();
        (!c.scanning && (!rescan || c.updated.is_some_and(|t| t >= asked)) && c.items.iter().all(|i| i.size.is_some())).then_some(())
    });
    (hub.view().cleanup.clone(), ready.is_some())
}

fn cleanup(cx: &Ctx, a: &Args) -> Reply {
    let (c, done) = items(cx, a.flag("rescan"));
    let mut v: Vec<&CleanItem> = c.items.iter().collect();
    v.sort_by_key(|i| std::cmp::Reverse(i.size.unwrap_or(0)));
    let rows: Vec<Json> = v
        .iter()
        .map(|i| {
            let mut j = json!({"id": (&i.id), "name": (&i.title), "what": (&i.detail), "safety": (safety(i))});
            j = match i.size {
                Some(b) => j.with("size_mb", mb(b)).with("files", i.files),
                None => j.with("size_mb", "still measuring"),
            };
            if i.action == CleanAction::Open {
                j = j.with("folders", i.paths.iter().take(6).cloned().collect::<Vec<_>>());
            }
            if i.needs_admin && !cx.back.admin {
                j = j.with("needs_administrator", true);
            }
            if i.busy { j.with("being_cleaned", true) } else { j }
        })
        .collect();
    let s = cx.back.stor.sense_now();
    let mut j = json!({"safe_to_clean_gb": (gb(c.reclaimable()))});
    if !done {
        j = j.with("note", "Some items are still being measured. Call again in a few seconds.");
    }
    if c.freed > 0 {
        j = j.with("freed_today_gb", gb(c.freed));
    }
    Ok(j.with("items", rows).with("storage_sense", sense_json(&s)).into())
}

fn clean(cx: &Ctx, a: &Args) -> Reply {
    let (c, _) = items(cx, false);
    let mut picked: Vec<CleanItem> = Vec::new();
    for id in a.texts("ids") {
        let i = c.items.iter().find(|i| i.id.eq_ignore_ascii_case(id)).ok_or_else(|| format!("There is no cleanup item \"{}\". list_cleanup shows them.", plain(id, 40)))?;
        if i.action == CleanAction::Open || i.safety == Safety::Review {
            return Err(format!("{} may matter to the user, so it can't be cleaned in one go. Look into it with analyze_space: {}.", i.title, i.paths.first().map_or("", |p| p)));
        }
        if i.needs_admin && !cx.back.admin {
            return Err(format!("{} needs administrator rights, which Glassbox doesn't have right now. If the user wants that, use restart_as_admin first.", i.title));
        }
        if i.busy {
            return Err(format!("{} is being cleaned already.", i.title));
        }
        if i.size.is_none() {
            return Err(format!("{} is still being measured. Try again in a few seconds.", i.title));
        }
        if !picked.iter().any(|p| p.id == i.id) {
            picked.push(i.clone());
        }
    }
    let total: u64 = picked.iter().filter_map(|i| i.size).sum();
    let bin = picked.iter().any(|i| i.action == CleanAction::EmptyRecycleBin);
    let title = match picked.as_slice() {
        [one] if one.action == CleanAction::EmptyRecycleBin => "Empty the Recycle Bin".to_owned(),
        [one] => format!("Clean up: {}", one.title),
        many => format!("Clean up {} things", many.len()),
    };
    let lines = if picked.len() > 1 { picked.iter().map(|i| format!("{} ({})", i.title, fmt::bytes(i.size.unwrap_or(0)))).collect() } else { vec![] };
    let lost = if bin { "What is in the Recycle Bin can't be restored after this." } else { "These files are deleted for good. Files in use and new ones stay." };
    let ask = Ask { title, detail: format!("Up to {}", fmt::bytes(total)), items: lines, cost: Cost::Permanent(lost.into()), always: false };
    let hub = cx.back.stor.clone();
    cx.ask(ask, move || {
        for i in &picked {
            hub.run_cleanup_of(&i.id, i.size);
        }
        let mine = |c: &CleanupState, id: &str| c.items.iter().find(|x| x.id == id).cloned();
        until(Duration::from_secs(900), || {
            let c = hub.view().cleanup.clone();
            !picked.iter().any(|i| mine(&c, &i.id).is_some_and(|x| x.busy))
        });
        let c = hub.view().cleanup.clone();
        let mut results = Vec::new();
        let mut good = 0;
        for i in &picked {
            let x = mine(&c, &i.id);
            let ok = x.as_ref().is_some_and(|x| x.result_ok);
            good += ok as usize;
            let say = x.as_ref().and_then(|x| x.result.clone()).unwrap_or_else(|| "No result".into());
            results.push(json!({"id": (&i.id), "worked": ok, "result": say}));
        }
        if good == 0 {
            return Err(results.first().and_then(|r| r.get("result")).and_then(Json::as_str).unwrap_or("Nothing was cleaned.").to_owned());
        }
        let done = match results.as_slice() {
            [one] => one.get("result").and_then(Json::as_str).unwrap_or("Cleaned up").to_owned(),
            _ => format!("Cleaned up {good} of {} things", picked.len()),
        };
        Ok(json!({"done": done, "results": results}).into())
    })
}

// ------------------------------------------------------------------ Storage Sense

fn runs(days: u32) -> String {
    match days {
        0 => "when_low_on_space".into(),
        1 => "daily".into(),
        7 => "weekly".into(),
        30 => "monthly".into(),
        n => format!("every {n} days"),
    }
}

fn sense_json(s: &StorageSense) -> Json {
    if !s.available {
        return s.error.clone().unwrap_or_else(|| "Windows doesn't offer Storage Sense here.".into()).into();
    }
    let j = json!({
        "on": (s.enabled),
        "runs": (runs(s.cadence_days)),
        "temporary_files": (s.delete_temp_files),
        "recycle_bin_days": (s.recycle_bin_days),
        "downloads_days": (s.downloads_days),
        "onedrive_days": (s.cloud_days),
    });
    if s.managed { j.with("note", "Set by the user's organization; it can't be changed here.") } else { j }
}

fn sense(cx: &Ctx, a: &Args) -> Reply {
    let hub = cx.back.stor.clone();
    let now = hub.sense_now();
    if !now.available {
        return Err(now.error.unwrap_or_else(|| "Windows doesn't offer Storage Sense here.".into()));
    }
    if now.managed {
        return Err("The user's organization manages Storage Sense, so it can't be changed here.".into());
    }
    let every = a.text("runs").map(|r| match r {
        "daily" => 1,
        "weekly" => 7,
        "monthly" => 30,
        _ => 0,
    });
    let days = |k: &str| a.int(k).map(|d| d as u32);
    let (on, temp) = (a.has("on").then(|| a.flag("on")), a.has("temporary_files").then(|| a.flag("temporary_files")));
    let (bin, downloads, cloud) = (days("recycle_bin_days"), days("downloads_days"), days("onedrive_days"));
    let edit = move |s: &mut StorageSense| {
        s.enabled = on.unwrap_or(s.enabled);
        s.cadence_days = every.unwrap_or(s.cadence_days);
        s.delete_temp_files = temp.unwrap_or(s.delete_temp_files);
        s.recycle_bin_days = bin.unwrap_or(s.recycle_bin_days);
        s.downloads_days = downloads.unwrap_or(s.downloads_days);
        s.cloud_days = cloud.unwrap_or(s.cloud_days);
    };
    let mut new = now.clone();
    edit(&mut new);
    // What changes, in words, for the user to decide on.
    let onoff = |b: bool| if b { "on" } else { "off" };
    let after = |d: u32| if d == 0 { "never".to_owned() } else { format!("after {d} day{}", if d == 1 { "" } else { "s" }) };
    let mut lines = Vec::new();
    if new.enabled != now.enabled {
        lines.push(format!("Storage Sense: {}", onoff(new.enabled)));
    }
    if new.cadence_days != now.cadence_days {
        lines.push(format!("Runs: {}", runs(new.cadence_days).replace('_', " ")));
    }
    if new.delete_temp_files != now.delete_temp_files {
        lines.push(format!("Delete temporary files: {}", onoff(new.delete_temp_files)));
    }
    if new.recycle_bin_days != now.recycle_bin_days {
        lines.push(format!("Empty old Recycle Bin items: {}", after(new.recycle_bin_days)));
    }
    if new.downloads_days != now.downloads_days {
        lines.push(format!("Delete unopened downloads: {}", after(new.downloads_days)));
    }
    if new.cloud_days != now.cloud_days {
        lines.push(format!("Make unused OneDrive files online-only: {}", after(new.cloud_days)));
    }
    if lines.is_empty() {
        return Err("Storage Sense is already set like that.".into());
    }
    // Switched on, it also starts to do what was set some time ago.
    let starts = new.enabled && !now.enabled;
    if starts {
        for (days, before, what) in [
            (new.downloads_days, now.downloads_days, "delete unopened downloads"),
            (new.recycle_bin_days, now.recycle_bin_days, "empty old Recycle Bin items"),
            (new.cloud_days, now.cloud_days, "make unused OneDrive files online-only"),
        ] {
            if days > 0 && days == before {
                lines.push(format!("Set earlier: {what} {}", after(days)));
            }
        }
    }
    let cost = if new.downloads_days > 0 && (starts || new.downloads_days != now.downloads_days) { Cost::Care("Windows will delete unopened files from your Downloads folder.".into()) } else { Cost::Free };
    let ask = Ask { title: "Change Storage Sense".into(), detail: "Windows' own automatic cleanup".into(), items: lines, cost, always: false };
    cx.ask(ask, move || {
        let s = hub.change_sense(edit)?;
        Ok(json!({"done": "Changed Storage Sense", "now": (sense_json(&s))}).into())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(name: &str, kind: NodeKind, size: u64, parent: NodeId, children: Vec<NodeId>) -> Node {
        Node { name: name.into(), kind, size, files: 1, dirs: 0, parent, children, modified: 0, denied: false, removed: false }
    }

    /// An AI must not wear out a dying disk by having all of it read.
    #[test]
    fn sick_disks_are_not_just_read() {
        let disk = |number, status| Disk { number, health: Health { status, ..Default::default() }, ..Default::default() };
        let on = |disks: Vec<u32>| Volume { disks, ..Default::default() };
        let all = [disk(0, HealthStatus::Healthy), disk(1, HealthStatus::Warning), disk(2, HealthStatus::Failing), disk(3, HealthStatus::Unknown)];
        let weak = |d: Vec<u32>| weak(&all, &on(d)).map(|d| d.number);
        assert_eq!([weak(vec![0]), weak(vec![1]), weak(vec![2]), weak(vec![3]), weak(vec![])], [None, Some(1), Some(2), None, None]);
        assert_eq!(weak(vec![0, 2]), Some(2), "a drive that spans disks is as weak as the weakest");
        // Not read yet, or asleep: nobody knows, and that isn't "healthy".
        let asleep = [Disk { number: 4, health: Health { unread: true, ..Default::default() }, ..Default::default() }];
        assert!(super::weak(&asleep, &on(vec![4])).is_some());
    }

    #[test]
    fn finds_things_in_the_tree() {
        let mut t = SpaceTree {
            root_path: r"C:\".into(),
            nodes: vec![
                node("", NodeKind::Dir, 30, NO_NODE, vec![1, 4]),
                node("Users", NodeKind::Dir, 20, 0, vec![2, 3]),
                node("Größe.mp4", NodeKind::File, 15, 1, vec![]),
                node("small", NodeKind::SmallFiles, 5, 1, vec![]),
                node("gone", NodeKind::Dir, 0, 0, vec![]),
            ],
            root: 0,
            categories: vec![],
            largest: vec![],
            denied_dirs: 0,
            skipped_links: 0,
            elapsed: Duration::ZERO,
            scanned_at: 0,
        };
        t.nodes[4].removed = true;
        assert_eq!(locate(&t, r"C:\"), Some(0));
        assert_eq!(locate(&t, r"C:\users"), Some(1));
        assert_eq!(locate(&t, r"C:\Users\GRÖßE.mp4"), Some(2));
        assert_eq!(locate(&t, r"C:\Users\small"), None);
        assert_eq!(locate(&t, r"C:\gone"), None);
        assert_eq!(locate(&t, r"D:\Users"), None);
        // The list of the biggest of all is empty here; the folder's own files are found all the same.
        assert_eq!((biggest(&t, 1, 9), biggest(&t, 0, 0), biggest(&t, 4, 9)), ((vec![2], 1), (vec![], 1), (vec![], 0)));
        assert!(within(r"C:\Users", r"C:\Users\a") && within(r"C:\", r"C:\") && within(r"c:\users", r"C:\USERS"));
        assert!(!within(r"C:\Users", r"C:\Users2") && !within(r"C:\Users\a", r"C:\Users"));
    }
}
