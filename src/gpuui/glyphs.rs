//! Vector glyphs for the GPU tab: a graphics card (discrete GPUs) and a chip (integrated ones).
//! Line art on a 24-unit grid centered on `c`, scaled to `size` points, with rounded corners and round caps,
//! in the same hand as the Storage glyphs. Fine details (fan blades and hubs, the die) appear only at sizes that show them crisply.

use egui::{vec2, Color32, Painter, Pos2, Rect, Shape, Stroke};

use crate::glass;
use crate::gpu::GpuKind;

/// The GPU's glyph: a graphics card with two fans, or a chip for integrated graphics.
pub fn gpu(p: &Painter, c: Pos2, size: f32, kind: GpuKind, color: Color32) {
    let pen = Pen { p, c, u: size / 24.0, w: (1.1 + size * 0.022).clamp(1.2, 2.4), col: color };
    let fine = size >= 19.0;
    match kind {
        GpuKind::Integrated => {
            pen.rrect(-7.0, -7.0, 7.0, 7.0, 2.0);
            if fine {
                pen.rrect(-3.2, -3.2, 3.2, 3.2, 1.0);
            }
            for k in [-3.6f32, 0.0, 3.6] {
                pen.line(&[(k, -7.0), (k, -10.4)]);
                pen.line(&[(k, 7.0), (k, 10.4)]);
                pen.line(&[(-7.0, k), (-10.4, k)]);
                pen.line(&[(7.0, k), (10.4, k)]);
            }
        }
        _ => {
            // Bracket (with its bent tab at the top), the shroud with two fans, and the PCIe connector tab
            // hanging under the board, so it reads as a card rather than a face.
            pen.line(&[(-12.9, -8.8), (-11.0, -8.8), (-11.0, 8.6)]);
            pen.rrect(-8.2, -6.8, 11.8, 4.6, 2.2);
            pen.line(&[(-5.4, 4.6), (-5.4, 7.6), (5.2, 7.6), (5.2, 4.6)]);
            for x in [-2.6f32, 6.2] {
                pen.circle(x, -1.1, 3.6);
                if size >= 34.0 {
                    // Three swept blades around the hub.
                    for k in 0..3 {
                        let a0 = k as f32 * std::f32::consts::TAU / 3.0 - 0.6;
                        let pts: Vec<(f32, f32)> = (0..=4)
                            .map(|i| {
                                let t = i as f32 / 4.0;
                                let (r, a) = (1.0 + 1.9 * t, a0 + 1.0 * t);
                                (x + r * a.cos(), -1.1 + r * a.sin())
                            })
                            .collect();
                        pen.line(&pts);
                    }
                } else if fine {
                    pen.dot(x, -1.1, 0.9);
                }
            }
        }
    }
}

struct Pen<'a> {
    p: &'a Painter,
    c: Pos2,
    u: f32,
    w: f32,
    col: Color32,
}

impl Pen<'_> {
    fn at(&self, x: f32, y: f32) -> Pos2 {
        self.c + vec2(x, y) * self.u
    }

    fn line(&self, pts: &[(f32, f32)]) {
        let v: Vec<Pos2> = pts.iter().map(|&(x, y)| self.at(x, y)).collect();
        if v.len() < 2 {
            return;
        }
        self.p.circle_filled(v[0], self.w * 0.5, self.col);
        self.p.circle_filled(v[v.len() - 1], self.w * 0.5, self.col);
        self.p.add(Shape::line(v, Stroke::new(self.w, self.col)));
    }

    fn rrect(&self, x0: f32, y0: f32, x1: f32, y1: f32, r: f32) {
        let rect = Rect::from_min_max(self.at(x0, y0), self.at(x1, y1));
        let pts = glass::rounded_points(rect, r * self.u);
        self.p.add(Shape::closed_line(pts, Stroke::new(self.w, self.col)));
    }

    fn circle(&self, x: f32, y: f32, r: f32) {
        self.p.circle_stroke(self.at(x, y), r * self.u, Stroke::new(self.w, self.col));
    }

    fn dot(&self, x: f32, y: f32, r: f32) {
        self.p.circle_filled(self.at(x, y), (r * self.u).max(self.w * 0.55), self.col);
    }
}
