//! "Liquid glass" material kit.
//!
//! The look is built from layers, in the spirit of iOS Liquid Glass:
//!   soft depth shadow -> very clear body -> colored light spill (from graphs)
//!   -> pointer spotlight -> lensing band (light bent along the inner edge)
//!   -> specular rim lit from a light direction that follows the cursor, with a
//!      faint cool/warm dispersion like light splitting at a glass edge.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use egui::epaint::{PathShape, PathStroke, RectShape, Shadow};
use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{
    pos2, vec2, Align2, Color32, Context, CursorIcon, FontFamily, FontId, Galley, Id, Mesh, Painter,
    Pos2, Rect, Response, Sense, Shape, Stroke, Ui, Vec2,
};

pub type Rgb = (u8, u8, u8);

pub const BLUE: Rgb = (10, 132, 255);
pub const PURPLE: Rgb = (191, 90, 242);
pub const ORANGE: Rgb = (255, 159, 10);
pub const GREEN: Rgb = (48, 209, 88);
pub const TEAL: Rgb = (100, 210, 255);
pub const RED: Rgb = (255, 69, 58);
/// Apple systemPink: the GPU's accent.
pub const PINK: Rgb = (255, 55, 95);

pub const TEXT: Color32 = Color32::from_rgb(244, 244, 248);

// User-tunable intensities (Appearance settings). Stored as f32 bits.
static GLOW_K: AtomicU32 = AtomicU32::new(0x3F80_0000); // 1.0
static SHINE_K: AtomicU32 = AtomicU32::new(0x3F80_0000); // 1.0

pub fn set_intensity(glow: f32, shine: f32) {
    GLOW_K.store(glow.to_bits(), Ordering::Relaxed);
    SHINE_K.store(shine.to_bits(), Ordering::Relaxed);
}
/// The user's Glow setting as a multiplier (for custom glow shapes).
pub fn glow_k() -> f32 {
    f32::from_bits(GLOW_K.load(Ordering::Relaxed))
}
fn shine_k() -> f32 {
    f32::from_bits(SHINE_K.load(Ordering::Relaxed))
}

/// Scale a premultiplied color's intensity (may exceed 1.0; clamps safely).
pub fn boost(c: Color32, k: f32) -> Color32 {
    let s = |v: u8| (v as f32 * k).round().clamp(0.0, 255.0) as u8;
    Color32::from_rgba_premultiplied(s(c.r()), s(c.g()), s(c.b()), s(c.a()))
}

pub fn rgba(c: Rgb, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.0, c.1, c.2, a)
}
pub fn white(a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(255, 255, 255, a)
}
pub fn text2() -> Color32 {
    Color32::from_rgba_unmultiplied(235, 235, 245, 160)
}
pub fn text3() -> Color32 {
    Color32::from_rgba_unmultiplied(235, 235, 245, 96)
}

pub fn semibold() -> FontFamily {
    FontFamily::Name("semibold".into())
}
pub fn font(size: f32) -> FontId {
    FontId::proportional(size)
}
pub fn font_sb(size: f32) -> FontId {
    FontId::new(size, semibold())
}

fn lerp_u8(a: u8, b: u8, t: f32) -> u8 {
    (a as f32 + (b as f32 - a as f32) * t).round().clamp(0.0, 255.0) as u8
}

/// Lerp in premultiplied space (correct for blending).
pub fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    Color32::from_rgba_premultiplied(
        lerp_u8(a.r(), b.r(), t),
        lerp_u8(a.g(), b.g(), t),
        lerp_u8(a.b(), b.b(), t),
        lerp_u8(a.a(), b.a(), t),
    )
}

pub fn lerp_rgb(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    (lerp_u8(a.0, b.0, t), lerp_u8(a.1, b.1, t), lerp_u8(a.2, b.2, t))
}

/// 0..100 load -> vivid neon ramp around the hue wheel:
/// blue -> indigo -> purple -> pink -> red-orange (never passes through grey).
pub fn heat(load: f32) -> Rgb {
    let t = (load / 100.0).clamp(0.0, 1.0);
    let hue = (212.0 + t * 163.0) % 360.0;
    hsv(hue, 0.78 + 0.12 * t, 1.0)
}

fn hsv(h: f32, s: f32, v: f32) -> Rgb {
    let c = v * s;
    let hp = h / 60.0;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r, g, b) = match hp as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    let to = |f: f32| ((f + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    (to(r), to(g), to(b))
}

// ------------------------------------------------------------------ geometry

fn segs(r: f32) -> usize {
    if r < 6.0 {
        4
    } else if r < 14.0 {
        7
    } else {
        10
    }
}

fn clamp_radius(rect: Rect, r: f32) -> f32 {
    r.min(rect.width() * 0.5).min(rect.height() * 0.5).max(0.0)
}

fn rounded_points_n(rect: Rect, radius: f32, seg: usize) -> Vec<Pos2> {
    let r = clamp_radius(rect, radius);
    let corners = [
        (pos2(rect.right() - r, rect.top() + r), -90.0f32),
        (pos2(rect.right() - r, rect.bottom() - r), 0.0),
        (pos2(rect.left() + r, rect.bottom() - r), 90.0),
        (pos2(rect.left() + r, rect.top() + r), 180.0),
    ];
    let mut pts = Vec::with_capacity(4 * (seg + 1));
    for (c, start) in corners {
        for i in 0..=seg {
            let a = (start + 90.0 * i as f32 / seg as f32).to_radians();
            pts.push(c + vec2(a.cos(), a.sin()) * r);
        }
    }
    pts
}

/// Outline of a rounded rectangle, clockwise from the top-right corner.
pub fn rounded_points(rect: Rect, radius: f32) -> Vec<Pos2> {
    rounded_points_n(rect, radius, segs(radius))
}

/// Outward surface normal of a rounded rect at (or near) its edge.
fn edge_normal(rect: Rect, r: f32, p: Pos2) -> Vec2 {
    let r = clamp_radius(rect, r);
    let inner = rect.shrink(r);
    let q = pos2(
        p.x.max(inner.left()).min(inner.right()),
        p.y.max(inner.top()).min(inner.bottom()),
    );
    let d = p - q;
    if d.length_sq() > 1e-4 {
        return d.normalized();
    }
    let (dl, dr, dt, db) = (p.x - rect.left(), rect.right() - p.x, p.y - rect.top(), rect.bottom() - p.y);
    let m = dl.min(dr).min(dt).min(db);
    if m == dt {
        vec2(0.0, -1.0)
    } else if m == db {
        vec2(0.0, 1.0)
    } else if m == dl {
        vec2(-1.0, 0.0)
    } else {
        vec2(1.0, 0.0)
    }
}

fn pointer(painter: &Painter) -> Option<Pos2> {
    painter.ctx().input(|i| i.pointer.hover_pos())
}

/// Direction toward the light. Defaults to "from the top-left", and swings
/// toward the cursor when it is near, so the glass catches light as you move.
fn to_light(painter: &Painter, rect: Rect) -> Vec2 {
    let base = vec2(-0.42, -1.0).normalized();
    let Some(p) = pointer(painter) else {
        return base;
    };
    let d = p - rect.center();
    let len = d.length();
    if len < 1.0 {
        return base;
    }
    let reach = rect.size().max_elem() * 0.75 + 140.0;
    let w = (1.0 - len / reach).clamp(0.0, 1.0) * 0.92;
    (base * (1.0 - w) + (d / len) * w).normalized()
}

/// (lit side, internal back reflection) intensities for a surface normal.
fn edge_light(n: Vec2, l: Vec2) -> (f32, f32) {
    let f = n.x * l.x + n.y * l.y;
    (f.max(0.0).powf(1.5), (-f).max(0.0).powf(2.2))
}

/// Edge color with a faint dispersion: cool where light enters, warm on the back reflection.
fn edge_rgb(lit: f32, back: f32, tint: Option<(Rgb, f32)>) -> Rgb {
    let base = if lit >= back {
        lerp_rgb((255, 255, 255), (198, 228, 255), lit * 0.55)
    } else {
        lerp_rgb((255, 255, 255), (255, 222, 200), back * 0.65)
    };
    match tint {
        Some((t, k)) => lerp_rgb(base, t, k),
        None => base,
    }
}

// ------------------------------------------------------------------ primitives

/// Rounded rect filled with a vertical gradient (exact: linear in y over a fan).
pub fn gradient_rrect(painter: &Painter, rect: Rect, radius: f32, top: Color32, bottom: Color32) {
    if !rect.is_positive() {
        return;
    }
    let pts = rounded_points(rect, radius);
    let mut mesh = Mesh::default();
    mesh.reserve_vertices(pts.len() + 1);
    mesh.reserve_triangles(pts.len());
    mesh.colored_vertex(rect.center(), lerp_color(top, bottom, 0.5));
    for p in &pts {
        let t = (p.y - rect.top()) / rect.height();
        mesh.colored_vertex(*p, lerp_color(top, bottom, t));
    }
    let n = pts.len() as u32;
    for i in 0..n {
        mesh.add_triangle(0, 1 + i, 1 + (i + 1) % n);
    }
    painter.add(Shape::mesh(mesh));
}

/// Specular rim, lit by the (cursor-following) light.
pub fn rim(painter: &Painter, rect: Rect, radius: f32, strength: f32) {
    rim_tinted(painter, rect, radius, strength, None);
}

pub fn rim_tinted(painter: &Painter, rect: Rect, radius: f32, strength: f32, tint: Option<(Rgb, f32)>) {
    let strength = strength * shine_k();
    if !rect.is_positive() || strength <= 0.0 {
        return;
    }
    let shape = rect.shrink(0.5);
    let r = (radius - 0.5).max(0.0);
    let l = to_light(painter, rect);
    let stroke = PathStroke::new_uv(1.25, move |_bb: Rect, p: Pos2| {
        let (lit, back) = edge_light(edge_normal(shape, r, p), l);
        let a = ((0.10 + 0.88 * lit + 0.42 * back) * strength).clamp(0.0, 1.0);
        rgba(edge_rgb(lit, back, tint), (a * 255.0) as u8)
    });
    painter.add(Shape::Path(PathShape {
        points: rounded_points(shape, r),
        closed: true,
        fill: Color32::TRANSPARENT,
        stroke,
    }));
}

/// Lensing band: light concentrated along the inner edge of thick glass,
/// strongest where the edge faces the light.
pub fn lens_band(painter: &Painter, rect: Rect, radius: f32, width: f32, strength: f32, tint: Option<(Rgb, f32)>) {
    let width = width.min(rect.width() * 0.45).min(rect.height() * 0.45);
    let strength = strength * shine_k();
    if width < 1.0 || strength <= 0.0 {
        return;
    }
    let seg = segs(radius);
    let outer = rounded_points_n(rect, radius, seg);
    let inner = rounded_points_n(rect.shrink(width), (clamp_radius(rect, radius) - width).max(0.0), seg);
    let l = to_light(painter, rect);
    let mut mesh = Mesh::default();
    let n = outer.len() as u32;
    for (o, i) in outer.iter().zip(&inner) {
        let (lit, back) = edge_light(edge_normal(rect, radius, *o), l);
        let a = ((0.05 + 0.34 * lit + 0.17 * back) * strength).clamp(0.0, 1.0);
        mesh.colored_vertex(*o, rgba(edge_rgb(lit, back, tint), (a * 255.0) as u8));
        mesh.colored_vertex(*i, Color32::TRANSPARENT);
    }
    for k in 0..n {
        let j = (k + 1) % n;
        let (a, b, c, d) = (2 * k, 2 * k + 1, 2 * j, 2 * j + 1);
        mesh.add_triangle(a, b, c);
        mesh.add_triangle(b, d, c);
    }
    painter.add(Shape::mesh(mesh));
}

/// Light pooled around a point, clipped exactly to the rounded shape
/// (a fan from an interior point of a convex shape).
pub fn spotlight(painter: &Painter, rect: Rect, radius: f32, at: Pos2, color: Color32, reach: f32) {
    if !rect.is_positive() || color.a() == 0 {
        return;
    }
    let c = pos2(
        at.x.max(rect.left() + 1.0).min(rect.right() - 1.0),
        at.y.max(rect.top() + 1.0).min(rect.bottom() - 1.0),
    );
    let outer = rounded_points(rect, radius);
    let mut mesh = Mesh::default();
    mesh.colored_vertex(c, color);
    let mid = color.gamma_multiply(0.42);
    for o in &outer {
        let d = *o - c;
        let len = d.length();
        let dir = if len > 1e-3 { d / len } else { Vec2::ZERO };
        mesh.colored_vertex(c + dir * (len * 0.4).min(reach * 0.33), mid);
    }
    for o in &outer {
        let d = *o - c;
        let len = d.length();
        let dir = if len > 1e-3 { d / len } else { Vec2::ZERO };
        mesh.colored_vertex(c + dir * len.min(reach), Color32::TRANSPARENT);
    }
    let n = outer.len() as u32;
    for k in 0..n {
        let j = (k + 1) % n;
        mesh.add_triangle(0, 1 + k, 1 + j);
        let (a, b, cc, d) = (1 + k, 1 + j, 1 + n + k, 1 + n + j);
        mesh.add_triangle(a, cc, b);
        mesh.add_triangle(b, cc, d);
    }
    painter.add(Shape::mesh(mesh));
}

/// Soft blurred glow (bloom) around a rounded rect.
pub fn glow(painter: &Painter, rect: Rect, radius: f32, color: Color32, blur: f32) {
    let k = glow_k();
    if k <= 0.01 {
        return;
    }
    let blur = blur * (0.7 + 0.3 * k.min(2.0));
    painter.add(RectShape::filled(rect, radius, boost(color, k)).with_blur_width(blur));
}

pub fn shadow(painter: &Painter, rect: Rect, radius: f32, blur: u8, dy: i8, alpha: u8) {
    painter.add(
        Shadow {
            offset: [0, dy],
            blur,
            spread: 0,
            color: Color32::from_black_alpha(alpha),
        }
        .as_shape(rect, radius),
    );
}

// ------------------------------------------------------------------ materials

pub struct Mat {
    /// Body fill alpha, top -> bottom. Liquid glass is very clear: keep these low.
    pub fill: (u8, u8),
    /// Body tint (color, opacity 0..1).
    pub tint: Option<(Rgb, f32)>,
    /// Edge tint for rim + lens band (color, mix 0..1).
    pub edge_tint: Option<(Rgb, f32)>,
    pub band: f32,
    pub band_strength: f32,
    pub rim: f32,
    /// (blur, dy, alpha)
    pub shadow: Option<(u8, i8, u8)>,
    /// Pointer spotlight alpha (0 = off).
    pub spot: u8,
    /// Colored light spilling onto the glass from inside: (source, color, reach).
    pub spill: Option<(Pos2, Color32, f32)>,
}

impl Default for Mat {
    fn default() -> Self {
        Self {
            fill: (18, 5),
            tint: None,
            edge_tint: None,
            band: 14.0,
            band_strength: 1.0,
            rim: 1.0,
            shadow: Some((36, 12, 46)),
            spot: 10,
            spill: None,
        }
    }
}

pub fn material(painter: &Painter, rect: Rect, r: f32, m: &Mat) {
    if !rect.is_positive() {
        return;
    }
    if let Some((blur, dy, a)) = m.shadow {
        shadow(painter, rect, r, blur, dy, a);
        shadow(painter, rect, r, 5, 1, a / 2);
    }
    gradient_rrect(painter, rect, r, white(m.fill.0), white(m.fill.1));
    if let Some((t, k)) = m.tint {
        gradient_rrect(painter, rect, r, rgba(t, (k * 150.0) as u8), rgba(t, (k * 255.0) as u8));
    }
    if let Some((src, col, reach)) = m.spill {
        spotlight(painter, rect, r, src, boost(col, glow_k()), reach);
    }
    let shine = shine_k();
    if m.spot > 0 {
        if let Some(p) = pointer(painter) {
            if rect.expand(24.0).contains(p) {
                spotlight(painter, rect, r, p, boost(white(m.spot), shine), rect.height().max(90.0) * 1.6);
            }
        }
    }
    // Curved-surface sheen across the top.
    let sheen_h = (rect.height() * 0.45).min(64.0);
    gradient_rrect(
        painter,
        Rect::from_min_max(rect.min, pos2(rect.max.x, rect.min.y + sheen_h)),
        r,
        boost(white(11), shine),
        white(0),
    );
    lens_band(painter, rect, r, m.band, m.band_strength, m.edge_tint);
    rim_tinted(painter, rect, r, m.rim, m.edge_tint);
}

/// A floating glass panel.
pub fn card(painter: &Painter, rect: Rect, radius: f32) {
    material(painter, rect, radius, &Mat::default());
}

/// A panel lit from within by a graph: its glass takes on the graph's hue.
pub fn card_lit(painter: &Painter, rect: Rect, radius: f32, accent: Rgb, load: f32, source: Pos2) {
    let load = load.clamp(0.0, 1.0);
    material(
        painter,
        rect,
        radius,
        &Mat {
            edge_tint: Some((accent, 0.22 + 0.38 * load)),
            band_strength: 1.0 + 0.5 * load,
            spill: Some((source, rgba(accent, (22.0 + 70.0 * load) as u8), rect.width() * 0.95)),
            ..Mat::default()
        },
    );
}

/// Glass capsule for controls; `hot` 0..1 brightens it (hover/press).
pub fn capsule(painter: &Painter, rect: Rect, hot: f32, tint: Option<(Rgb, f32)>) {
    let r = rect.height() / 2.0;
    material(
        painter,
        rect,
        r,
        &Mat {
            fill: ((24.0 + 18.0 * hot) as u8, (9.0 + 8.0 * hot) as u8),
            tint,
            edge_tint: tint.map(|(c, k)| (c, (k * 0.6).min(0.5))),
            band: 7.0,
            band_strength: 1.15 + 0.4 * hot,
            rim: 1.0 + 0.35 * hot,
            shadow: Some((16, 4, 42)),
            spot: (14.0 + 26.0 * hot) as u8,
            spill: None,
        },
    );
}

/// Ambient light blob (background color the glass picks up).
pub fn blob(painter: &Painter, center: Pos2, radius: f32, color: Color32) {
    let n = 56u32;
    let mut mesh = Mesh::default();
    mesh.colored_vertex(center, color);
    for (rf, af) in [(0.45f32, 0.55f32), (1.0, 0.0)] {
        for i in 0..n {
            let a = i as f32 / n as f32 * std::f32::consts::TAU;
            mesh.colored_vertex(center + vec2(a.cos(), a.sin()) * radius * rf, color.gamma_multiply(af));
        }
    }
    for i in 0..n {
        let j = (i + 1) % n;
        mesh.add_triangle(0, 1 + i, 1 + j);
        let (a, b, c, d) = (1 + i, 1 + j, 1 + n + i, 1 + n + j);
        mesh.add_triangle(a, c, b);
        mesh.add_triangle(b, c, d);
    }
    painter.add(Shape::mesh(mesh));
}

// ------------------------------------------------------------------ motion

/// Slightly under-damped spring (damping 0.72): a little liquid overshoot.
/// Returns (position, velocity).
pub fn spring(ctx: &Context, id: Id, target: f32) -> (f32, f32) {
    let dt = ctx.input(|i| i.stable_dt).clamp(0.001, 1.0 / 30.0);
    let (mut x, mut v) = ctx.data_mut(|d| *d.get_temp_mut_or_insert_with(id, || (target, 0.0f32)));
    let k = 280.0f32;
    let c = 2.0 * k.sqrt() * 0.72;
    let steps = 4;
    let h = dt / steps as f32;
    for _ in 0..steps {
        let a = k * (target - x) - c * v;
        v += a * h;
        x += v * h;
    }
    if (target - x).abs() < 0.0008 && v.abs() < 0.002 {
        x = target;
        v = 0.0;
    } else {
        ctx.request_repaint();
    }
    ctx.data_mut(|d| d.insert_temp(id, (x, v)));
    (x, v)
}

pub fn forget_spring(ctx: &Context, id: Id) {
    ctx.data_mut(|d| d.remove::<(f32, f32)>(id));
}

// ------------------------------------------------------------------ controls

/// Segmented control: a clear glass track with a liquid "lens" thumb that
/// slides on a spring, stretches with speed and swells when pressed.
pub fn segmented(ui: &mut Ui, id: Id, rect: Rect, labels: &[&str], selected: &mut usize) -> bool {
    segmented_by(ui, id, rect, labels, &vec![1.0; labels.len()], selected)
}

/// The segments of a control whose widths are in proportion to `shares`.
pub fn segments(rect: Rect, shares: &[f32]) -> Vec<Rect> {
    let unit = rect.width() / shares.iter().sum::<f32>().max(1e-6);
    let mut x = rect.left();
    shares
        .iter()
        .map(|s| {
            let r = Rect::from_min_size(pos2(x, rect.top()), vec2(s * unit, rect.height()));
            x += r.width();
            r
        })
        .collect()
}

/// [`segmented`] with segments in proportion to `shares`, for labels of very different length.
pub fn segmented_by(ui: &mut Ui, id: Id, rect: Rect, labels: &[&str], shares: &[f32], selected: &mut usize) -> bool {
    let painter = ui.painter().clone();
    let r = rect.height() / 2.0;
    material(
        &painter,
        rect,
        r,
        &Mat {
            fill: (12, 4),
            band: 6.0,
            band_strength: 0.85,
            rim: 0.8,
            shadow: Some((14, 3, 34)),
            spot: 10,
            ..Mat::default()
        },
    );

    let segs = segments(rect, shares);
    if segs.is_empty() {
        return false;
    }
    let pressed = ui.ctx().input(|i| i.pointer.primary_down()) && ui.rect_contains_pointer(rect);
    let (x, v) = spring(ui.ctx(), id.with("thumb"), *selected as f32);
    let (swell, _) = spring(ui.ctx(), id.with("swell"), if pressed { 1.0 } else { 0.0 });
    // Between two segments the thumb has a place and a width between theirs (and overshoots the ends a little).
    let i = (x.floor().max(0.0) as usize).min(segs.len().saturating_sub(2));
    let (a, b) = (segs[i], segs[(i + 1).min(segs.len() - 1)]);
    let t = x - i as f32;
    let seg_w = (a.width() + (b.width() - a.width()) * t).max(8.0);
    let cx = a.center().x + (b.center().x - a.center().x) * t;
    let stretch = (v.abs() * seg_w * 0.014).min(seg_w * 0.35);
    let thumb = Rect::from_center_size(
        pos2(cx, rect.center().y),
        vec2(seg_w - 4.0 + stretch + swell * 4.0, rect.height() - 4.0 + swell * 3.0 - stretch * 0.08),
    );
    let thumb = if swell > 0.01 { thumb } else { thumb.intersect(rect.shrink(2.0)) };
    let tr = thumb.height() / 2.0;
    let moving = (v.abs() / 8.0).min(1.0);
    if moving > 0.02 {
        glow(&painter, thumb.expand(2.0), tr + 2.0, white((40.0 * moving) as u8), 14.0);
    }
    material(
        &painter,
        thumb,
        tr,
        &Mat {
            fill: ((62.0 + 30.0 * swell) as u8, (26.0 + 14.0 * swell) as u8),
            band: 6.0,
            band_strength: 1.45 + 0.5 * moving,
            rim: 1.3 + 0.3 * swell,
            shadow: Some((12, 3, 60)),
            spot: 34,
            ..Mat::default()
        },
    );

    let mut changed = false;
    for (i, label) in labels.iter().enumerate() {
        let Some(&sr) = segs.get(i) else {
            break;
        };
        let resp = ui.interact(sr, id.with(i), Sense::click());
        if resp.clicked() && *selected != i {
            *selected = i;
            changed = true;
        }
        if resp.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        let col = if *selected == i {
            TEXT
        } else if resp.hovered() {
            white(225)
        } else {
            text2()
        };
        if *label == "||" {
            let c = sr.center();
            for dx in [-3.0, 3.0] {
                painter.rect_filled(Rect::from_center_size(c + vec2(dx, 0.0), vec2(3.0, 11.0)), 1.0, col);
            }
        } else {
            painter.text(sr.center(), Align2::CENTER_CENTER, *label, font_sb(12.5), col);
        }
    }
    changed
}

/// iOS 26-style slider: a glowing fill, and a thumb that is a solid white pill
/// at rest but turns into a swollen, clear glass lens while you drag it.
pub fn slider(ui: &mut Ui, id: Id, rect: Rect, value: &mut f32, min: f32, max: f32, accent: Rgb) -> bool {
    let resp = ui.interact(rect.expand2(vec2(8.0, 6.0)), id, Sense::click_and_drag());
    let track = Rect::from_center_size(rect.center(), vec2(rect.width(), 6.0));
    let mut changed = false;
    let active = resp.is_pointer_button_down_on() || resp.dragged();
    if active {
        if let Some(p) = resp.interact_pointer_pos() {
            let t = ((p.x - track.left()) / track.width()).clamp(0.0, 1.0);
            let nv = min + t * (max - min);
            if (nv - *value).abs() > 1e-4 {
                *value = nv;
                changed = true;
            }
        }
    }
    if resp.hovered() || active {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let painter = ui.painter().clone();
    let t = ((*value - min) / (max - min)).clamp(0.0, 1.0);
    gradient_rrect(&painter, track, 3.0, Color32::from_black_alpha(70), Color32::from_black_alpha(36));
    rim(&painter, track, 3.0, 0.45);
    let fill = Rect::from_min_max(track.min, pos2(track.left() + track.width() * t, track.max.y));
    if fill.width() > 1.0 {
        glow(&painter, fill, 3.0, rgba(accent, 130), 12.0);
        gradient_rrect(&painter, fill, 3.0, rgba(lerp_rgb(accent, (255, 255, 255), 0.35), 255), rgba(accent, 235));
    }
    let (lens, _) = spring(ui.ctx(), id.with("lens"), if active { 1.0 } else { 0.0 });
    let c = pos2(track.left() + track.width() * t, track.center().y);
    let thumb = Rect::from_center_size(c, vec2(26.0 + 16.0 * lens, 18.0 + 8.0 * lens));
    let tr = thumb.height() / 2.0;
    material(
        &painter,
        thumb,
        tr,
        &Mat {
            fill: ((235.0 - 190.0 * lens) as u8, (215.0 - 185.0 * lens) as u8),
            band: 5.0,
            band_strength: 0.6 + 1.0 * lens,
            rim: 0.9 + 0.6 * lens,
            shadow: Some((12, 3, (70.0 - 30.0 * lens) as u8)),
            spot: (20.0 * lens) as u8,
            ..Mat::default()
        },
    );
    changed
}

/// A four-pointed star with a small one beside it: the AI glyph. `s` is the big star's radius.
pub fn sparkle(painter: &Painter, c: Pos2, s: f32, color: Color32) {
    let star = |c: Pos2, r: f32| {
        // Each point is a curve from tip to tip that bends in towards the center.
        let tip = |i: usize| c + [vec2(0.0, -r), vec2(r, 0.0), vec2(0.0, r), vec2(-r, 0.0)][i % 4];
        let mut mesh = Mesh::default();
        mesh.colored_vertex(c, color);
        let steps = 10u32;
        for i in 0..4 {
            let (a, b, mid) = (tip(i), tip(i + 1), c + (tip(i) - c + (tip(i + 1) - c)) * 0.13);
            for k in 0..steps {
                let t = k as f32 / steps as f32;
                let (u, v) = (1.0 - t, t);
                let p = a.to_vec2() * u * u + mid.to_vec2() * 2.0 * u * v + b.to_vec2() * v * v;
                mesh.colored_vertex(p.to_pos2(), color);
            }
        }
        let n = 4 * steps;
        for k in 0..n {
            mesh.add_triangle(0, 1 + k, 1 + (k + 1) % n);
        }
        painter.add(Shape::mesh(mesh));
    };
    star(c + vec2(-s * 0.14, s * 0.1), s);
    star(c + vec2(s * 0.78, -s * 0.72), s * 0.42);
}

/// "Adjustments" glyph: three tracks with knobs.
pub fn sliders_glyph(painter: &Painter, c: Pos2, color: Color32) {
    let st = Stroke::new(1.4, color);
    for (dy, kx) in [(-4.5f32, 2.5f32), (0.0, -2.5), (4.5, 1.0)] {
        painter.line_segment([c + vec2(-6.5, dy), c + vec2(6.5, dy)], st);
        painter.circle_filled(c + vec2(kx, dy), 2.3, color);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Glass,
    Danger,
    Accent,
}

/// Glass pill button. Swells slightly while pressed, like touching liquid glass.
pub fn pill_button(ui: &mut Ui, id: Id, rect: Rect, label: &str, tone: Tone, emphasized: bool) -> Response {
    let resp = ui.interact(rect, id, Sense::click());
    let hov = resp.hovered();
    let down = resp.is_pointer_button_down_on();
    let painter = ui.painter().clone();
    let (swell, _) = spring(ui.ctx(), id.with("swell"), if down { 1.0 } else { 0.0 });
    let shape = rect.expand(swell * 2.0);
    let hot = if down { 1.0 } else if hov { 0.6 } else { 0.0 };
    let tint = match tone {
        Tone::Glass => None,
        Tone::Danger => Some((RED, if emphasized { 0.62 } else { 0.24 })),
        Tone::Accent => Some((BLUE, if emphasized { 0.62 } else { 0.26 })),
    };
    if let (Some((c, k)), true) = (tint, emphasized || hov) {
        glow(&painter, shape.expand(1.0), shape.height() / 2.0, rgba(c, (90.0 * k + 30.0 * hot) as u8), 18.0);
    }
    capsule(&painter, shape, hot, tint);
    let txt = match (tone, emphasized) {
        (_, true) | (Tone::Glass, _) => TEXT,
        (Tone::Danger, false) => Color32::from_rgb(255, 176, 168),
        (Tone::Accent, false) => Color32::from_rgb(176, 214, 255),
    };
    painter.text(shape.center(), Align2::CENTER_CENTER, label, font_sb(13.0), txt);
    if hov {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp
}

pub enum WinAction {
    Close,
    Minimize,
    Zoom,
}

/// Close / minimize / zoom buttons as little glass beads.
pub fn traffic_lights(ui: &mut Ui, left_center: Pos2) -> Option<WinAction> {
    let focused = ui.ctx().input(|i| i.viewport().focused.unwrap_or(true));
    let r = 6.5;
    let spacing = 21.0;
    let group = Rect::from_min_max(
        pos2(left_center.x - 8.0, left_center.y - 13.0),
        pos2(left_center.x + 2.0 * spacing + 2.0 * r + 8.0, left_center.y + 13.0),
    );
    let group_hot = ui.rect_contains_pointer(group);
    let colors: [Rgb; 3] = [(255, 95, 87), (254, 188, 46), (40, 200, 64)];
    let mut action = None;
    for (i, col) in colors.iter().enumerate() {
        let c = pos2(left_center.x + r + i as f32 * spacing, left_center.y);
        let hit = Rect::from_center_size(c, vec2(spacing, 26.0));
        let resp = ui.interact(hit, Id::new(("traffic", i)), Sense::click());
        let p = ui.painter();
        let lit = focused || group_hot;
        let base = if lit { *col } else { (92, 92, 100) };
        let base = if resp.is_pointer_button_down_on() { lerp_rgb(base, (0, 0, 0), 0.25) } else { base };
        if lit {
            glow(p, Rect::from_center_size(c, vec2(r * 2.0, r * 2.0)), r, rgba(base, 70), 8.0);
        }
        p.circle_filled(c, r, rgba(base, 255));
        p.circle_stroke(c, r - 0.3, Stroke::new(0.6, Color32::from_black_alpha(60)));
        p.circle_filled(c - vec2(0.0, r * 0.4), r * 0.45, white(60));
        p.circle_filled(c + vec2(0.0, r * 0.45), r * 0.35, white(14));
        if group_hot {
            let g = Stroke::new(1.35, Color32::from_black_alpha(165));
            let s = 3.0;
            match i {
                0 => {
                    p.line_segment([c + vec2(-s, -s), c + vec2(s, s)], g);
                    p.line_segment([c + vec2(-s, s), c + vec2(s, -s)], g);
                }
                1 => {
                    p.line_segment([c + vec2(-s - 0.5, 0.0), c + vec2(s + 0.5, 0.0)], g);
                }
                _ => {
                    p.line_segment([c + vec2(-s - 0.5, 0.0), c + vec2(s + 0.5, 0.0)], g);
                    p.line_segment([c + vec2(0.0, -s - 0.5), c + vec2(0.0, s + 0.5)], g);
                }
            }
        }
        if resp.clicked() {
            action = Some(match i {
                0 => WinAction::Close,
                1 => WinAction::Minimize,
                _ => WinAction::Zoom,
            });
        }
    }
    action
}

// ------------------------------------------------------------------ graphs

/// Sparkline that emits light: bloom around the line, a luminous fill and a glowing head.
pub fn sparkline(painter: &Painter, rect: Rect, values: &[f32], max: f32, cap: usize, color: Rgb) {
    if values.len() < 2 || !rect.is_positive() {
        return;
    }
    let max = max.max(1e-6);
    let dx = rect.width() / (cap.max(2) - 1) as f32;
    let n = values.len();
    let pts: Vec<Pos2> = values
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let x = rect.right() - (n - 1 - i) as f32 * dx;
            let y = rect.bottom() - (v / max).clamp(0.0, 1.0) * rect.height();
            pos2(x, y)
        })
        .collect();
    let bright = lerp_rgb(color, (255, 255, 255), 0.35);
    let k = glow_k();
    let fill_k = 0.55 + 0.45 * k;
    let mut mesh = Mesh::default();
    for p in &pts {
        let lift = (rect.bottom() - p.y) / rect.height();
        mesh.colored_vertex(*p, boost(rgba(color, (60.0 + 90.0 * lift) as u8), fill_k));
        mesh.colored_vertex(pos2(p.x, rect.bottom()), rgba(color, 0));
    }
    for i in 0..(pts.len() as u32 - 1) {
        let (a, b, c, d) = (2 * i, 2 * i + 1, 2 * i + 2, 2 * i + 3);
        mesh.add_triangle(a, b, c);
        mesh.add_triangle(b, d, c);
    }
    painter.add(Shape::mesh(mesh));
    // Bloom: wide soft strokes under the crisp line.
    if k > 0.01 {
        painter.add(Shape::line(pts.clone(), Stroke::new(10.0, boost(rgba(color, 22), k))));
        painter.add(Shape::line(pts.clone(), Stroke::new(5.0, boost(rgba(color, 52), k))));
    }
    painter.add(Shape::line(pts.clone(), Stroke::new(1.8, rgba(bright, 255))));
    if let Some(last) = pts.last() {
        glow(painter, Rect::from_center_size(*last, vec2(12.0, 12.0)), 6.0, rgba(color, 150), 14.0);
        painter.circle_filled(*last, 2.8, lerp_color(rgba(color, 255), Color32::WHITE, 0.55));
    }
}

/// Per-core bars that glow in their heat color; neighbouring glows merge into a light field.
pub fn core_bars(painter: &Painter, rect: Rect, cores: &[f32]) {
    let n = cores.len().max(1) as f32;
    let gap = if n > 32.0 { 1.0 } else { 2.0 };
    let w = ((rect.width() - gap * (n - 1.0)) / n).max(1.0);
    let cr = (w / 2.0).min(2.0);
    let bar = |i: usize, u: f32| {
        let x = rect.left() + i as f32 * (w + gap);
        let h = (u / 100.0).clamp(0.0, 1.0) * rect.height();
        Rect::from_min_max(pos2(x, rect.bottom() - h), pos2(x + w, rect.bottom()))
    };
    for i in 0..cores.len() {
        let x = rect.left() + i as f32 * (w + gap);
        painter.rect_filled(Rect::from_min_size(pos2(x, rect.top()), vec2(w, rect.height())), cr, white(14));
    }
    for (i, &u) in cores.iter().enumerate() {
        let b = bar(i, u);
        if b.height() > 0.6 {
            let a = (70.0 + 110.0 * (u / 100.0)) as u8;
            glow(painter, b.expand2(vec2(2.0, 1.5)), cr + 2.0, rgba(heat(u), a), 10.0);
        }
    }
    for (i, &u) in cores.iter().enumerate() {
        let b = bar(i, u);
        if b.height() > 0.6 {
            let c = heat(u);
            gradient_rrect(painter, b, cr, rgba(lerp_rgb(c, (255, 255, 255), 0.4), 255), rgba(c, 225));
        }
    }
}

// ------------------------------------------------------------------ text & glyphs

pub fn elided(painter: &Painter, text: &str, max_w: f32, font_id: FontId, color: Color32) -> Arc<Galley> {
    let mut job = LayoutJob::single_section(
        text.to_owned(),
        TextFormat {
            font_id,
            color,
            ..Default::default()
        },
    );
    job.wrap = TextWrapping::truncate_at_width(max_w.max(8.0));
    painter.layout_job(job)
}

pub fn wrapped(painter: &Painter, text: &str, max_w: f32, font_id: FontId, color: Color32, max_rows: usize) -> Arc<Galley> {
    let mut job = LayoutJob::single_section(
        text.to_owned(),
        TextFormat {
            font_id,
            color,
            ..Default::default()
        },
    );
    job.wrap = TextWrapping {
        max_width: max_w.max(8.0),
        max_rows,
        // Word wrap; egui still splits a single word that is wider than the line (paths, command lines).
        break_anywhere: false,
        overflow_character: Some('…'),
        ..Default::default()
    };
    painter.layout_job(job)
}

/// Small-caps style section label with tracking.
pub fn caps(painter: &Painter, pos: Pos2, text: &str, color: Color32) -> Rect {
    let job = LayoutJob::single_section(
        text.to_uppercase(),
        TextFormat {
            font_id: font_sb(10.5),
            color,
            extra_letter_spacing: 1.1,
            ..Default::default()
        },
    );
    let g = painter.layout_job(job);
    let r = Rect::from_min_size(pos, g.size());
    painter.galley(pos, g, color);
    r
}

/// Big number with a smaller unit, baseline-aligned.
pub fn big_value(painter: &Painter, pos: Pos2, value: &str, unit: &str, size: f32) -> Rect {
    let g = painter.layout_no_wrap(value.to_owned(), font_sb(size), TEXT);
    let vr = Rect::from_min_size(pos, g.size());
    painter.galley(pos, g, TEXT);
    let ug = painter.layout_no_wrap(unit.to_owned(), font_sb(size * 0.5), text2());
    let upos = pos2(vr.right() + 3.0, vr.bottom() - ug.size().y - size * 0.12);
    let ur = Rect::from_min_size(upos, ug.size());
    painter.galley(upos, ug, text2());
    vr.union(ur)
}

pub fn chevron(painter: &Painter, c: Pos2, s: f32, down: bool, color: Color32) {
    let st = Stroke::new(1.5, color);
    let pts = if down {
        vec![c + vec2(-s, -s * 0.5), c + vec2(0.0, s * 0.5), c + vec2(s, -s * 0.5)]
    } else {
        vec![c + vec2(-s * 0.5, -s), c + vec2(s * 0.5, 0.0), c + vec2(-s * 0.5, s)]
    };
    painter.add(Shape::line(pts, st));
}

pub fn sort_arrow(painter: &Painter, c: Pos2, desc: bool, color: Color32) {
    let s = 3.2;
    let pts = if desc {
        vec![c + vec2(-s, -s * 0.55), c + vec2(s, -s * 0.55), c + vec2(0.0, s * 0.65)]
    } else {
        vec![c + vec2(-s, s * 0.55), c + vec2(s, s * 0.55), c + vec2(0.0, -s * 0.65)]
    };
    painter.add(Shape::convex_polygon(pts, color, Stroke::NONE));
}

pub fn magnifier(painter: &Painter, c: Pos2, color: Color32) {
    let st = Stroke::new(1.6, color);
    painter.circle_stroke(c + vec2(-1.5, -1.5), 5.0, st);
    painter.line_segment([c + vec2(2.2, 2.2), c + vec2(6.0, 6.0)], st);
}

pub fn close_glyph(painter: &Painter, c: Pos2, hot: bool) {
    let r = Rect::from_center_size(c, vec2(20.0, 20.0));
    capsule(painter, r, if hot { 0.8 } else { 0.0 }, None);
    let st = Stroke::new(1.4, if hot { TEXT } else { text2() });
    let s = 3.2;
    painter.line_segment([c + vec2(-s, -s), c + vec2(s, s)], st);
    painter.line_segment([c + vec2(-s, s), c + vec2(s, -s)], st);
}

/// Fallback app icon: a colored glass tile with the process's initial.
pub fn monogram(painter: &Painter, rect: Rect, name: &str) {
    let palette = [BLUE, PURPLE, ORANGE, GREEN, TEAL, PINK, (94, 92, 230)];
    let h = name.bytes().fold(5381u32, |h, b| h.wrapping_mul(33) ^ b as u32);
    let c = palette[(h as usize) % palette.len()];
    let r = rect.width() * 0.28;
    gradient_rrect(painter, rect, r, rgba(lerp_rgb(c, (255, 255, 255), 0.15), 220), rgba(lerp_rgb(c, (0, 0, 0), 0.3), 220));
    rim(painter, rect, r, 0.9);
    let ch = name.chars().find(|c| c.is_alphanumeric()).unwrap_or('?').to_ascii_uppercase();
    painter.text(rect.center(), Align2::CENTER_CENTER, ch, font_sb(rect.height() * 0.55), Color32::WHITE);
}
