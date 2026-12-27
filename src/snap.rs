//! Self-screenshots for automated visual checks (no DWM involved).
//!
//! GLASSBOX_SNAPSHOT=<file.png>      save one frame as PNG
//! GLASSBOX_SNAPSHOT_AFTER=<secs>    wait this long first (default 6)
//! GLASSBOX_SNAPSHOT_EXIT=1          close the app after saving
//!
//! The frame is composited over a dark, softly lit backdrop so translucent glass reads as it would on a desktop.

use std::time::{Duration, Instant};

use eframe::icon_data::IconDataExt;
use egui::{ColorImage, Context, Event, ViewportCommand};

pub struct Snapper {
    path: String,
    at: Instant,
    requested: bool,
    exit: bool,
}

impl Snapper {
    pub fn from_env() -> Option<Self> {
        let path = std::env::var("GLASSBOX_SNAPSHOT").ok()?;
        let secs = std::env::var("GLASSBOX_SNAPSHOT_AFTER").ok().and_then(|v| v.parse::<f32>().ok()).unwrap_or(6.0);
        Some(Self {
            path,
            at: Instant::now() + Duration::from_secs_f32(secs.max(0.5)),
            requested: false,
            exit: std::env::var_os("GLASSBOX_SNAPSHOT_EXIT").is_some(),
        })
    }

    /// Call once per frame.
    pub fn tick(&mut self, ctx: &Context) {
        let shot = ctx.input(|i| {
            i.events.iter().find_map(|e| match e {
                // (Pictures for AI apps carry a mark; those aren't ours.)
                Event::Screenshot { image, user_data, .. } if user_data.data.is_none() => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(img) = shot {
            if let Ok(png) = png(&img, usize::MAX) {
                let _ = std::fs::write(&self.path, png);
            }
            if self.exit {
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            self.requested = true;
            self.at = Instant::now() + Duration::from_secs(3600 * 24 * 365);
            return;
        }
        if !self.requested && Instant::now() >= self.at {
            self.requested = true;
            ctx.send_viewport_cmd(ViewportCommand::Screenshot(Default::default()));
        }
        ctx.request_repaint_after(Duration::from_millis(100));
    }
}

fn backdrop(x: usize, y: usize, w: usize, h: usize) -> [f32; 3] {
    // Dark wallpaper with a faint blue/purple wash, like a typical dark desktop behind acrylic.
    let fx = x as f32 / w.max(1) as f32;
    let fy = y as f32 / h.max(1) as f32;
    [24.0 + 10.0 * (1.0 - fx) * (1.0 - fy), 26.0 + 6.0 * fy, 38.0 + 14.0 * fx]
}

/// A frame of the window as a PNG. Frames wider than `max_w` are halved (thirded...) until they fit: a picture
/// for an AI gains nothing from a high-DPI screen's extra pixels, nor from the finest shades of the glass. (Rounding
/// those a little makes the file several times smaller.)
pub fn png(img: &ColorImage, max_w: usize) -> Result<Vec<u8>, String> {
    let [w, h] = img.size;
    let step = if max_w == usize::MAX { 1.0 } else { 8.0 };
    let k = w.div_ceil(max_w.max(1)).max(1);
    let (ow, oh) = (w / k, h / k);
    let mut rgba = Vec::with_capacity(ow * oh * 4);
    for oy in 0..oh {
        for ox in 0..ow {
            let mut sum = [0.0f32; 3];
            for y in oy * k..(oy + 1) * k {
                for x in ox * k..(ox + 1) * k {
                    let c = img.pixels[y * w + x];
                    // ColorImage pixels are premultiplied: out = src + bg * (1 - a).
                    let see = 1.0 - c.a() as f32 / 255.0;
                    let bg = backdrop(x, y, w, h);
                    for (i, v) in [c.r(), c.g(), c.b()].into_iter().enumerate() {
                        sum[i] += v as f32 + bg[i] * see;
                    }
                }
            }
            let n = (k * k) as f32;
            rgba.extend(sum.map(|v| ((v / n / step).round() * step).clamp(0.0, 255.0) as u8));
            rgba.push(255);
        }
    }
    egui::IconData { rgba, width: ow as u32, height: oh as u32 }.to_png_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pngs_fit_and_are_opaque() {
        let img = ColorImage::filled([300, 90], egui::Color32::TRANSPARENT);
        let read = |b: &[u8]| eframe::icon_data::from_png_bytes(b).unwrap();
        let full = read(&png(&img, usize::MAX).unwrap());
        assert_eq!((full.width, full.height), (300, 90));
        let small = read(&png(&img, 100).unwrap());
        assert_eq!((small.width, small.height), (100, 30));
        // Clear glass shows the backdrop; nothing stays see-through.
        assert!(small.rgba.chunks_exact(4).all(|p| p[3] == 255 && p[2] > 30));
    }
}
