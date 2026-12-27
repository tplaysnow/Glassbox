//! Shared building blocks for the Network pages, matching the Processes tab's look.
//! Page-specific helpers belong in their own page module.

use egui::{pos2, vec2, Align2, Color32, CursorIcon, FontId, Id, Margin, Painter, Pos2, Rect, RichText, Sense, Stroke, TextEdit, Ui};

use crate::glass::{self, rgba, text2, text3, white, Rgb, TEXT};

pub const ROW_H: f32 = 34.0;
pub const DETAIL_W: f32 = 340.0;
pub const RADIUS: f32 = 22.0;
/// Link color used for clickable values.
pub const LINK: Color32 = Color32::from_rgb(120, 190, 255);

/// Plain glass panel (same material as the process table and detail panels).
pub fn panel(p: &Painter, r: Rect) {
    glass::card(p, r, RADIUS);
}

/// Hover highlight for a table row (call before painting the row's text).
pub fn row_hover(p: &Painter, r: Rect) {
    glass::material(
        p,
        r.shrink2(vec2(4.0, 2.0)),
        12.0,
        &glass::Mat {
            fill: (12, 5),
            band: 5.0,
            band_strength: 0.6,
            rim: 0.45,
            shadow: None,
            spot: 26,
            ..Default::default()
        },
    );
}

/// The springy blue glass selection lens used by the process table. `y` is the row's top in screen space;
/// pass the spring-animated value for the slide (see `glass::spring`).
pub fn selection_pill(p: &Painter, left: f32, width: f32, y: f32, row_h: f32, stretch: f32) {
    let pill = Rect::from_min_size(pos2(left + 4.0, y + 2.0 - stretch * 0.5), vec2(width - 8.0, row_h - 4.0 + stretch));
    glass::glow(p, pill, 12.0, rgba(glass::BLUE, 64), 22.0);
    glass::material(
        p,
        pill,
        12.0,
        &glass::Mat {
            fill: (30, 12),
            tint: Some((glass::BLUE, 0.30)),
            edge_tint: Some((glass::TEAL, 0.25)),
            band: 7.0,
            band_strength: 1.35,
            rim: 1.25,
            shadow: Some((14, 3, 36)),
            spot: 24,
            spill: None,
        },
    );
}

/// Column header label. Returns true when clicked. `active`/`desc` draw the sort arrow.
pub fn header_cell(ui: &mut Ui, id: Id, r: Rect, label: &str, right_align: bool, active: bool, desc: bool) -> bool {
    let p = ui.painter().clone();
    let resp = ui.interact(r.expand2(vec2(4.0, 0.0)), id, Sense::click());
    let col = if active {
        TEXT
    } else if resp.hovered() {
        white(215)
    } else {
        text2()
    };
    let cy = r.center().y;
    let tr = if right_align {
        p.text(pos2(r.right(), cy), Align2::RIGHT_CENTER, label, glass::font_sb(12.0), col)
    } else {
        p.text(pos2(r.left(), cy), Align2::LEFT_CENTER, label, glass::font_sb(12.0), col)
    };
    if active {
        let ax = if right_align { tr.left() - 8.0 } else { tr.right() + 8.0 };
        glass::sort_arrow(&p, pos2(ax, cy), desc, rgba(glass::BLUE, 255));
    }
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp.clicked()
}

/// Thin divider line under a header.
pub fn hline(p: &Painter, x0: f32, x1: f32, y: f32) {
    p.line_segment([pos2(x0, y), pos2(x1, y)], Stroke::new(1.0, white(20)));
}

/// Key/value row for detail panels: label left (secondary), value right (semibold). Returns the row rect.
/// When `copy` is true the value copies to the clipboard on click; returns (rect, copied).
pub fn kv(ui: &mut Ui, w: f32, key: &str, value: &str, copy: bool) -> (Rect, bool) {
    let (r, resp) = ui.allocate_exact_size(vec2(w, 24.0), if copy { Sense::click() } else { Sense::hover() });
    let p = ui.painter();
    p.text(pos2(r.left(), r.center().y), Align2::LEFT_CENTER, key, glass::font(12.5), text2());
    let hot = copy && resp.hovered();
    let g = glass::elided(p, value, w * 0.64, glass::font_sb(12.5), TEXT);
    let vx = r.right() - g.size().x;
    if hot {
        p.rect_filled(Rect::from_min_size(pos2(vx - 5.0, r.top() + 1.0), vec2(g.size().x + 10.0, r.height() - 2.0)), 6.0, white(12));
        ui.ctx().set_cursor_icon(CursorIcon::Copy);
    }
    p.galley(pos2(vx, r.center().y - g.size().y / 2.0), g, TEXT);
    (r, copy && resp.clicked())
}

/// Clickable value row (blue link with underline on hover). Returns true when clicked.
pub fn kv_link(ui: &mut Ui, w: f32, key: &str, value: &str) -> bool {
    let (r, resp) = ui.allocate_exact_size(vec2(w, 24.0), Sense::click());
    let p = ui.painter();
    p.text(pos2(r.left(), r.center().y), Align2::LEFT_CENTER, key, glass::font(12.5), text2());
    let g = glass::elided(p, value, w * 0.64, glass::font_sb(12.5), LINK);
    let vx = r.right() - g.size().x;
    let gy = r.center().y - g.size().y / 2.0;
    let gw = g.size().x;
    p.galley(pos2(vx, gy), g, LINK);
    if resp.hovered() {
        p.line_segment([pos2(vx, gy + 16.0), pos2(vx + gw, gy + 16.0)], Stroke::new(1.0, LINK));
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp.clicked()
}

/// Horizontal divider inside a scrolling detail body.
pub fn divider(ui: &mut Ui, w: f32) {
    let (r, _) = ui.allocate_exact_size(vec2(w, 13.0), Sense::hover());
    ui.painter().line_segment([pos2(r.left(), r.center().y), pos2(r.right(), r.center().y)], Stroke::new(1.0, white(18)));
}

/// Small caps section label inside a scrolling body.
pub fn section(ui: &mut Ui, w: f32, label: &str) {
    let (r, _) = ui.allocate_exact_size(vec2(w, 20.0), Sense::hover());
    glass::caps(ui.painter(), r.min + vec2(0.0, 2.0), label, text2());
}

/// Centered message with an optional secondary line, for empty and loading states.
pub fn empty_state(p: &Painter, r: Rect, title: &str, detail: Option<&str>) {
    let c = r.center();
    p.text(c - vec2(0.0, if detail.is_some() { 10.0 } else { 0.0 }), Align2::CENTER_CENTER, title, glass::font_sb(14.5), text2());
    if let Some(d) = detail {
        let g = glass::wrapped(p, d, (r.width() - 60.0).clamp(120.0, 460.0), glass::font(12.5), text3(), 3);
        p.galley(pos2(c.x - g.size().x / 2.0, c.y + 4.0), g, text3());
    }
}

/// Glass search capsule with a text field, like the Processes toolbar. Returns true if the text changed.
pub fn search_field(ui: &mut Ui, id: Id, r: Rect, text: &mut String, hint: &str) -> bool {
    let p = ui.painter().clone();
    let focused = ui.ctx().memory(|m| m.has_focus(id));
    let rad = r.height() / 2.0;
    if focused {
        glass::glow(&p, r.expand(1.0), rad + 1.0, rgba(glass::BLUE, 95), 18.0);
    }
    let hot = if focused { 0.7 } else if ui.rect_contains_pointer(r) { 0.35 } else { 0.0 };
    glass::capsule(&p, r, hot, focused.then_some((glass::BLUE, 0.16)));
    glass::magnifier(&p, pos2(r.left() + 18.0, r.center().y), if focused { TEXT } else { text2() });
    let clear_w = if text.is_empty() { 12.0 } else { 32.0 };
    let te = Rect::from_min_max(pos2(r.left() + 32.0, r.center().y - 10.0), pos2(r.right() - clear_w, r.center().y + 10.0));
    let resp = ui.put(
        te,
        TextEdit::singleline(text)
            .id(id)
            .frame(false)
            .margin(Margin::ZERO)
            .font(glass::font(13.5))
            .text_color(TEXT)
            .desired_width(te.width())
            .hint_text(RichText::new(hint).color(text3())),
    );
    let mut changed = resp.changed();
    if !text.is_empty() {
        let cr = Rect::from_center_size(pos2(r.right() - 17.0, r.center().y), vec2(20.0, 20.0));
        let c = ui.interact(cr, id.with("clear"), Sense::click());
        p.circle_filled(cr.center(), 8.0, white(if c.hovered() { 70 } else { 40 }));
        let st = Stroke::new(1.3, Color32::from_black_alpha(190));
        let cc = cr.center();
        p.line_segment([cc + vec2(-3.0, -3.0), cc + vec2(3.0, 3.0)], st);
        p.line_segment([cc + vec2(-3.0, 3.0), cc + vec2(3.0, -3.0)], st);
        if c.clicked() {
            text.clear();
            changed = true;
        }
    }
    changed
}

/// Tinted glass chip with text (status badges like "New", "Online", "Internet").
pub fn chip(p: &Painter, left_center: Pos2, text: &str, tint: Rgb, glow: bool) -> Rect {
    let g = p.layout_no_wrap(text.to_owned(), glass::font_sb(11.0), TEXT);
    let r = Rect::from_min_size(pos2(left_center.x, left_center.y - 10.0), vec2(g.size().x + 16.0, 20.0));
    if glow {
        glass::glow(p, r, 10.0, rgba(tint, 60), 12.0);
    }
    glass::capsule(p, r, 0.0, Some((tint, 0.32)));
    let col = glass::lerp_color(rgba(tint, 255), Color32::WHITE, 0.55);
    p.galley(pos2(r.left() + 8.0, r.center().y - g.size().y / 2.0), g, col);
    r
}

/// Glowing status dot.
pub fn status_dot(p: &Painter, c: Pos2, color: Rgb, on: bool) {
    if on {
        glass::glow(p, Rect::from_center_size(c, vec2(9.0, 9.0)), 4.5, rgba(color, 150), 10.0);
        p.circle_filled(c, 3.6, rgba(color, 255));
    } else {
        p.circle_stroke(c, 3.2, Stroke::new(1.2, text3()));
    }
}

/// A liquid progress capsule (fills left to right, glowing head). `t` in 0..=1.
pub fn progress(p: &Painter, r: Rect, t: f32, color: Rgb) {
    let rad = r.height() / 2.0;
    glass::capsule(p, r, 0.0, None);
    let t = t.clamp(0.0, 1.0);
    if t > 0.0 {
        let w = (r.width() * t).max(r.height());
        let fill = Rect::from_min_size(r.min, vec2(w, r.height()));
        glass::glow(p, fill, rad, rgba(color, 80), 14.0);
        glass::gradient_rrect(p, fill, rad, rgba(color, 230), rgba(color, 150));
        glass::rim_tinted(p, fill, rad, 0.8, Some((color, 0.3)));
    }
}

/// Label + value pair stacked vertically (for cards): small caps label, then a value line.
#[allow(dead_code)] // shared widget kit for pages
pub fn stat(p: &Painter, pos: Pos2, label: &str, value: &str, font: FontId) -> Rect {
    glass::caps(p, pos, label, text2());
    p.text(pos + vec2(0.0, 17.0), Align2::LEFT_TOP, value, font, TEXT)
}
