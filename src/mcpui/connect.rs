//! "Connect your AI": the AI apps on this PC with one button each, and the setup to copy for any other app.

use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{pos2, vec2, Align2, Color32, Galley, Id, Painter, Rect, ScrollArea, Sense, Ui, UiBuilder};

use super::widgets::{self, busy_dots, full_on_hover, hairline, put, small_button, tile, width, BAD_TEXT, CARE_TEXT, GOOD_TEXT, NEUTRAL, PAD};
use super::{page::Settle, Cx};
use crate::glass::{self, text2, white, Tone, TEXT};
use crate::mcp::connect::{self as setup, AiApp, Connector, Link};
use crate::mcp::Client;
use crate::netui::widgets::panel;

const TILE: f32 = 30.0;
/// A row's height as it likes it, and what it can be squeezed or stretched to.
const ROW: f32 = 50.0;
const ROW_MIN: f32 = 42.0;
const ROW_MAX: f32 = 59.0;
/// Another line of small text.
const LINE: f32 = 15.0;
/// Air above and below the rows.
const LIST_TOP: f32 = 2.0;
const LIST_END: f32 = 6.0;
const FOOT: f32 = 72.0;
const BUTTON: f32 = 98.0;
/// "Click again" goes back to "New key" after this.
const ARMED: f32 = 4.0;
const KEY_ASK: &str = "Click again: apps connected by address need the new one";

#[derive(Default)]
pub struct ConnectUi {
    apps: Option<Connector>,
    /// "New key" was clicked once, and when.
    armed: Option<Instant>,
    /// Apps that were just set up, and since when: once one of them calls, it is simply connected.
    fresh: Vec<(&'static str, Instant)>,
    /// The same for apps that are being set up.
    busy: Vec<(&'static str, Instant)>,
}

/// Keeps `list` to the apps that `now` holds for, each with the time that began.
fn track(list: &mut Vec<(&'static str, Instant)>, apps: &[AiApp], now: impl Fn(&Link) -> bool) {
    list.retain(|(id, _)| apps.iter().any(|a| a.id == *id && now(&a.link)));
    for a in apps.iter().filter(|a| now(&a.link)) {
        if since(list, a.id).is_none() {
            list.push((a.id, Instant::now()));
        }
    }
}

fn since(list: &[(&'static str, Instant)], id: &str) -> Option<Instant> {
    list.iter().find(|l| l.0 == id).map(|l| l.1)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mood {
    Quiet,
    On,
    Done,
    Care,
    Bad,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Button {
    Connect,
    Disconnect,
    Fix,
    Retry,
}

impl Button {
    fn label(self) -> &'static str {
        match self {
            Button::Connect => "Connect",
            Button::Disconnect => "Disconnect",
            Button::Fix => "Fix",
            Button::Retry => "Try again",
        }
    }
}

/// What a row says and offers. `used`: this app has called since it was set up (seconds ago, number of calls).
fn describe(link: &Link, used: Option<(u64, u32)>) -> (String, Mood, Option<Button>) {
    let on = |(secs, calls)| (widgets::activity(secs, calls), Mood::On, Some(Button::Disconnect));
    match (link, used) {
        (Link::Off, _) => (String::new(), Mood::Quiet, Some(Button::Connect)),
        (Link::Working, _) => ("Setting it up\u{2026}".into(), Mood::Quiet, None),
        (Link::Done(_) | Link::On, Some(u)) => on(u),
        (Link::Done(next), None) => (next.clone(), Mood::Done, Some(Button::Disconnect)),
        (Link::On, None) => ("Connected".into(), Mood::On, Some(Button::Disconnect)),
        (Link::Moved, _) => ("Set up for a Glassbox.exe in another place".into(), Mood::Care, Some(Button::Fix)),
        (Link::Failed(why), _) => (why.clone(), Mood::Bad, Some(Button::Retry)),
    }
}

/// The same app under the name it gives itself: "opencode" is OpenCode.
fn same_name(a: &str, b: &str) -> bool {
    let bare = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect::<String>();
    bare(a) == bare(b)
}

struct Row {
    app: AiApp,
    mood: Mood,
    button: Option<Button>,
    text: Option<Arc<Galley>>,
    full: String,
    /// Height on top of the common one, for small text that takes more than one line.
    more: f32,
}

/// The panel's content for this frame, laid out for its width.
pub struct Plan {
    rows: Vec<Row>,
    looking: bool,
    under: Arc<Galley>,
    head: f32,
}

impl Plan {
    /// Height that shows everything.
    pub fn height(&self) -> f32 {
        self.head + self.rows_h(ROW) + FOOT
    }

    /// Below this the panel is no use: a list needs room for two rows and a half.
    pub fn least(&self) -> f32 {
        self.height().min(self.head + LIST_TOP + 2.5 * ROW_MIN + FOOT)
    }

    fn rows_h(&self, row: f32) -> f32 {
        let n = if !self.rows.is_empty() { self.rows.len() } else if self.looking { 3 } else { 1 };
        LIST_TOP + n as f32 * row + self.rows.iter().map(|r| r.more).sum::<f32>() + LIST_END
    }
}

pub fn plan(ui: &Ui, w: f32, st: &mut ConnectUi, cx: &Cx) -> Plan {
    let p = ui.painter();
    let link = st.apps.get_or_insert_with(|| Connector::new(ui.ctx())).clone();
    link.look();
    let apps = link.view();
    track(&mut st.fresh, &apps, |l| matches!(l, Link::Done(_)));
    track(&mut st.busy, &apps, |l| *l == Link::Working);
    let used = |a: &AiApp| -> Option<(u64, u32)> {
        let c: &Client = cx.view.clients.iter().find(|c| same_name(&c.name, a.name))?;
        since(&st.fresh, a.id).is_none_or(|t| c.last > t).then(|| (c.last.elapsed().as_secs(), c.calls))
    };
    let text_w = w - 2.0 * PAD - TILE - 12.0 - BUTTON - 14.0;
    let rows = apps
        .iter()
        .map(|a| {
            let (full, mood, button) = describe(&a.link, used(a));
            let color = match mood {
                Mood::Quiet | Mood::On => text2(),
                Mood::Done => GOOD_TEXT,
                Mood::Care => CARE_TEXT,
                Mood::Bad => BAD_TEXT,
            };
            let lead = if matches!(mood, Mood::On | Mood::Done) { 14.0 } else { 0.0 };
            // A reason has to be read whole; everything else fits on one line anyway.
            let text = (!full.is_empty()).then(|| glass::wrapped(p, &full, text_w - lead, glass::font(11.5), color, if mood == Mood::Bad { 3 } else { 2 }));
            let more = text.as_ref().map_or(0.0, |g| (g.rows.len().max(1) - 1) as f32 * LINE);
            Row { app: a.clone(), mood, button, text, full, more }
        })
        .collect();
    // Where one line isn't enough, each sentence gets its own.
    let lay = |s: &str| glass::wrapped(p, s, w - 2.0 * PAD, glass::font(12.0), widgets::small_print(), 3);
    let under = Some(lay("One click for apps on this PC. Any other app that speaks MCP works too.")).filter(|g| g.rows.len() == 1);
    let under = under.unwrap_or_else(|| lay("One click for apps on this PC.\nAny other app that speaks MCP works too."));
    let head = 14.0 + 21.0 + under.size().y + 8.0;
    Plan { rows, looking: link.looking(), under, head }
}

pub fn show(ui: &mut Ui, r: Rect, plan: &Plan, st: &mut ConnectUi, settle: &mut Settle, cx: &mut Cx) {
    let p = ui.painter().clone();
    panel(&p, r);
    widgets::heading(&p, r, "Connect your AI", Some(&plan.under));
    // "Another app" comes right after the others, and stays in place below them when they have to scroll.
    let room = r.height() - plan.head - FOOT;
    let more: Vec<f32> = plan.rows.iter().map(|r| r.more).collect();
    let row = if more.is_empty() { ROW } else { row_height(room, &more) };
    let list = Rect::from_min_size(pos2(r.left(), r.top() + plan.head), vec2(r.width(), plan.rows_h(row).min(room)));
    let foot = Rect::from_min_size(list.left_bottom(), vec2(r.width(), FOOT));
    if plan.rows.is_empty() {
        if plan.looking {
            looking(&p, list);
        } else {
            p.text(list.center() - vec2(0.0, 2.0), Align2::CENTER_CENTER, "No AI apps found on this PC", glass::font_sb(13.0), text2());
        }
    } else {
        rows(ui, list, row, plan, st, settle);
    }
    hairline(&p, r.left() + PAD, r.right() - PAD, foot.top());
    another(ui, foot, st, settle, cx);
}

/// Rows as they will look, while the first look at what is installed goes on.
fn looking(p: &Painter, list: Rect) {
    for i in 0..3 {
        let mid = list.top() + (i as f32 + 0.5) * ROW;
        if mid + 16.0 > list.bottom() {
            break;
        }
        let k = [1.0, 0.65, 0.35][i];
        let t = Rect::from_center_size(pos2(list.left() + PAD + TILE / 2.0, mid), vec2(TILE, TILE));
        p.rect_filled(t, 9.0, white((14.0 * k) as u8));
        let x = t.right() + 12.0;
        if i == 0 {
            put(p, x, mid, p.layout_no_wrap("Looking for AI apps\u{2026}".into(), glass::font(12.5), text2()), text2());
        } else {
            p.rect_filled(Rect::from_min_size(pos2(x, mid - 11.0), vec2(96.0, 9.0)), 4.5, white((13.0 * k) as u8));
            p.rect_filled(Rect::from_min_size(pos2(x, mid + 4.0), vec2(150.0, 7.0)), 3.5, white((9.0 * k) as u8));
        }
        let b = Rect::from_min_size(pos2(list.right() - PAD - BUTTON, mid - 14.0), vec2(BUTTON, 28.0));
        p.rect_filled(b, 14.0, white((9.0 * k) as u8));
    }
}

fn rows(ui: &mut Ui, list: Rect, row: f32, plan: &Plan, st: &ConnectUi, settle: &mut Settle) {
    ui.scope_builder(UiBuilder::new().max_rect(list), |ui| {
        ScrollArea::vertical().id_salt("ai-apps").auto_shrink([false, false]).show(ui, |ui| {
            let (all, _) = ui.allocate_exact_size(vec2(list.width(), plan.rows_h(row)), Sense::hover());
            let mut y = all.top() + LIST_TOP;
            for (i, it) in plan.rows.iter().enumerate() {
                let r = Rect::from_min_size(pos2(all.left(), y), vec2(all.width(), row + it.more));
                y = r.bottom();
                if ui.is_rect_visible(r) {
                    if i > 0 {
                        hairline(ui.painter(), r.left() + PAD + TILE + 12.0, r.right() - PAD, r.top());
                    }
                    let mut line = ui.new_child(UiBuilder::new().max_rect(r));
                    line.multiply_opacity(widgets::in_view(r, ui.clip_rect()));
                    app_row(&mut line, r, it, st, settle);
                }
            }
        });
    });
}

/// The common height of the rows in a list `room` high; `more` is what each needs on top of it. They fill the list
/// within reason. If they don't fit, the last one in view is cut in the middle, so it is plain that there are more.
fn row_height(room: f32, more: &[f32]) -> f32 {
    let fill = (room - LIST_TOP - LIST_END - more.iter().sum::<f32>()) / more.len().max(1) as f32;
    if fill >= ROW_MIN {
        return fill.min(ROW_MAX);
    }
    // How far the edge of the list is from the middle of the row it cuts, as a part of that row.
    let off = |row: f32| {
        let mut y = LIST_TOP;
        for m in more {
            let h = row + m;
            if y + h > room {
                return ((room - y) / h - 0.5).abs();
            }
            y += h;
        }
        1.0
    };
    let tries = (0..=((ROW_MAX - ROW_MIN) * 2.0) as u32).map(|i| ROW_MIN + i as f32 / 2.0);
    tries.min_by(|a, b| off(*a).total_cmp(&off(*b))).unwrap_or(ROW)
}

fn app_row(ui: &mut Ui, r: Rect, it: &Row, st: &ConnectUi, settle: &mut Settle) {
    let p = ui.painter().clone();
    let id = Id::new(("ai-app", it.app.id));
    let mid = r.center().y;
    let t = Rect::from_center_size(pos2(r.left() + PAD + TILE / 2.0, mid), vec2(TILE, TILE));
    // By id: the colors tell apart what starts with the same letter.
    glass::monogram(&p, t, it.app.id);
    let x = t.right() + 12.0;
    let name = p.layout_no_wrap(it.app.name.to_owned(), glass::font_sb(13.5), TEXT);
    let small = it.text.as_ref().map_or(0.0, |g| g.size().y);
    let top = mid - (name.size().y + small) / 2.0;
    let name_h = name.size().y;
    p.galley(pos2(x, top), name, TEXT);
    if let Some(g) = &it.text {
        let mut tx = x;
        let line = top + name_h + g.rows.first().map_or(7.0, |l| l.height() / 2.0);
        match it.mood {
            Mood::On => {
                widgets::dot(&p, pos2(x + 4.0, line + 0.5), glass::GREEN);
                tx += 14.0;
            }
            Mood::Done => {
                widgets::check(&p, pos2(x + 5.0, line + 0.5), GOOD_TEXT);
                tx += 14.0;
            }
            _ => {}
        }
        let tr = Rect::from_min_size(pos2(tx, top + name_h), g.size());
        p.galley(tr.min, g.clone(), Color32::WHITE);
        full_on_hover(ui, tr, id.with("text"), g, &it.full);
    }
    let br = Rect::from_center_size(pos2(r.right() - PAD - BUTTON / 2.0, mid), vec2(BUTTON, 28.0));
    let Some(b) = it.button else {
        busy_dots(&p, br.center(), glass::BLUE, since(&st.busy, it.app.id).map_or(0.0, |t| t.elapsed().as_secs_f32()));
        return;
    };
    let tone = if matches!(b, Button::Connect | Button::Fix) { Tone::Accent } else { Tone::Glass };
    if settle.takes(&small_button(ui, id.with("do"), br, b.label(), 12.5, tone, false)) {
        if let Some(c) = &st.apps {
            if b == Button::Disconnect { c.disconnect(it.app.id) } else { c.connect(it.app.id) }
        }
        ui.ctx().request_repaint();
    }
}

/// The last row, always there: the setup for any other app, and a new key.
fn another(ui: &mut Ui, r: Rect, st: &mut ConnectUi, settle: &mut Settle, cx: &mut Cx) {
    let p = ui.painter().clone();
    let right = r.right() - PAD;
    let mid = r.top() + 34.0;
    let t = Rect::from_center_size(pos2(r.left() + PAD + TILE / 2.0, mid), vec2(TILE, TILE));
    tile(&p, t, NEUTRAL, widgets::plus);
    let x = t.right() + 12.0;
    put(&p, x, mid - 9.5, p.layout_no_wrap("Another app".into(), glass::font_sb(13.5), TEXT), TEXT);

    let button = |ui: &Ui, right: f32, label: &str| {
        let w = width(&p, label, glass::font_sb(12.5)) + 26.0;
        let br = Rect::from_min_size(pos2(right - w, r.top() + 8.0), vec2(w, 27.0));
        (small_button(ui, Id::new(("ai-copy", label)), br, label, 12.5, Tone::Glass, false).clicked(), br.left() - 7.0)
    };
    let (address, left) = button(ui, right, "Copy address");
    let (all, _) = button(ui, left, "Copy setup");
    if all {
        ui.ctx().copy_text(setup::setup_text());
        cx.toast("Setup copied");
    }
    if address {
        let (address, key) = cx.hub.address();
        ui.ctx().copy_text(setup::setup_by_address(&address, &key));
        cx.toast("Address and key copied. Treat the key like a password.");
    }

    // "New key" grows over the small text while it asks for the second click.
    let ctx = ui.ctx();
    let left = st.armed.map(|t| ARMED - t.elapsed().as_secs_f32()).filter(|l| *l > 0.0);
    st.armed = st.armed.filter(|_| left.is_some());
    if let Some(l) = left {
        ctx.request_repaint_after(Duration::from_secs_f32(l + 0.03));
    }
    let asking = left.is_some();
    let ask_w = |s: f32| width(&p, KEY_ASK, glass::font_sb(s)) + 22.0;
    let size = if asking { [12.0, 11.5, 11.0, 10.5].into_iter().find(|s| ask_w(*s) <= right - x + 4.0).unwrap_or(10.0) } else { 12.0 };
    let label = if asking { KEY_ASK } else { "New key" };
    let want = if asking { ask_w(size) } else { width(&p, label, glass::font_sb(12.0)) + 24.0 };
    let id = Id::new("ai-new-key");
    let w = ctx.animate_value_with_time(id.with("w"), want, 0.16);
    let kr = Rect::from_min_size(pos2(right - w, r.top() + 39.0), vec2(w, 22.0));

    let g = glass::elided(&p, "Paste the setup into its MCP settings.", right - x, glass::font(11.5), text2());
    let mut quiet = p.clone();
    quiet.multiply_opacity(((kr.left() - x - g.size().x) / 18.0).clamp(0.0, 1.0));
    put(&quiet, x, mid + 8.5, g, text2());

    let (tone, strong) = if asking { (Tone::Danger, true) } else { (Tone::Glass, false) };
    let resp = small_button(ui, id, kr, label, size, tone, strong);
    if asking {
        if settle.takes(&resp) {
            st.armed = None;
            cx.hub.new_key();
            cx.toast("New key made. Copy the address again for apps that use it.");
        }
    } else if settle.takes(&resp) {
        st.armed = Some(Instant::now());
        ctx.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_say_what_is_going_on() {
        let row = |l: Link, used| {
            let (text, mood, b) = describe(&l, used);
            (text, mood, b.map(Button::label))
        };
        assert_eq!(row(Link::Off, None), (String::new(), Mood::Quiet, Some("Connect")));
        assert_eq!(row(Link::Working, None), ("Setting it up\u{2026}".into(), Mood::Quiet, None));
        assert_eq!(row(Link::On, None), ("Connected".into(), Mood::On, Some("Disconnect")));
        assert_eq!(row(Link::On, Some((2, 23))), ("Active 2 s ago \u{b7} 23 calls".into(), Mood::On, Some("Disconnect")));
        assert_eq!(row(Link::Moved, Some((2, 23))), ("Set up for a Glassbox.exe in another place".into(), Mood::Care, Some("Fix")));
        assert_eq!(row(Link::Failed("No.".into()), None), ("No.".into(), Mood::Bad, Some("Try again")));
        // Just set up: what to do next, until the app has called.
        let done = || Link::Done("Restart Codex to use it.".into());
        assert_eq!(row(done(), None), ("Restart Codex to use it.".into(), Mood::Done, Some("Disconnect")));
        assert_eq!(row(done(), Some((0, 1))), ("Active now \u{b7} 1 call".into(), Mood::On, Some("Disconnect")));
    }

    #[test]
    fn rows_fill_the_list_or_show_that_it_goes_on() {
        assert_eq!(row_height(308.0, &[0.0; 6]), 50.0);
        assert_eq!(row_height(900.0, &[0.0; 6]), ROW_MAX);
        for more in [[0.0; 9], [0.0, 0.0, LINE, 0.0, LINE, 0.0, 2.0 * LINE, 0.0, 0.0]] {
            for room in 107..350 {
                let row = row_height(room as f32, &more);
                let mut y = LIST_TOP;
                let cut = more.iter().find_map(|m| {
                    y += row + m;
                    (y > room as f32).then(|| (y - room as f32) / (row + m))
                });
                assert!((ROW_MIN..=ROW_MAX).contains(&row) && (0.3..0.7).contains(&cut.unwrap()), "{room}: {cut:?} of a row of {row} is hidden");
            }
        }
    }

    #[test]
    fn apps_are_known_by_the_name_they_use() {
        assert!(same_name("opencode", "OpenCode") && same_name("LM Studio", "lm-studio") && same_name("Claude Code", "Claude Code"));
        assert!(!same_name("Claude", "Claude Code") && !same_name("Codex", "Cursor"));
    }
}
