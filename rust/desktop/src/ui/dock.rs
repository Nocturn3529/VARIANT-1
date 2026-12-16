mod tiles;
mod window;
use super::*;
use tiles::{HEADER, Plan, Tiles};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) enum Pane {
    #[default]
    Chat,
    Files,
    Changes,
    Browser,
    Terminal,
    Details,
}

impl Pane {
    fn title(self) -> &'static str {
        match self {
            Self::Chat => "Chat",
            Self::Files => "Files",
            Self::Changes => "Changes",
            Self::Browser => "Browser",
            Self::Terminal => "Terminal",
            Self::Details => "Details",
        }
    }

    fn close(self) -> &'static str {
        match self {
            Self::Files => "Hide files",
            Self::Changes => "Hide changes",
            Self::Browser => "Hide browser",
            Self::Terminal => "Hide terminal",
            Self::Details => "Hide details",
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
    tiles: Tiles,
    pub focus: Pane,
    drag: Option<Drag>,
    visible: Vec<(Pane, Rect)>,
    preview: Option<Rect>,
    detached: Option<window::Detached>,
}

impl Dock {
    pub fn visible(&self, pane: Pane) -> bool {
        self.visible.iter().any(|(item, _)| *item == pane)
    }

    pub fn dismissible(&self) -> Option<Pane> {
        if self.focus != Pane::Chat && self.visible(self.focus) {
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
                self.tiles = layout;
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
            3.,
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
        if self.web_open() {
            panes.push(Pane::Browser);
        }
        if self.console.open {
            panes.push(Pane::Terminal);
        }
        if self.inspector && self.dock.detached.is_none() {
            panes.push(Pane::Details);
        }
        panes
    }

    pub(super) fn has_panels(&self) -> bool {
        self.web_open()
            || self.files_open()
            || self.changes_open()
            || self.console.open
            || (self.inspector && self.dock.detached.is_none())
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
        width < if self.has_panels() { 920. } else { 700. }
    }

    pub(super) fn toggle_pane(&mut self, pane: Pane) {
        let show = !self.dock.visible(pane) || self.list_only;
        self.menu = false;
        self.list_only = false;
        self.dock.cancel_drag();
        if show {
            self.dock.focus = pane;
        }
        match pane {
            Pane::Chat => {}
            Pane::Terminal => self.console.open = show,
            Pane::Details => {
                self.inspector = show;
                if show {
                    let request = self.deck.inventory();
                    self.post(request);
                }
            }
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
                    if show && let Some(owner) = self.changes_owner() {
                        self.files.changes.request(&owner, self.deck.epoch, None);
                    }
                }
            }
            Pane::Browser => {
                #[cfg(target_os = "macos")]
                {
                    self.browser.open = show;
                }
            }
        }
    }

    fn switcher(&mut self, ui: &mut Ui, area: Rect, plan: &Plan) {
        let bar = Rect::from_min_size(area.min, vec2(area.width(), HEADER));
        let mut child = sub(ui, bar.shrink2(vec2(4., 1.)), "compact panel switcher");
        child.spacing_mut().item_spacing.x = 2.;
        let width = (child.available_width() / plan.tabs.len() as f32 - 2.).min(95.);
        child.horizontal_centered(|ui| {
            for &pane in &plan.tabs {
                let selected = plan.slots.iter().any(|(p, _)| *p == pane);
                let response = ui.add_sized(
                    [width, 23.],
                    Button::selectable(selected, pane.title()).truncate(),
                );
                self.manager
                    .watch(&format!("Show {}", pane.title()), &response);
                if response.on_hover_text(pane.title()).clicked() {
                    self.dock.focus = pane;
                    ui.ctx().request_repaint();
                }
            }
        });
    }

    fn owner_caption(&self) -> String {
        let title = self.deck.title();
        let same_title = self
            .deck
            .sessions
            .iter()
            .filter(|s| !s.archived && s.title == title)
            .nth(1)
            .is_some();
        if same_title {
            format!(
                "{} · {}",
                self.deck
                    .active
                    .get(self.deck.active.len().saturating_sub(6)..)
                    .unwrap_or(&self.deck.active),
                title
            )
        } else {
            title.to_owned()
        }
    }

    fn pane_bar(
        &mut self,
        ui: &mut Ui,
        pane: Pane,
        rect: Rect,
        can_drag: bool,
        owner: &str,
    ) -> (bool, bool) {
        let header = Rect::from_min_size(rect.min, vec2(rect.width(), HEADER));
        let mut handle = header;
        let close = if pane == Pane::Chat {
            false
        } else {
            handle.max.x -= 31.;
            let button =
                Rect::from_center_size(header.right_center() - vec2(16., 0.), Vec2::splat(25.));
            let close = tool(ui, pane.close(), button, Icon::Close, false);
            self.manager.watch(pane.close(), &close);
            close.clicked()
        };
        if pane == Pane::Details && self.can_detach_details(ui.ctx()) {
            let button =
                Rect::from_center_size(handle.right_center() - vec2(14., 0.), Vec2::splat(25.));
            handle.max.x -= 29.;
            let action = tool(ui, "Detach details", button, Icon::Detach, false);
            self.manager.watch("Detach details", &action);
            if action.clicked() {
                self.dock.detach_details(&self.deck.active, self.deck.epoch);
                ui.ctx().request_repaint();
            }
        }
        let drag = ui.interact(
            handle,
            Id::unique(("dock grip", pane, &self.deck.active)),
            if can_drag {
                Sense::click_and_drag()
            } else {
                Sense::hover()
            },
        );
        self.manager.watch(&format!("Move {}", pane.title()), &drag);
        let p = ui.painter().with_clip_rect(handle);
        let y = handle.center().y;
        let mut x = handle.left() + 10.;
        if can_drag {
            let tint = if drag.hovered() || drag.dragged() {
                PAPER
            } else {
                MUTED
            };
            for dx in [0., 4.] {
                for dy in [-4., 0., 4.] {
                    p.circle_filled(pos2(x + dx, y + dy), 0.9, tint);
                }
            }
            x += 14.;
        }
        if pane != Pane::Chat {
            x = p
                .text(
                    pos2(x, y),
                    Align2::LEFT_CENTER,
                    pane.title(),
                    FontId::proportional(13.),
                    PAPER,
                )
                .right()
                + 10.;
        }
        fit(
            &p,
            Rect::from_min_max(pos2(x, handle.top()), handle.max - vec2(7., 0.)),
            owner,
            if pane == Pane::Chat { 13. } else { 11.5 },
            if pane == Pane::Chat { PAPER } else { MUTED },
        );
        ui.painter()
            .hline(header.x_range(), header.bottom() - 0.5, (1., EDGE));
        let start = can_drag && drag.drag_started_by(PointerButton::Primary);
        if can_drag {
            drag.on_hover_cursor(CursorIcon::Grab)
                .on_hover_text(format!(
                    "{owner}\nDrag to an edge to split or to the center to swap."
                ));
        } else {
            drag.on_hover_text(owner);
        }
        (start, close)
    }

    pub(super) fn docked(&mut self, ui: &mut Ui, area: Rect, blocked: bool) -> Option<Rect> {
        let open = self.open_panes();
        self.dock.tiles.sync(&open, &mut self.dock.focus);
        if !area.is_positive() || self.list_only {
            self.menu = false;
            self.dock.visible.clear();
            self.dock.cancel_drag();
            return None;
        }
        let keep_chat = self.browser_waiting();
        let mut plan = self.dock.tiles.plan(area, self.dock.focus, keep_chat);
        let blocked = blocked
            || self.menu
            || self.settings.open
            || self.tasks.open
            || self.deck.switching.is_some()
            || self.deck.library.edit.is_some()
            || self.deck.active.is_empty();
        if self.dock.dragging() && self.dock.update_drag(ui, &plan, area, &self.deck, blocked) {
            plan = self.dock.tiles.plan(area, self.dock.focus, keep_chat);
        }
        if !plan.tabs.is_empty() {
            self.switcher(ui, area, &plan);
        }
        self.dock.visible.clone_from(&plan.slots);
        let can_drag = !blocked && plan.tabs.is_empty();
        let mut browser = None;
        let owner = (open.len() > 1).then(|| self.owner_caption());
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
                ui.painter().rect_filled(outer, 0., PANEL);
            }
            if let Some(owner) = owner.as_deref() {
                let (start, close) = self.pane_bar(ui, pane, outer, can_drag, owner);
                if pane == Pane::Details && self.dock.detached.is_some() {
                    continue;
                }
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
                    self.toggle_pane(pane);
                    continue;
                }
                rect.min.y += HEADER;
            }
            if !rect.is_positive() {
                continue;
            }
            let mut child = sub(ui, rect, ("pane", pane));
            match pane {
                Pane::Chat => self.conversation(&mut child, rect),
                Pane::Files => {
                    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
                    self.files_panel(&mut child, rect, false);
                }
                Pane::Changes => {
                    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
                    self.files_panel(&mut child, rect, true);
                }
                Pane::Details => self.details(&mut child, rect),
                Pane::Terminal => self.console_panel(&mut child, rect),
                Pane::Browser => browser = Some(rect),
            }
        }
        for (_, rect) in &plan.slots {
            if rect.left() > area.left() {
                ui.painter().vline(rect.left(), rect.y_range(), (1., EDGE));
            }
            if rect.top() > area.top() {
                ui.painter().hline(rect.x_range(), rect.top(), (1., EDGE));
            }
        }
        browser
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
