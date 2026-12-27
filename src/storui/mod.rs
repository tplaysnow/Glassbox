//! The Storage tab: a sub-tab bar plus four pages. Each page module exposes
//! `toolbar(ui, rect, state, cx)` for the right side of the toolbar row and `body(ui, rect, state, cx)`.
//! Shared painting helpers live in `crate::netui::widgets` (panel, rows, kv, chips, progress…).

pub mod cleanup;
pub mod disks;
pub mod glyphs;
pub mod overview;
pub mod space;

use egui::{pos2, vec2, Id, Rect, Ui};

use crate::glass;
use crate::storage::{SPage, StorHub, StorView};

/// Everything a page needs for one frame.
pub struct Cx<'a> {
    pub hub: &'a StorHub,
    pub view: &'a StorView,
    /// Toasts to show (text, is_error).
    pub toasts: &'a mut Vec<(String, bool)>,
    pub is_admin: bool,
    /// The app window, for Windows dialogs (Properties, Format).
    pub hwnd: Option<isize>,
    /// Set by a page to switch sub-tabs after this frame (e.g. "Analyze C:" -> Space).
    pub goto: Option<SPage>,
}

impl Cx<'_> {
    pub fn toast(&mut self, text: impl Into<String>, error: bool) {
        self.toasts.push((text.into(), error));
    }
}

pub struct StorUi {
    pub page: SPage,
    pub overview: overview::OverviewUi,
    pub disks: disks::DisksUi,
    pub space: space::SpaceUi,
    pub cleanup: cleanup::CleanupUi,
}

impl Default for StorUi {
    fn default() -> Self {
        // GLASSBOX_STORPAGE=overview|disks|space|cleanup opens a page directly (testing).
        let page = std::env::var("GLASSBOX_STORPAGE")
            .ok()
            .and_then(|v| SPage::ALL.into_iter().find(|p| p.label().eq_ignore_ascii_case(v.trim())))
            .unwrap_or_default();
        Self {
            page,
            overview: Default::default(),
            disks: Default::default(),
            space: Default::default(),
            cleanup: Default::default(),
        }
    }
}

pub const TOOLBAR_H: f32 = 34.0;
const TOOLBAR_GAP: f32 = 12.0;

/// Paint the whole Storage tab into `area` (everything below the title bar, inside the window padding).
pub fn show(ui: &mut Ui, area: Rect, su: &mut StorUi, cx: &mut Cx) {
    let toolbar = Rect::from_min_size(area.min, vec2(area.width(), TOOLBAR_H));
    let labels: Vec<&str> = SPage::ALL.iter().map(|p| p.label()).collect();
    let seg_w = (area.width() * 0.36).clamp(320.0, 400.0);
    let seg = Rect::from_min_size(pos2(toolbar.left(), toolbar.top() + 3.0), vec2(seg_w, toolbar.height() - 6.0));
    let mut i = SPage::ALL.iter().position(|p| *p == su.page).unwrap_or(0);
    if glass::segmented(ui, Id::new("stor-page"), seg, &labels, &mut i) {
        su.page = SPage::ALL[i];
    }
    let right = Rect::from_min_max(pos2(seg.right() + 16.0, toolbar.top()), toolbar.max);
    let body = Rect::from_min_max(pos2(area.left(), toolbar.bottom() + TOOLBAR_GAP), area.max);
    match su.page {
        SPage::Overview => {
            overview::toolbar(ui, right, &mut su.overview, cx);
            overview::body(ui, body, &mut su.overview, cx);
        }
        SPage::Disks => {
            disks::toolbar(ui, right, &mut su.disks, cx);
            disks::body(ui, body, &mut su.disks, cx);
        }
        SPage::Space => {
            space::toolbar(ui, right, &mut su.space, cx);
            space::body(ui, body, &mut su.space, cx);
        }
        SPage::Cleanup => {
            cleanup::toolbar(ui, right, &mut su.cleanup, cx);
            cleanup::body(ui, body, &mut su.cleanup, cx);
        }
    }
    if let Some(p) = cx.goto.take() {
        su.page = p;
        ui.ctx().request_repaint();
    }
}
