#![windows_subsystem = "windows"]
//! Glassbox: a lightweight, liquid-glass task manager for Windows.

mod app;
mod collector;
mod demand;
mod fmt;
mod glass;
mod gpu;
mod gpuui;
mod mcp;
mod mcpui;
mod net;
mod netui;
mod snap;
mod storage;
mod storui;
mod tasks;
mod win;

fn main() -> eframe::Result<()> {
    // `glassbox.exe --mcp` is what AI apps start: no window, it passes their messages on to the one that is open.
    if mcp::bridge::wanted() {
        mcp::bridge::run();
        return Ok(());
    }
    let icon = egui::IconData {
        rgba: include_bytes!(concat!(env!("OUT_DIR"), "/icon_64.rgba")).to_vec(),
        width: 64,
        height: 64,
    };
    // GLASSBOX_OFFSCREEN=1 (or "x,y") opens the window at a fixed spot, mostly off-screen (automated visual checks).
    let offscreen = std::env::var("GLASSBOX_OFFSCREEN").ok();
    let mut viewport = egui::ViewportBuilder::default();
    if let Some(spec) = &offscreen {
        let xy: Vec<f32> = spec.split(',').filter_map(|v| v.trim().parse().ok()).collect();
        let pos = if xy.len() == 2 { [xy[0], xy[1]] } else { [-1192.0, 40.0] };
        viewport = viewport.with_position(pos);
    }
    let offscreen = offscreen.is_some();
    // GLASSBOX_SIZE=w,h overrides the initial window size (testing layouts).
    let size = std::env::var("GLASSBOX_SIZE")
        .ok()
        .map(|s| s.split(',').filter_map(|v| v.trim().parse::<f32>().ok()).collect::<Vec<_>>())
        .filter(|v| v.len() == 2)
        .map_or([1200.0, 780.0], |v| [v[0].max(780.0), v[1].max(520.0)]);
    let options = eframe::NativeOptions {
        viewport: viewport
            .with_title("Glassbox")
            .with_app_id("glassbox")
            .with_inner_size(size)
            .with_min_inner_size([780.0, 520.0])
            .with_decorations(false)
            .with_transparent(true)
            .with_resizable(true)
            .with_icon(icon),
        renderer: eframe::Renderer::Glow,
        vsync: true,
        centered: !offscreen,
        ..Default::default()
    };
    eframe::run_native(
        "Glassbox",
        options,
        Box::new(|cc| Ok(Box::new(app::GlassApp::new(cc)))),
    )
}
