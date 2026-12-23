use super::*;

pub(super) fn link(ui: &mut Ui, r: Rect, icon: Icon, name: &str) -> Response {
    let response = ui
        .interact(r, ui.make_persistent_id(name), Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    response.widget_info(|| WidgetInfo::labeled(Role::Button, response.enabled(), name));
    let p = ui.painter();
    let active = response.hovered() || response.has_focus();
    if active {
        p.rect_filled(r, 0., PANEL);
    }
    let tint = if active {
        PAPER
    } else {
        Color32::from_gray(179)
    };
    symbol(p, r.left_center() + vec2(12., 0.), icon, tint);
    label(p, r.left_center() + vec2(24., 0.), name, 11., tint);
    response
}

struct Controls {
    strip: Rect,
    step: f32,
    right: Pos2,
}

impl Controls {
    fn new(rect: Rect) -> Self {
        let tight = rect.width() < 560.;
        let step = if tight { 24. } else { 32. };
        let width = if tight { 128. } else { 194. };
        let end = rect.right_center() - vec2(8. + step * 0.5, 0.);
        let x = rect
            .center()
            .x
            .min(end.x - step * 7. - width / 2.)
            .max(rect.left() + 80. + width / 2.);
        Self {
            strip: Rect::from_center_size(pos2(x, rect.center().y), vec2(width, 28.)),
            step,
            right: end,
        }
    }

    fn item(&self, index: usize) -> Rect {
        Rect::from_min_size(
            self.strip.min + vec2(3. + self.step * index as f32, 2.),
            vec2(self.step - 1., 24.),
        )
    }

    fn end(&self, index: usize) -> Rect {
        Rect::from_center_size(
            self.right
                - vec2(
                    self.step * index as f32 + if index > 0 { 9. } else { 0. },
                    0.,
                ),
            vec2(self.step - 1., 26.),
        )
    }
}

impl Desktop {
    pub(super) fn top(&mut self, ui: &mut Ui, r: Rect) -> bool {
        let drag = ui.interact(r, Id::unique("title area"), Sense::drag());
        if drag.drag_started() {
            ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag)
        }
        let line = Controls::new(r);
        let sidebar = if self.compact(r.width()) {
            self.list_only
        } else {
            self.sidebar
        };
        ui.painter().rect(
            line.strip,
            0.,
            PANEL,
            Stroke::new(1., EDGE),
            StrokeKind::Inside,
        );
        if tool(
            ui,
            "Toggle conversations",
            line.item(0),
            Icon::Sidebar,
            sidebar,
        )
        .clicked()
        {
            self.toggle_list(r.width(), false)
        }
        let layout = tool(ui, "Workbench layout", line.item(1), Icon::Layout, false);
        self.manager.watch("Workbench layout", &layout);
        let layout_open = Popup::menu(&layout).show(|ui| self.layout_menu(ui));
        let shown = self.right_visible();
        let label = if shown {
            "Hide right panel"
        } else {
            "Show right panel"
        };
        let right = tool(ui, label, line.item(2), Icon::Dock, shown);
        self.manager.watch(label, &right);
        if right
            .on_hover_text(if cfg!(target_os = "macos") {
                "⌘ ⌥ B"
            } else {
                "Ctrl Alt B"
            })
            .clicked()
        {
            self.toggle_right();
        }
        let windows = tool(ui, "Chats and windows", line.item(3), Icon::Windows, false);
        self.manager.watch("Chats and windows", &windows);
        let windows_open = Popup::menu(&windows).show(|ui| self.windows_menu(ui));
        let mut search = line.item(4);
        search.max.x = line.strip.right() - 2.;
        let x = search.left() + 1.;
        ui.painter()
            .vline(x, search.shrink(4.).y_range(), (1., EDGE));
        let hit = ui
            .interact(search, Id::unique("search chats"), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        hit.widget_info(|| {
            WidgetInfo::labeled(Role::Button, hit.enabled(), "Search conversations")
        });
        if hit.hovered() || hit.has_focus() {
            ui.painter().rect_filled(search.shrink(1.), 0., RAISED);
        }
        symbol(
            ui.painter(),
            search.left_center() + vec2(15., 0.),
            Icon::Search,
            SECONDARY,
        );
        if search.width() > 45. {
            ui.painter().text(
                search.right_center() - vec2(6., 0.),
                Align2::RIGHT_CENTER,
                if cfg!(target_os = "macos") {
                    "⌘ K"
                } else {
                    "Ctrl K"
                },
                FontId::proportional(10.5),
                MUTED,
            );
        }
        if hit.on_hover_text("Search conversations").clicked() {
            self.toggle_list(r.width(), true)
        }
        let settings = line.end(0);
        ui.painter().vline(
            settings.left() - 5.,
            settings.shrink(5.).y_range(),
            (1., EDGE),
        );
        let preferences = tool(ui, "Settings", settings, Icon::Gear, self.settings.open);
        self.manager.watch("Settings", &preferences);
        if preferences.clicked() {
            self.settings.discard_external(&mut self.deck);
            self.settings.toggle();
            self.menu = false;
        }
        let mut index = 1;
        let mut pane_button = |this: &mut Self, name, pane, icon| {
            let hit = tool(
                ui,
                name,
                line.end(index),
                icon,
                this.dock.visible(pane) && !this.list_only,
            );
            index += 1;
            this.manager.watch(name, &hit);
            if hit.clicked() {
                this.toggle_pane(pane)
            }
        };
        #[cfg(target_os = "macos")]
        pane_button(self, "Browser", Pane::Browser, Icon::Globe);
        #[cfg(windows)]
        if self.browser_available() {
            pane_button(self, "Browser", Pane::Browser, Icon::Globe);
        }
        #[cfg(any(target_os = "macos", target_os = "linux", windows))]
        pane_button(self, "Review changes", Pane::Changes, Icon::Changes);
        if self.config.runtime == Runtime::Native {
            pane_button(self, "Terminal", Pane::Terminal, Icon::Terminal);
        }
        #[cfg(any(target_os = "macos", target_os = "linux", windows))]
        pane_button(self, "Project files", Pane::Files, Icon::Folder);
        if !sidebar
            && line.end(index).left() > line.strip.right() + 3.
            && tool(ui, "New chat", line.end(index), Icon::Plus, false).clicked()
        {
            self.change(None)
        }
        layout_open.is_some() || windows_open.is_some()
    }

    fn windows_menu(&mut self, ui: &mut Ui) {
        ui.set_width(212.);
        if ui.button("New chat").clicked() {
            self.change(None);
            ui.close();
            return;
        }
        if self.config.runtime == Runtime::Native && !self.pinned && !ui.ctx().embed_viewports() {
            let mut first = true;
            for session in &self.deck.sessions {
                if !self.windows.contains(&session.id) {
                    continue;
                }
                if first {
                    ui.separator();
                    ui.weak("Chat windows");
                    first = false;
                }
                if ui.add(Button::new(&session.title).truncate()).clicked() {
                    self.windows.focus(&session.id);
                    ui.close();
                }
            }
        }
        if self.can_open_control(turns::Control::Usage) {
            ui.separator();
            ui.weak("Current chat");
            use turns::Control;
            for control in [
                Control::Goal,
                Control::Queue,
                Control::Agents,
                Control::Tools,
                Control::Usage,
            ] {
                if !self.can_open_control(control) {
                    continue;
                }
                let action = ui.button(control.label());
                self.manager.watch(control.label(), &action);
                if action.clicked() {
                    self.open_control(control);
                    ui.close();
                    return;
                }
            }
            let refresh = ui.add_enabled(self.can_refresh_chat(), Button::new("Refresh chat"));
            self.manager.watch("Refresh chat", &refresh);
            if refresh.clicked() {
                for cmd in self.deck.refresh_usage() {
                    self.post(Some(cmd));
                }
                for cmd in self.deck.refresh_control_state() {
                    self.post(Some(cmd));
                }
                ui.close();
            }
        }
    }

    pub(super) fn can_refresh_chat(&self) -> bool {
        self.deck.ready()
            && self
                .deck
                .current()
                .is_some_and(|chat| !chat.mutation.waiting())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_stays_clear_of_system_and_tool_buttons() {
        for width in 480..=1600 {
            let bounds = Rect::from_min_size(Pos2::ZERO, vec2(width as f32, 36.));
            let controls = Controls::new(bounds);
            assert!(controls.strip.left() >= 79.9);
            assert!(controls.strip.right() < controls.end(5).left());
            assert!(bounds.contains_rect(controls.end(0)));
        }
    }
}
