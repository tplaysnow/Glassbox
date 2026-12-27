//! "Activity": what AI apps did since Glassbox was opened, newest first, on a timeline.

use std::collections::VecDeque;

use egui::containers::scroll_area;
use egui::{pos2, vec2, Align2, Color32, Id, Painter, Rect, ScrollArea, Sense, Stroke, Ui, UiBuilder};

use super::widgets::{self, ago, dot, full_on_hover, put, small_button, small_print, width, BAD_TEXT, CARE_TEXT, NEUTRAL, PAD};
use super::{Cx, ACCENT};
use crate::glass::{self, text2, white, Rgb, Tone, TEXT};
use crate::mcp::tool::Risk;
use crate::mcp::{Entry, McpView, Outcome, Request};
use crate::netui::widgets::panel;
use crate::win::now_unix;

const ROW: f32 = 46.0;
const HEAD: f32 = 60.0;
/// Height of "Nothing yet" where the page scrolls as a whole.
const EMPTY: f32 = 236.0;
/// An unfinished line says so once it has taken this long.
const SLOW: u64 = 2;
const IDEAS: [&str; 4] = [
    "What is slowing my PC down?",
    "What is filling up my C: drive?",
    "Is my internet slow, or is it my Wi-Fi?",
    "Which devices are on my network?",
];

#[derive(Default)]
pub struct LogUi {
    /// The newest line on the last frame, to see when others come in above it.
    newest: Option<(u64, String, String)>,
    /// The panel's own scroll area, once it was shown.
    scroll: Option<Id>,
}

/// The color of a line's dot, and what it says when it didn't simply work.
fn state(risk: Risk, outcome: &Outcome, waiting: bool, age: u64) -> (Rgb, Option<(String, Color32)>) {
    let kind = match risk {
        Risk::Look => glass::BLUE,
        Risk::App => glass::TEAL,
        Risk::Change => glass::ORANGE,
    };
    match outcome {
        Outcome::Done => (kind, None),
        Outcome::Running if waiting => (kind, Some(("Waiting for you".into(), CARE_TEXT))),
        Outcome::Running if age >= SLOW => (kind, Some(("Working\u{2026}".into(), text2()))),
        Outcome::Running => (kind, None),
        Outcome::Failed(why) => (glass::RED, Some((why.clone(), BAD_TEXT))),
        Outcome::Declined => (NEUTRAL, Some(("You declined it".into(), text2()))),
        Outcome::Blocked => (NEUTRAL, Some(("Blocked: look only".into(), text2()))),
    }
}

/// Which lines wait for the user's answer. The list itself only knows "not finished", but a request comes right
/// after its line: each one belongs to its app's latest unfinished change from before it. `unfinished`: those
/// changes, newest first, as (line, app, unix seconds); `now` is unix seconds, too.
fn waiting(unfinished: &[(usize, &str, u64)], requests: &[Request], now: u64) -> Vec<usize> {
    let mut found = Vec::new();
    for r in requests {
        let asked = now.saturating_sub(r.at.elapsed().as_secs());
        let line = unfinished.iter().find(|(i, app, at)| *app == r.client && *at <= asked + 1 && !found.contains(i));
        found.extend(line.map(|l| l.0));
    }
    found
}

/// How tall the panel is when nothing in it scrolls.
pub fn height(v: &McpView) -> f32 {
    if v.log.is_empty() { HEAD + EMPTY } else { HEAD + v.log.len() as f32 * ROW + 10.0 }
}

/// `inner`: the list scrolls inside the panel; otherwise the panel is as tall as it needs to be ([`height`]).
pub fn show(ui: &mut Ui, r: Rect, inner: bool, st: &mut LogUi, cx: &mut Cx) {
    let p = ui.painter().clone();
    panel(&p, r);
    let under = p.layout_no_wrap("Kept until you close Glassbox.".into(), glass::font(12.0), small_print());
    widgets::heading(&p, r, "Activity", Some(&under));
    // Clearing leaves what isn't finished.
    if cx.view.log.iter().any(|e| e.outcome != Outcome::Running) {
        let w = width(&p, "Clear", glass::font_sb(12.0)) + 26.0;
        let br = Rect::from_min_size(pos2(r.right() - PAD - w, r.top() + 14.0), vec2(w, 25.0));
        if small_button(ui, Id::new("ai-clear"), br, "Clear", 12.0, Tone::Glass, false).clicked() {
            cx.hub.clear_log();
            ui.ctx().request_repaint();
        }
    }
    let body = Rect::from_min_max(pos2(r.left(), r.top() + HEAD), pos2(r.right(), r.bottom()));
    if cx.view.log.is_empty() {
        st.newest = None;
        nothing_yet(&p, body);
        return;
    }
    let shift = arrivals(ui, st, &cx.view.log);
    if inner {
        // Down to the panel's edge: a line that is cut off there shows that the list goes on.
        let clip = Rect::from_min_max(body.min, pos2(body.right(), body.bottom() - 2.0));
        ui.scope_builder(UiBuilder::new().max_rect(clip), |ui| {
            let out = ScrollArea::vertical().id_salt("ai-log").auto_shrink([false, false]).show(ui, |ui| {
                let (all, _) = ui.allocate_exact_size(vec2(body.width(), cx.view.log.len() as f32 * ROW + 8.0), Sense::hover());
                lines(ui, all, shift, cx.view);
            });
            st.scroll = Some(out.id);
        });
    } else {
        st.scroll = None;
        lines(ui, body, shift, cx.view);
    }
}

/// New lines slide in from above: how far (in rows) the list still has to go. Somebody who has scrolled down to
/// read keeps their place instead.
fn arrivals(ui: &Ui, st: &mut LogUi, log: &VecDeque<Entry>) -> f32 {
    let id = Id::new("ai-log-in");
    let same = |e: &Entry, k: &(u64, String, String)| e.at == k.0 && e.client == k.1 && e.text == k.2;
    let first = log.front().map(|e| (e.at, e.client.clone(), e.text.clone()));
    if let (Some(old), true) = (&st.newest, first != st.newest) {
        if let Some(n) = log.iter().position(|e| same(e, old)).filter(|n| *n > 0) {
            let place = st.scroll.and_then(|s| Some((s, scroll_area::State::load(ui.ctx(), s)?))).filter(|(_, at)| at.offset.y > ROW / 2.0);
            if let Some((s, mut at)) = place {
                at.offset.y += n as f32 * ROW;
                at.store(ui.ctx(), s);
            } else {
                ui.ctx().data_mut(|d| d.insert_temp(id, (n.min(3) as f32, 0.0f32)));
            }
        }
    }
    st.newest = first;
    glass::spring(ui.ctx(), id, 0.0).0.max(0.0)
}

/// Paints the lines that are in view.
fn lines(ui: &mut Ui, all: Rect, shift: f32, v: &McpView) {
    let now = now_unix();
    let unfinished: Vec<_> = v.log.iter().enumerate().filter(|(_, e)| e.outcome == Outcome::Running && e.risk == Risk::Change).map(|(i, e)| (i, e.client.as_str(), e.at)).collect();
    let asked = waiting(&unfinished, &v.requests, now);
    let clip = ui.clip_rect().intersect(all);
    let p = ui.painter().with_clip_rect(clip);
    let top = |i: usize| all.top() + (i as f32 - shift) * ROW;
    let first = ((clip.top() - all.top()) / ROW).floor().max(0.0) as usize;
    let last = v.log.len().min(((clip.bottom() - all.top()) / ROW + shift).ceil().max(0.0) as usize);
    let dot_x = all.left() + PAD + 6.0;
    for (i, e) in v.log.iter().enumerate().take(last).skip(first) {
        let r = Rect::from_min_size(pos2(all.left(), top(i)), vec2(all.width(), ROW));
        // (A line that is still coming in from above isn't all there yet, either.)
        let mut p = p.clone();
        p.multiply_opacity(widgets::in_view(r, clip));
        let y = r.top() + 14.0;
        if i > 0 {
            widgets::hairline(&p, dot_x + 17.0, r.right() - PAD, r.top() - 4.0);
        }
        if i + 1 < v.log.len() {
            p.line_segment([pos2(dot_x, y + 9.0), pos2(dot_x, y + ROW - 9.0)], Stroke::new(1.5, white(20)));
        }
        line(ui, &p, r, e, asked.contains(&i), now.saturating_sub(e.at), (dot_x, y));
    }
}

fn line(ui: &Ui, p: &Painter, r: Rect, e: &Entry, waiting: bool, age: u64, (dot_x, y): (f32, f32)) {
    let (color, says) = state(e.risk, &e.outcome, waiting, age);
    dot(p, pos2(dot_x, y), color);
    // No row has an identity of its own that lasts; its place on screen will do for hover texts.
    let id = Id::new(("ai-line", r.top() as i32));
    let x = dot_x + 17.0;
    let right = r.right() - PAD;

    let times = (e.times > 1).then(|| format!("\u{d7}{}", e.times));
    let chip_w = times.as_ref().map_or(0.0, |t| width(p, t, glass::font_sb(11.0)) + 14.0);
    let room = right - x - if chip_w > 0.0 { chip_w + 8.0 } else { 0.0 };
    let g = glass::elided(p, &e.text, room, glass::font(13.5), TEXT);
    let tr = put(p, x, y, g.clone(), TEXT);
    full_on_hover(ui, tr, id.with("text"), &g, &e.text);
    if let Some(t) = times {
        let c = Rect::from_min_size(pos2(tr.right() + 8.0, y - 8.5), vec2(chip_w, 18.0));
        glass::capsule(p, c, 0.0, Some((color, 0.20)));
        p.text(c.center(), Align2::CENTER_CENTER, t, glass::font_sb(11.0), white(225));
    }

    let y = y + 18.5;
    let who = format!("{} \u{b7} {}", e.client, ago(age));
    let g = glass::elided(p, &who, right - x, glass::font(11.5), small_print());
    let wr = put(p, x, y, g, small_print());
    if let Some((text, color)) = says {
        let sep = put(p, wr.right(), y, p.layout_no_wrap(" \u{b7} ".into(), glass::font(11.5), small_print()), small_print());
        let g = glass::elided(p, &text, right - sep.right(), if waiting { glass::font_sb(11.5) } else { glass::font(11.5) }, color);
        let sr = put(p, sep.right(), y, g.clone(), color);
        full_on_hover(ui, sr, id.with("says"), &g, &text);
    }
}

/// Before any app has done anything: what one could ask.
fn nothing_yet(p: &Painter, r: Rect) {
    // The chips flow into as many rows as the width needs, each row centered.
    let font = || glass::font(12.5);
    let widths = IDEAS.map(|s| width(p, s, font()) + 28.0);
    let (gap, chip_h) = (8.0, 30.0);
    let most = (r.width() - 2.0 * PAD).min(560.0);
    let rows = flow(&widths, most, gap);
    let chips_h = rows.len() as f32 * (chip_h + gap) - gap;
    let h = 44.0 + 14.0 + 20.0 + 5.0 + 17.0 + 16.0 + chips_h;
    let c = r.center().x;
    let mut y = r.top() + ((r.height() - h) * 0.44).max(0.0);

    let star = pos2(c, y + 22.0);
    widgets::halo(p, star, 6.0, 30.0, glass::rgba(ACCENT, 80));
    widgets::sparkle(p, star, 16.0, glass::rgba(glass::lerp_rgb(ACCENT, (255, 255, 255), 0.55), 255));
    y += 44.0 + 14.0;
    p.text(pos2(c, y + 10.0), Align2::CENTER_CENTER, "Nothing yet", glass::font_sb(15.0), TEXT);
    y += 25.0;
    p.text(pos2(c, y + 8.5), Align2::CENTER_CENTER, "Connect an app, then ask it things like:", glass::font(12.5), text2());
    y += 17.0 + 16.0;
    for row in rows {
        let w = row.clone().map(|i| widths[i]).sum::<f32>() + gap * (row.len() - 1) as f32;
        let mut x = c - w / 2.0;
        for i in row {
            let chip = Rect::from_min_size(pos2(x, y), vec2(widths[i].min(most), chip_h));
            glass::capsule(p, chip, 0.0, Some((ACCENT, 0.10)));
            let g = glass::elided(p, IDEAS[i], chip.width() - 20.0, font(), white(214));
            p.galley(chip.center() - g.size() / 2.0, g, white(214));
            x = chip.right() + gap;
        }
        y += chip_h + gap;
    }
}

/// Splits things of these widths into rows no wider than `most`.
pub fn flow(widths: &[f32], most: f32, gap: f32) -> Vec<std::ops::Range<usize>> {
    let mut rows = Vec::new();
    let (mut start, mut w) = (0, 0.0);
    for (i, &x) in widths.iter().enumerate() {
        if i > start && w + gap + x > most {
            rows.push(start..i);
            (start, w) = (i, x);
        } else {
            w += if i > start { gap + x } else { x };
        }
    }
    if start < widths.len() {
        rows.push(start..widths.len());
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_say_what_did_not_simply_work() {
        let say = |risk, o: Outcome, waiting, age| {
            let (c, s) = state(risk, &o, waiting, age);
            (c, s.map(|s| s.0))
        };
        assert_eq!(say(Risk::Look, Outcome::Done, false, 9), (glass::BLUE, None));
        assert_eq!(say(Risk::App, Outcome::Done, false, 9), (glass::TEAL, None));
        assert_eq!(say(Risk::Change, Outcome::Done, false, 9), (glass::ORANGE, None));
        assert_eq!(say(Risk::Change, Outcome::Running, true, 0), (glass::ORANGE, Some("Waiting for you".into())));
        assert_eq!(say(Risk::Change, Outcome::Declined, false, 9), (NEUTRAL, Some("You declined it".into())));
        assert_eq!(say(Risk::App, Outcome::Blocked, false, 9), (NEUTRAL, Some("Blocked: look only".into())));
        assert_eq!(say(Risk::Look, Outcome::Failed("No such drive.".into()), false, 9), (glass::RED, Some("No such drive.".into())));
        // A quick look is over before it could be called work.
        assert_eq!(say(Risk::Look, Outcome::Running, false, 0), (glass::BLUE, None));
        assert_eq!(say(Risk::Look, Outcome::Running, false, 5), (glass::BLUE, Some("Working\u{2026}".into())));
    }

    #[test]
    fn requests_find_their_lines() {
        let ago = |secs| std::time::Instant::now() - std::time::Duration::from_secs(secs);
        let ask = |client: &str, secs| Request {
            id: secs,
            client: client.into(),
            program: None,
            title: String::new(),
            detail: String::new(),
            items: vec![],
            reason: None,
            cost: crate::mcp::Cost::Free,
            always: false,
            at: ago(secs),
        };
        let now = 1_000;
        // Codex asked twice: the first call took until after the second one to look things up.
        let lines = [(0, "Codex", 992), (3, "Codex", 990), (4, "Claude Code", 960), (9, "Codex", 900)];
        assert_eq!(waiting(&lines, &[ask("Codex", 8), ask("Codex", 2)], now), [0, 3]);
        assert_eq!(waiting(&lines, &[ask("Claude Code", 40)], now), [4]);
        // Allowed and still running: a change from later than the request isn't what it is about.
        assert_eq!(waiting(&lines, &[ask("Codex", 100)], now), [9]);
        assert!(waiting(&lines, &[ask("LM Studio", 1)], now).is_empty() && waiting(&[], &[ask("Codex", 1)], now).is_empty());
        // More requests than lines (never expected): no line is used twice.
        assert_eq!(waiting(&lines[2..3], &[ask("Claude Code", 40), ask("Claude Code", 39)], now), [4]);
    }

    #[test]
    fn chips_flow_into_rows() {
        assert_eq!(flow(&[100.0, 100.0, 100.0], 210.0, 8.0), [0..2, 2..3]);
        assert_eq!(flow(&[100.0, 100.0, 100.0], 400.0, 8.0).len(), 1);
        assert_eq!(flow(&[300.0, 100.0], 210.0, 8.0), [0..1, 1..2], "one that is too wide gets a row to itself");
        assert_eq!(flow(&[], 210.0, 8.0), []);
    }
}
