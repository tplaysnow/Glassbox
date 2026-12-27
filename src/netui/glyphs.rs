//! Vector glyphs for the Network tab: device kinds and link types.
//!
//! Every glyph is line art on a unit box ([-0.5, 0.5]², scaled by `size`) with strokes that grow with the
//! size, a subtle fill on closed bodies, and fewer details below ~18 px so small glyphs stay crisp.

use std::f32::consts::TAU;

use egui::{pos2, vec2, Align2, Color32, Mesh, Painter, Pos2, Rect, Shape, Stroke};

use crate::glass::{self, rgba, Rgb};
use crate::net::model::{DeviceKind, LinkKind};

/// Accent color for a device kind (used for its glass badge and glow).
pub fn kind_color(kind: DeviceKind) -> Rgb {
    match kind {
        DeviceKind::Router => glass::TEAL,
        DeviceKind::ThisPc => glass::BLUE,
        DeviceKind::Computer => (110, 172, 255),
        DeviceKind::Phone => glass::PURPLE,
        DeviceKind::Tablet => (172, 150, 255),
        DeviceKind::Tv => glass::ORANGE,
        DeviceKind::Speaker => (255, 96, 152),
        DeviceKind::Printer => (52, 212, 172),
        DeviceKind::Camera => glass::RED,
        DeviceKind::Console => (236, 82, 214),
        DeviceKind::Nas => (46, 214, 236),
        DeviceKind::Iot => glass::GREEN,
        DeviceKind::Unknown => (150, 160, 182),
    }
}

/// Line-art glyph for a device kind, centered at `c`, roughly `size` points across.
pub fn device(p: &Painter, c: Pos2, size: f32, kind: DeviceKind, color: Color32) {
    let g = Pen::new(p, c, size, color);
    match kind {
        DeviceKind::Router => {
            g.rrect(-0.44, 0.04, 0.44, 0.36, 0.09, true);
            g.line(&[(-0.27, 0.04), (-0.33, -0.36)]);
            g.line(&[(0.27, 0.04), (0.33, -0.36)]);
            let leds: &[f32] = if g.detail > 0 { &[-0.27, -0.14, -0.01] } else { &[-0.24, -0.08] };
            for &x in leds {
                g.dot(x, 0.2, 0.042);
            }
            if g.detail > 0 {
                g.arc(0.0, -0.02, 0.11, -132.0, -48.0);
                g.arc(0.0, -0.02, 0.22, -128.0, -52.0);
            }
        }
        DeviceKind::ThisPc => {
            g.rrect(-0.45, -0.37, 0.45, 0.2, 0.07, true);
            g.line(&[(0.0, 0.21), (0.0, 0.35)]);
            g.line(&[(-0.19, 0.37), (0.19, 0.37)]);
        }
        DeviceKind::Computer => {
            g.rrect(-0.34, -0.33, 0.34, 0.14, 0.06, true);
            g.line(&[(-0.47, 0.26), (0.47, 0.26)]);
        }
        DeviceKind::Phone => {
            g.rrect(-0.23, -0.43, 0.23, 0.43, 0.1, true);
            if g.detail > 0 {
                g.fill_rrect(-0.07, -0.335, 0.07, -0.285, 0.03);
            } else {
                g.dot(0.0, -0.3, 0.04);
            }
        }
        DeviceKind::Tablet => {
            g.rrect(-0.33, -0.41, 0.33, 0.41, 0.07, true);
            g.dot(0.0, -0.27, 0.035);
            if g.detail > 0 {
                g.line(&[(-0.08, 0.27), (0.08, 0.27)]);
            }
        }
        DeviceKind::Tv => {
            g.rrect(-0.47, -0.33, 0.47, 0.22, 0.05, true);
            g.line(&[(-0.29, 0.23), (-0.35, 0.37)]);
            g.line(&[(0.29, 0.23), (0.35, 0.37)]);
            if g.detail > 0 {
                g.fill_poly(&[(-0.06, -0.17), (0.12, -0.055), (-0.06, 0.06)]);
            }
        }
        DeviceKind::Speaker => {
            g.rrect(-0.29, -0.43, 0.29, 0.43, 0.09, true);
            if g.detail > 0 {
                g.circle(0.0, -0.22, 0.075, false);
            } else {
                g.dot(0.0, -0.23, 0.05);
            }
            g.circle(0.0, 0.12, 0.17, false);
            g.dot(0.0, 0.12, 0.05);
        }
        DeviceKind::Printer => {
            g.line(&[(-0.24, -0.13), (-0.24, -0.41), (0.24, -0.41), (0.24, -0.13)]);
            g.rrect(-0.45, -0.14, 0.45, 0.19, 0.07, true);
            g.line(&[(-0.24, 0.19), (-0.24, 0.41), (0.24, 0.41), (0.24, 0.19)]);
            g.dot(0.3, 0.02, 0.04);
            if g.detail > 1 {
                g.line(&[(-0.12, 0.3), (0.12, 0.3)]);
            }
        }
        DeviceKind::Camera => {
            g.line(&[(-0.19, -0.23), (-0.13, -0.35), (0.13, -0.35), (0.19, -0.23)]);
            g.rrect(-0.45, -0.23, 0.45, 0.35, 0.09, true);
            g.circle(0.0, 0.06, 0.17, false);
            if g.detail > 0 {
                g.dot(0.0, 0.06, 0.06);
                g.dot(0.31, -0.1, 0.035);
            }
        }
        DeviceKind::Console => {
            // Controller silhouette through a smooth closed spline.
            g.spline(&[
                (-0.25, -0.2),
                (0.25, -0.2),
                (0.4, -0.13),
                (0.47, 0.08),
                (0.46, 0.27),
                (0.36, 0.33),
                (0.24, 0.22),
                (0.12, 0.13),
                (-0.12, 0.13),
                (-0.24, 0.22),
                (-0.36, 0.33),
                (-0.46, 0.27),
                (-0.47, 0.08),
                (-0.4, -0.13),
            ]);
            if g.detail > 0 {
                g.line(&[(-0.32, -0.02), (-0.14, -0.02)]);
                g.line(&[(-0.23, -0.11), (-0.23, 0.07)]);
                g.dot(0.19, -0.05, 0.045);
                g.dot(0.3, 0.04, 0.045);
            } else {
                g.dot(-0.22, -0.02, 0.05);
                g.dot(0.22, -0.02, 0.05);
            }
        }
        DeviceKind::Nas => {
            let slots: &[(f32, f32)] = if g.detail > 0 {
                &[(-0.42, -0.17), (-0.12, 0.13), (0.18, 0.43)]
            } else {
                &[(-0.38, -0.04), (0.04, 0.38)]
            };
            for &(y0, y1) in slots {
                g.rrect(-0.4, y0, 0.4, y1, 0.06, true);
                let m = (y0 + y1) * 0.5;
                g.dot(0.25, m, 0.04);
                if g.detail > 1 {
                    g.line(&[(-0.26, m), (-0.02, m)]);
                }
            }
        }
        DeviceKind::Iot => {
            g.line(&[(-0.45, -0.01), (0.0, -0.41), (0.45, -0.01)]);
            g.line(&[(-0.32, -0.13), (-0.32, 0.39), (0.32, 0.39), (0.32, -0.13)]);
            g.dot(0.0, 0.25, 0.05);
            if g.detail > 0 {
                g.arc(0.0, 0.25, 0.15, -140.0, -40.0);
            }
        }
        DeviceKind::Unknown => {
            g.rrect(-0.28, -0.28, 0.28, 0.28, 0.07, true);
            let pins: &[f32] = if g.detail > 0 { &[-0.14, 0.0, 0.14] } else { &[-0.1, 0.1] };
            for &k in pins {
                g.line(&[(k, -0.29), (k, -0.42)]);
                g.line(&[(k, 0.29), (k, 0.42)]);
                g.line(&[(-0.29, k), (-0.42, k)]);
                g.line(&[(0.29, k), (0.42, k)]);
            }
            if g.detail > 1 {
                p.text(g.at(0.0, 0.01), Align2::CENTER_CENTER, "?", glass::font_sb(size * 0.34), color);
            } else {
                g.fill_rrect(-0.09, -0.09, 0.09, 0.09, 0.03);
            }
        }
    }
}

/// Line-art glyph for a link type (Wi‑Fi fan, Ethernet port, VPN shield, globe for Other…).
pub fn link(p: &Painter, c: Pos2, size: f32, kind: LinkKind, color: Color32) {
    let g = Pen::new(p, c, size, color);
    match kind {
        LinkKind::WiFi => {
            g.dot(0.0, 0.3, 0.065);
            let radii: &[f32] = if g.detail > 0 { &[0.24, 0.44, 0.64] } else { &[0.3, 0.58] };
            for &r in radii {
                g.arc(0.0, 0.3, r, -136.0, -44.0);
            }
        }
        LinkKind::Ethernet => {
            g.poly(
                &[(-0.39, -0.31), (0.39, -0.31), (0.39, 0.17), (0.2, 0.17), (0.2, 0.33), (-0.2, 0.33), (-0.2, 0.17), (-0.39, 0.17)],
                false,
            );
            let pins: &[f32] = if g.detail > 0 { &[-0.18, -0.06, 0.06, 0.18] } else { &[-0.12, 0.12] };
            for &x in pins {
                g.line(&[(x, -0.31), (x, -0.15)]);
            }
        }
        LinkKind::Vpn => {
            g.spline_fill(&[
                (0.0, -0.43),
                (0.2, -0.36),
                (0.35, -0.31),
                (0.34, 0.0),
                (0.22, 0.25),
                (0.0, 0.43),
                (-0.22, 0.25),
                (-0.34, 0.0),
                (-0.35, -0.31),
                (-0.2, -0.36),
            ]);
            if g.detail > 0 {
                g.fill_rrect(-0.13, -0.02, 0.13, 0.19, 0.035);
                g.arc(0.0, -0.03, 0.085, 180.0, 360.0);
            } else {
                g.dot(0.0, 0.02, 0.08);
            }
        }
        LinkKind::Virtual => {
            let hex: Vec<(f32, f32)> = (0..6)
                .map(|i| {
                    let a = (-90.0 + 60.0 * i as f32).to_radians();
                    (0.43 * a.cos(), 0.43 * a.sin())
                })
                .collect();
            g.poly(&hex, true);
            g.line(&[hex[5], (0.0, 0.0), hex[1]]);
            g.line(&[(0.0, 0.0), hex[3]]);
        }
        LinkKind::Cellular => {
            for (i, h) in [0.26f32, 0.46, 0.66, 0.86].into_iter().enumerate() {
                let x = -0.33 + i as f32 * 0.22;
                g.fill_rrect(x - 0.065, 0.43 - h, x + 0.065, 0.43, 0.035);
            }
        }
        LinkKind::Bluetooth => {
            g.line(&[(-0.2, -0.19), (0.2, 0.2), (0.0, 0.4), (0.0, -0.4), (0.2, -0.2), (-0.2, 0.19)]);
        }
        LinkKind::Loopback => {
            g.arc(0.0, 0.0, 0.33, -50.0, 250.0);
            // Arrowhead at the arc's start, pointing back along the direction of travel.
            let a = (-50.0f32).to_radians();
            let tip = (0.33 * a.cos(), 0.33 * a.sin());
            g.line(&[(tip.0 - 0.17, tip.1 - 0.01), tip, (tip.0 + 0.01, tip.1 + 0.17)]);
        }
        LinkKind::Other => {
            g.circle(0.0, 0.0, 0.41, true);
            g.line(&[(-0.41, 0.0), (0.41, 0.0)]);
            g.ellipse(0.0, 0.0, 0.17, 0.41);
            if g.detail > 1 {
                g.line(&[(-0.35, -0.21), (0.35, -0.21)]);
                g.line(&[(-0.35, 0.21), (0.35, 0.21)]);
            }
        }
    }
}

/// Device glyph inside a round glass badge tinted with the kind's color (list rows, map nodes, detail header).
pub fn device_badge(p: &Painter, c: Pos2, diameter: f32, kind: DeviceKind, online: bool) {
    device_badge_hot(p, c, diameter, kind, online, 0.0);
}

/// `device_badge` with a hover brightness (`hot` 0..1).
pub fn device_badge_hot(p: &Painter, c: Pos2, diameter: f32, kind: DeviceKind, online: bool, hot: f32) {
    orb(p, c, diameter, kind_color(kind), online, hot);
    let glyph = if online {
        glass::lerp_color(rgba(kind_color(kind), 255), Color32::WHITE, 0.82)
    } else {
        Color32::from_rgba_unmultiplied(225, 228, 240, 120)
    };
    device(p, c, diameter.max(4.0) * 0.54, kind, glyph);
}

/// Link glyph in the same glass orb (interface lists, connection badges).
pub fn link_badge(p: &Painter, c: Pos2, diameter: f32, kind: LinkKind, color: Rgb, up: bool) {
    orb(p, c, diameter, color, up, 0.0);
    let glyph = if up {
        glass::lerp_color(rgba(color, 255), Color32::WHITE, 0.82)
    } else {
        Color32::from_rgba_unmultiplied(225, 228, 240, 120)
    };
    link(p, c, diameter.max(4.0) * 0.54, kind, glyph);
}

/// Tinted glass bead: glow when lit, a body that is lighter at the top and deeper at the bottom, then the
/// shared capsule material (sheen, lens band, rim).
fn orb(p: &Painter, c: Pos2, diameter: f32, col: Rgb, lit: bool, hot: f32) {
    let d = diameter.max(4.0);
    let r = Rect::from_center_size(c, vec2(d, d));
    let hot = hot.clamp(0.0, 1.0);
    if lit {
        glass::glow(p, r.shrink(d * 0.06), d * 0.5, rgba(col, (54.0 + 50.0 * hot) as u8), (d * 0.42).clamp(8.0, 30.0));
    }
    let (top, bottom) = if lit { (62.0, 112.0) } else { (14.0, 26.0) };
    glass::gradient_rrect(
        p,
        r,
        d * 0.5,
        rgba(glass::lerp_rgb(col, (255, 255, 255), 0.25), (top + 30.0 * hot) as u8),
        rgba(col, (bottom + 30.0 * hot) as u8),
    );
    glass::capsule(p, r, hot, Some((col, if lit { 0.16 } else { 0.05 })));
}

// ------------------------------------------------------------------ pen

/// Draws in glyph units: (0, 0) is the center, ±0.5 the edges of the `size` box.
struct Pen<'a> {
    p: &'a Painter,
    c: Pos2,
    s: f32,
    w: f32,
    col: Color32,
    fill: Color32,
    /// 0 below 18 px, 1 below 28 px, 2 above: how much small detail to draw.
    detail: u8,
}

impl<'a> Pen<'a> {
    fn new(p: &'a Painter, c: Pos2, size: f32, col: Color32) -> Self {
        let s = size.max(4.0);
        Self {
            p,
            c,
            s,
            w: (0.25 + s * 0.066).clamp(1.2, 4.2),
            col,
            fill: col.gamma_multiply(0.16),
            detail: if s < 18.0 {
                0
            } else if s < 28.0 {
                1
            } else {
                2
            },
        }
    }

    fn at(&self, x: f32, y: f32) -> Pos2 {
        pos2(self.c.x + x * self.s, self.c.y + y * self.s)
    }

    fn stroke(&self) -> Stroke {
        Stroke::new(self.w, self.col)
    }

    /// Round caps (only on opaque colors: overlapping translucent shapes would show darker spots).
    fn caps(&self, a: Pos2, b: Pos2) {
        if self.col.a() >= 250 {
            self.p.circle_filled(a, self.w * 0.5, self.col);
            self.p.circle_filled(b, self.w * 0.5, self.col);
        }
    }

    fn line(&self, pts: &[(f32, f32)]) {
        let v: Vec<Pos2> = pts.iter().map(|&(x, y)| self.at(x, y)).collect();
        if let (Some(&a), Some(&b)) = (v.first(), v.last()) {
            self.caps(a, b);
        }
        self.p.add(Shape::line(v, self.stroke()));
    }

    fn poly(&self, pts: &[(f32, f32)], fill: bool) {
        let v: Vec<Pos2> = pts.iter().map(|&(x, y)| self.at(x, y)).collect();
        self.outline(v, fill);
    }

    /// Closed outline, optionally over the subtle body fill. The fill is a fan around the centroid:
    /// epaint's own convex fill fans from the first vertex, and its slivers leave faint seams.
    fn outline(&self, pts: Vec<Pos2>, fill: bool) {
        if fill && pts.len() >= 3 {
            let n = pts.len() as u32;
            let mid = pts.iter().fold(vec2(0.0, 0.0), |a, p| a + p.to_vec2()) / n as f32;
            let mut mesh = Mesh::default();
            mesh.colored_vertex(mid.to_pos2(), self.fill);
            for p in &pts {
                mesh.colored_vertex(*p, self.fill);
            }
            for i in 0..n {
                mesh.add_triangle(0, 1 + i, 1 + (i + 1) % n);
            }
            self.p.add(Shape::mesh(mesh));
        }
        self.p.add(Shape::closed_line(pts, self.stroke()));
    }

    fn fill_poly(&self, pts: &[(f32, f32)]) {
        let v: Vec<Pos2> = pts.iter().map(|&(x, y)| self.at(x, y)).collect();
        self.p.add(Shape::convex_polygon(v, self.col, Stroke::NONE));
    }

    /// Stroked rounded rect from unit coords, optionally with the subtle body fill.
    fn rrect(&self, x0: f32, y0: f32, x1: f32, y1: f32, r: f32, fill: bool) {
        // Inset by half the stroke so the outline's outer edge lands on the box.
        let rect = Rect::from_min_max(self.at(x0, y0), self.at(x1, y1)).shrink(self.w * 0.5);
        if !rect.is_positive() {
            return;
        }
        self.outline(glass::rounded_points(rect, (r * self.s - self.w * 0.5).max(0.5)), fill);
    }

    fn fill_rrect(&self, x0: f32, y0: f32, x1: f32, y1: f32, r: f32) {
        let rect = Rect::from_min_max(self.at(x0, y0), self.at(x1, y1));
        if !rect.is_positive() {
            return;
        }
        glass::gradient_rrect(self.p, rect, r * self.s, self.col, self.col);
    }

    fn circle(&self, x: f32, y: f32, r: f32, fill: bool) {
        let c = self.at(x, y);
        let rr = (r * self.s).max(self.w);
        if fill {
            self.p.circle_filled(c, rr, self.fill);
        }
        self.p.circle_stroke(c, rr, self.stroke());
    }

    fn ellipse(&self, x: f32, y: f32, rx: f32, ry: f32) {
        let n = 28;
        let pts: Vec<Pos2> = (0..n)
            .map(|i| {
                let a = i as f32 / n as f32 * TAU;
                self.at(x + rx * a.cos(), y + ry * a.sin())
            })
            .collect();
        self.p.add(Shape::closed_line(pts, self.stroke()));
    }

    /// Filled dot; never thinner than the stroke so it reads at small sizes.
    fn dot(&self, x: f32, y: f32, r: f32) {
        self.p.circle_filled(self.at(x, y), (r * self.s).max(self.w * 0.62), self.col);
    }

    /// Arc in degrees (0 = right, 90 = down).
    fn arc(&self, x: f32, y: f32, r: f32, a0: f32, a1: f32) {
        let n = (((a1 - a0).abs() / 12.0).ceil() as usize).clamp(4, 40);
        let pts: Vec<(f32, f32)> = (0..=n)
            .map(|i| {
                let a = (a0 + (a1 - a0) * i as f32 / n as f32).to_radians();
                (x + r * a.cos(), y + r * a.sin())
            })
            .collect();
        self.line(&pts);
    }

    /// Closed Catmull-Rom spline through the control points.
    fn spline_points(&self, ctrl: &[(f32, f32)]) -> Vec<Pos2> {
        let n = ctrl.len();
        let steps = if self.detail > 1 { 8 } else { 5 };
        let mut out = Vec::with_capacity(n * steps);
        for i in 0..n {
            let p0 = ctrl[(i + n - 1) % n];
            let p1 = ctrl[i];
            let p2 = ctrl[(i + 1) % n];
            let p3 = ctrl[(i + 2) % n];
            for s in 0..steps {
                let t = s as f32 / steps as f32;
                let (t2, t3) = (t * t, t * t * t);
                let f = |a: f32, b: f32, c: f32, d: f32| {
                    0.5 * (2.0 * b + (-a + c) * t + (2.0 * a - 5.0 * b + 4.0 * c - d) * t2 + (-a + 3.0 * b - 3.0 * c + d) * t3)
                };
                out.push(self.at(f(p0.0, p1.0, p2.0, p3.0), f(p0.1, p1.1, p2.1, p3.1)));
            }
        }
        out
    }

    /// Closed smooth outline without fill (the shape may be concave).
    fn spline(&self, ctrl: &[(f32, f32)]) {
        self.p.add(Shape::closed_line(self.spline_points(ctrl), self.stroke()));
    }

    /// Closed smooth outline with the body fill (star-shaped around the centroid).
    fn spline_fill(&self, ctrl: &[(f32, f32)]) {
        self.outline(self.spline_points(ctrl), true);
    }
}
