//! The Network tab: a sub-tab bar plus four pages. Each page module exposes
//! `toolbar(ui, rect, state, cx)` for the right side of the toolbar row and `body(ui, rect, state, cx)`.

pub mod conns;
pub mod devices;
pub mod glyphs;
pub mod interfaces;
pub mod overview;
pub mod widgets;

use std::collections::HashMap;

use egui::{pos2, vec2, Id, Painter, Rect, TextureId, Ui};

use crate::glass;
use crate::net::{NetHub, NetView, Page};

/// What the Network tab knows about a process (for the Connections page).
pub struct ProcRef {
    pub name: String,
    #[allow(dead_code)] // filled for every connection; kept for a future "open file location" action
    pub exe: Option<String>,
    pub icon: Option<TextureId>,
}

/// Requests from a page to the app.
pub enum Action {
    /// Switch to the Processes tab and select this PID.
    ShowProcess(u32),
    /// Show a toast (text, is_error).
    Toast(String, bool),
}

/// Everything a page needs for one frame.
pub struct Cx<'a> {
    pub hub: &'a NetHub,
    pub view: &'a NetView,
    /// Live processes by PID (only filled while the Connections page is shown).
    pub procs: &'a HashMap<u32, ProcRef>,
    pub actions: &'a mut Vec<Action>,
    pub is_admin: bool,
    /// Set by a page to switch sub-tabs after this frame (e.g. Overview's Devices card -> Devices).
    pub goto: Option<Page>,
}

impl Cx<'_> {
    pub fn toast(&mut self, text: impl Into<String>, error: bool) {
        self.actions.push(Action::Toast(text.into(), error));
    }

    /// Paint a process's icon (or a monogram) into `r`.
    pub fn proc_icon(&self, p: &Painter, r: Rect, pid: u32) {
        match self.procs.get(&pid) {
            Some(ProcRef { icon: Some(tex), .. }) => {
                p.image(*tex, r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), egui::Color32::WHITE);
            }
            Some(pr) => glass::monogram(p, r, &pr.name),
            None => glass::monogram(p, r, "?"),
        }
    }

    pub fn proc_name(&self, pid: u32) -> &str {
        match self.procs.get(&pid) {
            Some(p) => &p.name,
            None if pid == 0 => "System Idle",
            None if pid == 4 => "System",
            None => "Unknown",
        }
    }
}

pub struct NetUi {
    pub page: Page,
    pub overview: overview::OverviewUi,
    pub interfaces: interfaces::InterfacesUi,
    pub devices: devices::DevicesUi,
    pub conns: conns::ConnsUi,
}

impl Default for NetUi {
    fn default() -> Self {
        // GLASSBOX_NETPAGE=overview|devices|connections|interfaces opens a page directly (testing).
        let page = std::env::var("GLASSBOX_NETPAGE")
            .ok()
            .and_then(|v| Page::ALL.into_iter().find(|p| p.label().eq_ignore_ascii_case(v.trim())))
            .unwrap_or_default();
        Self {
            page,
            overview: Default::default(),
            interfaces: Default::default(),
            devices: Default::default(),
            conns: Default::default(),
        }
    }
}

/// Toolbar row height and the gap below it, matching the Processes tab.
pub const TOOLBAR_H: f32 = 34.0;
const TOOLBAR_GAP: f32 = 12.0;

/// Paint the whole Network tab into `area` (everything below the title bar, inside the window padding).
pub fn show(ui: &mut Ui, area: Rect, nu: &mut NetUi, cx: &mut Cx) {
    let toolbar = Rect::from_min_size(area.min, vec2(area.width(), TOOLBAR_H));
    let labels: Vec<&str> = Page::ALL.iter().map(|p| p.label()).collect();
    let seg_w = (area.width() * 0.42).clamp(360.0, 460.0);
    let seg = Rect::from_min_size(pos2(toolbar.left(), toolbar.top() + 3.0), vec2(seg_w, toolbar.height() - 6.0));
    let mut i = Page::ALL.iter().position(|p| *p == nu.page).unwrap_or(0);
    if glass::segmented(ui, Id::new("net-page"), seg, &labels, &mut i) {
        nu.page = Page::ALL[i];
    }
    let right = Rect::from_min_max(pos2(seg.right() + 16.0, toolbar.top()), toolbar.max);
    let body = Rect::from_min_max(pos2(area.left(), toolbar.bottom() + TOOLBAR_GAP), area.max);
    match nu.page {
        Page::Overview => {
            overview::toolbar(ui, right, &mut nu.overview, cx);
            overview::body(ui, body, &mut nu.overview, cx);
        }
        Page::Devices => {
            devices::toolbar(ui, right, &mut nu.devices, cx);
            devices::body(ui, body, &mut nu.devices, cx);
        }
        Page::Connections => {
            conns::toolbar(ui, right, &mut nu.conns, cx);
            conns::body(ui, body, &mut nu.conns, cx);
        }
        Page::Interfaces => {
            interfaces::toolbar(ui, right, &mut nu.interfaces, cx);
            interfaces::body(ui, body, &mut nu.interfaces, cx);
        }
    }
    if let Some(p) = cx.goto.take() {
        nu.page = p;
        ui.ctx().request_repaint();
    }
}
