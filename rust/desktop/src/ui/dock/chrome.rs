use super::*;

impl Desktop {
    pub(super) fn switcher(&mut self, ui: &mut Ui, area: Rect, plan: &Plan) {
        let bar = Rect::from_min_size(area.min, vec2(area.width(), HEADER));
        ui.painter()
            .hline(bar.x_range(), bar.bottom() - 0.5, (1., EDGE));
        let width = (bar.width() / plan.tabs.len() as f32).min(106.);
        for (index, &pane) in plan.tabs.iter().enumerate() {
            let selected = plan.slots.iter().any(|(p, _)| *p == pane);
            let rect = Rect::from_min_size(
                bar.min + vec2(index as f32 * width, 0.),
                vec2(width, HEADER),
            );
            let name = format!("Show {}", pane.title());
            let response = layout::tab_button(ui, rect, pane, &name, selected);
            self.manager.watch(&name, &response);
            if response.clicked() {
                self.dock.focus = pane;
                ui.ctx().request_repaint();
            }
        }
    }

    pub(super) fn divider(&mut self, ui: &mut Ui, split: tiles::Split) {
        let id = Id::unique((
            "resize split",
            &self.deck.active,
            split.pair,
            self.deck.epoch,
        ));
        let vertical = split.pair.2;
        let response = ui
            .interact(split.hit, id, Sense::click_and_drag())
            .on_hover_cursor(if vertical {
                CursorIcon::ResizeHorizontal
            } else {
                CursorIcon::ResizeVertical
            });
        if response.double_clicked() {
            self.dock.view.sizes.remove(&split.pair);
            ui.ctx().request_repaint();
        } else if response.dragged()
            && let Some(pos) = response.interact_pointer_pos()
        {
            self.dock.view.customized = true;
            self.dock.view.sizes.insert(split.pair, split.fraction(pos));
            ui.ctx().request_repaint();
        }
        if response.hovered() || response.dragged() {
            let inset = if vertical { vec2(2., 0.) } else { vec2(0., 2.) };
            ui.painter()
                .rect_filled(split.hit.shrink2(inset), 0., MUTED);
        }
    }

    pub(super) fn owner_caption(&self) -> String {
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

    pub(super) fn pane_bar(
        &mut self,
        ui: &mut Ui,
        pane: Pane,
        rect: Rect,
        can_drag: bool,
        owner: &str,
    ) -> (bool, bool) {
        let header = Rect::from_min_size(
            rect.min,
            vec2(rect.width(), if pane == Pane::Chat { HEADER } else { 24. }),
        );
        let mut handle = header;
        let mut close = false;
        if pane != Pane::Chat {
            handle.max.x -= 4.;
            let mut control = |ui: &mut Ui, name: &str, icon: Icon| {
                let r =
                    Rect::from_center_size(handle.right_center() - vec2(11., 0.), Vec2::splat(22.));
                handle.max.x -= 22.;
                tool(ui, name, r, icon, false)
            };
            let action = control(ui, pane.close(), Icon::Close);
            self.manager.watch(pane.close(), &action);
            close = action.clicked();
            let zoom = self.dock.view.zoom == Some(pane);
            let title = format!(
                "{} {}",
                if zoom { "Restore size of" } else { "Maximize" },
                pane.label()
            );
            let maximize = control(
                ui,
                &title,
                if zoom { Icon::Windows } else { Icon::Maximize },
            );
            self.manager.watch(&title, &maximize);
            if maximize.clicked() {
                self.dock.view.customized = true;
                self.dock.view.zoom = (!zoom).then_some(pane);
                self.dock.focus = pane;
                ui.ctx().request_repaint();
            }
            let title = format!("Minimize {}", pane.label());
            let minimize = control(ui, &title, Icon::Minimize);
            self.manager.watch(&title, &minimize);
            if minimize.clicked() {
                self.dock.restore_zoom();
                self.dock.view.customized = true;
                self.dock.view.minimized.push(pane);
                self.dock.focus = Pane::Chat;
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
            symbol(
                &p,
                pos2(x + 2., y),
                Icon::Grip,
                if drag.hovered() || drag.dragged() {
                    PAPER
                } else {
                    MUTED
                },
            );
            x += 14.;
        }
        fit(
            &p,
            Rect::from_min_max(pos2(x, handle.top()), handle.max - vec2(5., 0.)),
            owner,
            12.,
            SECONDARY,
        );
        if matches!(pane, Pane::Changes | Pane::Terminal) {
            let bar = Rect::from_min_size(header.left_bottom(), vec2(header.width(), HEADER));
            let tab = Rect::from_min_size(
                bar.min,
                vec2(if pane == Pane::Terminal { 96. } else { 85. }, HEADER),
            );
            symbol(
                ui.painter(),
                tab.left_center() + vec2(18., 0.),
                pane.icon(),
                SECONDARY,
            );
            label(
                ui.painter(),
                tab.left_center() + vec2(32., 0.),
                pane.label(),
                11.5,
                PAPER,
            );
            ui.painter()
                .hline(bar.x_range(), bar.bottom() - 0.5, (1., SOFT_LINE));
            ui.painter()
                .hline(tab.shrink(8.).x_range(), bar.bottom() - 1., (2., PAPER));
        }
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
}
