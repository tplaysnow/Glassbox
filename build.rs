//! Procedurally renders the Glassbox icon (a glass tile with a pulse line),
//! writes it as a multi-size .ico, and embeds it in the exe.

use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));

    fs::write(out.join("icon_64.rgba"), render_icon(64)).expect("write runtime icon");

    let sizes = [16u32, 20, 24, 32, 40, 48, 64, 72, 96, 128];
    let ico_path = out.join("glassbox.ico");
    fs::write(&ico_path, build_ico(&sizes)).expect("write ico");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon(ico_path.to_str().expect("utf8 path"));
        res.set("ProductName", "Glassbox");
        res.set("FileDescription", "Glassbox Task Manager");
        if let Err(e) = res.compile() {
            println!("cargo:warning=icon resource not embedded: {e}");
        }
    }
}

fn build_ico(sizes: &[u32]) -> Vec<u8> {
    let images: Vec<Vec<u8>> = sizes.iter().map(|&s| bmp_entry(s)).collect();
    let mut ico = Vec::new();
    ico.extend_from_slice(&0u16.to_le_bytes());
    ico.extend_from_slice(&1u16.to_le_bytes());
    ico.extend_from_slice(&(sizes.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * sizes.len() as u32;
    for (s, img) in sizes.iter().zip(&images) {
        let dim = if *s >= 256 { 0u8 } else { *s as u8 };
        ico.extend_from_slice(&[dim, dim, 0, 0]);
        ico.extend_from_slice(&1u16.to_le_bytes());
        ico.extend_from_slice(&32u16.to_le_bytes());
        ico.extend_from_slice(&(img.len() as u32).to_le_bytes());
        ico.extend_from_slice(&offset.to_le_bytes());
        offset += img.len() as u32;
    }
    for img in &images {
        ico.extend_from_slice(img);
    }
    ico
}

fn bmp_entry(size: u32) -> Vec<u8> {
    let rgba = render_icon(size);
    let mask_row = size.div_ceil(32) as usize * 4;
    let mut v = Vec::new();
    v.extend_from_slice(&40u32.to_le_bytes());
    v.extend_from_slice(&(size as i32).to_le_bytes());
    v.extend_from_slice(&((size * 2) as i32).to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&32u16.to_le_bytes());
    v.extend_from_slice(&0u32.to_le_bytes());
    v.extend_from_slice(&((size * size * 4) as usize + mask_row * size as usize).to_le_bytes()[..4]);
    v.extend_from_slice(&[0u8; 16]);
    for y in (0..size).rev() {
        for x in 0..size {
            let i = ((y * size + x) * 4) as usize;
            v.extend_from_slice(&[rgba[i + 2], rgba[i + 1], rgba[i], rgba[i + 3]]);
        }
    }
    v.extend(std::iter::repeat_n(0u8, mask_row * size as usize));
    v
}

type C3 = [f32; 3];

fn mix(a: C3, b: C3, t: f32) -> C3 {
    let t = t.clamp(0.0, 1.0);
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

fn seg_dist(px: f32, py: f32, a: (f32, f32), b: (f32, f32)) -> f32 {
    let (vx, vy) = (b.0 - a.0, b.1 - a.1);
    let (wx, wy) = (px - a.0, py - a.1);
    let t = ((wx * vx + wy * vy) / (vx * vx + vy * vy)).clamp(0.0, 1.0);
    let (dx, dy) = (wx - t * vx, wy - t * vy);
    (dx * dx + dy * dy).sqrt()
}

const PULSE: [(f32, f32); 7] = [(0.19, 0.56), (0.36, 0.56), (0.44, 0.33), (0.54, 0.75), (0.62, 0.47), (0.68, 0.56), (0.81, 0.56)];

fn shade(u: f32, v: f32, s: f32) -> Option<C3> {
    let m = 0.055;
    let r = 0.225;
    let h = 0.5 - m;
    let (qx, qy) = ((u - 0.5).abs() - (h - r), (v - 0.5).abs() - (h - r));
    let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
    if d > 0.0 {
        return None;
    }
    let t = (((u + v) * 0.5 - m) / (1.0 - 2.0 * m)).clamp(0.0, 1.0);
    let (c0, c1, c2) = ([0.16, 0.62, 1.0], [0.45, 0.38, 0.98], [0.86, 0.36, 0.82]);
    let mut col = if t < 0.55 { mix(c0, c1, t / 0.55) } else { mix(c1, c2, (t - 0.55) / 0.45) };
    // Glass sheen across the upper half, depth toward the bottom.
    let sheen = (1.0 - (v - m) / 0.5).clamp(0.0, 1.0).powf(1.6) * 0.30;
    col = mix(col, [1.0, 1.0, 1.0], sheen);
    col = mix(col, [0.05, 0.02, 0.15], ((v - 0.55) / 0.4).clamp(0.0, 1.0) * 0.2);
    // Specular rim.
    let rim_w = (1.6 / s).max(0.018);
    let rim = (1.0 + d / rim_w).clamp(0.0, 1.0);
    col = mix(col, [1.0, 1.0, 1.0], rim * (0.22 + 0.55 * (1.0 - v)));
    // Pulse line with a soft glow.
    let half = 0.045f32.max(0.75 / s);
    let dist = PULSE.windows(2).map(|w| seg_dist(u, v, w[0], w[1])).fold(f32::MAX, f32::min);
    if dist < half {
        col = mix(col, [1.0, 1.0, 1.0], 0.97);
    } else if dist < half + 0.04 {
        let g = 1.0 - (dist - half) / 0.04;
        col = mix(col, [1.0, 1.0, 1.0], g * g * 0.28);
    }
    Some(col)
}

fn render_icon(size: u32) -> Vec<u8> {
    let n = 4u32;
    let s = size as f32;
    let mut out = vec![0u8; (size * size * 4) as usize];
    for py in 0..size {
        for px in 0..size {
            let mut acc = [0.0f32; 4];
            for sy in 0..n {
                for sx in 0..n {
                    let u = (px as f32 + (sx as f32 + 0.5) / n as f32) / s;
                    let v = (py as f32 + (sy as f32 + 0.5) / n as f32) / s;
                    if let Some(c) = shade(u, v, s) {
                        acc[0] += c[0];
                        acc[1] += c[1];
                        acc[2] += c[2];
                        acc[3] += 1.0;
                    }
                }
            }
            if acc[3] > 0.0 {
                let i = ((py * size + px) * 4) as usize;
                let a = acc[3] / (n * n) as f32;
                for k in 0..3 {
                    out[i + k] = ((acc[k] / acc[3]).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                }
                out[i + 3] = (a * 255.0 + 0.5) as u8;
            }
        }
    }
    out
}
