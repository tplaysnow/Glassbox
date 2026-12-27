//! The PC at a glance, and its processes.

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::{gb, local_path, mb, mb_per_s, more, moves, note_age, pct, sample};
use crate::collector::{is_critical, CpuPast, Load, ProcInfo, Snapshot};
use crate::gpu::GPage;
use crate::gpuui;
use crate::mcp::json::{json, round, Json};
use crate::mcp::tool::{flag, int, one_of, reason, text, Args, Reply, Risk, Tool};
use crate::mcp::{Access, Ask, Cost, Ctx, McpHub};
use crate::net::conns;
use crate::net::model::TcpState;
use crate::net::Page;
use crate::storage::model::HealthStatus;
use crate::storage::SPage;
use crate::{fmt, tasks, win};

pub fn tools() -> Vec<Tool> {
    vec![
        Tool {
            name: "get_overview",
            title: "PC overview",
            about: "How the PC is doing right now: CPU, memory, disk activity, network, GPUs, drives, the busiest processes, and a list of anything that needs attention. Also what the user is looking at in Glassbox. Start here for general questions.",
            risk: Risk::Look,
            destroys: false,
            outside: false,
            args: vec![],
            doing: |_| "Looked at the overview".into(),
            run: overview,
        },
        Tool {
            name: "list_processes",
            title: "Processes",
            about: "The running processes with CPU, memory and disk use. CPU percent is of the whole machine, like Task Manager. Browsers and many apps run dozens of processes: by_program adds them up, which is usually what \"what uses my memory\" means.",
            risk: Risk::Look,
            destroys: false,
            outside: false,
            args: vec![
                text("search", "Only processes whose name, path, user or PID matches this."),
                one_of("sort", &["cpu", "memory", "disk", "name", "started"], "What to put first. Default: cpu."),
                flag("by_program", "Add up all processes of the same program."),
                int("limit", 1, 200, "How many to list. Default: 25."),
            ],
            doing: |a| match a.text("search") {
                Some(q) => format!("Looked for processes matching \u{201c}{q}\u{201d}"),
                None => format!("Looked at processes, by {}", a.text("sort").map_or("CPU", |s| if s == "cpu" { "CPU" } else { s })),
            },
            run: list,
        },
        Tool {
            name: "get_process",
            title: "Process details",
            about: "Everything about one process: program file, command line, user, CPU, memory, disk and GPU use, what started it, what it started, how long it runs and its network connections. Give its pid, or its name if you don't have the pid.",
            risk: Risk::Look,
            destroys: false,
            outside: false,
            args: vec![int("pid", 1, u32::MAX as i64, "The process's PID."), text("name", "Its name, for example chrome.exe. With several of that name, you get a list to choose from.")],
            doing: |a| match (a.text("name"), a.int("pid")) {
                (Some(n), _) => format!("Looked at {n}"),
                (None, Some(p)) => format!("Looked at process {p}"),
                _ => "Looked at a process".into(),
            },
            run: details,
        },
        Tool {
            name: "end_process",
            title: "End a process",
            about: "Ends a process right away, like End task in a task manager. Unsaved work in it is lost. The user is asked first unless they switched that off. Processes Windows needs are refused. Give both pid and name exactly as you saw them, so a PID that was reused can't hit the wrong process.",
            risk: Risk::Change,
            destroys: true,
            outside: false,
            args: vec![
                int("pid", 1, u32::MAX as i64, "The process's PID.").required(),
                text("name", "The name you saw for that PID, for example chrome.exe.").required(),
                flag("tree", "Also end everything it started."),
                reason().required(),
            ],
            doing: |a| format!("Asked to end {}", a.text("name").unwrap_or("a process")),
            run: end,
        },
    ]
}

// ------------------------------------------------------------------ overview

fn overview(cx: &Ctx, _: &Args) -> Reply {
    let (snap, age) = sample(cx)?;
    let b = cx.back;
    // The drives, GPU and network are only measured while someone wants to know: ask, and give them a moment.
    let asked = Instant::now();
    let keep = Duration::from_secs(4);
    b.gpu.want(GPage::Overview, keep);
    b.stor.want(SPage::Overview, keep);
    b.net.want(Page::Interfaces, keep);
    let fresh = |t: Option<Instant>| t.is_some_and(|t| t >= asked);
    cx.wait(Duration::from_millis(2500), || {
        let (g, s, n) = (b.gpu.view(), b.stor.view(), b.net.view());
        let gpu = fresh(g.measured) || g.error.is_some() || (g.updated.is_some() && g.gpus.is_empty());
        (gpu && fresh(s.drives.updated) && s.drives.disks_updated.is_some() && fresh(n.overview.updated)).then_some(())
    });
    let (gpu, stor, net) = (b.gpu.view(), b.stor.view(), b.net.view());
    let past = b.ctl.live.cpu_past();
    let (loads, span) = b.ctl.live.loads();
    let mem_pct = snap.mem_used as f32 / snap.mem_total.max(1) as f32 * 100.0;
    let mut attention: Vec<String> = Vec::new();

    let mut cpu = json!({"model": (&snap.cpu_brand), "percent": (pct(snap.cpu_total)), "threads": (snap.logical)}).with_some("cores", snap.physical);
    // A single moment says little: also what the last minute or so looked like, as (average, peak).
    let past_of = |of: fn(&Load) -> f64| {
        let v: Vec<f64> = loads.iter().map(of).collect();
        (v.iter().sum::<f64>() / v.len().max(1) as f64, v.iter().copied().fold(0.0, f64::max))
    };
    let known = loads.len() > 5;
    let recent = |j: Json, of: fn(&Load) -> f64| {
        let (avg, peak) = past_of(of);
        if known { j.with("recent", json!({"seconds": (span.as_secs()), "average_mb_per_s": (mb_per_s(avg)), "peak_mb_per_s": (mb_per_s(peak))})) } else { j }
    };
    if known {
        let (avg, peak) = past_of(|l| f64::from(l.cpu));
        cpu = cpu.with("recent", json!({"seconds": (span.as_secs()), "average_percent": (round(avg, 1)), "peak_percent": (round(peak, 1))}));
        if avg >= 85.0 {
            attention.push(format!("The CPU has been at {avg:.0}% on average for the last {} seconds.", span.as_secs()));
        }
    }
    if mem_pct >= 90.0 {
        attention.push(format!("Memory is {mem_pct:.0}% full."));
    }

    let gpus: Vec<Json> = gpu.gpus.iter().map(super::gpu::brief).collect();
    for g in gpu.gpus.iter() {
        if let Some(t) = g.sensors.temp_c.filter(|t| gpuui::temp_word(*t) == "Hot") {
            attention.push(format!("{} runs hot: {t:.0} °C.", g.short_name()));
        }
    }

    let mut drives = Vec::new();
    for v in stor.drives.volumes.iter().filter(|v| v.total > 0) {
        drives.push(json!({"drive": (v.short_name()), "name": (v.display_name()), "free_gb": (gb(v.free)), "total_gb": (gb(v.total)), "percent_full": (pct(v.fill() * 100.0))}));
        if v.fill() >= 0.9 && !v.read_only {
            attention.push(format!("{} is almost full: {} free of {}.", v.display_name(), fmt::bytes(v.free), fmt::bytes(v.total)));
        }
    }
    let mut unread = Vec::new();
    for d in &stor.drives.disks {
        let on = stor.drives.volumes.iter().filter(|v| v.disks.contains(&d.number)).map(|v| v.short_name()).collect::<Vec<_>>().join(", ");
        let what = if on.is_empty() { format!("Disk {} ({})", d.number, d.model) } else { format!("Disk {} ({}, drive {on})", d.number, d.model) };
        match d.health.status {
            HealthStatus::Failing => attention.push(format!("{what} is failing. Back up what is on it now.")),
            HealthStatus::Warning => attention.push(format!("{what} reports problems. Back up what is on it.")),
            HealthStatus::Unknown if d.health.unread => unread.push(what),
            _ => {}
        }
    }

    let disk = recent(json!({"read_mb_per_s": (mb_per_s(snap.io_read_ps)), "write_mb_per_s": (mb_per_s(snap.io_write_ps))}), |l| l.disk);
    let mut network = recent(json!({"down_mb_per_s": (mb_per_s(snap.net_rx_ps)), "up_mb_per_s": (mb_per_s(snap.net_tx_ps))}), |l| l.net);
    match net.overview.primary() {
        Some(a) => {
            network = network.with("connected_by", a.kind.label().replace('\u{2011}', "-")).with("adapter", &a.name).with_some("local_ip", a.first_ipv4().map(|(ip, _)| ip.to_string()));
        }
        None if net.overview.updated.is_some() => {
            network = network.with("connected", false);
            attention.push("The PC isn't connected to a network.".into());
        }
        None => {}
    }

    let top = |by: fn(&ProcInfo) -> f64| {
        let mut v: Vec<&ProcInfo> = snap.procs.iter().collect();
        v.sort_by(|a, b| by(b).total_cmp(&by(a)));
        Json::Arr(v.into_iter().take(5).map(|p| row(p, &past)).collect())
    };
    let v = cx.hub.view();
    let w = cx.window();
    let glassbox = json!({
        "showing": (if w.page.is_empty() { w.tab.to_owned() } else { format!("{} > {}", w.tab, w.page) }),
        "minimized": (w.minimized),
        "refresh": (super::app::speed_word(b.ctl.interval_ms.load(Ordering::Relaxed))),
        "runs_as_administrator": (b.admin),
        "changes": (match v.access {
            Access::Look => "The user lets you look, not change anything.",
            Access::Full if !McpHub::asks_anyway(&v) => "The user lets you change things without asking.",
            _ => "Glassbox asks the user before you change anything.",
        }),
    })
    .with_some("selected", w.selected)
    .with_some("search", w.search);

    let j = json!({
        "attention": attention,
        "cpu": cpu,
        "memory": {"percent": (pct(mem_pct)), "used_gb": (gb(snap.mem_used)), "total_gb": (gb(snap.mem_total))},
        "disk_activity": disk,
        "gpus": gpus,
        "drives": drives,
        "network": network,
        "processes": (snap.procs.len()),
        "busiest": (top(|p| f64::from(p.cpu))),
        "most_memory": (top(|p| p.mem as f64)),
        "up_for": (fmt::duration(snap.uptime)),
        "glassbox": glassbox,
    });
    let j = j.with_some("disk_health_not_read_yet", (!unread.is_empty()).then_some(unread));
    Ok(note_age(j, age).into())
}

/// One process in a list.
fn row(p: &ProcInfo, past: &HashMap<u32, CpuPast>) -> Json {
    let j = json!({"pid": (p.pid), "name": (&p.name), "cpu_percent": (pct(p.cpu)), "memory_mb": (mb(p.mem))});
    let j = match past.get(&p.pid) {
        // Only when it says something the current value doesn't.
        Some(h) if (h.peak - p.cpu).abs() >= 1.0 => j.with("cpu_recent_average", pct(h.avg)).with("cpu_recent_peak", pct(h.peak)),
        _ => j,
    };
    let io = p.read_ps + p.write_ps;
    if moves(io) { j.with("disk_mb_per_s", mb_per_s(io)) } else { j }
}

// ------------------------------------------------------------------ list

fn matches(p: &ProcInfo, q: &str) -> bool {
    p.name.to_lowercase().contains(q)
        || p.pid.to_string() == q
        || p.exe.as_deref().is_some_and(|e| e.to_lowercase().contains(q))
        || p.user.as_deref().is_some_and(|u| u.to_lowercase().contains(q))
}

fn list(cx: &Ctx, a: &Args) -> Reply {
    let (snap, age) = sample(cx)?;
    let past = cx.back.ctl.live.cpu_past();
    let q = a.text("search").map(str::to_lowercase);
    let mut v: Vec<&ProcInfo> = snap.procs.iter().filter(|p| q.as_deref().is_none_or(|q| matches(p, q))).collect();
    let sort = a.text("sort").unwrap_or("cpu");
    let limit = a.int("limit").unwrap_or(25) as usize;
    let mut j = json!({"running": (snap.procs.len()), "sorted_by": sort});
    if q.is_some() {
        j = j.with("matching", v.len());
    }

    if a.flag("by_program") {
        struct Sum<'a> {
            name: &'a str,
            pids: Vec<u32>,
            cpu: f32,
            mem: u64,
            io: f64,
            started: u64,
        }
        let mut sums: Vec<Sum> = Vec::new();
        let mut at: HashMap<String, usize> = HashMap::new();
        for p in v {
            let i = *at.entry(p.name.to_lowercase()).or_insert_with(|| {
                sums.push(Sum { name: &p.name, pids: vec![], cpu: 0.0, mem: 0, io: 0.0, started: u64::MAX });
                sums.len() - 1
            });
            let s = &mut sums[i];
            s.pids.push(p.pid);
            s.cpu += p.cpu;
            s.mem += p.mem;
            s.io += p.read_ps + p.write_ps;
            s.started = s.started.min(p.start_time);
        }
        match sort {
            "memory" => sums.sort_by(|a, b| b.mem.cmp(&a.mem)),
            "disk" => sums.sort_by(|a, b| b.io.total_cmp(&a.io)),
            "name" => sums.sort_by_key(|s| s.name.to_lowercase()),
            "started" => sums.sort_by(|a, b| b.started.cmp(&a.started)),
            _ => sums.sort_by(|a, b| b.cpu.total_cmp(&a.cpu)),
        }
        let total = sums.len();
        let rows: Vec<Json> = sums
            .iter()
            .take(limit)
            .map(|s| {
                let r = json!({"name": (s.name), "processes": (s.pids.len()), "cpu_percent": (pct(s.cpu)), "memory_mb": (mb(s.mem))});
                let r = if moves(s.io) { r.with("disk_mb_per_s", mb_per_s(s.io)) } else { r };
                if s.pids.len() == 1 { r.with("pid", s.pids[0]) } else { r }
            })
            .collect();
        let j = j.with("programs", total).with_some("more", more(total, rows.len())).with("list", rows);
        return Ok(note_age(j, age).into());
    }

    let io = |p: &ProcInfo| p.read_ps + p.write_ps;
    match sort {
        "memory" => v.sort_by(|a, b| b.mem.cmp(&a.mem)),
        "disk" => v.sort_by(|a, b| io(b).total_cmp(&io(a))),
        "name" => v.sort_by_key(|p| p.name.to_lowercase()),
        "started" => v.sort_by(|a, b| b.create.cmp(&a.create)),
        _ => v.sort_by(|a, b| b.cpu.total_cmp(&a.cpu)),
    }
    let rows: Vec<Json> = v
        .iter()
        .take(limit)
        .map(|p| {
            let r = row(p, &past).with_some("user", p.user.as_deref());
            if sort == "started" { r.with("started", win::format_start(p.start_time)) } else { r }
        })
        .collect();
    let j = j.with_some("more", more(v.len(), rows.len())).with("list", rows);
    Ok(note_age(j, age).into())
}

// ------------------------------------------------------------------ one process

/// The process a call means. Err: a list to choose from, or what to do instead.
fn pick<'a>(snap: &'a Snapshot, a: &Args) -> Result<&'a ProcInfo, Json> {
    let say = |s: String| Err(Json::Str(s));
    match (a.int("pid"), a.text("name")) {
        (Some(pid), _) => match snap.procs.iter().find(|p| i64::from(p.pid) == pid) {
            Some(p) => Ok(p),
            None => say(format!("No process has PID {pid} (any more). list_processes shows what runs now.")),
        },
        (None, Some(name)) => {
            let q = name.to_lowercase();
            let exact = |p: &&ProcInfo| p.name.eq_ignore_ascii_case(name) || p.name.to_lowercase().strip_suffix(".exe") == Some(&q);
            let mut v: Vec<&ProcInfo> = snap.procs.iter().filter(exact).collect();
            if v.is_empty() {
                v = snap.procs.iter().filter(|p| matches(p, &q)).collect();
            }
            v.sort_by(|a, b| b.cpu.total_cmp(&a.cpu).then(b.mem.cmp(&a.mem)));
            match v.len() {
                0 => say(format!("Nothing called \"{name}\" is running.")),
                1 => Ok(v[0]),
                n => {
                    let past = HashMap::new();
                    let rows: Vec<Json> = v.iter().take(20).map(|p| row(p, &past).with_some("command_line", (!p.cmd.is_empty()).then(|| crate::mcp::plain(&p.cmd, 160)))).collect();
                    Err(json!({"found": n, "note": "Several processes match. Call again with the pid of the one you mean.", "list": rows}))
                }
            }
        }
        (None, None) => say("get_process needs a pid or a name.".into()),
    }
}

fn details(cx: &Ctx, a: &Args) -> Reply {
    let (snap, age) = sample(cx)?;
    let p = match pick(&snap, a) {
        Ok(p) => p,
        Err(Json::Str(e)) => return Err(e),
        Err(list) => return Ok(list.into()),
    };
    // GPU use per process is only measured on demand, and takes two samples.
    let asked = Instant::now();
    cx.back.gpu.want(GPage::Processes, Duration::from_secs(4));
    cx.wait(Duration::from_millis(1800), || {
        let g = cx.back.gpu.view();
        (g.procs_ready && g.measured.is_some_and(|t| t >= asked) || g.procs_error.is_some() || g.error.is_some()).then_some(())
    });
    let gpu = cx.back.gpu.view();
    let brief = |p: &ProcInfo| json!({"pid": (p.pid), "name": (&p.name)});
    let mut j = json!({
        "pid": (p.pid),
        "name": (&p.name),
    })
    .with_some("program", p.exe.as_deref())
    .with_some("command_line", (!p.cmd.trim().is_empty()).then(|| crate::mcp::plain(&p.cmd, 2000)))
    .with_some("user", p.user.as_deref())
    .with("cpu_percent", pct(p.cpu))
    .with("cores_in_use", round(f64::from(p.cores), 2));
    if let Some(h) = cx.back.ctl.live.cpu_past().get(&p.pid) {
        j = j.with("cpu_recent_average", pct(h.avg)).with("cpu_recent_peak", pct(h.peak));
    }
    j = j
        .with("memory_mb", mb(p.mem))
        .with("disk_read_mb_per_s", mb_per_s(p.read_ps))
        .with("disk_write_mb_per_s", mb_per_s(p.write_ps))
        .with("cpu_time", fmt::duration(p.cpu_time_ms / 1000));
    if p.start_time > 0 {
        j = j.with("started", win::format_start(p.start_time)).with("running_for", fmt::duration(win::now_unix().saturating_sub(p.start_time)));
    }
    let on: Vec<Json> = gpu
        .procs
        .iter()
        .filter(|g| g.pid == p.pid && (g.util >= 0.05 || g.dedicated + g.shared > 0))
        .map(|g| {
            let card = gpu.gpu(g.gpu);
            let mem = super::gpu::believable(g.dedicated, card.and_then(|c| c.dedicated_used)).then(|| mb(g.dedicated));
            json!({"gpu": (card.map_or_else(String::new, |c| c.short_name())), "percent": (pct(g.util))}).with_some("memory_mb", mem).with("shared_mb", mb(g.shared)).with_some("engine", (!g.engine.is_empty()).then_some(&g.engine))
        })
        .collect();
    if !on.is_empty() {
        j = j.with("gpu", on);
    }
    j = match (tasks::parent(&snap, p), p.ppid) {
        (Some(par), _) => j.with("started_by", brief(par)),
        (None, Some(pp)) => j.with("started_by", format!("PID {pp}, which has exited")),
        _ => j,
    };
    let kids: Vec<&ProcInfo> = tasks::children(&snap, p).collect();
    if !kids.is_empty() {
        j = j.with("started_count", kids.len()).with("started_processes", kids.iter().take(20).map(|k| brief(k)).collect::<Vec<_>>());
    }
    if let Ok(all) = conns::snapshot() {
        let mine: Vec<_> = all.iter().filter(|c| c.pid == p.pid).collect();
        let open = mine.iter().filter(|c| c.state == Some(TcpState::Established)).count();
        let mut ports: Vec<u16> = mine.iter().filter(|c| c.state == Some(TcpState::Listen)).map(|c| c.local.port()).collect();
        ports.sort_unstable();
        ports.dedup();
        if open > 0 {
            j = j.with("open_connections", open);
        }
        if !ports.is_empty() {
            ports.truncate(20);
            j = j.with("listens_on_ports", ports);
        }
    }
    if tasks::is_protected(p) || is_critical(p.pid) {
        j = j.with("critical", "Windows can't run without it; Glassbox won't end it.");
    }
    if p.exe.is_none() && p.cmd.trim().is_empty() && !cx.back.admin {
        j = j.with("note", "Windows hides this process's path and command line from apps without administrator rights.");
    }
    Ok(note_age(j, age).into())
}

fn end(cx: &Ctx, a: &Args) -> Reply {
    let (snap, _) = sample(cx)?;
    let (pid, name, tree) = (a.int("pid").unwrap_or(0) as u32, a.text("name").unwrap_or(""), a.flag("tree"));
    let Some(p) = snap.procs.iter().find(|p| p.pid == pid) else {
        return Err(format!("No process has PID {pid} (any more). list_processes shows what runs now."));
    };
    let bare = |n: &str| n.to_lowercase().trim_end_matches(".exe").to_owned();
    if bare(&p.name) != bare(name) {
        return Err(format!("PID {pid} is {} now, not {name}. Look again before you end anything.", p.name));
    }
    if let Some(why) = tasks::refusal(&snap, p, tree) {
        return Err(why);
    }
    let family = if tree { tasks::descendants(&snap, pid) } else { Vec::new() };
    let mem = p.mem + family.iter().map(|c| c.mem).sum::<u64>();
    let title = match family.len() {
        0 => format!("End {}", p.name),
        1 => format!("End {} and the process it started", p.name),
        n => format!("End {} and the {n} processes it started", p.name),
    };
    let mut detail = format!("PID {pid} \u{b7} {}", fmt::bytes(mem));
    if let Some(u) = &p.user {
        detail += &format!(" \u{b7} {u}");
    }
    let me = std::process::id();
    if pid == me || family.iter().any(|c| c.pid == me) {
        detail += " \u{b7} This closes Glassbox";
    }
    let items = family.iter().take(12).map(|c| format!("{} (PID {})", c.name, c.pid)).collect();
    let ask = Ask { title, detail, items, cost: Cost::Care("Unsaved work in it is lost.".into()), always: true };
    let (create, ctl, snap) = (p.create, cx.back.ctl.clone(), Arc::clone(&snap));
    cx.ask(ask, move || {
        let done = tasks::end(&snap, pid, create, tree);
        ctl.refresh_now.store(true, Ordering::Relaxed);
        done.map(|m| json!({"done": m}).into())
    })
}

/// The program file of the process a call means, for tools that show it.
pub fn program_file(cx: &Ctx, pid: i64) -> Result<String, String> {
    let (snap, _) = sample(cx)?;
    let p = snap.procs.iter().find(|p| i64::from(p.pid) == pid).ok_or_else(|| format!("No process has PID {pid} (any more)."))?;
    let exe = p.exe.as_deref().ok_or_else(|| format!("Windows hides where {} is from apps without administrator rights.", p.name))?;
    local_path(exe)
}
