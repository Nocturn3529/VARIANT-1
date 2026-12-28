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

#[derive(Clone, Copy)]
enum PanelWindow {
    Tool(Pane),
    Logs,
    Overview,
    Automations,
}

impl PanelWindow {
    fn label(self) -> &'static str {
        match self {
            Self::Tool(pane) => pane.label(),
            Self::Logs => "Log monitor",
            Self::Overview => "Overview",
            Self::Automations => "Automations",
        }
    }
}

struct Controls {
    compact: bool,
    strip: Rect,
    step: f32,
    right: Pos2,
}

impl Controls {
    fn new(rect: Rect) -> Self {
        let compact = rect.width() <= 980.;
        let tight = rect.width() <= 960.;
        let step = if tight { 30. } else { 32. };
        let margin = if tight { 4. } else { 8. };
        let end = rect.right_center() - vec2(margin + step * 0.5, 0.);
        let strip = if compact {
            let inset = if cfg!(target_os = "macos") { 82. } else { 8. };
            Rect::from_center_size(
                rect.left_center() + vec2(inset + step / 2., 0.),
                vec2(step, 28.),
            )
        } else {
            Rect::from_center_size(rect.center(), vec2(194., 28.))
        };
        Self {
            compact,
            strip,
            step,
            right: end,
        }
    }

    fn item(&self, index: usize) -> Rect {
        if self.compact {
            return self.strip;
        }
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
        if !line.compact {
            ui.painter().rect(
                line.strip,
                0.,
                PANEL,
                Stroke::new(1., EDGE),
                StrokeKind::Inside,
            );
        }
        let toggle = tool(
            ui,
            "Toggle conversations",
            line.item(0),
            Icon::Sidebar,
            sidebar,
        );
        let pending = self.deck.questions.pending_chats();
        if !sidebar && pending > 0 && self.deck.epoch != 0 {
            let detail = if pending == 1 {
                "1 chat needs input".into()
            } else {
                format!("{pending} chats need input")
            };
            let center = toggle.rect.right_top() + vec2(-6., 6.);
            let badge = if pending > 9 {
                "9+".into()
            } else {
                pending.to_string()
            };
            let size = if pending > 9 { 16. } else { 12. };
            ui.painter()
                .rect_filled(Rect::from_center_size(center, vec2(size, 12.)), 0., GREEN);
            ui.painter()
                .text(center, Align2::CENTER_CENTER, badge, semibold(10.), INK);
            toggle.widget_info(|| {
                WidgetInfo::labeled(
                    Role::Button,
                    toggle.enabled(),
                    format!("Toggle conversations · {detail}"),
                )
            });
            toggle.clone().on_hover_text(detail);
        }
        if toggle.clicked() {
            self.toggle_list(r.width(), false)
        }
        let header_menu = if line.compact {
            let slot = line.strip.translate(vec2(line.step, 0.));
            self.window_count() > 0
                && slot.right() + 4. < line.end(4).left()
                && self.window_button(ui, slot)
        } else {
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
            let windows_open = self.window_button(ui, line.item(3));
            let mut search = line.item(4);
            search.max.x = line.strip.right() - 2.;
            let x = search.left() + 1.;
            ui.painter()
                .vline(x, search.shrink(4.).y_range(), (1., EDGE));
            let hit = ui
                .interact(search, Id::unique("search chats"), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand);
            hit.widget_info(|| {
                WidgetInfo::labeled(Role::Button, hit.enabled(), "Find an action or chat")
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
                    FontId::monospace(10.5),
                    MUTED,
                );
            }
            if hit.on_hover_text("Find an action or chat").clicked() {
                self.open_commands(ui.ctx())
            }
            layout_open.is_some() || windows_open
        };
        let settings = line.end(0);
        ui.painter().vline(
            settings.left() - 5.,
            settings.shrink(5.).y_range(),
            (1., EDGE),
        );
        let preferences = tool(ui, "Settings", settings, Icon::Gear, self.settings.open);
        self.manager.watch("Settings", &preferences);
        if preferences.clicked() {
            self.leave_settings();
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
        pane_button(self, "Terminal", Pane::Terminal, Icon::Terminal);
        #[cfg(any(target_os = "macos", target_os = "linux", windows))]
        pane_button(self, "Project files", Pane::Files, Icon::Folder);
        header_menu
    }

    fn panel_windows(&self) -> impl Iterator<Item = PanelWindow> + use<> {
        use PanelWindow::*;
        let detached = |p| self.dock.detached(p).then_some(Tool(p));
        [
            detached(Pane::Files),
            detached(Pane::Changes),
            detached(Pane::Terminal),
            detached(Pane::Browser),
            self.footer_ui.logs_detached().then_some(Logs),
            self.footer_ui.overview_detached().then_some(Overview),
            self.tasks.window.is_some().then_some(Automations),
        ]
        .into_iter()
        .flatten()
    }

    pub(crate) fn window_count(&self) -> usize {
        self.windows
            .count()
            .saturating_sub(usize::from(self.windows.has_inline()))
            + self.panel_windows().count()
    }

    fn window_button(&mut self, ui: &mut Ui, slot: Rect) -> bool {
        let windows = tool(ui, "Chats and windows", slot, Icon::Windows, false);
        self.manager.watch("Chats and windows", &windows);
        let n = self.window_count();
        if n > 0 {
            ui.painter().text(
                slot.right_top() - vec2(2., 1.),
                Align2::RIGHT_TOP,
                n.to_string(),
                FontId::proportional(10.),
                PAPER,
            );
            windows.widget_info(|| {
                WidgetInfo::labeled(
                    Role::Button,
                    windows.enabled(),
                    format!("Chats and windows, {n} detached"),
                )
            });
        }
        Popup::menu(&windows)
            .show(|ui| self.windows_menu(ui))
            .is_some()
    }

    fn panel_window_menu(&mut self, ui: &mut Ui) {
        use PanelWindow::*;
        for (index, target) in self.panel_windows().enumerate() {
            if index == 0 {
                ui.separator();
                ui.weak("Panel windows");
            }
            let name = target.label();
            let (focus, dock) = ui
                .push_id(name, |ui| {
                    ui.horizontal(|ui| {
                        let focus = ui
                            .add_sized([146., 24.], Button::new(name))
                            .on_hover_text(format!("Focus {name}"));
                        let dock = ui
                            .add_sized([50., 24.], Button::new("Dock"))
                            .on_hover_text(format!("Dock {name}"));
                        self.manager.watch(&format!("Dock {name} window"), &dock);
                        (focus.clicked(), dock.clicked())
                    })
                    .inner
                })
                .inner;
            if !focus && !dock {
                continue;
            }
            match (target, dock) {
                (Tool(p), true) => self.return_panel(p, true),
                (Tool(p), false) => self.toggle_pane(p),
                (Overview, true) => self.footer_ui.dock_overview(),
                (Overview, false) => self.footer_ui.overview(),
                (Logs, true) => self.footer_ui.dock_logs(),
                (Logs, false) => self.footer_ui.logs(ui.ctx()),
                (Automations, true) => self.tasks.dock(),
                (Automations, false) => self.tasks.open(),
            }
            ui.close();
            ui.ctx().request_repaint();
            break;
        }
    }

    fn windows_menu(&mut self, ui: &mut Ui) {
        ui.set_width(212.);
        if ui.button("New chat").clicked() {
            self.change(None);
            ui.close();
            return;
        }
        if !self.pinned && !ui.ctx().embed_viewports() {
            self.panel_window_menu(ui);
            let mut first = true;
            for session in &self.deck.sessions {
                if !self.windows.detached(&session.id) {
                    continue;
                }
                if first {
                    ui.separator();
                    ui.weak("Chat windows");
                    first = false;
                }
                if self
                    .windows
                    .chat_menu_entry(ui, &session.id, &session.title, self.deck.epoch)
                {
                    ui.close();
                    ui.ctx().request_repaint();
                    return;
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
            if settings::Page::Peers.enabled(&self.deck) && !self.settings.open {
                let peers = ui.button("Peers");
                self.manager.watch("Open peer inbox", &peers);
                if peers
                    .on_hover_text("Inbox and directory for this chat")
                    .clicked()
                {
                    let query = self.settings_page(settings::Page::Peers);
                    self.post(query);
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
            assert_eq!(controls.compact, width <= 980);
            if width > 980 {
                assert_eq!(controls.strip.center(), bounds.center());
            } else {
                assert_eq!(
                    controls.item(0).left(),
                    if cfg!(target_os = "macos") { 82. } else { 8. }
                );
            }
            assert!(controls.strip.right() < controls.end(5).left());
            assert!(bounds.contains_rect(controls.end(0)));
        }
    }
}
