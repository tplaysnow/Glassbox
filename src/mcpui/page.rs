//! The AI page: the hero with the switch, what AI apps may do, and where the two lists go.
//!
//! From 900 px the hero sits above two columns (what AI apps may do and the apps on the left, the activity on the
//! right) and each list scrolls in its own panel. Narrower, everything is one column that scrolls as a whole.

use std::sync::Arc;
use std::time::Duration;

use egui::{pos2, vec2, Color32, Context, CursorIcon, Event, Galley, Id, Key, Painter, Pos2, Rect, Response, ScrollArea, Sense, Ui, UiBuilder};

use super::widgets::{self, bolt, bubble, cross, eye, full_on_hover, orb, put, quiet_chip, quiet_chip_w, tile, warning, width, CARE_TEXT, GAP, NEUTRAL, PAD};
use super::{activity, connect, Cx, ACCENT};
use crate::glass::{self, rgba, text2, white, Mat, Rgb, TEXT};
use crate::mcp::{Access, McpHub, McpView, Status};
use crate::netui::widgets::{panel, RADIUS};
use crate::win;

const WIDE: f32 = 900.0;
const HERO_H: f32 = 104.0;
const ORB: f32 = 64.0;
/// An app counts as at work until this long after its last call (like the light on the tab).
const BUSY: Duration = Duration::from_millis(2500);

#[derive(Default)]
pub struct PageUi {
    connect: connect::ConnectUi,
    log: activity::LogUi,
    settle: Settle,
}

/// Clicks on things that change what is under the pointer: a chip goes away and the next one takes its place,
/// "Connect" becomes "Disconnect", "New key" asks for a second click. The rest of a double-click, or a key that is
/// held down, must not hit the new thing.
#[derive(Default)]
pub struct Settle(Option<f64>);

impl Settle {
    pub fn takes(&mut self, resp: &Response) -> bool {
        if !resp.clicked() {
            return false;
        }
        let soon = win::double_click_secs().clamp(0.45, 1.0) as f64;
        let held = |e: &Event| matches!(e, Event::Key { key: Key::Space | Key::Enter, pressed: true, repeat: true, .. });
        let (now, held) = resp.ctx.input(|i| (i.time, i.events.iter().any(held)));
        let rest = held || resp.double_clicked() || resp.triple_clicked() || self.0.is_some_and(|t| now - t < soon);
        if !rest {
            self.0 = Some(now);
        }
        !rest
    }
}

pub fn show(ui: &mut Ui, area: Rect, st: &mut PageUi, cx: &mut Cx) {
    // Minimized, the window is tiny: laid out for that, everything would glide back into place when it returns.
    if ui.ctx().input(|i| i.viewport().minimized) == Some(true) {
        return;
    }
    wake(ui.ctx(), cx.view);
    if area.width() >= WIDE {
        let hero_r = Rect::from_min_size(area.min, vec2(area.width(), HERO_H));
        hero(ui, hero_r, cx);
        let top = hero_r.bottom() + GAP;
        let left_w = (area.width() * 0.44).clamp(400.0, 620.0).round();
        let left = Rect::from_min_max(pos2(area.left(), top), pos2(area.left() + left_w, area.bottom()));
        let log = Rect::from_min_max(pos2(left.right() + GAP, top), area.max);
        let list = connect::plan(ui, left_w, &mut st.connect, cx);
        let may = AccessPlan::new(ui.painter(), left_w, cx.view);
        let may_h = glide(ui.ctx(), "ai-access-h", may.h);
        if left.height() - may_h - GAP >= list.least() {
            left_column(ui, left, may_h, &may, &list, st, cx);
        } else {
            // Too low for both: the column scrolls, and the list is as long as it wants to be.
            scrolling(ui, left, "ai-left", may_h + GAP + list.height(), |ui, r| left_column(ui, r, may_h, &may, &list, st, cx));
        }
        activity::show(ui, log, true, &mut st.log, cx);
    } else {
        let w = area.width();
        let list = connect::plan(ui, w, &mut st.connect, cx);
        let may = AccessPlan::new(ui.painter(), w, cx.view);
        let may_h = glide(ui.ctx(), "ai-access-h", may.h);
        let list_h = glide(ui.ctx(), "ai-connect-h", list.height());
        let log_h = activity::height(cx.view);
        let total = HERO_H + GAP + may_h + GAP + list_h + GAP + log_h;
        scrolling(ui, area, "ai-page", total.max(area.height()), |ui, r| {
            hero(ui, Rect::from_min_size(r.min, vec2(w, HERO_H)), cx);
            let top = r.top() + HERO_H + GAP;
            left_column(ui, Rect::from_min_size(pos2(r.left(), top), vec2(w, may_h + GAP + list_h)), may_h, &may, &list, st, cx);
            let log = Rect::from_min_max(pos2(r.left(), top + may_h + GAP + list_h + GAP), pos2(r.left() + w, r.bottom()));
            activity::show(ui, log, false, &mut st.log, cx);
        });
    }
}

fn left_column(ui: &mut Ui, r: Rect, may_h: f32, may: &AccessPlan, list: &connect::Plan, st: &mut PageUi, cx: &mut Cx) {
    let upper = Rect::from_min_size(r.min, vec2(r.width(), may_h));
    access(ui, upper, may, &mut st.settle, cx);
    connect::show(ui, Rect::from_min_max(pos2(r.left(), upper.bottom() + GAP), r.max), list, &mut st.connect, &mut st.settle, cx);
}

/// A vertical scroll area over `r` with content `h` high.
fn scrolling(ui: &mut Ui, r: Rect, id: &str, h: f32, content: impl FnOnce(&mut Ui, Rect)) {
    ui.scope_builder(UiBuilder::new().max_rect(r), |ui| {
        ScrollArea::vertical().id_salt(id).auto_shrink([false, false]).show(ui, |ui| {
            let (all, _) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::hover());
            content(ui, all);
        });
    });
}

/// A height that glides to its new value, so the panels below it do, too.
fn glide(ctx: &Context, id: &str, h: f32) -> f32 {
    ctx.animate_value_with_time(Id::new(id), h, 0.18)
}

/// Times pass and lights go out without anything else happening: when to paint the page again.
fn wake(ctx: &Context, v: &McpView) {
    if let Some(left) = v.last_call.filter(|_| v.running == 0).and_then(|t| BUSY.checked_sub(t.elapsed())) {
        ctx.request_repaint_after(left + Duration::from_millis(20));
    }
    let now = win::now_unix();
    let newest = v.log.front().map(|e| now.saturating_sub(e.at)).into_iter().chain(v.clients.first().map(|c| c.last.elapsed().as_secs())).min();
    if let Some(age) = newest {
        // A bit over a second: at the usual refresh speed the samples paint the page anyway.
        ctx.request_repaint_after(if age < 60 { Duration::from_millis(1050) } else { Duration::from_secs(30) });
    }
}

// ------------------------------------------------------------------ hero

/// The app that is at work: one of its calls is running or has just ended.
fn at_work(v: &McpView) -> Option<&str> {
    let now = v.running > 0 || v.last_call.is_some_and(|t| t.elapsed() < BUSY);
    let on = matches!(v.status, Status::On { .. });
    v.clients.first().filter(|_| now && on).map(|c| c.name.as_str())
}

struct Words {
    status: String,
    color: Rgb,
    title: &'static str,
    line: String,
}

/// What the hero says.
fn words(v: &McpView) -> Words {
    let open = "Your AI can use Glassbox";
    let may = match v.access {
        Access::Look => "It can look at everything here, but it can\u{2019}t change anything.",
        Access::Ask => "It sees what you see here, and asks you before it changes your PC.",
        Access::Full if McpHub::asks_anyway(v) => "It can do everything you can do here. Glassbox runs as administrator, so it still asks.",
        Access::Full => "It can do everything you can do here, without asking.",
    };
    let (status, color, title, line) = match &v.status {
        Status::On { .. } => (at_work(v).map_or("On".into(), |n| format!("{n} is at work")), glass::GREEN, open, may.into()),
        Status::Starting => ("Starting\u{2026}".into(), NEUTRAL, open, may.into()),
        Status::Elsewhere => ("On in another window".into(), glass::ORANGE, "Another Glassbox is serving your AI", "This window takes over when you close the other one.".into()),
        Status::Failed(why) => {
            let why = why.trim_end_matches('.');
            ("Couldn\u{2019}t start".into(), glass::RED, "AI apps can\u{2019}t connect right now", format!("{why}. Glassbox keeps trying."))
        }
        Status::Off => ("Off".into(), NEUTRAL, "AI access is off", "AI apps can\u{2019}t see or do anything here.".into()),
    };
    Words { status, color, title, line }
}

fn hero(ui: &mut Ui, r: Rect, cx: &mut Cx) {
    let v = cx.view;
    let w = words(v);
    let ctx = ui.ctx().clone();
    let ready = matches!(v.status, Status::On { .. } | Status::Starting);
    let k = |id: &str, on: bool| glass::spring(&ctx, Id::new(id), if on { 1.0 } else { 0.0 }).0.clamp(0.0, 1.0);
    let lit = k("ai-lit", ready);
    let busy = k("ai-busy", at_work(v).is_some());
    let p = ui.painter().clone();
    let orb_c = pos2(r.left() + 22.0 + ORB / 2.0, r.center().y);

    // Lit from inside by the orb, or by the color of what is wrong.
    let (tint, glow) = match v.status {
        Status::Elsewhere | Status::Failed(_) => (w.color, 0.5),
        _ => (ACCENT, lit * (0.7 + 0.5 * busy)),
    };
    glass::material(
        &p,
        r,
        RADIUS,
        &Mat {
            edge_tint: Some((tint, 0.38 * glow)),
            band_strength: 1.0 + 0.25 * glow,
            spill: Some((orb_c, rgba(tint, (58.0 * glow) as u8), r.width().min(900.0) * 0.8)),
            ..Mat::default()
        },
    );
    orb(&p, orb_c, ORB, lit, busy);

    let sw = Rect::from_center_size(pos2(r.right() - 24.0 - 34.0, r.center().y), vec2(68.0, 36.0));
    if widgets::switch(ui, Id::new("ai-on"), sw, v.on) {
        cx.hub.set_on(!v.on);
    }

    let mut chips = vec!["Only on this PC".to_owned()];
    if let Status::On { port } = v.status {
        chips.push(format!("Port {port}"));
    }
    let chips_w = chips.iter().map(|c| quiet_chip_w(&p, c)).sum::<f32>() + 6.0 * (chips.len() - 1) as f32;
    let chips_l = sw.left() - 22.0 - chips_w;
    let mut x = chips_l;
    for c in &chips {
        x = quiet_chip(&p, pos2(x, r.center().y), c).right() + 6.0;
    }

    // Three lines beside the orb. The chips are level with the title, so only the title has to end before them.
    let x = orb_c.x + ORB / 2.0 + 20.0;
    let room = sw.left() - 22.0 - x;
    let sc = if w.color == NEUTRAL { text2() } else { glass::lerp_color(rgba(w.color, 255), Color32::WHITE, 0.35) };
    let status = glass::elided(&p, &w.status, room - 14.0, glass::font_sb(12.5), sc);
    let title = glass::elided(&p, w.title, chips_l - 14.0 - x, glass::font_sb(22.0), TEXT);
    let line = glass::wrapped(&p, &w.line, room, glass::font(12.5), text2(), 2);
    let (hs, ht, hl) = (status.size().y, title.size().y, line.size().y);
    let top = r.center().y - (hs + ht + hl + 3.0) / 2.0;
    widgets::dot(&p, pos2(x + 4.0, top + hs / 2.0 + 0.5), w.color);
    p.galley(pos2(x + 14.0, top), status, sc);
    p.galley(pos2(x - 1.0, top + hs + 1.0), title, TEXT);
    let lr = Rect::from_min_size(pos2(x, top + hs + ht + 3.0), line.size());
    p.galley(lr.min, line.clone(), text2());
    full_on_hover(ui, lr, Id::new("ai-hero-line"), &line, &w.line);
}

// ------------------------------------------------------------------ what AI apps may do

fn about(a: Access) -> &'static str {
    match a {
        Access::Look => "AI apps can read what Glassbox shows. They can\u{2019}t change anything, not even the page you\u{2019}re on.",
        Access::Ask => "Reading is free. Before ending a process, deleting files or opening something, Glassbox asks you.",
        Access::Full => "Everything you can do here, without asking. For AI apps you trust to act on their own.",
    }
}

const TILE: f32 = 34.0;
const SEG_TOP: f32 = 44.0;
const SEG_H: f32 = 31.0;
const CHIP_H: f32 = 25.0;

/// The panel's content, laid out for its width.
struct AccessPlan {
    text: Arc<Galley>,
    admin: Option<Arc<Galley>>,
    /// The chips of what was always allowed, relative to the panel.
    chips: Vec<Rect>,
    /// Bottom of the description.
    mid: f32,
    h: f32,
}

impl AccessPlan {
    fn new(p: &Painter, w: f32, v: &McpView) -> Self {
        let most = w - 2.0 * PAD;
        let text_w = most - TILE - 13.0;
        let text = glass::wrapped(p, about(v.access), text_w, glass::font(12.5), text2(), 4);
        let admin = McpHub::asks_anyway(v).then(|| glass::wrapped(p, "Glassbox runs as administrator, so it asks you anyway.", text_w - 18.0, glass::font(12.5), CARE_TEXT, 3));
        let text_h = text.size().y + admin.as_ref().map_or(0.0, |a| a.size().y + 4.0);
        let mid = SEG_TOP + SEG_H + 12.0 + text_h.max(TILE);
        let mut h = mid + 15.0;
        let mut chips = Vec::new();
        if !v.grants.is_empty() {
            let widths: Vec<f32> = v.grants.iter().map(|g| (width(p, &grant_text(g), glass::font_sb(12.0)) + 12.0 + 26.0).min(most)).collect();
            let mut y = mid + 12.0 + 13.0 + 7.0;
            for row in activity::flow(&widths, most, 6.0) {
                let mut x = PAD;
                for i in row {
                    chips.push(Rect::from_min_size(pos2(x, y), vec2(widths[i], CHIP_H)));
                    x += widths[i] + 6.0;
                }
                y += CHIP_H + 6.0;
            }
            h = y - 6.0 + 15.0;
        }
        AccessPlan { text, admin, chips, mid, h }
    }
}

fn grant_text(g: &crate::mcp::Grant) -> String {
    format!("{}: {}", g.client, g.what)
}

fn access(ui: &mut Ui, r: Rect, plan: &AccessPlan, settle: &mut Settle, cx: &mut Cx) {
    let v = cx.view;
    panel(ui.painter(), r);
    // While the panel's height glides, what doesn't fit yet stays inside.
    let clip = ui.clip_rect().intersect(r);
    let p = ui.painter().with_clip_rect(clip);
    widgets::heading(&p, r, "What AI apps may do", None);

    let mut i = Access::ALL.iter().position(|a| *a == v.access).unwrap_or(0);
    let seg = Rect::from_min_size(pos2(r.left() + PAD, r.top() + SEG_TOP), vec2(r.width() - 2.0 * PAD, SEG_H));
    if glass::segmented(ui, Id::new("ai-access"), seg, &Access::ALL.map(Access::label), &mut i) {
        cx.hub.set_access(Access::ALL[i]);
    }

    // The description fades in when it changes.
    let at = ui.ctx().animate_value_with_time(Id::new("ai-access-at"), i as f32, 0.22);
    let mut fade = p.clone();
    fade.multiply_opacity((1.0 - (at - i as f32).abs()).clamp(0.0, 1.0).powi(2));
    let (color, glyph): (Rgb, fn(&Painter, Pos2, Color32)) = match v.access {
        Access::Look => (glass::BLUE, eye),
        Access::Ask => (ACCENT, bubble),
        Access::Full => (glass::ORANGE, bolt),
    };
    let top = seg.bottom() + 12.0;
    let mid = r.top() + plan.mid;
    let t = Rect::from_min_size(pos2(seg.left(), top + ((mid - top - TILE) / 2.0).max(0.0)), vec2(TILE, TILE));
    tile(&fade, t, color, glyph);
    let x = t.right() + 13.0;
    let text_h = plan.text.size().y + plan.admin.as_ref().map_or(0.0, |a| a.size().y + 4.0);
    let y = (top + mid - text_h) / 2.0;
    fade.galley(pos2(x, y), plan.text.clone(), text2());
    if let Some(a) = &plan.admin {
        let y = y + plan.text.size().y + 4.0;
        warning(&fade, pos2(x + 6.0, y + 8.5), 6.0, CARE_TEXT);
        fade.galley(pos2(x + 18.0, y), a.clone(), CARE_TEXT);
    }

    if plan.chips.is_empty() {
        return;
    }
    glass::caps(&p, pos2(seg.left(), mid + 12.0), "Allowed until you close Glassbox", text2());
    for (g, c) in v.grants.iter().zip(&plan.chips) {
        let c = c.translate(r.min.to_vec2());
        let id = Id::new(("ai-grant", &g.client, g.what));
        let x_r = Rect::from_min_max(pos2(c.right() - 28.0, c.top()), c.max);
        let resp = ui.interact(x_r.intersect(clip), id, Sense::click());
        let hot = resp.hovered();
        glass::capsule(&p, c, if hot { 0.25 } else { 0.0 }, Some((glass::ORANGE, 0.16)));
        let full = grant_text(g);
        let text = glass::elided(&p, &full, c.width() - 12.0 - 26.0 + 1.0, glass::font_sb(12.0), white(230));
        let tr = put(&p, c.left() + 12.0, c.center().y - 0.5, text.clone(), white(230));
        full_on_hover(ui, tr, id.with("text"), &text, &full);
        let xc = pos2(c.right() - 14.5, c.center().y);
        if hot {
            p.circle_filled(xc, 8.0, white(if resp.is_pointer_button_down_on() { 60 } else { 34 }));
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        cross(&p, xc, 3.1, if hot { TEXT } else { white(170) });
        if settle.takes(&resp) {
            cx.hub.revoke(g);
            ui.ctx().request_repaint();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::Client;
    use std::time::Instant;
    use super::widgets::headless::Window;

    /// The demo's hub. Its workers sleep: nothing they feed is on screen.
    fn demo(ctx: &Context) -> McpHub {
        let ctl = crate::collector::Control { interval_ms: 1000.into(), refresh_now: false.into(), live: Default::default() };
        let (net, stor, gpu) = (crate::net::NetHub::new(ctx), crate::storage::StorHub::new(ctx), crate::gpu::GpuHub::new(ctx));
        McpHub::demo(ctx, crate::mcp::Backend { ctl: Arc::new(ctl), net, stor, gpu, hwnd: None, admin: false })
    }

    /// Every state at every kind of size, with names and reasons as long as they get: it lays out, and then rests.
    #[test]
    fn it_holds_in_every_state_and_comes_to_rest() {
        let mut w = Window::new();
        let hub = demo(&w.ctx);
        let plain = (*hub.view()).clone();
        let mut long = plain.clone();
        let name = "My Very Long Internal Automation Agent 1";
        long.clients.iter_mut().for_each(|c| c.name = name.into());
        for (i, e) in long.log.iter_mut().enumerate() {
            (e.client, e.text, e.times) = (name.into(), r"Looked into C:\Users\alex\AppData\Local\".repeat(4), i as u32 * 50);
        }
        for _ in 0..4 {
            long.log.extend(long.log.clone());
        }
        long.grants = vec![long.grants[0].clone(); 9];
        long.grants.iter_mut().enumerate().for_each(|(i, g)| g.client = name[..name.len() - 4 * i].into());
        long.admin = true;
        let nobody = McpView { on: true, status: Status::On { port: 1 }, ..Default::default() };
        let failed = Status::Failed("An attempt was made to use a port in a way that its access permissions forbid (os error 10013), and then some more of the same".into());
        for v in [plain, long, nobody] {
            for size in [vec2(748.0, 452.0), vec2(900.0, 452.0), vec2(1168.0, 712.0), vec2(2168.0, 1132.0)] {
                for status in [Status::On { port: 65_535 }, Status::Off, Status::Starting, Status::Elsewhere, failed.clone()] {
                    for access in Access::ALL {
                        let v = McpView { status: status.clone(), access, ..v.clone() };
                        let mut st = PageUi::default();
                        w.size = size;
                        let mut page = |ui: &mut Ui| {
                            let mut toasts = Vec::new();
                            show(ui, ui.max_rect(), &mut st, &mut Cx { hub: &hub, view: &v, toasts: &mut toasts });
                            assert!(toasts.is_empty());
                        };
                        w.frame(0.1, vec![], &mut page);
                        for _ in 0..90 {
                            w.frame(1.0 / 60.0, vec![], &mut page);
                        }
                        let sw = w.ctx.read_response(Id::new("ai-on")).expect("the switch").rect;
                        assert!(Rect::from_min_size(Pos2::ZERO, size).contains_rect(sw));
                        assert!(w.rest > Duration::from_millis(900), "{size:?} {status:?} {access:?} paints again after {:?}", w.rest);
                    }
                }
            }
        }
    }

    fn view(status: Status, access: Access) -> McpView {
        McpView { on: status != Status::Off, status, access, ..Default::default() }
    }

    #[test]
    fn the_hero_says_how_things_are() {
        let on = || Status::On { port: 4527 };
        let said = |v: &McpView| {
            let w = words(v);
            (w.status, w.title, w.line)
        };
        let s = said(&view(on(), Access::Ask));
        assert_eq!(s, ("On".into(), "Your AI can use Glassbox", "It sees what you see here, and asks you before it changes your PC.".into()));
        assert_eq!(said(&view(Status::Starting, Access::Look)).0, "Starting\u{2026}");
        assert_eq!(said(&view(on(), Access::Look)).2, "It can look at everything here, but it can\u{2019}t change anything.");
        assert_eq!(said(&view(on(), Access::Full)).2, "It can do everything you can do here, without asking.");
        let admin = McpView { admin: true, ..view(on(), Access::Full) };
        assert_eq!(said(&admin).2, "It can do everything you can do here. Glassbox runs as administrator, so it still asks.");
        let failed = view(Status::Failed("No free port was found on this PC.".into()), Access::Ask);
        assert_eq!(said(&failed), ("Couldn\u{2019}t start".into(), "AI apps can\u{2019}t connect right now", "No free port was found on this PC. Glassbox keeps trying.".into()));
        assert_eq!(said(&view(Status::Elsewhere, Access::Ask)).1, "Another Glassbox is serving your AI");
        assert_eq!(said(&view(Status::Off, Access::Ask)), ("Off".into(), "AI access is off", "AI apps can\u{2019}t see or do anything here.".into()));
    }

    #[test]
    fn the_rest_of_a_double_click_hits_nothing() {
        let mut w = Window::new();
        let mut settle = Settle::default();
        let at = pos2(50.0, 50.0);
        let r = Rect::from_center_size(at, vec2(60.0, 20.0));
        let mut chip = |ui: &mut Ui| settle.takes(&ui.interact(r, Id::new("chip"), Sense::click()));
        w.frame(0.1, vec![], &mut chip);
        assert!(w.click(1.0, at, &mut chip));
        assert!(!w.click(0.1, at, &mut chip), "a quick second click");
        assert!(!w.click(0.2, at, &mut chip), "a third");
        assert!(w.click(1.2, at, &mut chip), "a click of its own");
        // A key that is held down on the button.
        w.ctx.memory_mut(|m| m.request_focus(Id::new("chip")));
        w.frame(2.0, vec![], &mut chip);
        assert!(w.key(2.0, Key::Enter, &mut chip));
        assert!((0..60).all(|_| !w.key(0.03, Key::Enter, &mut chip)));
    }

    #[test]
    fn an_app_is_at_work_while_it_calls_and_a_moment_after() {
        let client = |name: &str| Client { name: name.into(), program: None, last: Instant::now(), calls: 1 };
        let mut v = McpView { clients: vec![client("Claude Code"), client("Codex")], ..view(Status::On { port: 1 }, Access::Ask) };
        assert_eq!(at_work(&v), None);
        v.running = 1;
        assert_eq!((at_work(&v), words(&v).status), (Some("Claude Code"), "Claude Code is at work".into()));
        v.running = 0;
        v.last_call = Some(Instant::now());
        assert_eq!(at_work(&v), Some("Claude Code"));
        v.last_call = Instant::now().checked_sub(BUSY);
        assert_eq!(at_work(&v), None);
        // Switched off in the middle of a call.
        (v.running, v.status) = (1, Status::Off);
        assert_eq!(at_work(&v), None);
    }
}
