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
                self.dock.reveal(pane);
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

    pub(super) fn pane_bar(
        &mut self,
        ui: &mut Ui,
        pane: Pane,
        rect: Rect,
        can_drag: bool,
        owner: &str,
    ) -> (bool, bool) {
        let mut handle = Rect::from_min_size(
            rect.min,
            vec2(rect.width(), if pane == Pane::Chat { HEADER } else { 19. }),
        );
        let quiet = pane == Pane::Chat && owner.is_empty();
        if quiet {
            if !can_drag {
                return (false, false);
            }
            handle.max.x = handle.min.x + 16.;
        }
        let drag = ui.interact(
            handle,
            Id::unique(("dock grip", pane, &self.deck.active)),
            if can_drag {
                Sense::click_and_drag()
            } else {
                Sense::click()
            },
        );
        self.manager.watch(&format!("Move {}", pane.title()), &drag);
        let start = can_drag && drag.drag_started_by(PointerButton::Primary);
        let p = ui.painter().with_clip_rect(handle);
        if quiet {
            if drag.hovered() || drag.dragged() {
                symbol(&p, handle.center(), Icon::Grip, PAPER);
            }
            drag.on_hover_cursor(CursorIcon::Grab)
                .on_hover_text("Drag to rearrange the chat");
            return (start, false);
        }
        let grip = can_drag && (drag.hovered() || drag.dragged());
        if grip {
            symbol(&p, handle.right_center() - vec2(12., 0.), Icon::Grip, MUTED);
        }
        fit(
            &p,
            Rect::from_min_max(
                handle.min + vec2(10., 0.),
                handle.max - vec2(if grip { 24. } else { 5. }, 0.),
            ),
            owner,
            12.,
            SECONDARY,
        );
        let mut close = false;
        if pane.tool() {
            let zoom = self.dock.view.zoom == Some(pane);
            let name = format!(
                "{} {}",
                if zoom { "Restore size of" } else { "Maximize" },
                pane.label()
            );
            let mut pop = drag.double_clicked();
            drag.context_menu(|ui| {
                let max = ui.button(&name);
                self.manager.watch(&name, &max);
                if max.clicked() {
                    pop = true;
                    ui.close();
                }
                if pane != Pane::Browser
                    && self.can_detach(ui.ctx(), pane)
                    && ui.button(format!("Detach {}", pane.label())).clicked()
                {
                    self.detach_panel(ui.ctx(), pane);
                    ui.close();
                }
                if ui.button(format!("Minimize {}", pane.label())).clicked() {
                    self.dock.minimize(pane);
                    ui.close();
                }
                if ui.button(pane.close()).clicked() {
                    close = true;
                    ui.close();
                }
            });
            if pop {
                self.dock.zoom(pane);
                ui.ctx().request_repaint();
            }
        }
        let drag = if can_drag {
            drag.on_hover_cursor(CursorIcon::Grab)
        } else {
            drag
        };
        let tip = match (can_drag, pane.tool()) {
            (true, true) => "Drag to rearrange. Double-click to expand or restore.",
            (_, true) => "Double-click to expand or restore.",
            _ => "Drag to rearrange.",
        };
        drag.on_hover_text(format!("{owner}\n{tip}"));
        (start, close)
    }

    // Browser owns a real multi-tab strip. The other three tools share
    // this strip in both the workbench and their native window.
    pub(super) fn panel_tabs(
        &mut self,
        ui: &mut Ui,
        pane: Pane,
        rect: &mut Rect,
        window: bool,
    ) -> bool {
        let bar = Rect::from_min_size(rect.min, vec2(rect.width(), HEADER));
        let mut tabs = sub(ui, bar, ("tool tabs", pane));
        let ui = &mut tabs;
        let right = |idx: f32| {
            Rect::from_center_size(
                bar.right_center() - vec2(15. + idx * 29., 0.),
                Vec2::splat(26.),
            )
        };
        let mut end = bar.right();
        if !window {
            let name = format!("Minimize {}", pane.label());
            let hit = tool(ui, &name, right(0.), Icon::ChevronDown, false);
            self.manager.watch(&name, &hit);
            if hit.clicked() {
                self.dock.minimize(pane);
                ui.ctx().request_repaint();
                return false;
            }
            end -= 29.;
            if self.can_detach(ui.ctx(), pane) {
                let name = format!("Detach {} panel", pane.label());
                let hit = tool(ui, &name, right(1.), Icon::Detach, false);
                self.manager.watch(&name, &hit);
                if hit.clicked() {
                    self.detach_panel(ui.ctx(), pane);
                    return false;
                }
                end -= 29.;
            }
        }
        #[cfg(target_os = "macos")]
        if pane == Pane::Files {
            let hit = tool(
                ui,
                "Open folder preview",
                Rect::from_center_size(pos2(end - 15., bar.center().y), Vec2::splat(26.)),
                Icon::Plus,
                false,
            );
            self.manager.watch("Open folder preview", &hit);
            if hit.clicked() {
                self.dock.folders.pick(ui.ctx(), self.deck.epoch);
            }
            end -= 29.;
        }
        let width: f32 = match pane {
            Pane::Terminal => 112.,
            Pane::Changes => 100.,
            _ => 88.,
        };
        let tab = Rect::from_min_size(bar.min, vec2(width.min((end - bar.left()).max(1.)), HEADER));
        let close = Rect::from_center_size(tab.right_center() - vec2(14., 0.), Vec2::splat(22.));
        let label = Rect::from_min_max(tab.min, pos2(close.left(), tab.bottom()));
        let p = ui.painter();
        p.hline(bar.x_range(), bar.bottom() - 0.5, (1., SOFT_LINE));
        symbol(p, label.left_center() + vec2(17., 0.), pane.icon(), PAPER);
        fit(
            p,
            Rect::from_min_max(label.min + vec2(31., 0.), label.max),
            pane.label(),
            11.5,
            PAPER,
        );
        p.hline(
            (tab.left() + 8.)..=(tab.right() - 2.),
            tab.bottom() - 1.,
            (2., PAPER),
        );
        let hit = tool(ui, pane.close(), close, Icon::Close, false);
        self.manager.watch(pane.close(), &hit);
        if hit.clicked() {
            self.set_pane(pane, false);
            ui.ctx().request_repaint();
            return false;
        }
        #[cfg(any(target_os = "macos", target_os = "linux", windows))]
        if pane == Pane::Files {
            let browse = ui
                .interact(label, ui.make_persistent_id("Browse files"), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand)
                .on_hover_text("Browse project files");
            browse.widget_info(|| {
                WidgetInfo::labeled(Role::Button, browse.enabled(), "Browse files")
            });
            self.manager.watch("Browse files", &browse);
            if browse.clicked() {
                #[cfg(target_os = "macos")]
                self.dock.folders.dismiss();
                if let Some(owner) = self.files_owner()
                    && !self.files.busy()
                    && self.deck.ready()
                {
                    self.file_preview = None;
                    self.files
                        .start(&owner, crate::workbench::Action::Select(None));
                }
            }
        }
        rect.min.y = bar.bottom();
        rect.is_positive()
    }
}
