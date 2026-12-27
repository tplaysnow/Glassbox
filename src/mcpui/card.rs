//! The card that asks the user when an AI app wants to change something. It slides down under the title bar, over
//! any tab, one request at a time, oldest first; the rest of the window stays usable.
//!
//! It is a safety device: an answer has to be a click the user meant for it. [`Guard`] decides which clicks count.
//! Keys never answer, and nothing under the card gets the pointer, also not for a moment after it has gone.

use std::sync::Arc;
use std::time::Duration;

use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{pos2, vec2, Align2, Area, Color32, Context, Event, Galley, Id, LayerId, Order, Painter, PointerButton, Pos2, Rect, Response, ScrollArea, Sense, Ui, UiBuilder};

use super::widgets::{self, full_on_hover, put, quiet_chip, quiet_chip_w, quote, shorten, sparkle_tile, warning, width, BAD_TEXT, CARE_TEXT};
use super::ACCENT;
use crate::glass::{self, rgba, text2, text3, white, Mat, Rgb, Tone, TEXT};
use crate::mcp::{Answer, Cost, Request};
use crate::win;

/// The buttons wait this long after a request came up, so a click that was meant for something else can't allow it.
const WAIT: f32 = 0.6;
/// A press this soon after the window came to the front is the click that brought it there, on a card in plain view.
const FRONT: f32 = 0.15;

const W: f32 = 520.0;
/// From the top of the window: the title bar and a little air.
const TOP: f32 = 48.0 + 10.0;
const PAD: f32 = 22.0;
const RADIUS: f32 = 26.0;
const TILE: f32 = 44.0;
const TEXT_X: f32 = PAD + TILE + 14.0;
const ITEM: f32 = 24.0;
const BUTTON_H: f32 = 36.0;
/// The card's area is this much larger than the card on every side.
const MARGIN: f32 = 8.0;
/// How far the next requests show below the front one.
const STACK: f32 = 9.0;
/// Time for one request to take the place of another.
const TURN: f64 = 0.30;

// ------------------------------------------------------------------ which clicks count

/// Decides which clicks may answer a request: only presses that began at least [`WAIT`] after this very request
/// came up, and never the second half of a double-click.
///
/// Time counts in painted frames of at most 0.1 s each. While the window hangs, or is minimized, nobody can read
/// the card, so that time doesn't count.
#[derive(Default)]
struct Guard {
    /// The request on screen, and how long it has been there.
    id: Option<u64>,
    up: f32,
    focused: bool,
    /// The window came to the front this long ago; None when that was before this request, or is long over.
    front: Option<f32>,
    /// The last press that may turn out to be the first half of a double-click.
    first: Option<(f64, Pos2)>,
    /// The request that the press going on right now may answer.
    press: Option<u64>,
}

impl Guard {
    /// The primary button went down. Comes before [`Guard::frame`]: what the user saw is the last frame.
    fn press(&mut self, now: f64, at: Pos2, double: f64) {
        let second = self.first.is_some_and(|(t, q)| now - t < double && q.distance(at) < 12.0);
        self.first = (!second).then_some((now, at));
        self.press = self.id.filter(|id| !second && self.ready(*id));
    }

    /// One frame with request `id` on screen (None: there is none, or the window is minimized), `dt` after the last.
    fn frame(&mut self, id: Option<u64>, dt: f32, focused: bool) {
        let dt = dt.clamp(0.0, 0.1);
        if id == self.id {
            self.up += dt;
            self.front = if focused && !self.focused { Some(0.0) } else { self.front.map(|f| f + dt).filter(|f| *f < WAIT) };
        } else {
            (self.id, self.up, self.front, self.press) = (id, 0.0, None, None);
        }
        self.focused = focused;
    }

    /// A press on a button of request `id` would count now.
    fn ready(&self, id: u64) -> bool {
        self.id == Some(id) && self.up >= WAIT && self.front.is_none_or(|f| f < FRONT)
    }

    /// The buttons react: they are ready, or in the middle of a press that counts.
    fn reacts(&self, id: u64) -> bool {
        self.ready(id) || self.press == Some(id)
    }

    /// A click on a button of request `id` is complete. True once, if its press counted.
    fn takes(&mut self, id: u64) -> bool {
        self.press.take() == Some(id) && self.id == Some(id)
    }
}

// ------------------------------------------------------------------ the card

#[derive(Default)]
pub struct CardUi {
    guard: Guard,
    /// Time of the last frame.
    last: f64,
    /// The request on the card, kept until the card has faded out.
    shown: Option<Request>,
    waiting: usize,
    /// The one before it, and when they changed places.
    before: Option<Request>,
    turned: f64,
    /// Bumped each time the card comes up, so its height starts fresh.
    round: u64,
    /// Where the card was, and until when that place keeps the pointer to itself: the rest of a double-click on
    /// "Allow" must not reach what was under it.
    shield: Option<(Rect, f64)>,
}

/// Paints the card for the first of `requests`, if there is one, and returns the user's answer to it.
pub fn show(ctx: &Context, full: Rect, st: &mut CardUi, requests: &[Request]) -> Option<(u64, Answer)> {
    let (now, minimized, focused) = ctx.input(|i| (i.time, i.viewport().minimized == Some(true), i.viewport().focused.unwrap_or(true)));
    let double = win::double_click_secs().clamp(0.3, 1.0) as f64;
    ctx.input(|i| {
        for e in &i.events {
            if let Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, .. } = e {
                st.guard.press(now, *pos, double);
            }
        }
    });
    let seen = !minimized && full.width() > 300.0 && full.height() > 300.0;
    let front = requests.first().filter(|_| seen);
    st.guard.frame(front.map(|r| r.id), (now - st.last) as f32, focused);
    st.last = now;
    let id = Id::new("ai-request");
    if !seen {
        // It comes up again, and its buttons wait again, when there is somebody to see it.
        (st.shown, st.before, st.shield) = (None, None, None);
        return None;
    }
    if let Some(r) = front {
        st.waiting = requests.len();
        if st.shown.is_none() {
            ctx.data_mut(|d| d.insert_temp(id.with("in"), (0.0f32, 0.0f32)));
            (st.before, st.turned) = (None, f64::MIN);
            st.round += 1;
        }
        if st.shown.as_ref().is_none_or(|s| s.id != r.id) {
            st.before = st.shown.replace(r.clone());
            if st.before.is_some() {
                st.turned = now;
            }
        }
    }

    let mut answer = None;
    if let Some(r) = &st.shown {
        let (t, _) = glass::spring(ctx, id.with("in"), if front.is_some() { 1.0 } else { 0.0 });
        if front.is_none() && t < 0.04 {
            glass::forget_spring(ctx, id.with("in"));
            (st.shown, st.before) = (None, None);
        } else {
            let turn = ((now - st.turned) / TURN).clamp(0.0, 1.0) as f32;
            if turn >= 1.0 {
                st.before = None;
            } else {
                ctx.request_repaint();
            }
            let scene = Scene { full, id, t, turn, live: front.is_some(), waiting: st.waiting, round: st.round };
            let (outer, a) = scene.paint(ctx, r, st.before.as_ref(), &mut st.guard);
            answer = a.map(|a| (r.id, a));
            st.shield = Some((outer, now + double.max(0.45)));
        }
    }
    if let Some((r, until)) = st.shield.filter(|_| st.shown.is_none()) {
        if now < until {
            Area::new(id).order(Order::Foreground).fixed_pos(r.min).constrain(false).show(ctx, |ui| {
                ui.allocate_exact_size(r.size(), Sense::click_and_drag());
            });
            ctx.request_repaint_after(Duration::from_secs_f64(until - now + 0.01));
        } else {
            st.shield = None;
        }
    }
    if front.is_some_and(|r| !st.guard.ready(r.id)) {
        ctx.request_repaint_after(Duration::from_millis(30));
    }
    if ctx.input(|i| !i.pointer.primary_down()) {
        st.guard.press = None;
    }
    answer
}

/// One frame of the card.
struct Scene {
    full: Rect,
    id: Id,
    /// 0 = hidden, 1 = in place (and a little beyond, while it springs).
    t: f32,
    /// How far this request has taken the place of the one before, 0..1.
    turn: f32,
    /// It still waits for an answer; otherwise it is on its way out.
    live: bool,
    waiting: usize,
    round: u64,
}

fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

impl Scene {
    fn paint(&self, ctx: &Context, r: &Request, before: Option<&Request>, guard: &mut Guard) -> (Rect, Option<Answer>) {
        let (full, id) = (self.full, self.id);
        let w = W.min(full.width() - 48.0).round();
        // Room for the requests behind it, too.
        let most = full.height() - TOP - if self.waiting > 1 { 14.0 + 2.0 * STACK } else { 18.0 };
        let measure = ctx.layer_painter(LayerId::new(Order::Foreground, id));
        let of = (self.waiting > 1).then_some(self.waiting);
        let plan = Plan::new(&measure, r, w, most, of);
        let (h, _) = glass::spring(ctx, id.with(("h", self.round)), plan.h);
        let stack = ctx.animate_value_with_time(id.with("stack"), self.waiting.saturating_sub(1).min(2) as f32, 0.2);
        let at = pos2((full.center().x - w / 2.0).round(), full.top() + TOP - (1.0 - self.t) * 30.0);
        // (Not over the window's lower edge, which resizes it.)
        let outer = vec2(w + 2.0 * MARGIN, (h + 2.0 * MARGIN + stack * STACK).min(full.bottom() - 7.0 - (at.y - MARGIN)));
        let layer = LayerId::new(Order::Foreground, id);
        let out = Area::new(id).order(Order::Foreground).fixed_pos(at - vec2(MARGIN, MARGIN)).constrain(false).show(ctx, |ui| {
            let alpha = smooth(self.t * 1.25 - 0.05);
            ui.set_opacity(alpha);
            // The whole area takes the pointer, so nothing under it does. (Larger than the card: egui helps with
            // clicks that just miss a button, also with those on the page beside the card.)
            let (outer, _) = ui.allocate_exact_size(outer, Sense::click_and_drag());
            if !self.live {
                ui.disable();
                ui.set_opacity(alpha);
            }
            let card = Rect::from_min_size(outer.min + vec2(MARGIN, MARGIN), vec2(w, h));
            for i in [2, 1] {
                let k = (stack - (i - 1) as f32).clamp(0.0, 1.0);
                if k > 0.01 {
                    behind(ui.painter(), card, i, k);
                }
            }
            let tone = if matches!(r.cost, Cost::Permanent(_)) { glass::RED } else { ACCENT };
            body(ui.painter(), card, tone);

            let mut answer = None;
            if let Some(b) = before {
                let gone = smooth(self.turn * 2.6);
                let old = Plan::new(&measure, b, w, most, Some(self.waiting + 1));
                layer_of(ui, card, alpha * (1.0 - gone), vec2(0.0, -7.0 * gone), |ui, card| {
                    ui.disable();
                    ui.set_opacity(alpha * (1.0 - gone));
                    old.paint(ui, card, b, 1.0, false, guard);
                });
            }
            let come = if before.is_some() { smooth((self.turn - 0.25) / 0.6) } else { 1.0 };
            let lit = ctx.animate_bool_with_time(id.with(("lit", r.id)), guard.reacts(r.id), 0.14);
            layer_of(ui, card, alpha * come, vec2(0.0, 9.0 * (1.0 - come)), |ui, card| {
                answer = plan.paint(ui, card, r, lit, self.live, guard);
            });
            (outer, answer)
        });
        // Above the Appearance popover, also when that was clicked last.
        ctx.move_to_top(layer);
        out.inner
    }
}

/// Paints into a part of the card of its own: clipped to the card, faded and moved.
fn layer_of(ui: &mut Ui, card: Rect, alpha: f32, by: egui::Vec2, f: impl FnOnce(&mut Ui, Rect)) {
    if alpha <= 0.004 {
        return;
    }
    ui.scope_builder(UiBuilder::new().max_rect(card), |ui| {
        ui.set_clip_rect(card.intersect(ui.clip_rect()));
        ui.set_opacity(alpha);
        f(ui, card.translate(by));
    });
}

/// The edge of a request that waits behind the front one.
fn behind(p: &Painter, card: Rect, i: usize, k: f32) {
    let n = i as f32;
    let r = Rect::from_min_max(card.min + vec2(15.0 * n, 40.0), card.max + vec2(-15.0 * n, STACK * n * k));
    let mut p = p.clone();
    p.multiply_opacity(k);
    glass::shadow(&p, r, RADIUS - 3.0, 22, 7, 80);
    let light = if i == 1 { Color32::from_rgb(62, 55, 88) } else { Color32::from_rgb(47, 43, 68) };
    glass::gradient_rrect(&p, r, RADIUS - 3.0, Color32::from_rgb(34, 32, 50), light);
    glass::rim_tinted(&p, r, RADIUS - 3.0, 1.1, Some((ACCENT, 0.35)));
}

/// Much denser glass than the page's panels: nothing from under it may mix with what the user is asked.
fn body(p: &Painter, r: Rect, tone: Rgb) {
    glass::glow(p, r.shrink(6.0).translate(vec2(0.0, 6.0)), RADIUS, rgba(tone, 62), 54.0);
    glass::shadow(p, r, RADIUS, 50, 18, 120);
    glass::gradient_rrect(p, r, RADIUS, Color32::from_rgba_unmultiplied(37, 34, 56, 252), Color32::from_rgba_unmultiplied(23, 23, 36, 253));
    glass::material(
        p,
        r,
        RADIUS,
        &Mat {
            fill: (16, 6),
            edge_tint: Some((tone, 0.34)),
            band: 18.0,
            band_strength: 1.25,
            shadow: None,
            spot: 12,
            spill: Some((r.min + vec2(PAD + TILE / 2.0, PAD + TILE / 2.0), rgba(ACCENT, 40), r.width() * 0.62)),
            ..Mat::default()
        },
    );
}

// ------------------------------------------------------------------ what is on it

/// A request laid out for the card's width and the window's height. All positions are from the card's top left.
struct Plan {
    who: Arc<Galley>,
    program: Option<Arc<Galley>>,
    of: Option<String>,
    title: Arc<Galley>,
    detail: Option<Arc<Galley>>,
    title_y: f32,
    detail_y: f32,
    /// The list of things it would touch.
    items: Option<Rect>,
    words: Option<(Rect, Arc<Galley>)>,
    cost: Option<(Rect, Arc<Galley>, Rgb, Color32)>,
    buttons: Vec<(Rect, Answer)>,
    note_y: Option<f32>,
    h: f32,
}

const WANTS: &str = " wants to";

/// "Claude Code wants to": the name is the app's own, so it gives way when it is too long; the rest stays.
fn who(p: &Painter, name: &str, room: f32) -> Arc<Galley> {
    let tail_w = width(p, WANTS, glass::font(12.5));
    let name = glass::elided(p, name, (room - tail_w).max(40.0), glass::font_sb(12.5), TEXT);
    let shown: String = name.rows.iter().map(|r| r.text()).collect();
    let part = |font_id, color| TextFormat { font_id, color, ..Default::default() };
    let mut job = LayoutJob::default();
    job.append(&shown, 0.0, part(glass::font_sb(12.5), white(238)));
    job.append(WANTS, 0.0, part(glass::font(12.5), text2()));
    job.wrap = TextWrapping::no_max_width();
    p.layout_job(job)
}

/// An AI app's reason, in a voice of its own.
fn spoken(p: &Painter, reason: &str, w: f32, rows: usize) -> Arc<Galley> {
    glass::wrapped(p, &quote(reason), w, glass::font(13.0), Color32::from_rgb(222, 214, 240), rows)
}

impl Plan {
    fn new(p: &Painter, r: &Request, w: f32, most: f32, of: Option<usize>) -> Plan {
        // What gives way first in a low window: rows of the list (it scrolls), then lines of the reason and of the
        // detail (there in full on hover). The title and the cost always stay.
        let tries = [(4.5, 6, 3), (3.5, 6, 3), (2.5, 6, 3), (2.5, 4, 3), (2.5, 3, 2), (1.5, 3, 2), (1.5, 2, 1)];
        let mut plan = Self::with(p, r, w, of, tries[0]);
        for t in &tries[1..] {
            if plan.h <= most {
                break;
            }
            plan = Self::with(p, r, w, of, *t);
        }
        plan
    }

    fn with(p: &Painter, r: &Request, w: f32, of: Option<usize>, (list, reason, detail): (f32, usize, usize)) -> Plan {
        let of = of.map(|n| format!("1 of {n}"));
        let text_w = w - TEXT_X - PAD;
        let mut line_w = text_w - of.as_ref().map_or(0.0, |o| quiet_chip_w(p, o) + 10.0);
        let program = r.program.as_ref().map(|s| glass::elided(p, s, 150.0, glass::font(12.0), text3()));
        line_w -= program.as_ref().map_or(0.0, |g| g.size().x + 8.0);
        let who = who(p, &r.client, line_w);
        // A long title gets smaller type and a third line rather than losing its end.
        let title = glass::wrapped(p, &r.title, text_w, glass::font_sb(20.0), TEXT, 2);
        let title = if title.elided { glass::wrapped(p, &r.title, text_w, glass::font_sb(16.5), TEXT, 3) } else { title };
        let detail = (!r.detail.is_empty()).then(|| glass::wrapped(p, &r.detail, text_w, glass::font(12.5), text2(), detail));

        let mut y = 20.0 + who.size().y + 1.0;
        let title_y = y;
        y += title.size().y;
        let detail_y = y + 2.0;
        y = detail.as_ref().map_or(y, |g| detail_y + g.size().y).max(20.0 + TILE);

        let block = |y: f32, h: f32| Rect::from_min_size(pos2(PAD, y), vec2(w - 2.0 * PAD, h));
        let items = (!r.items.is_empty()).then(|| {
            let b = block(y + 14.0, (r.items.len() as f32).min(list) * ITEM + 10.0);
            y = b.bottom();
            b
        });
        let words = r.reason.as_ref().map(|s| {
            let g = spoken(p, s, w - 2.0 * PAD - 30.0, reason);
            let b = block(y + 14.0, g.size().y + 16.0);
            y = b.bottom();
            (b, g)
        });
        let cost = match &r.cost {
            Cost::Free => None,
            Cost::Care(what) => Some((what.clone(), glass::ORANGE, CARE_TEXT)),
            Cost::Permanent(what) => Some((format!("This can\u{2019}t be undone. {what}"), glass::RED, BAD_TEXT)),
        }
        .map(|(text, color, light)| {
            let g = glass::wrapped(p, &text, w - 2.0 * PAD - 52.0, glass::font_sb(12.5), light, 3);
            let b = block(y + if words.is_some() { 10.0 } else { 14.0 }, g.size().y + 16.0);
            y = b.bottom();
            (b, g, color, light)
        });

        y += 18.0;
        let answers: &[Answer] = if r.always { &[Answer::Deny, Answer::Always, Answer::Allow] } else { &[Answer::Deny, Answer::Allow] };
        let gap = 10.0;
        let bw = (w - 2.0 * PAD - gap * (answers.len() - 1) as f32) / answers.len() as f32;
        let buttons = answers.iter().enumerate().map(|(i, a)| (Rect::from_min_size(pos2(PAD + i as f32 * (bw + gap), y), vec2(bw, BUTTON_H)), *a)).collect();
        y += BUTTON_H;
        let note_y = r.always.then_some(y + 9.0);
        let h = (if r.always { y + 9.0 + 15.0 + 14.0 } else { y + PAD }).round();
        Plan { who, program, of, title, detail, title_y, detail_y, items, words, cost, buttons, note_y, h }
    }

    /// `lit`: 0 = the buttons are dimmed, 1 = they are ready.
    fn paint(&self, ui: &mut Ui, card: Rect, r: &Request, lit: f32, live: bool, guard: &mut Guard) -> Option<Answer> {
        let o = card.min.to_vec2();
        let id = Id::new(("ai-ask", r.id));
        let p = ui.painter().clone();
        sparkle_tile(&p, Rect::from_min_size(pos2(PAD, 21.0), vec2(TILE, TILE)).translate(o));

        let line_y = o.y + 20.0 + self.who.size().y / 2.0;
        let wr = put(&p, o.x + TEXT_X, line_y, self.who.clone(), TEXT);
        full_on_hover(ui, wr, id.with("who"), &self.who, &format!("{}{WANTS}", r.client));
        if let Some(g) = &self.program {
            let pr = put(&p, wr.right() + 8.0, line_y + 0.5, g.clone(), text3());
            full_on_hover(ui, pr, id.with("program"), g, r.program.as_deref().unwrap_or(""));
        }
        if let Some(of) = &self.of {
            let x = card.right() - PAD + 4.0 - quiet_chip_w(&p, of);
            quiet_chip(&p, pos2(x, line_y), of);
        }
        let tr = Rect::from_min_size(pos2(TEXT_X - 0.5, self.title_y) + o, self.title.size());
        p.galley(tr.min, self.title.clone(), TEXT);
        full_on_hover(ui, tr, id.with("title"), &self.title, &r.title);
        if let Some(g) = &self.detail {
            let dr = Rect::from_min_size(pos2(TEXT_X, self.detail_y) + o, g.size());
            p.galley(dr.min, g.clone(), text2());
            full_on_hover(ui, dr, id.with("detail"), g, &r.detail);
        }
        if let Some(b) = self.items {
            items(ui, b.translate(o), id.with("items"), &r.items);
        }
        if let (Some((b, g)), Some(reason)) = (&self.words, &r.reason) {
            let b = b.translate(o);
            glass::gradient_rrect(&p, b, 12.0, rgba(ACCENT, 30), rgba(ACCENT, 16));
            glass::rim_tinted(&p, b, 12.0, 0.28, Some((ACCENT, 0.5)));
            let bar = Rect::from_min_max(b.min + vec2(8.0, 8.0), pos2(b.left() + 11.0, b.bottom() - 8.0));
            p.rect_filled(bar, 1.5, rgba(glass::lerp_rgb(ACCENT, (255, 255, 255), 0.25), 235));
            let gr = Rect::from_min_size(b.min + vec2(20.0, 8.0), g.size());
            p.galley(gr.min, g.clone(), TEXT);
            full_on_hover(ui, b, id.with("reason"), g, &quote(reason));
        }
        if let Some((b, g, color, light)) = &self.cost {
            let b = b.translate(o);
            glass::gradient_rrect(&p, b, 12.0, rgba(*color, 40), rgba(*color, 24));
            glass::rim_tinted(&p, b, 12.0, 0.45, Some((*color, 0.6)));
            warning(&p, pos2(b.left() + 20.0, b.center().y - 0.5), 7.5, *light);
            p.galley(pos2(b.left() + 38.0, b.center().y - g.size().y / 2.0), g.clone(), *light);
        }
        if let Some(y) = self.note_y {
            p.text(pos2(card.center().x, o.y + y), Align2::CENTER_TOP, "Always allow lasts until you close Glassbox.", glass::font(11.5), widgets::small_print());
        }

        // A disabled button doesn't take the press at all: the card itself gets it, and the release later can't
        // become a click on the button.
        let mut row = ui.new_child(UiBuilder::new().max_rect(card));
        let alpha = ui.opacity() * (0.40 + 0.60 * lit);
        if !live || !guard.reacts(r.id) {
            row.disable();
        }
        row.set_opacity(alpha);
        let mut answer = None;
        for (b, a) in &self.buttons {
            let (label, tone, strong) = match a {
                Answer::Deny => ("Don\u{2019}t allow", Tone::Glass, false),
                Answer::Always => ("Always allow", Tone::Glass, false),
                Answer::Allow if matches!(r.cost, Cost::Permanent(_)) => ("Allow", Tone::Danger, true),
                Answer::Allow => ("Allow", Tone::Accent, true),
            };
            let resp = glass::pill_button(&mut row, id.with(label), b.translate(o), label, tone, strong);
            if live && clicked(&resp) && guard.takes(r.id) {
                answer = Some(*a);
            }
        }
        answer
    }
}

/// A single click with the pointer. Not Space or Enter on a button that got the focus somehow.
fn clicked(resp: &Response) -> bool {
    resp.clicked_by(PointerButton::Primary) && !resp.double_clicked() && !resp.triple_clicked()
}

/// The things a request is about: a small list that scrolls, each line cut in the middle and whole on hover.
fn items(ui: &mut Ui, r: Rect, id: Id, items: &[String]) {
    let p = ui.painter().clone();
    p.rect_filled(r, 12.0, Color32::from_black_alpha(58));
    glass::rim(&p, r, 12.0, 0.30);
    let inner = Rect::from_min_max(r.min + vec2(0.0, 1.0), r.max - vec2(0.0, 1.0));
    ui.scope_builder(UiBuilder::new().max_rect(inner), |ui| {
        ScrollArea::vertical().id_salt(id).auto_shrink([false, false]).show(ui, |ui| {
            let (all, _) = ui.allocate_exact_size(vec2(inner.width(), items.len() as f32 * ITEM + 8.0), Sense::hover());
            for (i, text) in items.iter().enumerate() {
                let row = Rect::from_min_size(pos2(all.left(), all.top() + 4.0 + i as f32 * ITEM), vec2(all.width(), ITEM));
                if !ui.is_rect_visible(row) {
                    continue;
                }
                let mut p = ui.painter().clone();
                p.multiply_opacity(widgets::in_view(row, ui.clip_rect()));
                let p = &p;
                let x = row.left() + 26.0;
                let room = row.right() - 14.0 - x;
                let font = || glass::font(12.5);
                let shown = shorten(text, |s| width(p, s, font()) <= room);
                if ui.interact(row, id.with(i), Sense::hover()).on_hover_text(text).hovered() {
                    p.rect_filled(row.shrink2(vec2(5.0, 1.0)), 7.0, white(13));
                }
                p.circle_filled(pos2(row.left() + 15.0, row.center().y), 2.0, rgba(glass::lerp_rgb(ACCENT, (255, 255, 255), 0.4), 200));
                put(p, x, row.center().y - 0.5, p.layout_no_wrap(shown, font(), white(222)), TEXT);
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    use egui::{CentralPanel, Key, Modifiers, MouseWheelUnit, RawInput, Vec2, ViewportId, ViewportInfo};

    use super::widgets::headless::{button, context, next_frame};

    fn ask(id: u64) -> Request {
        Request {
            id,
            client: "Claude Code".into(),
            program: Some("claude.exe".into()),
            title: format!("End node{id}.exe"),
            detail: "PID 9832 \u{b7} 1.4 GB \u{b7} alex".into(),
            items: vec![],
            reason: Some("It has been using a whole CPU core.".into()),
            cost: Cost::Care("Unsaved work in it is lost.".into()),
            always: true,
            at: Instant::now(),
        }
    }

    /// The window: a page that takes clicks and scrolls, maybe a popover, and the card over them. Real egui input.
    struct Screen {
        ctx: Context,
        st: CardUi,
        t: f64,
        size: Vec2,
        asks: Vec<Request>,
        answers: Vec<(u64, Answer)>,
        minimized: bool,
        focused: bool,
        popover: bool,
        page_clicks: u32,
        page_scroll: f32,
        rest: Duration,
    }

    impl Screen {
        fn new(asks: Vec<Request>) -> Self {
            let mut s = Self { ctx: context(), st: CardUi::default(), t: 1.0, size: vec2(1200.0, 780.0), asks: vec![], answers: vec![], minimized: false, focused: true, popover: false, page_clicks: 0, page_scroll: 0.0, rest: Duration::ZERO };
            s.wait(2.0);
            s.asks = asks;
            s
        }

        fn frame(&mut self, dt: f64, events: Vec<Event>) {
            self.t += dt;
            let full = Rect::from_min_size(Pos2::ZERO, self.size);
            let mut input = RawInput { time: Some(self.t), screen_rect: Some(full), events, ..Default::default() };
            input.viewports.insert(ViewportId::ROOT, ViewportInfo { minimized: Some(self.minimized), focused: Some(self.focused), ..Default::default() });
            let Self { ctx, st, asks, answers, popover, page_clicks, page_scroll, .. } = self;
            let out = ctx.run(input, |ctx| {
                CentralPanel::default().show(ctx, |ui| {
                    let out = ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| ui.allocate_exact_size(vec2(10.0, 5000.0), Sense::hover()));
                    *page_scroll = out.state.offset.y;
                    if ui.interact(full, Id::new("page"), Sense::click_and_drag()).clicked() {
                        *page_clicks += 1;
                    }
                });
                if *popover {
                    Area::new(Id::new("popover")).order(Order::Foreground).fixed_pos(pos2(0.0, 0.0)).show(ctx, |ui| {
                        ui.allocate_exact_size(vec2(1200.0, 780.0), Sense::click());
                    });
                }
                if let Some(a) = show(ctx, full, st, asks) {
                    asks.retain(|r| r.id != a.0);
                    answers.push(a);
                }
            });
            self.rest = next_frame(&out);
        }

        fn wait(&mut self, secs: f64) {
            for _ in 0..(secs * 60.0).round() as u32 {
                self.frame(1.0 / 60.0, vec![]);
            }
        }

        fn button(&mut self, at: Pos2, down: bool) {
            self.frame(1.0 / 60.0, vec![Event::PointerMoved(at), button(at, down)]);
        }

        /// Pressed for four frames, 67 ms.
        fn click(&mut self, at: Pos2) {
            self.button(at, true);
            self.wait(0.05);
            self.button(at, false);
        }

        fn at(&self, id: u64, label: &str) -> Pos2 {
            self.ctx.read_response(Id::new(("ai-ask", id)).with(label)).expect("the button is on screen").rect.center()
        }

        fn key(&mut self, key: Key) {
            for pressed in [true, false] {
                self.frame(1.0 / 60.0, vec![Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE }]);
            }
        }
    }

    #[test]
    fn a_click_counts_only_after_the_wait() {
        let mut s = Screen::new(vec![ask(1)]);
        s.wait(0.4);
        let allow = s.at(1, "Allow");
        s.click(allow);
        assert!(s.answers.is_empty(), "too early");
        s.wait(1.1);
        s.click(allow);
        assert_eq!(s.answers, [(1, Answer::Allow)]);
        assert_eq!(s.page_clicks, 0);
    }

    #[test]
    fn a_press_from_before_never_counts() {
        let mut s = Screen::new(vec![ask(1)]);
        s.wait(0.5);
        let allow = s.at(1, "Allow");
        s.button(allow, true);
        s.wait(0.4);
        s.button(allow, false);
        assert!(s.answers.is_empty(), "pressed at 0.5 s, let go at 0.9 s");
        s.wait(1.1);
        let deny = s.at(1, "Don\u{2019}t allow");
        s.click(deny);
        assert_eq!(s.answers, [(1, Answer::Deny)]);
    }

    #[test]
    fn a_double_click_answers_one_request() {
        let mut s = Screen::new(vec![ask(1), ask(2)]);
        s.wait(1.5);
        let allow = s.at(1, "Allow");
        s.click(allow);
        s.wait(0.05);
        s.click(allow);
        s.wait(0.25);
        s.click(allow);
        assert_eq!(s.answers, [(1, Answer::Allow)], "the next request waits anew");
        s.wait(1.5);
        let always = s.at(2, "Always allow");
        s.click(always);
        assert_eq!(s.answers, [(1, Answer::Allow), (2, Answer::Always)]);
    }

    #[test]
    fn a_request_that_goes_away_takes_its_click_along() {
        let mut s = Screen::new(vec![ask(1), ask(2)]);
        s.wait(1.5);
        let allow = s.at(1, "Allow");
        s.button(allow, true);
        s.asks.remove(0);
        s.wait(0.05);
        s.button(allow, false);
        s.wait(1.5);
        assert!(s.answers.is_empty() && s.page_clicks == 0);
        // The last one goes away just as it is clicked: nobody gets that click.
        let allow = s.at(2, "Allow");
        s.asks.clear();
        s.click(allow);
        s.wait(0.3);
        assert!(s.answers.is_empty() && s.page_clicks == 0);
    }

    #[test]
    fn minimized_time_does_not_count() {
        let mut s = Screen::new(vec![ask(1)]);
        s.wait(2.0);
        s.minimized = true;
        s.wait(2.0);
        s.minimized = false;
        s.wait(0.4);
        let allow = s.at(1, "Allow");
        s.click(allow);
        assert!(s.answers.is_empty(), "back for 0.4 s");
        s.wait(1.1);
        s.click(allow);
        assert_eq!(s.answers, [(1, Answer::Allow)]);
        // The same for one that came while the window was minimized.
        s.minimized = true;
        s.asks = vec![ask(2)];
        s.wait(5.0);
        s.minimized = false;
        s.wait(0.4);
        let allow = s.at(2, "Allow");
        s.click(allow);
        assert_eq!(s.answers.len(), 1);
    }

    #[test]
    fn nothing_under_the_card_gets_the_pointer() {
        let mut s = Screen::new(vec![ask(1)]);
        s.wait(1.5);
        let allow = s.at(1, "Allow");
        let blank = allow + vec2(0.0, 34.0);
        s.click(blank);
        let wheel = |at| vec![Event::PointerMoved(at), Event::MouseWheel { unit: MouseWheelUnit::Point, delta: vec2(0.0, -80.0), modifiers: Modifiers::NONE }];
        s.frame(0.02, wheel(blank));
        s.wait(0.5);
        assert_eq!((s.page_clicks, s.page_scroll), (0, 0.0));
        // Beside the card the page works as always.
        let beside = pos2(60.0, 400.0);
        s.click(beside);
        s.frame(0.02, wheel(beside));
        s.wait(0.5);
        assert!(s.page_clicks == 1 && s.page_scroll > 10.0, "{} clicks, scrolled {}", s.page_clicks, s.page_scroll);
        // After the answer the card's place keeps the rest of a double-click, and then lets go.
        s.wait(1.0);
        s.click(allow);
        s.wait(0.2);
        s.click(allow);
        assert_eq!((s.answers.len(), s.page_clicks), (1, 1));
        s.wait(1.5);
        s.click(allow);
        assert_eq!(s.page_clicks, 2);
    }

    #[test]
    fn it_comes_to_rest() {
        let mut s = Screen::new(vec![ask(1), ask(2), ask(3)]);
        s.wait(0.2);
        assert!(s.rest < Duration::from_millis(50), "coming up");
        let long = Duration::from_secs(60);
        s.wait(3.0);
        assert!(s.rest > long, "waiting for an answer: {:?}", s.rest);
        let allow = s.at(1, "Allow");
        s.click(allow);
        s.wait(3.0);
        assert!(s.rest > long, "the next one: {:?}", s.rest);
        s.asks.clear();
        s.wait(3.0);
        assert!(s.rest > long && s.st.shown.is_none() && s.st.shield.is_none(), "gone: {:?}", s.rest);
    }

    #[test]
    fn keys_never_answer() {
        let mut s = Screen::new(vec![ask(1)]);
        s.wait(1.5);
        s.key(Key::Escape);
        s.key(Key::Enter);
        for label in ["Don\u{2019}t allow", "Always allow", "Allow"] {
            s.ctx.memory_mut(|m| m.request_focus(Id::new(("ai-ask", 1u64)).with(label)));
            s.wait(0.1);
            s.key(Key::Enter);
            s.key(Key::Space);
            s.key(Key::Escape);
        }
        for _ in 0..8 {
            s.key(Key::Tab);
            s.key(Key::Enter);
        }
        s.wait(0.5);
        assert!(s.answers.is_empty() && s.st.shown.is_some());
    }

    #[test]
    fn it_stays_above_the_popover() {
        let mut s = Screen::new(vec![ask(1)]);
        s.popover = true;
        s.wait(1.5);
        s.click(pos2(60.0, 700.0));
        s.wait(1.0);
        let allow = s.at(1, "Allow");
        s.click(allow);
        assert_eq!(s.answers, [(1, Answer::Allow)]);
    }

    #[test]
    fn coming_to_the_front_waits_too_but_takes_the_click_that_did_it() {
        let double = 0.5;
        let mut g = Guard::default();
        let frames = |g: &mut Guard, n: u32, focused| (0..n).for_each(|_| g.frame(Some(7), 0.02, focused));
        frames(&mut g, 40, false);
        // A card in plain view of a window in the background: the click that activates it answers it.
        g.press(10.0, Pos2::ZERO, double);
        assert!(g.takes(7));
        frames(&mut g, 2, true);
        g.press(20.0, Pos2::ZERO, double);
        assert!(g.takes(7), "the press came right after the window was activated");
        // Brought up from the taskbar: the buttons wait.
        frames(&mut g, 1, false);
        frames(&mut g, 15, true);
        g.press(30.0, Pos2::ZERO, double);
        assert!(!g.takes(7) && !g.reacts(7));
        frames(&mut g, 20, true);
        g.press(40.0, Pos2::ZERO, double);
        assert!(g.takes(7) && !g.takes(7), "once");
    }

    #[test]
    fn second_halves_of_double_clicks_do_not_count() {
        let (here, double) = (pos2(5.0, 5.0), 0.5);
        let mut g = Guard::default();
        (0..32).for_each(|_| g.frame(Some(1), 0.02, true));
        // The first half came just too early, or was meant for something else.
        g.up = 0.5;
        g.press(10.0, here, double);
        assert!(!g.takes(1));
        g.up = 0.9;
        g.press(10.4, here, double);
        assert!(!g.takes(1), "the second half");
        g.press(10.8, here, double);
        assert!(g.takes(1), "somebody who keeps clicking slowly gets through");
        // A click somewhere else and then one here are two clicks.
        g.press(20.0, pos2(300.0, 5.0), double);
        assert!(g.takes(1));
        g.press(20.3, here, double);
        assert!(g.takes(1));
    }

    #[test]
    fn time_counts_in_frames() {
        let mut g = Guard::default();
        g.frame(Some(1), 0.02, true);
        g.frame(Some(1), 30.0, true);
        assert!(!g.ready(1), "a window that hung for 30 s showed the card for one frame");
        (0..6).for_each(|_| g.frame(Some(1), 0.1, true));
        assert!(g.ready(1) && !g.ready(2));
        g.frame(Some(2), 0.02, true);
        assert!(!g.ready(1) && !g.ready(2));
    }

    #[test]
    fn everything_fits_in_a_low_window() {
        let s = Screen::new(vec![]);
        let p = s.ctx.layer_painter(LayerId::background());
        let long = Request {
            client: "My Very Long Internal Automation Agent 12".into(),
            program: Some("my-very-long-internal-automation-agent-host.exe".into()),
            title: "End a-process-with-quite-a-long-name-for-a-process.exe and the 12 processes it started, among them one more long name.exe".into(),
            detail: "PID 9832 \u{b7} 1.4 GB \u{b7} alex \u{b7} This closes Glassbox \u{b7} ".repeat(3),
            items: (0..12).map(|i| format!(r"C:\Users\alex\Videos\Captures\A folder with a long name\2026-11-{i:02} match against the others.mp4 (14.2 GB)")).collect(),
            reason: Some("It has been using a whole CPU core for twenty minutes. ".repeat(4)),
            cost: Cost::Permanent("These files are deleted for good. Files in use and new ones stay.".into()),
            ..ask(1)
        };
        for r in [&ask(1), &long] {
            for h in [520.0, 780.0, 1200.0] {
                let most = h - TOP - 18.0;
                let plan = Plan::new(&p, r, W, most, Some(5));
                assert!(plan.h <= most, "{} px of {most}", plan.h);
                assert!(!plan.title.elided, "the title always shows whole");
                assert!(plan.cost.as_ref().is_none_or(|c| !c.1.elided), "and so does the cost");
                let blocks: Vec<Rect> = plan.items.into_iter().chain(plan.words.as_ref().map(|w| w.0)).chain(plan.cost.as_ref().map(|c| c.0)).chain([plan.buttons[0].0]).collect();
                assert!(blocks.windows(2).all(|b| b[0].bottom() + 8.0 <= b[1].top()), "{blocks:?}");
                assert!(plan.detail_y + plan.detail.as_ref().unwrap().size().y + 8.0 <= blocks[0].top());
                assert!(plan.buttons.iter().all(|b| b.0.bottom() < plan.h && b.0.right() <= W - PAD + 0.5));
                assert!(TEXT_X + plan.who.size().x + 8.0 + plan.program.as_ref().unwrap().size().x + 10.0 + quiet_chip_w(&p, "1 of 5") <= W - PAD + 1.0, "the first line has room for all of it");
            }
        }
    }
}
