//! The AI tab: whether AI apps may use Glassbox, what they may do, which ones are set up, and what they did.
//! Also the card that asks the user when an AI app wants to change something; it shows over every tab.
//!
//! - `page` lays the tab out and holds its two upper cards: the hero with the switch, and what AI apps may do.
//! - `connect` is the list of AI apps on this PC, `activity` the list of what AI apps did.
//! - `card` is the request card, with the rules for which clicks count as an answer.
//! - `widgets` has the orb, the switch, glyphs and wording they share.

mod activity;
mod card;
mod connect;
mod page;
mod widgets;

use egui::{Context, Rect, Ui};

use crate::glass::{self, Rgb};
use crate::mcp::{McpHub, McpView};

/// The AI accent.
pub const ACCENT: Rgb = glass::PURPLE;

/// Everything the page needs for one frame.
pub struct Cx<'a> {
    pub hub: &'a McpHub,
    pub view: &'a McpView,
    /// Toasts to show (text, is_error).
    pub toasts: &'a mut Vec<(String, bool)>,
}

impl Cx<'_> {
    fn toast(&mut self, text: impl Into<String>) {
        self.toasts.push((text.into(), false));
    }
}

#[derive(Default)]
pub struct McpUi {
    page: page::PageUi,
    card: card::CardUi,
}

/// Paint the AI page into `area` (everything below the title bar, inside the window padding).
pub fn show(ui: &mut Ui, area: Rect, st: &mut McpUi, cx: &mut Cx) {
    page::show(ui, area, &mut st.page, cx);
}

/// The request card, over whatever tab is on screen. `full` is the window. Call it every frame, also when nothing
/// waits: it has to know which clicks came before a request did.
pub fn request_card(ctx: &Context, full: Rect, st: &mut McpUi, cx: &mut Cx) {
    if let Some((id, answer)) = card::show(ctx, full, &mut st.card, &cx.view.requests) {
        cx.hub.answer(id, answer);
    }
}
