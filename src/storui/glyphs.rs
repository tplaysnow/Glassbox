//! Vector glyphs for the Storage tab (drives, folders, file categories) and their palette.
//!
//! Every glyph is line art on a 24-unit grid centered on `c`, scaled to `size` points, with rounded corners
//! and round caps; strokes thicken gently with size (~1.4 px at 16 pt, ~1.8 px at 32 pt). Fine details
//! (chips, pins, screws) only appear once the glyph is large enough to show them crisply.

use egui::{pos2, vec2, Align2, Color32, Painter, Pos2, Rect, Shape, Stroke};

use crate::glass::{self, rgba, text2, text3, Rgb, TEXT};
use crate::storage::model::{Bus, Category, DriveKind, Media};

/// A drive glyph: NVMe stick, 2.5"/3.5" SSD/HDD, USB stick, network drive, optical disc…
pub fn drive(p: &Painter, c: Pos2, size: f32, kind: DriveKind, media: Media, bus: Bus, color: Color32) {
    let pen = Pen::new(p, c, size, color);
    match drive_shape(kind, media, bus) {
        Form::M2 => m2_stick(pen),
        Form::Ssd => ssd(pen),
        Form::Hdd => hdd(pen),
        Form::Usb => usb_stick(pen),
        Form::Sd => sd_card(pen),
        Form::Net => net_drive(pen),
        Form::Optical => optical(pen),
        Form::Ram => ram(pen),
    }
}

/// Folder glyph.
pub fn folder(p: &Painter, c: Pos2, size: f32, color: Color32) {
    let pen = Pen::new(p, c, size, color);
    pen.poly(&[(-11.0, -8.5), (-4.2, -8.5), (-2.0, -6.0), (11.0, -6.0), (11.0, 8.5), (-11.0, 8.5)], 2.0);
    pen.line(&[(-11.0, -2.2), (11.0, -2.2)]);
}

/// File-category glyph (film strip, photo, note, page, archive box, chip, code brackets, brain…).
pub fn category(p: &Painter, c: Pos2, size: f32, cat: Category, color: Color32) {
    let pen = Pen::new(p, c, size, color);
    let fine = pen.fine;
    match cat {
        Category::Video => {
            pen.rrect(-11.0, -8.5, 11.0, 8.5, 2.4);
            pen.line(&[(-6.2, -8.5), (-6.2, 8.5)]);
            pen.line(&[(6.2, -8.5), (6.2, 8.5)]);
            let ys: &[f32] = if fine { &[-4.2, 0.0, 4.2] } else { &[0.0] };
            for &y in ys {
                pen.line(&[(-11.0, y), (-6.2, y)]);
                pen.line(&[(6.2, y), (11.0, y)]);
            }
            pen.fill(&[(-1.9, -3.2), (3.0, 0.0), (-1.9, 3.2)]);
        }
        Category::Image => {
            pen.rrect(-11.0, -8.5, 11.0, 8.5, 2.6);
            pen.line(&[(-10.0, 6.6), (-3.6, -0.6), (1.4, 4.6), (4.4, 1.6), (10.0, 6.6)]);
            pen.dot(4.6, -3.6, 1.9);
        }
        Category::Audio => {
            pen.line(&[(-4.6, 5.6), (-4.6, -7.4), (8.0, -10.0), (8.0, 3.2)]);
            if fine {
                pen.line(&[(-4.6, -3.4), (8.0, -6.0)]);
            }
            pen.dot(-7.2, 5.8, 2.9);
            pen.dot(5.4, 3.4, 2.9);
        }
        Category::Document => {
            pen.poly(&[(-8.0, -11.0), (3.2, -11.0), (8.5, -5.7), (8.5, 11.0), (-8.0, 11.0)], 2.0);
            pen.line(&[(3.2, -10.6), (3.2, -5.7), (8.1, -5.7)]);
            pen.line(&[(-4.2, 0.0), (4.6, 0.0)]);
            pen.line(&[(-4.2, 4.2), (4.6, 4.2)]);
            if fine {
                pen.line(&[(-4.2, -4.2), (-0.6, -4.2)]);
            }
        }
        Category::Archive => {
            pen.rrect(-11.0, -9.5, 11.0, -4.0, 1.6);
            pen.poly(&[(-9.3, -4.0), (9.3, -4.0), (9.3, 9.5), (-9.3, 9.5)], 1.8);
            pen.line(&[(-3.2, 0.6), (3.2, 0.6)]);
        }
        Category::DiskImage => {
            pen.rrect(-10.5, -10.5, 10.5, 10.5, 3.2);
            pen.circle(0.0, 0.0, 6.4);
            pen.circle(0.0, 0.0, 1.7);
        }
        Category::App => {
            pen.rrect(-11.0, -9.0, 11.0, 9.0, 2.6);
            pen.line(&[(-11.0, -4.2), (11.0, -4.2)]);
            for x in [-7.8f32, -5.2, -2.6] {
                pen.dot(x, -6.6, 0.95);
            }
            if fine {
                pen.rrect(-7.6, -0.6, -1.0, 5.6, 1.0);
                pen.line(&[(1.6, -0.2), (7.6, -0.2)]);
                pen.line(&[(1.6, 2.6), (7.6, 2.6)]);
                pen.line(&[(1.6, 5.4), (5.2, 5.4)]);
            }
        }
        Category::Code => {
            pen.line(&[(-4.5, -7.0), (-11.0, 0.0), (-4.5, 7.0)]);
            pen.line(&[(4.5, -7.0), (11.0, 0.0), (4.5, 7.0)]);
            pen.line(&[(2.2, -9.4), (-2.2, 9.4)]);
        }
        Category::Model => {
            sparkle(pen, -1.4, 1.4, 9.6);
            sparkle(pen, 7.6, -7.6, 3.6);
        }
        Category::Game => {
            pen.poly(
                &[(-6.4, -6.6), (6.4, -6.6), (10.4, -2.4), (11.4, 6.0), (8.2, 8.6), (4.6, 4.6), (-4.6, 4.6), (-8.2, 8.6), (-11.4, 6.0), (-10.4, -2.4)],
                3.0,
            );
            pen.line(&[(-8.4, -0.6), (-3.4, -0.6)]);
            pen.line(&[(-5.9, -3.1), (-5.9, 1.9)]);
            pen.dot(4.4, 0.4, 1.25);
            pen.dot(7.4, -2.4, 1.25);
        }
        Category::System => {
            let mut pts = Vec::new();
            let teeth = 8;
            for i in 0..teeth {
                let a = i as f32 / teeth as f32 * std::f32::consts::TAU;
                for (da, r) in [(-0.30f32, 7.6f32), (-0.16, 10.6), (0.16, 10.6), (0.30, 7.6)] {
                    pts.push(((a + da).cos() * r, (a + da).sin() * r));
                }
            }
            pen.poly(&pts, 0.9);
            pen.circle(0.0, 0.0, 3.3);
        }
        Category::Other => {
            pen.circle(0.0, 0.0, 10.6);
            for x in [-5.0f32, 0.0, 5.0] {
                pen.dot(x, 0.0, 1.5);
            }
        }
    }
}

/// Accent color for a file category (used by the space analyzer and cleanup).
pub fn category_color(cat: Category) -> Rgb {
    match cat {
        Category::Video => (191, 90, 242),
        Category::Image => (255, 204, 0),
        Category::Audio => (255, 55, 95),
        Category::Document => (10, 132, 255),
        Category::Archive => (196, 156, 108),
        Category::DiskImage => (99, 230, 226),
        Category::App => (48, 209, 88),
        Category::Code => (110, 108, 240),
        Category::Model => (255, 110, 210),
        Category::Game => (255, 128, 64),
        Category::System => (152, 152, 160),
        Category::Other => (110, 110, 120),
    }
}

/// Color for how full a drive is: calm blue/teal when roomy, orange when tight, red when nearly full.
pub fn fill_color(fill: f32) -> Rgb {
    let f = if fill.is_finite() { fill.clamp(0.0, 1.0) } else { 0.0 };
    if f >= 0.9 {
        glass::RED
    } else if f >= 0.75 {
        glass::lerp_rgb((255, 184, 48), (255, 146, 24), (f - 0.75) / 0.15)
    } else {
        glass::lerp_rgb((90, 200, 250), glass::BLUE, f / 0.75)
    }
}

// ------------------------------------------------------------------ extras (Storage pages)

/// Accent color for a kind of drive (its badge tint): NVMe indigo, SATA SSD blue, HDD slate, USB green…
pub fn drive_color(kind: DriveKind, media: Media, bus: Bus) -> Rgb {
    match drive_shape(kind, media, bus) {
        Form::M2 => (110, 108, 240),
        Form::Ssd => glass::BLUE,
        Form::Hdd => (118, 134, 160),
        Form::Usb | Form::Sd => glass::GREEN,
        Form::Net => glass::TEAL,
        Form::Optical => (172, 142, 104),
        Form::Ram => glass::PURPLE,
    }
}

/// The drive glyph on a small rounded glass tile tinted with the drive's color (cards, rows, detail headers).
pub fn drive_badge(p: &Painter, r: Rect, kind: DriveKind, media: Media, bus: Bus) {
    let col = drive_color(kind, media, bus);
    let rad = r.width() * 0.3;
    glass::glow(p, r.shrink(2.0), rad, rgba(col, 46), 14.0);
    glass::gradient_rrect(p, r, rad, rgba(glass::lerp_rgb(col, (255, 255, 255), 0.18), 120), rgba(glass::lerp_rgb(col, (0, 0, 0), 0.25), 120));
    let sheen = Rect::from_min_max(r.min, pos2(r.right(), r.top() + r.height() * 0.5));
    glass::gradient_rrect(p, sheen, rad, glass::white(34), glass::white(0));
    glass::rim_tinted(p, r, rad, 1.0, Some((col, 0.3)));
    drive(p, r.center(), r.width() * 0.66, kind, media, bus, TEXT);
}

/// Small thermometer (temperatures).
pub fn thermometer(p: &Painter, c: Pos2, size: f32, color: Color32) {
    let pen = Pen::new(p, c, size, color);
    let (sw, top, neck, by, br) = (2.6f32, -8.0f32, 3.6f32, 7.0f32, 4.8f32);
    let mut v = Vec::new();
    // Up the left side of the stem, over the rounded top, down the right side…
    v.push(pen.at(-sw, neck));
    for i in 0..=10 {
        let a = std::f32::consts::PI + i as f32 / 10.0 * std::f32::consts::PI;
        v.push(pen.at(sw * a.cos(), top + sw * a.sin()));
    }
    v.push(pen.at(sw, neck));
    // …and round the bulb back to the left side.
    let start = (sw / br).asin();
    let a0 = -std::f32::consts::FRAC_PI_2 + start;
    let a1 = std::f32::consts::TAU - std::f32::consts::FRAC_PI_2 - start;
    for i in 0..=24 {
        let a = a0 + (a1 - a0) * i as f32 / 24.0;
        v.push(pen.at(br * a.cos(), by + br * a.sin()));
    }
    p.add(Shape::closed_line(v, pen.stroke()));
    pen.dot(0.0, by, 2.4);
    pen.line(&[(0.0, by - 1.0), (0.0, -3.0)]);
}

/// Pencil glyph for "rename".
pub fn pencil(p: &Painter, c: Pos2, size: f32, color: Color32) {
    let pen = Pen::new(p, c, size, color);
    pen.poly(&[(-9.0, 9.0), (-8.0, 4.2), (4.6, -8.4), (8.4, -4.6), (-4.2, 8.0)], 0.8);
    pen.line(&[(1.8, -5.6), (5.6, -1.8)]);
}

/// Shield (health / administrator explainers), with a tick when `ok`, otherwise an exclamation mark.
pub fn shield(p: &Painter, c: Pos2, size: f32, ok: bool, color: Color32) {
    let pen = Pen::new(p, c, size, color);
    pen.poly(&[(0.0, -11.0), (9.0, -7.6), (8.4, 1.6), (0.0, 11.0), (-8.4, 1.6), (-9.0, -7.6)], 2.6);
    if ok {
        pen.line(&[(-4.2, -0.4), (-1.0, 3.2), (4.6, -3.6)]);
    } else {
        pen.line(&[(0.0, -5.4), (0.0, 1.2)]);
        pen.dot(0.0, 4.8, 1.2);
    }
}

/// Every glyph at 14/20/32/64 pt on a labelled grid (visual QA; GLASSBOX_GLYPHS=1 on the Overview page).
pub fn contact_sheet(p: &Painter, r: Rect) {
    let drives: [(&str, DriveKind, Media, Bus); 9] = [
        ("NVMe", DriveKind::Fixed, Media::Ssd, Bus::Nvme),
        ("SSD", DriveKind::Fixed, Media::Ssd, Bus::Sata),
        ("HDD", DriveKind::Fixed, Media::Hdd, Bus::Sata),
        ("USB", DriveKind::Removable, Media::Unknown, Bus::Usb),
        ("SD", DriveKind::Removable, Media::Unknown, Bus::SdCard),
        ("Network", DriveKind::Network, Media::Unknown, Bus::Unknown),
        ("Optical", DriveKind::Optical, Media::Unknown, Bus::Unknown),
        ("RAM", DriveKind::RamDisk, Media::Unknown, Bus::Unknown),
        ("Folder", DriveKind::Unknown, Media::Unknown, Bus::Unknown),
    ];
    let sizes = [14.0f32, 20.0, 32.0, 64.0];
    let n = drives.len() + Category::ALL.len();
    let cols = 11usize;
    let cell_w = r.width() / cols as f32;
    let block_h = sizes.iter().sum::<f32>() + 4.0 * 10.0 + 18.0;
    for i in 0..n {
        let (col, row) = (i % cols, i / cols);
        let x = r.left() + col as f32 * cell_w + cell_w / 2.0;
        let mut y = r.top() + row as f32 * block_h;
        let (label, tint) = if i < drives.len() {
            let (l, k, m, b) = drives[i];
            (l.to_owned(), if l == "Folder" { (255, 204, 0) } else { drive_color(k, m, b) })
        } else {
            let c = Category::ALL[i - drives.len()];
            (c.label().to_owned(), category_color(c))
        };
        p.text(pos2(x, y), Align2::CENTER_TOP, &label, glass::font(11.0), text2());
        y += 18.0;
        for (k, s) in sizes.iter().enumerate() {
            let c = pos2(x, y + s / 2.0);
            let col = if k == 3 { rgba(tint, 255) } else { TEXT };
            if i < drives.len() {
                let (l, kd, m, b) = drives[i];
                if l == "Folder" {
                    folder(p, c, *s, col);
                } else {
                    drive(p, c, *s, kd, m, b, col);
                }
            } else {
                category(p, c, *s, Category::ALL[i - drives.len()], col);
            }
            y += s + 10.0;
        }
    }
    // Badges, helper glyphs and the fullness ramp.
    let y = r.top() + 2.0 * block_h + 4.0;
    let mut x = r.left() + 20.0;
    for (_, k, m, b) in drives.iter().take(8) {
        drive_badge(p, Rect::from_min_size(pos2(x, y), vec2(40.0, 40.0)), *k, *m, *b);
        x += 54.0;
    }
    thermometer(p, pos2(x + 10.0, y + 20.0), 20.0, TEXT);
    shield(p, pos2(x + 44.0, y + 20.0), 24.0, true, rgba(glass::GREEN, 255));
    shield(p, pos2(x + 78.0, y + 20.0), 24.0, false, rgba(glass::ORANGE, 255));
    pencil(p, pos2(x + 110.0, y + 20.0), 16.0, text3());
    let mut fx = x + 140.0;
    for f in [0.0f32, 0.3, 0.6, 0.74, 0.76, 0.85, 0.89, 0.95] {
        let rr = Rect::from_min_size(pos2(fx, y + 8.0), vec2(30.0, 24.0));
        p.rect_filled(rr, 6.0, rgba(fill_color(f), 255));
        fx += 36.0;
    }
}

// ------------------------------------------------------------------ drawing kit

#[derive(Clone, Copy, PartialEq, Eq)]
enum Form {
    M2,
    Ssd,
    Hdd,
    Usb,
    Sd,
    Net,
    Optical,
    Ram,
}

fn drive_shape(kind: DriveKind, media: Media, bus: Bus) -> Form {
    match kind {
        DriveKind::Network => Form::Net,
        DriveKind::Optical => Form::Optical,
        DriveKind::RamDisk => Form::Ram,
        _ if bus == Bus::SdCard => Form::Sd,
        DriveKind::Removable => Form::Usb,
        _ if bus == Bus::Nvme => Form::M2,
        _ if media == Media::Hdd => Form::Hdd,
        _ if bus == Bus::Usb && media == Media::Unknown => Form::Usb,
        _ => Form::Ssd,
    }
}

/// Stroke width for a glyph of this size.
fn stroke_w(size: f32) -> f32 {
    (1.05 + size * 0.024).clamp(1.3, 2.6)
}

/// Draws in a 24-unit design space centered on `c`.
#[derive(Clone, Copy)]
struct Pen<'a> {
    p: &'a Painter,
    c: Pos2,
    u: f32,
    w: f32,
    col: Color32,
    rot: (f32, f32),
    fine: bool,
}

impl<'a> Pen<'a> {
    fn new(p: &'a Painter, c: Pos2, size: f32, col: Color32) -> Self {
        Self {
            p,
            c,
            u: size / 24.0,
            w: stroke_w(size),
            col,
            rot: (1.0, 0.0),
            fine: size >= 19.0,
        }
    }

    fn rotated(mut self, deg: f32) -> Self {
        let a = deg.to_radians();
        self.rot = (a.cos(), a.sin());
        self
    }

    fn at(&self, x: f32, y: f32) -> Pos2 {
        let (c, s) = self.rot;
        self.c + vec2(x * c - y * s, x * s + y * c) * self.u
    }

    fn stroke(&self) -> Stroke {
        Stroke::new(self.w, self.col)
    }

    /// Open polyline with round caps.
    fn line(&self, pts: &[(f32, f32)]) {
        let v: Vec<Pos2> = pts.iter().map(|&(x, y)| self.at(x, y)).collect();
        if v.len() < 2 {
            return;
        }
        let cap = self.w * 0.5;
        self.p.circle_filled(v[0], cap, self.col);
        self.p.circle_filled(v[v.len() - 1], cap, self.col);
        self.p.add(Shape::line(v, self.stroke()));
    }

    /// Closed polygon with rounded corners (radius in design units).
    fn poly(&self, pts: &[(f32, f32)], r: f32) {
        let v: Vec<Pos2> = fillet(pts, r).into_iter().map(|(x, y)| self.at(x, y)).collect();
        self.p.add(Shape::closed_line(v, self.stroke()));
    }

    fn rrect(&self, x0: f32, y0: f32, x1: f32, y1: f32, r: f32) {
        self.poly(&[(x0, y0), (x1, y0), (x1, y1), (x0, y1)], r);
    }

    fn circle(&self, x: f32, y: f32, r: f32) {
        self.p.circle_stroke(self.at(x, y), r * self.u, self.stroke());
    }

    fn dot(&self, x: f32, y: f32, r: f32) {
        self.p.circle_filled(self.at(x, y), (r * self.u).max(self.w * 0.55), self.col);
    }

    fn fill(&self, pts: &[(f32, f32)]) {
        let v: Vec<Pos2> = pts.iter().map(|&(x, y)| self.at(x, y)).collect();
        self.p.add(Shape::convex_polygon(v, self.col, Stroke::NONE));
    }

    /// Arc (degrees, 0 = +x, clockwise on screen).
    fn arc(&self, x: f32, y: f32, r: f32, a0: f32, a1: f32) {
        let n = (((a1 - a0).abs() / 10.0).ceil() as usize).max(2);
        let pts: Vec<(f32, f32)> = (0..=n)
            .map(|i| {
                let a = (a0 + (a1 - a0) * i as f32 / n as f32).to_radians();
                (x + r * a.cos(), y + r * a.sin())
            })
            .collect();
        self.line(&pts);
    }
}

/// Round every corner of a closed polygon with a (near-)circular fillet of radius `r`.
fn fillet(pts: &[(f32, f32)], r: f32) -> Vec<(f32, f32)> {
    let n = pts.len();
    if n < 3 || r <= 0.0 {
        return pts.to_vec();
    }
    let mut out = Vec::with_capacity(n * 7);
    for i in 0..n {
        let p = pts[i];
        let a = pts[(i + n - 1) % n];
        let b = pts[(i + 1) % n];
        let (da, db) = ((a.0 - p.0, a.1 - p.1), (b.0 - p.0, b.1 - p.1));
        let (la, lb) = ((da.0 * da.0 + da.1 * da.1).sqrt(), (db.0 * db.0 + db.1 * db.1).sqrt());
        if la < 1e-4 || lb < 1e-4 {
            out.push(p);
            continue;
        }
        let (ua, ub) = ((da.0 / la, da.1 / la), (db.0 / lb, db.1 / lb));
        let cos = (ua.0 * ub.0 + ua.1 * ub.1).clamp(-1.0, 1.0);
        let half = cos.acos() / 2.0;
        let t = if half.tan().abs() > 1e-4 { r / half.tan() } else { 0.0 };
        let t = t.min(la * 0.5).min(lb * 0.5);
        let p1 = (p.0 + ua.0 * t, p.1 + ua.1 * t);
        let p2 = (p.0 + ub.0 * t, p.1 + ub.1 * t);
        let steps = 6;
        for s in 0..=steps {
            let k = s as f32 / steps as f32;
            let (m0, m1, m2) = ((1.0 - k) * (1.0 - k), 2.0 * (1.0 - k) * k, k * k);
            out.push((m0 * p1.0 + m1 * p.0 + m2 * p2.0, m0 * p1.1 + m1 * p.1 + m2 * p2.1));
        }
    }
    out
}

/// Four-pointed sparkle with concave sides.
fn sparkle(pen: Pen, cx: f32, cy: f32, r: f32) {
    let tips = [(0.0, -r), (r, 0.0), (0.0, r), (-r, 0.0)];
    let mut pts = Vec::new();
    for i in 0..4 {
        let a = tips[i];
        let b = tips[(i + 1) % 4];
        // Control point pulled toward the center makes the sides curve inward.
        let ctrl = ((a.0 + b.0) * 0.16, (a.1 + b.1) * 0.16);
        for s in 0..8 {
            let t = s as f32 / 8.0;
            let (m0, m1, m2) = ((1.0 - t) * (1.0 - t), 2.0 * (1.0 - t) * t, t * t);
            pts.push(pen.at(cx + m0 * a.0 + m1 * ctrl.0 + m2 * b.0, cy + m0 * a.1 + m1 * ctrl.1 + m2 * b.1));
        }
    }
    pen.p.add(Shape::closed_line(pts, pen.stroke()));
}

// ------------------------------------------------------------------ drive shapes

fn m2_stick(pen: Pen) {
    let pen = pen.rotated(-32.0);
    // Board with the screw notch on the left and the keyed edge connector on the right.
    pen.poly(&[(-12.0, -5.0), (12.0, -5.0), (12.0, -1.2), (10.8, -1.2), (10.8, 0.4), (12.0, 0.4), (12.0, 5.0), (-12.0, 5.0)], 0.9);
    pen.arc(-12.0, 0.0, 1.8, -90.0, 90.0);
    if pen.fine {
        pen.rrect(-7.6, -2.6, -1.8, 2.6, 0.8);
        pen.rrect(0.0, -2.6, 6.0, 2.6, 0.8);
        for y in [-3.3f32, 2.1] {
            pen.line(&[(8.6, y), (10.0, y)]);
        }
    } else {
        pen.rrect(-5.0, -2.4, 5.0, 2.4, 0.8);
    }
}

fn ssd(pen: Pen) {
    pen.rrect(-11.0, -7.6, 11.0, 7.6, 2.8);
    pen.line(&[(-11.0, 2.4), (11.0, 2.4)]);
    pen.dot(7.4, 5.0, 1.05);
    if pen.fine {
        pen.line(&[(-7.6, 5.0), (-3.0, 5.0)]);
        pen.rrect(-7.6, -4.4, -2.2, -0.8, 0.7);
        pen.rrect(0.0, -4.4, 5.4, -0.8, 0.7);
    }
}

fn hdd(pen: Pen) {
    pen.rrect(-8.8, -11.2, 8.8, 11.2, 2.6);
    pen.circle(0.0, -2.2, 6.0);
    pen.dot(0.0, -2.2, 1.15);
    // Actuator arm: pivot at the lower right, head resting over the platter.
    pen.circle(5.0, 7.4, 1.5);
    pen.line(&[(4.0, 6.3), (1.6, 0.6)]);
    if pen.fine {
        for (x, y) in [(-6.4, -8.8), (6.4, -8.8), (-6.4, 8.8)] {
            pen.dot(x, y, 0.55);
        }
    }
}

fn usb_stick(pen: Pen) {
    let pen = pen.rotated(-45.0);
    pen.rrect(-11.0, -5.2, 3.6, 5.2, 2.6);
    pen.poly(&[(3.6, -3.6), (11.2, -3.6), (11.2, 3.6), (3.6, 3.6)], 0.8);
    if pen.fine {
        pen.rrect(6.0, -1.9, 7.8, -0.5, 0.3);
        pen.rrect(6.0, 0.5, 7.8, 1.9, 0.3);
        pen.circle(-7.6, 0.0, 1.2);
    }
}

fn sd_card(pen: Pen) {
    pen.poly(&[(-8.0, -11.0), (3.4, -11.0), (8.0, -6.4), (8.0, 11.0), (-8.0, 11.0)], 1.8);
    let xs: &[f32] = if pen.fine { &[-4.6, -2.0, 0.6, 3.2] } else { &[-3.6, 0.4] };
    for &x in xs {
        pen.line(&[(x, -7.8), (x, -4.0)]);
    }
}

fn net_drive(pen: Pen) {
    pen.rrect(-11.4, -11.0, 5.0, -2.2, 2.0);
    pen.dot(1.6, -6.6, 0.95);
    // Globe.
    let (gx, gy, r) = (4.8f32, 5.4f32, 6.2f32);
    pen.circle(gx, gy, r);
    pen.line(&[(gx - r, gy), (gx + r, gy)]);
    let mer: Vec<(f32, f32)> = (0..=16)
        .map(|i| {
            let a = -std::f32::consts::FRAC_PI_2 + i as f32 / 16.0 * std::f32::consts::PI;
            (gx + 2.6 * a.cos(), gy + r * a.sin())
        })
        .collect();
    pen.line(&mer);
    let mer2: Vec<(f32, f32)> = mer.iter().map(|&(x, y)| (2.0 * gx - x, y)).collect();
    pen.line(&mer2);
    // Link from the drive to the globe.
    pen.line(&[(-6.0, -2.2), (-6.0, 5.4), (gx - r - 0.2, 5.4)]);
}

fn optical(pen: Pen) {
    pen.circle(0.0, 0.0, 10.8);
    pen.circle(0.0, 0.0, 2.6);
    if pen.fine {
        pen.arc(0.0, 0.0, 6.6, 200.0, 250.0);
    }
}

fn ram(pen: Pen) {
    pen.poly(&[(-11.6, -6.6), (11.6, -6.6), (11.6, 4.0), (1.6, 4.0), (1.6, 2.6), (0.0, 2.6), (0.0, 4.0), (-11.6, 4.0)], 1.0);
    let chips: &[(f32, f32)] = if pen.fine { &[(-9.4, -4.4), (-3.0, -4.4), (3.4, -4.4)] } else { &[(-8.4, -4.4), (1.6, -4.4)] };
    let cw = if pen.fine { 4.8 } else { 6.8 };
    for &(x, y) in chips {
        pen.rrect(x, y, x + cw, y + 5.0, 0.6);
    }
    if pen.fine {
        let mut x = -10.0f32;
        while x < 10.5 {
            if !(-0.6..=2.2).contains(&x) {
                pen.line(&[(x, 4.0), (x, 6.6)]);
            }
            x += 2.4;
        }
    }
}
