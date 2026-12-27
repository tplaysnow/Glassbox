//! GPUs and the apps that use them.

use std::time::{Duration, Instant};

use super::{gb, mb, more, note_age, pct, sample};
use crate::gpu::{GPage, Gpu, GpuKind};
use crate::gpuui;
use crate::mcp::json::{json, round, Json};
use crate::mcp::tool::{flag, int, text, Args, Reply, Risk, Tool};
use crate::mcp::Ctx;

pub fn tools() -> Vec<Tool> {
    vec![Tool {
        name: "get_gpu",
        title: "GPU",
        about: "Every GPU in the PC: load, busiest engine (3D, video decode, compute...), memory, temperature, fan, power, clocks and what holds them back, driver. With apps: which processes use each GPU and how much video memory they take.",
        risk: Risk::Look,
        destroys: false,
        outside: false,
        args: vec![
            flag("apps", "Also list the processes that use a GPU."),
            text("search", "With apps: only processes whose name, PID or engine matches this."),
            int("limit", 1, 200, "With apps: how many to list. Default: 25."),
        ],
        doing: |a| if a.flag("apps") { "Looked at the GPU and the apps on it".into() } else { "Looked at the GPU".into() },
        run: get,
    }]
}

/// A GPU in one line of an overview.
pub fn brief(g: &Gpu) -> Json {
    let (used, total) = g.main_memory();
    json!({"name": (&g.name), "percent": (load(g))}).with_some("memory_used_gb", used.map(gb)).with_some("memory_total_gb", total.map(gb)).with_some("temperature_c", g.sensors.temp_c.map(|t| round(f64::from(t), 0)))
}

/// Null until it has been measured (the first reading would say 0).
fn load(g: &Gpu) -> Json {
    if g.util_hist.last().is_some_and(|v| v.is_finite()) { pct(g.util) } else { Json::Null }
}

/// Windows' counters put far more video memory on some processes (dwm.exe, overlays) than the whole card has in
/// use (`used`). Passed on, such a number would send an AI after the wrong app.
pub fn believable(dedicated: u64, used: Option<u64>) -> bool {
    used.is_none_or(|used| dedicated <= used + used / 20)
}

/// `run`: how many of the newest samples belong together (see [`GpuView::run`](crate::gpu::GpuView)).
fn full(g: &Gpu, run: usize) -> Json {
    let s = &g.sensors;
    let mut j = brief(g).with("kind", g.kind.label());
    if let Some((e, u)) = gpuui::busiest(g).filter(|(_, u)| *u >= 1.0) {
        j = j.with("busiest_engine", json!({"name": e, "percent": (pct(u))}));
    }
    let recent: Vec<f32> = g.util_hist.iter().rev().take(run).copied().filter(|v| v.is_finite()).collect();
    if recent.len() > 5 {
        j = j.with("recent_peak_percent", pct(recent.iter().copied().fold(0.0, f32::max)));
    }
    let engines: Vec<Json> = g.engines.iter().filter(|e| e.util.is_finite()).map(|e| json!({"name": (&e.name), "percent": (pct(e.util))})).collect();
    j = j.with("engines", engines);
    if g.kind != GpuKind::Integrated {
        j = j.with_some("shared_memory_used_gb", g.shared_used.map(gb));
    }
    let whole = |v: f32| round(f64::from(v), 0);
    let sensors = Json::obj()
        .with_some("temperature_c", s.temp_c.map(whole))
        .with_some("feels", s.temp_c.map(gpuui::temp_word))
        .with_some("power_w", s.power_w.map(whole))
        .with_some("power_limit_w", s.power_limit_w.map(whole))
        .with_some("power_percent", s.power_pct.map(whole))
        .with_some("fan_percent", s.fan_pct.map(whole))
        .with_some("fan_rpm", s.fan_rpm)
        .with_some("core_mhz", s.core_mhz)
        .with_some("core_max_mhz", s.core_max_mhz)
        .with_some("memory_mhz", s.mem_mhz)
        .with_some("memory_max_mhz", s.mem_max_mhz)
        .with_some("performance_state", s.pstate.map(|p| format!("P{p}")))
        .with_some("held_back_by", (!s.throttle.is_empty()).then(|| s.throttle.join(", ")))
        .with_some("video_encoder_percent", s.encoder_pct.map(pct))
        .with_some("video_decoder_percent", s.decoder_pct.map(pct))
        .with_some("pcie", gpuui::pcie_line(s.pcie, s.pcie_max));
    j = match g.sensors_from {
        Some(from) => j.with("sensors", sensors.with("from", from)),
        None => j.with("sensors", "This GPU's driver doesn't report temperature, power or clocks."),
    };
    let driver = Json::obj()
        .with_some("version", g.vendor_driver.as_deref().or(g.driver_version.as_deref()))
        .with_some("windows_version", g.vendor_driver.is_some().then_some(g.driver_version.as_deref()).flatten())
        .with_some("date", g.driver_date.as_deref())
        .with_some("model", g.wddm.as_deref());
    j.with("driver", driver).with_some("location", g.location.as_deref())
}

fn get(cx: &Ctx, a: &Args) -> Reply {
    let apps = a.flag("apps") || a.has("search");
    let hub = &cx.back.gpu;
    let asked = Instant::now();
    hub.want(GPage::Overview, Duration::from_secs(4));
    if apps {
        hub.want(GPage::Processes, Duration::from_secs(4));
    }
    cx.wait(Duration::from_millis(3000), || {
        let v = hub.view();
        let rows = !apps || v.procs_ready || v.procs_error.is_some();
        (v.error.is_some() || (v.updated.is_some() && v.gpus.is_empty()) || (v.measured.is_some_and(|t| t >= asked) && rows)).then_some(())
    });
    let v = hub.view();
    if v.gpus.is_empty() {
        return Err(v.error.clone().unwrap_or_else(|| "Windows doesn't report a graphics card Glassbox can measure.".into()));
    }
    let mut j = json!({"gpus": (v.gpus.iter().map(|g| full(g, v.run)).collect::<Vec<_>>())});
    if apps {
        if let Some(e) = &v.procs_error {
            return Ok(j.with("apps", e).into());
        }
        let (snap, _) = sample(cx)?;
        let q = a.text("search").map(str::to_lowercase);
        let name = |pid: u32| snap.procs.iter().find(|p| p.pid == pid).map_or_else(|| "(exited)".to_owned(), |p| p.name.clone());
        let mut rows: Vec<Json> = Vec::new();
        let mut total = 0;
        let mut odd: Vec<String> = Vec::new();
        let limit = a.int("limit").unwrap_or(25) as usize;
        for p in v.procs.iter() {
            let n = name(p.pid);
            let hit = |q: &str| n.to_lowercase().contains(q) || p.pid.to_string() == q || p.engine.to_lowercase().contains(q);
            if !q.as_deref().is_none_or(hit) {
                continue;
            }
            total += 1;
            if rows.len() < limit {
                let g = v.gpu(p.gpu);
                let ok = believable(p.dedicated, g.and_then(|g| g.dedicated_used));
                if !ok && !odd.contains(&n) {
                    odd.push(n.clone());
                }
                let r = json!({"pid": (p.pid), "name": n, "percent": (pct(p.util))}).with_some("memory_mb", ok.then(|| mb(p.dedicated))).with("shared_mb", mb(p.shared));
                let r = r.with_some("engine", (!p.engine.is_empty()).then_some(&p.engine));
                rows.push(if v.gpus.len() > 1 { r.with_some("gpu", g.map(Gpu::short_name)) } else { r });
            }
        }
        let note = (!odd.is_empty()).then(|| format!("Windows reports more video memory for {} than the whole GPU has in use, so that number is left out.", odd.join(", ")));
        j = j.with("apps_count", total).with_some("more", more(total, rows.len())).with_some("note", note).with("apps", rows);
    }
    let age = v.updated.map_or(Duration::ZERO, |t| t.elapsed());
    Ok(note_age(j, age).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn impossible_memory_is_not_passed_on() {
        let gib = 1u64 << 30;
        assert!(believable(2 * gib, Some(3 * gib)));
        // The counters are read at slightly different moments.
        assert!(believable(3 * gib + (gib >> 4), Some(3 * gib)));
        assert!(!believable(12 * gib, Some(3 * gib)));
        assert!(believable(12 * gib, None), "nothing to compare with");
    }
}
