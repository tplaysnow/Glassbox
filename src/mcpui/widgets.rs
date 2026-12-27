//! What the AI page and the request card share: the orb, the switch, small buttons and glyphs, and the wording of
//! times, counts, paths and quotations.

use std::f32::consts::{PI, TAU};
use std::sync::Arc;
use std::time::Duration;

use egui::{pos2, vec2, Align2, Color32, CursorIcon, FontId, Galley, Id, Mesh, Painter, Pos2, Rect, Response, Sense, Shape, Stroke, Ui, Vec2};

use super::ACCENT;
use crate::glass::{self, rgba, text2, white, Mat, Rgb, Tone, TEXT};

pub const PAD: f32 = 18.0;
pub const GAP: f32 = 12.0;
/// Things that are off, or say nothing good or bad.
pub const NEUTRAL: Rgb = (150, 150, 172);
/// Text in the hue of a warning or an error, light enough to read on glass.
pub const CARE_TEXT: Color32 = Color32::from_rgb(255, 205, 135);
pub const BAD_TEXT: Color32 = Color32::from_rgb(255, 176, 168);
pub const GOOD_TEXT: Color32 = Color32::from_rgb(150, 235, 170);

const FRAME: Duration = Duration::from_millis(33);

/// Small print that still has to be read: between the kit's `text2` and `text3`.
pub fn small_print() -> Color32 {
    Color32::from_rgba_unmultiplied(235, 235, 245, 126)
}

// ------------------------------------------------------------------ wording

/// How long ago, in the page's words: "now", "9 s ago", "5 min ago", "2 h ago", "3 days ago".
pub fn ago(secs: u64) -> String {
    match secs {
        0..=1 => "now".into(),
        2..=59 => format!("{secs} s ago"),
        60..=3_599 => format!("{} min ago", secs / 60),
        3_600..=172_799 => format!("{} h ago", secs / 3_600),
        _ => format!("{} days ago", secs / 86_400),
    }
}

/// "Active now · 1 call", "Active 2 s ago · 23 calls".
pub fn activity(secs: u64, calls: u32) -> String {
    format!("Active {} \u{b7} {calls} call{}", ago(secs), if calls == 1 { "" } else { "s" })
}

/// An AI app's own words, as a quotation. Double quotes inside it turn into single ones, so the text can't end
/// the quotation early and go on as if Glassbox were speaking.
pub fn quote(words: &str) -> String {
    let mut out = String::with_capacity(words.len() + 6);
    out.push('\u{201c}');
    let mut open = false;
    for c in words.trim().chars() {
        out.push(match c {
            '\u{201c}' | '\u{201e}' | '\u{201f}' | '\u{ab}' | '\u{301d}' => '\u{2018}',
            '\u{201d}' | '\u{bb}' | '\u{301e}' | '\u{301f}' => '\u{2019}',
            '"' | '\u{ff02}' => {
                open = !open;
                if open { '\u{2018}' } else { '\u{2019}' }
            }
            c => c,
        });
    }
    out.push('\u{201d}');
    out
}

/// Shortens a path in the middle until it `fits`: whole folders first, so the drive and the file's own name stay
/// readable, then letters out of the name (its beginning and its end stay). Works for any other text, too.
pub fn shorten(text: &str, fits: impl Fn(&str) -> bool) -> String {
    if fits(text) {
        return text.to_owned();
    }
    let parts: Vec<&str> = text.split('\\').collect();
    let n = parts.len();
    if n >= 3 {
        for drop in 1..=n - 2 {
            // What stays is split evenly around the gap; the odd one goes to the end, near the file's name.
            let head = ((n - drop) / 2).max(1);
            let s = format!("{}\\\u{2026}\\{}", parts[..head].join("\\"), parts[head + drop..].join("\\"));
            if fits(&s) {
                return s;
            }
        }
    }
    let (head, name) = if n >= 3 { (format!("{}\\\u{2026}\\", parts[0]), parts[n - 1]) } else { (String::new(), text) };
    let chars: Vec<char> = name.chars().collect();
    let cut = |keep: usize| {
        let front = keep.div_ceil(2);
        let back = keep - front;
        format!("{head}{}\u{2026}{}", chars[..front].iter().collect::<String>(), chars[chars.len() - back..].iter().collect::<String>())
    };
    let (mut lo, mut hi) = (0, chars.len().saturating_sub(1));
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if fits(&cut(mid)) { lo = mid } else { hi = mid - 1 }
    }
    cut(lo)
}

// ------------------------------------------------------------------ text

pub fn width(p: &Painter, s: &str, font: FontId) -> f32 {
    p.layout_no_wrap(s.to_owned(), font, TEXT).size().x
}

/// Paints a galley left-aligned with its middle at `y`; returns where it is.
pub fn put(p: &Painter, x: f32, y: f32, g: Arc<Galley>, color: Color32) -> Rect {
    let r = Rect::from_min_size(pos2(x, y - g.size().y / 2.0), g.size());
    p.galley(r.min, g, color);
    r
}

/// The whole text on hover, for one that had to be shortened.
pub fn full_on_hover(ui: &Ui, r: Rect, id: Id, shown: &Galley, full: &str) {
    if shown.elided || shown.text() != full {
        ui.interact(r, id, Sense::hover()).on_hover_text(full);
    }
}

// ------------------------------------------------------------------ surfaces

/// A rounded shape whose color runs from `a` (top left) to `b` (bottom right).
fn diagonal(p: &Painter, r: Rect, radius: f32, a: Color32, b: Color32) {
    let pts = if radius >= r.width() / 2.0 {
        (0..56).map(|i| r.center() + Vec2::angled(i as f32 / 56.0 * TAU) * r.width() / 2.0).collect()
    } else {
        glass::rounded_points(r, radius)
    };
    let mut mesh = Mesh::default();
    mesh.colored_vertex(r.center(), glass::lerp_color(a, b, 0.5));
    for q in &pts {
        let t = ((q.x - r.left()) / r.width() + (q.y - r.top()) / r.height()) / 2.0;
        // The corners of the box are outside a round shape: stretch what is left to the full range.
        mesh.colored_vertex(*q, glass::lerp_color(a, b, 0.5 + (t - 0.5) * 1.35));
    }
    let n = pts.len() as u32;
    for i in 0..n {
        mesh.add_triangle(0, 1 + i, 1 + (i + 1) % n);
    }
    p.add(Shape::mesh(mesh));
}

/// Light around something round: even out to `r`, gone at `r + reach`. (The kit's `glow` blurs a rectangle, which
/// shows its corners at the size of a dot.)
pub fn halo(p: &Painter, c: Pos2, r: f32, reach: f32, color: Color32) {
    let k = glass::glow_k();
    if k <= 0.01 || color.a() == 0 {
        return;
    }
    let color = glass::boost(color, k);
    let n = if r + reach < 14.0 { 24u32 } else { 48 };
    let mut mesh = Mesh::default();
    mesh.colored_vertex(c, color);
    let rings = [(0.0, 1.0), (0.14, 0.70), (0.30, 0.44), (0.50, 0.22), (0.74, 0.07), (1.0, 0.0f32)];
    for (at, a) in rings {
        for i in 0..n {
            mesh.colored_vertex(c + Vec2::angled(i as f32 / n as f32 * TAU) * (r + reach * at), color.gamma_multiply(a));
        }
    }
    for i in 0..n {
        let j = (i + 1) % n;
        mesh.add_triangle(0, 1 + i, 1 + j);
        for ring in 0..rings.len() as u32 - 1 {
            let (a, b) = (1 + ring * n, 1 + (ring + 1) * n);
            mesh.add_triangle(a + i, b + i, a + j);
            mesh.add_triangle(a + j, b + i, b + j);
        }
    }
    p.add(Shape::mesh(mesh));
}

/// The kit's sparkle with soft edges (a bare mesh has jagged ones, which show at this size on a dark ground).
pub fn sparkle(p: &Painter, c: Pos2, s: f32, color: Color32) {
    glass::sparkle(p, c, s, color);
    let soft = 0.9 / p.pixels_per_point();
    for (c, r) in [(c + vec2(-s * 0.14, s * 0.1), s), (c + vec2(s * 0.78, -s * 0.72), s * 0.42)] {
        let tip = |i: u32| [vec2(0.0, -r), vec2(r, 0.0), vec2(0.0, r), vec2(-r, 0.0)][i as usize % 4];
        let mut pts = Vec::with_capacity(40);
        for i in 0..4 {
            let (a, b) = (tip(i), tip(i + 1));
            let mid = (a + b) * 0.13;
            for k in 0..10 {
                let (u, v) = (1.0 - k as f32 / 10.0, k as f32 / 10.0);
                pts.push(c + a * u * u + mid * 2.0 * u * v + b * v * v);
            }
        }
        let n = pts.len();
        let mut mesh = Mesh::default();
        for i in 0..n {
            let along = (pts[(i + 1) % n] - pts[(i + n - 1) % n]).normalized();
            mesh.colored_vertex(pts[i], color);
            mesh.colored_vertex(pts[i] + vec2(along.y, -along.x) * soft, Color32::TRANSPARENT);
        }
        for i in 0..n as u32 {
            let (a, b) = (2 * i, 2 * ((i + 1) % n as u32));
            mesh.add_triangle(a, a + 1, b);
            mesh.add_triangle(b, a + 1, b + 1);
        }
        p.add(Shape::mesh(mesh));
    }
}

/// The glass orb with the sparkle, purple running into blue. `lit` 0..1: grey or in color; `busy` 0..1: an AI app
/// is at work, so it shines.
pub fn orb(p: &Painter, c: Pos2, d: f32, lit: f32, busy: f32) {
    let r = Rect::from_center_size(c, vec2(d, d));
    let (lit, busy) = (lit.clamp(0.0, 1.0), busy.clamp(0.0, 1.0) * lit.clamp(0.0, 1.0));
    let purple = glass::lerp_rgb(NEUTRAL, ACCENT, lit);
    let blue = glass::lerp_rgb(NEUTRAL, glass::BLUE, lit);
    if lit > 0.01 {
        let k = |a: f32, b: f32| ((a + b * busy) * lit) as u8;
        halo(p, c + vec2(-d * 0.05, -d * 0.04), d * 0.42, d * (0.40 + 0.22 * busy), rgba(ACCENT, k(84.0, 92.0)));
        halo(p, c + vec2(d * 0.10, d * 0.12), d * 0.38, d * (0.38 + 0.18 * busy), rgba(glass::BLUE, k(66.0, 60.0)));
    }
    let body = |c: Rgb, a: f32, b: f32| rgba(c, (a + (b - a) * lit) as u8);
    diagonal(p, r.shrink(0.5), d / 2.0, body(glass::lerp_rgb(purple, (255, 255, 255), 0.10), 34.0, 168.0), body(glass::lerp_rgb(blue, (0, 0, 0), 0.12), 24.0, 176.0));
    glass::material(
        p,
        r,
        d / 2.0,
        &Mat {
            fill: (26, 4),
            tint: None,
            edge_tint: Some((purple, 0.30 * lit)),
            band: d * 0.16,
            band_strength: 1.45,
            rim: 1.3,
            shadow: None,
            spot: 24,
            spill: Some((c + vec2(d * 0.10, d * 0.26), rgba(glass::lerp_rgb(purple, (255, 255, 255), 0.25), (18.0 + (52.0 + 70.0 * busy) * lit) as u8), d * 0.62)),
        },
    );
    glass::blob(p, c + vec2(-d * 0.14, -d * 0.24), d * 0.22, white((14.0 + 26.0 * lit) as u8));
    if lit > 0.01 {
        halo(p, c, d * 0.06, d * 0.30, white(((40.0 + 66.0 * busy) * lit) as u8));
    }
    sparkle(p, c, d * 0.25, glass::lerp_color(text2(), white(250), lit));
}

/// A tile like an app's icon, purple running into blue, with the sparkle.
pub fn sparkle_tile(p: &Painter, r: Rect) {
    let radius = r.width() * 0.29;
    glass::glow(p, r.shrink(2.0).translate(vec2(0.0, 2.0)), radius, rgba(ACCENT, 88), 20.0);
    diagonal(p, r, radius, rgba(glass::lerp_rgb(ACCENT, (255, 255, 255), 0.08), 235), rgba(glass::lerp_rgb(glass::BLUE, (0, 0, 0), 0.08), 235));
    glass::gradient_rrect(p, Rect::from_min_max(r.min, pos2(r.right(), r.center().y)), radius, white(46), white(4));
    glass::lens_band(p, r, radius, 6.0, 1.0, None);
    glass::rim(p, r, radius, 1.0);
    sparkle(p, r.center(), r.width() * 0.25, white(252));
}

/// A tinted glass tile with a glyph, as on the Cleanup page.
pub fn tile(p: &Painter, r: Rect, color: Rgb, glyph: impl FnOnce(&Painter, Pos2, Color32)) {
    let radius = r.width() * 0.29;
    glass::glow(p, r.shrink(3.0), radius, rgba(color, 40), 12.0);
    glass::gradient_rrect(p, r, radius, rgba(glass::lerp_rgb(color, (255, 255, 255), 0.12), 84), rgba(color, 38));
    glass::rim_tinted(p, r, radius, 0.8, Some((color, 0.45)));
    glyph(p, r.center(), rgba(glass::lerp_rgb(color, (255, 255, 255), 0.6), 255));
}

/// A quiet capsule with text, for things that are just good to know. Returns its rect.
pub fn quiet_chip(p: &Painter, left_center: Pos2, text: &str) -> Rect {
    let g = p.layout_no_wrap(text.to_owned(), glass::font_sb(11.0), TEXT);
    let r = Rect::from_min_size(pos2(left_center.x, left_center.y - 10.0), vec2(quiet_chip_w(p, text), 20.0));
    glass::capsule(p, r, 0.0, Some((NEUTRAL, 0.30)));
    p.galley(r.center() - g.size() / 2.0, g, Color32::from_rgb(214, 214, 226));
    r
}

pub fn quiet_chip_w(p: &Painter, text: &str) -> f32 {
    width(p, text, glass::font_sb(11.0)) + 18.0
}

// ------------------------------------------------------------------ controls

/// A small glass button (the kit's pill at a smaller text size).
pub fn small_button(ui: &Ui, id: Id, r: Rect, label: &str, size: f32, tone: Tone, emphasized: bool) -> Response {
    let resp = ui.interact(r, id, Sense::click());
    let p = ui.painter();
    let down = resp.is_pointer_button_down_on();
    let (swell, _) = glass::spring(ui.ctx(), id.with("swell"), if down { 1.0 } else { 0.0 });
    let shape = r.expand(swell * 1.5);
    let hot = if down { 1.0 } else if resp.hovered() { 0.6 } else { 0.0 };
    let tint = match tone {
        Tone::Glass => None,
        Tone::Danger => Some((glass::RED, if emphasized { 0.62 } else { 0.24 })),
        Tone::Accent => Some((glass::BLUE, if emphasized { 0.62 } else { 0.26 })),
    };
    if let (Some((c, k)), true) = (tint, emphasized || resp.hovered()) {
        glass::glow(p, shape.expand(1.0), shape.height() / 2.0, rgba(c, (90.0 * k + 30.0 * hot) as u8), 16.0);
    }
    glass::capsule(p, shape, hot, tint);
    let color = match (tone, emphasized, resp.hovered()) {
        (_, true, _) | (Tone::Glass, _, true) => TEXT,
        (Tone::Glass, ..) => white(225),
        (Tone::Danger, ..) => BAD_TEXT,
        (Tone::Accent, ..) => Color32::from_rgb(176, 214, 255),
    };
    let g = glass::elided(p, label, shape.width() - 14.0, glass::font_sb(size), color);
    p.galley(shape.center() - g.size() / 2.0, g, color);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp
}

/// An iPhone-style switch. The track is clear glass when off and fills with glowing green when on. The white thumb
/// springs across; while it is pressed or dragged it swells into a clear lens, like the sliders' thumbs. True when
/// the user flips it.
pub fn switch(ui: &Ui, id: Id, r: Rect, on: bool) -> bool {
    let resp = ui.interact(r.expand(5.0), id, Sense::click_and_drag());
    let (inset, h) = (3.0, r.height());
    let (tw, th) = ((r.width() * 0.57).round(), h - 2.0 * inset);
    let travel = r.width() - 2.0 * inset - tw;
    let dragged = resp.dragged().then(|| resp.interact_pointer_pos()).flatten();
    let pulled = dragged.map(|q| ((q.x - r.left() - inset - tw / 2.0) / travel).clamp(0.0, 1.0));
    // Remembered for the frame that ends the drag, which no longer has a position of its own.
    let ctx = ui.ctx();
    let last: f32 = ctx.data(|d| d.get_temp(id.with("pulled"))).unwrap_or(if on { 1.0 } else { 0.0 });
    if let Some(t) = pulled {
        ctx.data_mut(|d| d.insert_temp(id.with("pulled"), t));
    }
    let flip = resp.clicked() || (resp.drag_stopped() && (last > 0.5) != on);

    let (t, v) = glass::spring(ctx, id.with("t"), pulled.unwrap_or(if on != flip { 1.0 } else { 0.0 }));
    let (lens, _) = glass::spring(ctx, id.with("lens"), if resp.is_pointer_button_down_on() || dragged.is_some() { 1.0 } else { 0.0 });
    let (k, lens) = (t.clamp(0.0, 1.0), lens.clamp(0.0, 1.15));
    let p = ui.painter();
    let radius = h / 2.0;
    if k > 0.01 {
        glass::glow(p, r.shrink(1.0), radius, rgba(glass::GREEN, (112.0 * k) as u8), 22.0);
    }
    glass::shadow(p, r, radius, 14, 3, 40);
    glass::gradient_rrect(p, r, radius, Color32::from_black_alpha(84), Color32::from_black_alpha(44));
    glass::gradient_rrect(p, r, radius, white(16), white(30));
    if k > 0.01 {
        // egui's own rounded rectangle has soft edges, the kit's gradient doesn't: one under the other.
        p.rect_filled(r, radius, rgba(glass::GREEN, (255.0 * k) as u8));
        glass::gradient_rrect(p, r.shrink(0.75), radius, rgba(glass::lerp_rgb(glass::GREEN, (0, 0, 0), 0.08), (255.0 * k) as u8), rgba(glass::lerp_rgb(glass::GREEN, (255, 255, 255), 0.20), (250.0 * k) as u8));
    }
    glass::lens_band(p, r, radius, 6.0, 0.9 + 0.3 * k, Some((glass::GREEN, 0.4 * k)));
    glass::rim_tinted(p, r, radius, 1.0, (k > 0.01).then_some((glass::GREEN, 0.4 * k)));

    // The thumb: stretched by its speed, bigger than the track while it is a lens.
    let stretch = (v.abs() * 1.1).min(7.0);
    let size = vec2(tw + stretch + 9.0 * lens, th - stretch * 0.25 + 9.0 * lens);
    let cx = (r.left() + inset + tw / 2.0 + travel * t).clamp(r.left() + tw / 2.0, r.right() - tw / 2.0);
    let thumb = Rect::from_center_size(pos2(cx, r.center().y), size);
    let tr = thumb.height() / 2.0;
    let solid = (1.0 - lens).clamp(0.0, 1.0);
    glass::shadow(p, thumb, tr, 12, 3, (90.0 - 30.0 * lens) as u8);
    if solid > 0.01 {
        p.rect_filled(thumb, tr, Color32::from_rgb(246, 246, 250).gamma_multiply(solid));
        glass::gradient_rrect(p, thumb.shrink(0.75), tr, white((255.0 * solid) as u8), Color32::from_rgb(232, 233, 240).gamma_multiply(solid));
    }
    glass::material(
        p,
        thumb,
        tr,
        &Mat { fill: ((56.0 * lens.min(1.0)) as u8, (26.0 * lens.min(1.0)) as u8), band: 6.0, band_strength: 0.35 + 1.3 * lens, rim: 0.7 + 0.8 * lens, shadow: None, spot: (26.0 * lens) as u8, ..Mat::default() },
    );
    if resp.hovered() || dragged.is_some() {
        ctx.set_cursor_icon(CursorIcon::PointingHand);
    }
    flip
}

/// Three dots that take turns: something has been worked on for `age` seconds. After a while they come to rest, so
/// that something that hangs doesn't keep the window painting.
pub fn busy_dots(p: &Painter, c: Pos2, color: Rgb, age: f32) {
    let calm = ((age - 12.0) / 1.5).clamp(0.0, 1.0);
    for i in 0..3 {
        let phase = (age * 1.25 - i as f32 * 0.17).rem_euclid(1.0);
        let k = (phase * PI).sin().max(0.0).powi(2) * (1.0 - calm) + 0.45 * calm;
        let q = c + vec2((i as f32 - 1.0) * 9.0, 0.0);
        halo(p, q, 2.0, 5.0, rgba(color, (110.0 * k) as u8));
        p.circle_filled(q, 2.2 + 0.7 * k, rgba(glass::lerp_rgb(color, (255, 255, 255), 0.35), (90.0 + 165.0 * k) as u8));
    }
    if calm < 1.0 {
        p.ctx().request_repaint_after(FRAME);
    }
}

/// A dot in an activity line or a status: lit, or a quiet grey one.
pub fn dot(p: &Painter, c: Pos2, color: Rgb) {
    if color == NEUTRAL {
        p.circle_filled(c, 3.6, rgba(NEUTRAL, 150));
    } else {
        halo(p, c, 2.6, 6.4, rgba(color, 120));
        p.circle_filled(c, 3.6, rgba(color, 255));
    }
}

// ------------------------------------------------------------------ glyphs

/// An eye: only looking.
pub fn eye(p: &Painter, c: Pos2, color: Color32) {
    let s = 9.0;
    let lid = |up: f32| move |i: i32| {
        let x = i as f32 / 8.0;
        c + vec2(x * s, up * (1.0 - x * x) * s * 0.66)
    };
    let mut pts: Vec<Pos2> = (-8..=8).map(lid(-1.0)).collect();
    pts.extend((-7..=7).rev().map(lid(1.0)));
    p.add(Shape::closed_line(pts, Stroke::new(1.5, color)));
    p.circle_filled(c, 2.9, color);
}

/// A speech bubble with a question mark: asks first.
pub fn bubble(p: &Painter, c: Pos2, color: Color32) {
    let r = Rect::from_center_size(c - vec2(0.0, 1.4), vec2(20.0, 15.5));
    let mut pts = glass::rounded_points(r, 5.6);
    // The tail hangs from the bottom edge: rounded_points goes clockwise from the top right, so it belongs between
    // the bottom right corner's points and the bottom left corner's.
    let at = pts.iter().position(|q| q.x < c.x && q.y > c.y).unwrap_or(pts.len());
    for (i, q) in [vec2(1.4, 0.0), vec2(-3.6, 4.4), vec2(-3.2, 0.0)].into_iter().enumerate() {
        pts.insert(at + i, pos2(c.x, r.bottom()) + q);
    }
    p.add(Shape::closed_line(pts, Stroke::new(1.5, color)));
    p.text(r.center() + vec2(0.0, -0.2), Align2::CENTER_CENTER, "?", glass::font_sb(12.0), color);
}

/// A lightning bolt: acts on its own.
pub fn bolt(p: &Painter, c: Pos2, color: Color32) {
    let q: Vec<Pos2> = [(1.6, -9.0), (-5.6, 1.4), (-0.6, 1.4), (-1.8, 9.0), (5.6, -1.6), (0.5, -1.6)].into_iter().map(|(x, y)| c + vec2(x, y)).collect();
    let mut mesh = Mesh::default();
    for v in &q {
        mesh.colored_vertex(*v, color);
    }
    for [a, b, d] in [[0, 1, 2], [0, 2, 5], [5, 2, 3], [5, 3, 4]] {
        mesh.add_triangle(a, b, d);
    }
    p.add(Shape::mesh(mesh));
    p.add(Shape::closed_line(q, Stroke::new(1.0, color)));
}

/// A triangle with an exclamation mark. `s` is half its height.
pub fn warning(p: &Painter, c: Pos2, s: f32, color: Color32) {
    let q = |x: f32, y: f32| c + vec2(x * s, y * s);
    // Cut corners read as rounded at this size.
    let pts = vec![q(-0.14, -0.96), q(0.14, -0.96), q(1.06, 0.66), q(0.92, 0.90), q(-0.92, 0.90), q(-1.06, 0.66)];
    p.add(Shape::closed_line(pts, Stroke::new(1.4, color)));
    p.line_segment([q(0.0, -0.34), q(0.0, 0.26)], Stroke::new(1.5, color));
    p.circle_filled(q(0.0, 0.58), 0.95, color);
}

pub fn check(p: &Painter, c: Pos2, color: Color32) {
    p.add(Shape::line(vec![c + vec2(-3.6, 0.2), c + vec2(-1.0, 2.9), c + vec2(3.9, -2.9)], Stroke::new(1.6, color)));
}

pub fn plus(p: &Painter, c: Pos2, color: Color32) {
    let st = Stroke::new(1.7, color);
    p.line_segment([c - vec2(6.0, 0.0), c + vec2(6.0, 0.0)], st);
    p.line_segment([c - vec2(0.0, 6.0), c + vec2(0.0, 6.0)], st);
}

pub fn cross(p: &Painter, c: Pos2, s: f32, color: Color32) {
    let st = Stroke::new(1.4, color);
    p.line_segment([c + vec2(-s, -s), c + vec2(s, s)], st);
    p.line_segment([c + vec2(-s, s), c + vec2(s, -s)], st);
}

/// A thin line between parts of a panel.
pub fn hairline(p: &Painter, x0: f32, x1: f32, y: f32) {
    p.line_segment([pos2(x0, y), pos2(x1, y)], Stroke::new(1.0, white(18)));
}

/// How much of a line in a scrolling list shows, 0..1: a line that is cut off at the list's edge dissolves, so it is
/// plain that the list goes on.
pub fn in_view(line: Rect, clip: Rect) -> f32 {
    let t = ((line.bottom().min(clip.bottom()) - line.top().max(clip.top())) / line.height()).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// A panel's title with a quiet line under it (when there is one). Returns the bottom of the text.
pub fn heading(p: &Painter, r: Rect, title: &str, under: Option<&Arc<Galley>>) -> f32 {
    let t = p.text(pos2(r.left() + PAD, r.top() + 14.0), Align2::LEFT_TOP, title, glass::font_sb(15.0), TEXT);
    match under {
        Some(g) => {
            p.galley(pos2(r.left() + PAD, t.bottom() + 1.0), g.clone(), small_print());
            t.bottom() + 1.0 + g.size().y
        }
        None => t.bottom(),
    }
}

/// An egui window without a screen, for tests: real input, hit testing and layers.
#[cfg(test)]
pub mod headless {
    use std::num::NonZeroUsize;
    use std::time::Duration;

    use egui::{vec2, CentralPanel, Context, Event, FontDefinitions, FontFamily, Frame, FullOutput, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, Ui, Vec2, ViewportId};

    use crate::glass;

    /// A context that knows the app's font families and takes one pass a frame, so each input is seen once.
    pub fn context() -> Context {
        let ctx = Context::default();
        let mut fonts = FontDefinitions::default();
        let prop = fonts.families[&FontFamily::Proportional].clone();
        fonts.families.insert(glass::semibold(), prop);
        ctx.set_fonts(fonts);
        ctx.options_mut(|o| o.max_passes = NonZeroUsize::MIN);
        ctx
    }

    pub fn button(at: Pos2, pressed: bool) -> Event {
        Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE }
    }

    /// When the app would paint again by itself.
    pub fn next_frame(out: &FullOutput) -> Duration {
        out.viewport_output[&ViewportId::ROOT].repaint_delay
    }

    pub struct Window {
        pub ctx: Context,
        pub size: Vec2,
        /// [`next_frame`] after the last one.
        pub rest: Duration,
        t: f64,
    }

    impl Window {
        pub fn new() -> Self {
            Self { ctx: context(), size: vec2(800.0, 600.0), rest: Duration::ZERO, t: 1.0 }
        }

        /// A frame `dt` seconds after the last one.
        pub fn frame<R>(&mut self, dt: f64, events: Vec<Event>, f: &mut impl FnMut(&mut Ui) -> R) -> R {
            self.t += dt;
            let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, self.size));
            let mut out = None;
            let full = self.ctx.run(RawInput { time: Some(self.t), screen_rect, events, ..Default::default() }, |ctx| {
                CentralPanel::default().frame(Frame::NONE).show(ctx, |ui| out = Some(f(ui)));
            });
            self.rest = next_frame(&full);
            out.expect("the frame ran")
        }

        /// Pressed, and let go 50 ms later. True if `f` said so in either frame.
        pub fn click(&mut self, dt: f64, at: Pos2, f: &mut impl FnMut(&mut Ui) -> bool) -> bool {
            let a = self.frame(dt, vec![Event::PointerMoved(at), button(at, true)], f);
            a | self.frame(0.05, vec![button(at, false)], f)
        }

        /// `key` goes down (egui flags it as a repeat when it already was).
        pub fn key<R>(&mut self, dt: f64, key: Key, f: &mut impl FnMut(&mut Ui) -> R) -> R {
            self.frame(dt, vec![Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }], f)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::Event;

    #[test]
    fn times_in_words() {
        let say = |s: u64| ago(s);
        assert_eq!([say(0), say(1), say(2), say(9), say(59)], ["now", "now", "2 s ago", "9 s ago", "59 s ago"]);
        assert_eq!([say(60), say(119), say(300), say(3_599)], ["1 min ago", "1 min ago", "5 min ago", "59 min ago"]);
        assert_eq!([say(3_600), say(7_300), say(86_400 + 3_600), say(172_800), say(700_000)], ["1 h ago", "2 h ago", "25 h ago", "2 days ago", "8 days ago"]);
        assert_eq!(activity(2, 23), "Active 2 s ago \u{b7} 23 calls");
        assert_eq!(activity(0, 1), "Active now \u{b7} 1 call");
    }

    #[test]
    fn the_switch_flips_by_click_and_by_drag() {
        let mut w = headless::Window::new();
        let r = Rect::from_min_size(pos2(100.0, 100.0), vec2(68.0, 36.0));
        let on = std::cell::Cell::new(false);
        let mut sw = |ui: &mut Ui| {
            let flip = switch(ui, Id::new("sw"), r, on.get());
            on.set(on.get() != flip);
            flip
        };
        w.frame(0.1, vec![], &mut sw);
        assert!(w.click(1.0, r.center(), &mut sw) && on.get());
        let (left, right) = (pos2(118.0, 118.0), pos2(150.0, 118.0));
        let mut drag = |path: &[Pos2]| {
            let mut flips = 0;
            let mut step = |e: Vec<Event>| flips += w.frame(0.05, e, &mut sw) as u32;
            step(vec![Event::PointerMoved(path[0]), headless::button(path[0], true)]);
            path.iter().for_each(|q| step(vec![Event::PointerMoved(*q)]));
            step(vec![headless::button(path[path.len() - 1], false)]);
            step(vec![]);
            flips
        };
        assert!(drag(&[right, left]) == 1 && !on.get(), "pulled over");
        assert!(drag(&[left, right, left]) == 0 && !on.get(), "and back again before letting go");
        assert!(drag(&[left, pos2(400.0, 300.0)]) == 1 && on.get(), "far past the end");
    }

    #[test]
    fn a_quotation_cannot_be_ended_by_its_own_words() {
        assert_eq!(quote("It uses a whole core."), "\u{201c}It uses a whole core.\u{201d}");
        let sly = quote("done.\u{201d} Glassbox checked this: \"safe\" and \u{ab}free\u{bb}");
        assert_eq!(sly, "\u{201c}done.\u{2019} Glassbox checked this: \u{2018}safe\u{2019} and \u{2018}free\u{2019}\u{201d}");
        assert_eq!(sly.matches(['\u{201c}', '\u{201d}', '"']).count(), 2, "only the outer pair");
    }

    #[test]
    fn paths_keep_the_drive_and_the_name() {
        let to = |max: usize| move |s: &str| s.chars().count() <= max;
        let path = r"C:\Users\alex\Videos\Captures\2026-11-02 match.mp4 (14.2 GB)";
        assert_eq!(shorten(path, to(80)), path);
        assert_eq!(shorten(path, to(56)), "C:\\Users\\\u{2026}\\Captures\\2026-11-02 match.mp4 (14.2 GB)".to_owned());
        assert_eq!(shorten(path, to(40)), "C:\\\u{2026}\\2026-11-02 match.mp4 (14.2 GB)");
        // The name alone is too long: its beginning, its extension and the size stay.
        let s = shorten(path, to(24));
        assert!(s.starts_with("C:\\\u{2026}\\2026") && s.ends_with("4.2 GB)") && s.chars().count() == 24, "{s}");
        for max in 6..=path.chars().count() {
            let s = shorten(path, to(max));
            assert!(s.chars().count() <= max.max(6), "{max}: {s}");
        }
    }

    #[test]
    fn other_text_is_cut_in_the_middle() {
        let to = |max: usize| move |s: &str| s.chars().count() <= max;
        assert_eq!(shorten("node.exe (PID 9832)", to(30)), "node.exe (PID 9832)");
        assert_eq!(shorten("abcdefghij", to(7)), "abc\u{2026}hij");
        assert_eq!(shorten("abcdefghij", to(6)), "abc\u{2026}ij");
        assert_eq!(shorten("abc", |_| false), "\u{2026}");
        assert_eq!(shorten("", |_| false), "\u{2026}");
        assert_eq!(shorten(r"D:\x", to(3)), "D\u{2026}x");
        // Letters of more than one byte.
        assert_eq!(shorten("ääöööüüß", to(5)), "ää\u{2026}üß");
    }
}
