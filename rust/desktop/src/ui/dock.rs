mod chrome;
mod floating;
mod layout;
mod presets;
mod shortcuts;
pub(super) use shortcuts::ChatDrag;
mod tiles;
use super::*;
use tiles::{HEADER, Plan, Tiles};

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub(super) enum Pane {
    #[default]
    Chat,
    Files,
    Changes,
    Browser,
    Terminal,
}

impl Pane {
    fn title(self) -> &'static str {
        match self {
            Self::Chat => "Chat",
            Self::Files => "Files",
            Self::Changes => "Changes",
            Self::Browser => "Browser",
            Self::Terminal => "Terminal",
        }
    }

    pub(super) fn label(self) -> &'static str {
        if self == Self::Changes {
            "Review"
        } else {
            self.title()
        }
    }

    fn icon(self) -> Icon {
        match self {
            Self::Chat => Icon::Sidebar,
            Self::Files => Icon::Folder,
            #[cfg(any(target_os = "macos", target_os = "linux", windows))]
            Self::Changes => Icon::Changes,
            #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
            Self::Changes => Icon::Layout,
            #[cfg(any(target_os = "macos", windows))]
            Self::Browser => Icon::Globe,
            #[cfg(not(any(target_os = "macos", windows)))]
            Self::Browser => Icon::Windows,
            Self::Terminal => Icon::Terminal,
        }
    }

    fn tool(self) -> bool {
        self != Self::Chat
    }

    fn close(self) -> &'static str {
        match self {
            Self::Files => "Hide files",
            Self::Changes => "Hide changes",
            Self::Browser => "Hide browser",
            Self::Terminal => "Hide terminal",
            Self::Chat => unreachable!(),
        }
    }
}

struct Drag {
    pane: Pane,
    owner: String,
    epoch: u64,
    area: Rect,
    start: Tiles,
}

#[derive(Default)]
pub(super) struct Dock {
    presets: presets::Presets,
    floating: Vec<floating::PanelWindow>,
    #[cfg(target_os = "macos")]
    pub(super) folders: super::files::Folders,
    closed: Vec<Pane>,
    // A narrow window masks the grid without editing the owner's layout.
    narrow: bool,
    drawer: Option<Pane>,
    tiles: Tiles,
    pub focus: Pane,
    owner: String,
    show_folder: Option<String>,
    view: layout::View,
    layouts: std::collections::VecDeque<(String, layout::Saved)>,
    drag: Option<Drag>,
    visible: Vec<(Pane, Rect)>,
    preview: Option<Rect>,
}

impl Dock {
    pub fn visible(&self, pane: Pane) -> bool {
        self.detached(pane) || self.visible.iter().any(|(item, _)| *item == pane)
    }

    pub fn dismissible(&self) -> Option<Pane> {
        if self.focus != Pane::Chat && !self.detached(self.focus) && self.visible(self.focus) {
            return Some(self.focus);
        }
        self.visible
            .iter()
            .rev()
            .map(|(pane, _)| *pane)
            .find(|p| *p != Pane::Chat)
    }

    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub fn cancel_drag(&mut self) -> bool {
        self.preview = None;
        self.drag.take().is_some()
    }

    fn update_drag(
        &mut self,
        ui: &Ui,
        plan: &Plan,
        area: Rect,
        deck: &Deck,
        blocked: bool,
    ) -> bool {
        self.preview = None;
        let Some(drag) = &self.drag else { return false };
        let (pos, held, released, lost) = ui.input(|i| {
            (
                i.pointer.interact_pos(),
                i.pointer.primary_down(),
                i.pointer.button_released(PointerButton::Primary),
                !i.focused || i.events.iter().any(|e| matches!(e, Event::PointerGone)),
            )
        });
        if blocked
            || lost
            || drag.owner != deck.active
            || drag.epoch != deck.epoch
            || drag.area != area
            || drag.start != plan.tiles
            || !plan.tabs.is_empty()
        {
            self.cancel_drag();
            return false;
        }
        let proposal = pos
            .filter(|p| area.contains(*p))
            .and_then(|p| plan.proposal(area, drag.pane, p));
        if released || !held {
            self.cancel_drag();
            if released && let Some((layout, _)) = proposal {
                self.view.customized = true;
                self.tiles = layout;
                self.view.sizes.clear();
                return true;
            }
        } else {
            self.preview = proposal.map(|(_, r)| r);
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        }
        false
    }

    pub fn paint_guide(&self, ctx: &Context) {
        let Some(rect) = self.preview else { return };
        let p = ctx.layer_painter(LayerId::new(
            Order::Foreground,
            Id::unique("docking preview"),
        ));
        p.rect(
            rect,
            0.,
            Color32::from_white_alpha(32),
            Stroke::new(1.5, Color32::from_gray(235)),
            StrokeKind::Inside,
        );
    }
}

impl Desktop {
    fn open_panes(&self) -> Vec<Pane> {
        let mut panes = vec![Pane::Chat];
        if self.files_open() {
            panes.push(Pane::Files);
        }
        if self.changes_open() {
            panes.push(Pane::Changes);
        }
        if self.web_open() || self.dock.view.parked {
            panes.push(Pane::Browser);
        }
        if self.console.open {
            panes.push(Pane::Terminal);
        }
        panes
    }

    pub(super) fn changes_open(&self) -> bool {
        #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
        {
            self.files.changes.open
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            false
        }
    }

    pub(super) fn compact(&self, width: f32) -> bool {
        width <= 1180.
    }

    pub(super) fn toggle_pane(&mut self, pane: Pane) {
        if self.dock.focus_window(pane) {
            return;
        }
        let show = !self.dock.visible(pane) || self.list_only;
        if !show && self.dock.narrow {
            // Dismissing a temporarily opened tool keeps the wide layout.
            self.dock.drawer = None;
            self.dock.restore_zoom();
            self.menu = false;
            return;
        }
        self.set_pane(pane, show);
    }

    fn set_pane(&mut self, pane: Pane, show: bool) {
        self.dock.view.customized = true;
        self.menu = false;
        self.list_only = false;
        self.dock.cancel_drag();
        self.dock.closed.retain(|p| *p != pane);
        if show {
            self.dock.reveal(pane);
        } else {
            self.dock.drawer = None;
            self.return_panel(pane, false);
            self.dock.closed.push(pane);
            self.dock.restore_zoom();
            self.dock.view.minimized.retain(|p| *p != pane);
        }
        match pane {
            Pane::Chat => {}
            Pane::Terminal => self.console.open = show,
            Pane::Files => {
                #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
                {
                    self.files.open = show;
                }
            }
            Pane::Changes => {
                #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
                {
                    self.files.changes.open = show;
                    if show
                        && let Some(owner) = self.changes_owner()
                        && !self.files.changes.active(&owner, self.deck.epoch)
                    {
                        self.files.changes.request(&owner, self.deck.epoch, None);
                    }
                }
            }
            Pane::Browser => {
                #[cfg(any(target_os = "macos", windows))]
                {
                    self.dock.view.parked = false;
                    self.browser.open = show;
                }
            }
        }
    }

    pub(super) fn docked(&mut self, ui: &mut Ui, area: Rect, blocked: bool) -> Option<Rect> {
        let open = self.open_panes();
        let keep_chat = self.browser_waiting();
        let shown = self.dock.shown(&open, keep_chat);
        if self.list_only {
            self.menu = false;
            self.dock.cancel_drag();
        }
        if !area.is_positive() {
            self.menu = false;
            self.dock.visible.clear();
            self.dock.cancel_drag();
            return None;
        }
        self.split_drop(ui, area, blocked);
        let Some(mut area) = self.render_split(ui, area, blocked) else {
            self.dock.visible.clear();
            self.dock.cancel_drag();
            return None;
        };
        self.dock.shelf(ui, &mut area);
        let mut plan = self.dock.plan(&shown, area, keep_chat);
        let mut splits = if self.dock.narrow {
            Vec::new()
        } else {
            plan.dividers(&self.dock.view.sizes)
        };
        let blocked = blocked
            || self.menu
            || self.settings.open
            || self.tasks.open
            || self.deck.switching.is_some()
            || self.deck.library.edit.is_some()
            || !ui.is_enabled()
            || Popup::is_any_open(ui.ctx())
            || self.deck.active.is_empty();
        if self.dock.dragging() && self.dock.update_drag(ui, &plan, area, &self.deck, blocked) {
            plan = self.dock.tiles.plan(area, self.dock.focus, keep_chat);
            splits = plan.dividers(&self.dock.view.sizes);
        }
        if !plan.tabs.is_empty() {
            self.switcher(ui, area, &plan);
        }
        self.dock.visible.clone_from(&plan.slots);
        let can_drag = !blocked
            && !self.dock.narrow
            && plan.tabs.is_empty()
            && self.dock.view.zoom.is_none()
            && shown == self.dock.tiles;
        let mut browser = None;
        let owner =
            (plan.slots.len() > 1 || !plan.tabs.is_empty() || self.dock.view.zoom.is_some())
                .then(|| self.deck.title().to_owned());
        let empty_chat = self
            .deck
            .current()
            .is_none_or(|c| c.lines.is_empty() && c.pending.is_none());
        if !self.dock.visible(Pane::Chat) {
            self.menu = false;
        }
        for &(pane, outer) in &plan.slots {
            if !blocked
                && (plan.tabs.is_empty() || pane != Pane::Chat)
                && ui.input(|i| {
                    i.pointer.primary_pressed()
                        && i.pointer.interact_pos().is_some_and(|p| outer.contains(p))
                })
            {
                self.dock.focus = pane;
            }
            let mut rect = outer;
            if pane != Pane::Chat {
                ui.painter().rect_filled(outer, 0., INK);
            }
            if let Some(owner) = owner.as_deref() {
                let quiet = pane == Pane::Chat && empty_chat;
                let (start, close) =
                    self.pane_bar(ui, pane, outer, can_drag, if quiet { "" } else { owner });
                if start {
                    self.dock.focus = pane;
                    self.dock.drag = Some(Drag {
                        pane,
                        owner: self.deck.active.clone(),
                        epoch: self.deck.epoch,
                        area,
                        start: plan.tiles.clone(),
                    });
                    self.dock.update_drag(ui, &plan, area, &self.deck, blocked);
                }
                if close {
                    self.set_pane(pane, false);
                    continue;
                }
                rect.min.y += match pane {
                    Pane::Chat if quiet => 0.,
                    Pane::Chat => HEADER,
                    _ => 19.,
                };
            }
            if !rect.is_positive() {
                continue;
            }
            if self.dock.detached(pane)
                || (pane.tool()
                    && pane != Pane::Browser
                    && !self.panel_tabs(ui, pane, &mut rect, false))
            {
                continue;
            }
            let mut child = sub(ui, rect, ("pane", pane));
            match pane {
                Pane::Chat => {
                    self.conversation(&mut child, rect, !self.windows.comparison_selected())
                }
                Pane::Files => {
                    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
                    self.files_panel(&mut child, rect, false);
                }
                Pane::Changes => {
                    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
                    self.files_panel(&mut child, rect, true);
                }
                Pane::Terminal => self.console_panel(&mut child, rect),
                Pane::Browser if self.dock.view.parked => {
                    #[cfg(any(target_os = "macos", windows))]
                    if child.button("Open Browser").clicked() {
                        self.dock.view.parked = false;
                        self.browser.open = true;
                    }
                }
                Pane::Browser => browser = Some(rect),
            }
        }
        for (_, rect) in &plan.slots {
            if rect.left() > area.left() {
                ui.painter()
                    .vline(rect.left(), rect.y_range(), (1., SOFT_LINE));
            }
            if rect.top() > area.top() {
                ui.painter()
                    .hline(rect.x_range(), rect.top(), (1., SOFT_LINE));
            }
        }
        if !blocked && !self.dock.dragging() {
            for split in splits {
                self.divider(ui, split);
            }
        }
        if self.list_only { None } else { browser }
    }
}

#[cfg(all(feature = "smoke", target_os = "macos"))]
impl Desktop {
    pub(crate) fn pane_slot(&self, name: &str) -> Option<Rect> {
        let mut matching = self.dock.visible.iter().filter(|(p, _)| p.title() == name);
        let result = matching.next().map(|(_, slot)| *slot);
        assert!(matching.next().is_none());
        result
    }
    pub(crate) fn drop_hint(&self) -> Option<Rect> {
        self.dock.preview
    }
}

#[cfg(test)]
mod tests;
