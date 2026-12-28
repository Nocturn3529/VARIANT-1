use super::*;

impl Dialog {
    fn title(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Updates => "Updates",
            Self::Kernels => "Kernel manager",
            Self::Logs => "Log monitor",
            Self::Chat(control) => control.label(),
        }
    }
    fn size(self) -> Vec2 {
        match self {
            Self::Overview => vec2(960., 540.),
            Self::Updates => vec2(490., 258.),
            Self::Kernels => vec2(790., 540.),
            Self::Logs => vec2(920., 480.),
            Self::Chat(turns::Control::Usage) => vec2(360., 326.),
            Self::Chat(turns::Control::Queue) => vec2(480., 320.),
            Self::Chat(_) => vec2(520., 430.),
        }
    }
}

enum Action {
    Close,
    PopOut,
    Return,
    Stay,
}

fn level(pin: bool) -> WindowLevel {
    if pin {
        WindowLevel::AlwaysOnTop
    } else {
        WindowLevel::Normal
    }
}

// The left side of the Mac title bar belongs to the native window controls.
// Keep both buttons inside the right-hand area reserved by utility_title.
pub(in crate::ui) fn chrome_button(
    ui: &mut Ui,
    rect: Rect,
    name: &str,
    selected: bool,
    enabled: bool,
) -> Response {
    let hit = ui.interact(
        rect,
        ui.scope_id().with(name),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    hit.widget_info(|| WidgetInfo::selected(Role::Button, enabled, selected, name));
    let hot = enabled && (hit.hovered() || hit.has_focus());
    if selected || hot {
        ui.painter()
            .rect_filled(rect, 0., if hot { RAISED } else { Color32::from_gray(35) });
    }
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        name,
        FontId::proportional(12.),
        if !enabled {
            MUTED
        } else if selected || hot {
            PAPER
        } else {
            SECONDARY
        },
    );
    if enabled {
        hit.on_hover_cursor(CursorIcon::PointingHand)
    } else {
        hit
    }
}

fn title_controls(
    ui: &mut Ui,
    manager: &mut sidebar::Manager,
    kind: Dialog,
    pin: &mut bool,
    dockable: bool,
) -> bool {
    let area = ui.available_rect_before_wrap();
    let top = Rect::from_min_size(area.min, vec2(area.width(), 34.));
    if cfg!(target_os = "macos") {
        crate::ui::windows::utility_title(ui, kind.title());
    } else {
        ui.allocate_exact_size(top.size(), Sense::hover());
        ui.painter()
            .hline(top.x_range(), top.bottom(), (1., SOFT_LINE));
        fit_font(
            ui.painter(),
            Rect::from_min_max(top.min + vec2(12., 0.), top.max - vec2(95., 0.)),
            kind.title(),
            semibold(13.),
            PAPER,
        );
    }
    let pin_rect = Rect::from_min_size(top.right_top() - vec2(36., 0.), vec2(36., 33.));
    let dock_rect = Rect::from_min_size(pin_rect.left_top() - vec2(52., 0.), vec2(52., 33.));
    let dock = chrome_button(ui, dock_rect, "Dock", false, dockable).on_hover_text(if dockable {
        "Return to the main window"
    } else {
        "Close the current dialog in the main window first"
    });
    manager.watch(&format!("Return {}", kind.title()), &dock);
    let toggle = chrome_button(ui, pin_rect, "Pin", *pin, true).on_hover_text(if *pin {
        "Stop keeping this window on top"
    } else {
        "Keep this window on top"
    });
    manager.watch(&format!("Pin {}", kind.title()), &toggle);
    if toggle.clicked() {
        *pin = !*pin;
        ui.ctx()
            .send_viewport_cmd(ViewportCommand::WindowLevel(level(*pin)));
        ui.ctx().request_repaint_of(ViewportId::ROOT);
    }
    dockable && dock.clicked()
}

impl Window {
    fn render(
        &mut self,
        ctx: &Context,
        kind: Dialog,
        manager: &mut sidebar::Manager,
        dockable: bool,
        mut body: impl FnMut(&mut Ui, &mut sidebar::Manager),
    ) -> bool {
        if !self.open {
            return false;
        }
        let id = ViewportId::from_hash_of(("footer window", kind.title()));
        let present = ctx.input(|i| i.raw.viewports.contains_key(&id));
        if ctx.embed_viewports() || (self.listed && !present) {
            return true;
        }
        self.listed |= present;
        let focus = std::mem::take(&mut self.focus);
        let pin = self.pin.get_or_insert(kind == Dialog::Logs);
        let builder = ViewportBuilder::default()
            .with_title(format!("{} · VARIANT-1", kind.title()))
            .with_inner_size(kind.size())
            .with_min_inner_size(if kind == Dialog::Logs {
                vec2(480., 280.)
            } else {
                vec2(410., 330.)
            })
            .with_window_level(level(*pin));
        let builder = crate::ui::windows::utility_viewport(builder);
        let outcome = ctx.show_viewport_immediate(id, builder, |ui, class| {
            if class != ViewportClass::Immediate {
                return Action::Return;
            }
            let view = ui.ctx().clone();
            if view.input(|i| i.viewport().close_requested()) {
                view.send_viewport_cmd(ViewportCommand::CancelClose);
                return Action::Close;
            }
            if view.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::W)) {
                return Action::Close;
            }
            if focus {
                view.send_viewport_cmd(ViewportCommand::Minimized(false));
                view.send_viewport_cmd(ViewportCommand::Focus);
            }
            ui.painter().rect_filled(ui.max_rect(), 0., INK);
            if title_controls(ui, manager, kind, pin, dockable) {
                view.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Visible(true));
                view.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Minimized(false));
                view.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Focus);
                return Action::Return;
            }
            let rect = ui.available_rect_before_wrap();
            body(&mut sub(ui, rect, kind.title()), manager);
            Action::Stay
        });
        if matches!(outcome, Action::Close) {
            self.hide();
        }
        if !matches!(outcome, Action::Stay) {
            ctx.request_repaint_of(ViewportId::ROOT);
        }
        matches!(outcome, Action::Return)
    }
}

fn header(ui: &mut Ui, manager: &mut sidebar::Manager, kind: Dialog, pop: bool) -> (Rect, Action) {
    let full = ui.max_rect();
    let top = Rect::from_min_size(full.min, vec2(full.width(), 36.));
    let p = ui.painter();
    p.hline(top.x_range(), top.bottom(), (1., SOFT_LINE));
    fit_font(
        p,
        top.shrink2(vec2(14., 0.)),
        kind.title(),
        semibold(14.),
        PAPER,
    );
    let mut action = Action::Stay;
    let x = Rect::from_center_size(top.right_center() - vec2(21., 0.), Vec2::splat(26.));
    let label = format!("Close {}", kind.title());
    let close = tool(ui, &label, x, Icon::Close, false);
    manager.watch(&label, &close);
    if close.clicked() {
        action = Action::Close;
    }
    if pop && matches!(kind, Dialog::Overview | Dialog::Logs) {
        let popout = tool(
            ui,
            &format!("Open {} in its own window", kind.title()),
            x.translate(vec2(-29., 0.)),
            Icon::Detach,
            false,
        );
        manager.watch(&format!("Pop out {}", kind.title()), &popout);
        if popout.clicked() {
            action = Action::PopOut;
        }
    }
    (Rect::from_min_max(top.left_bottom(), full.max), action)
}

impl Desktop {
    pub(in crate::ui) fn footer_surfaces(&mut self, ctx: &Context, blocked: bool) {
        let hidden = blocked
            || self.settings.open
            || self.tasks.open
            || self.deck.library.edit.is_some()
            || self.deck.deletion.active();
        if hidden {
            self.footer_ui.dialog = None;
            self.footer_ui.runtime.popup = None;
        }
        let state = &mut self.footer_ui;
        if !self.pinned && !self.trial_profile {
            let dockable = !hidden && !state.blocking();
            if state
                .monitor
                .render(ctx, Dialog::Logs, &mut self.manager, dockable, |ui, _| {
                    state.logs.panel(ui, &mut self.activity)
                })
            {
                if dockable {
                    state.dock_logs();
                } else {
                    state.monitor.hide();
                }
            }
        } else {
            state.monitor = Default::default();
            state.logs = Default::default();
            if state.dialog == Some(Dialog::Logs) {
                state.dialog = None;
            }
        }
        let dockable = !hidden && !state.blocking();
        if state.detached.render(
            ctx,
            Dialog::Overview,
            &mut self.manager,
            dockable,
            |ui, manager| state.overview.show(ui, manager),
        ) {
            if dockable {
                state.dock_overview();
            } else {
                state.detached.hide();
            }
        }
        let Some(dialog) = self.footer_ui.dialog else {
            return;
        };
        if let Dialog::Chat(kind) = dialog
            && !self.showing_control(kind)
        {
            self.footer_ui.dialog = None;
            return;
        }
        let size = dialog
            .size()
            .min(ctx.content_rect().size() - vec2(40., 40.))
            .max(vec2(250., 200.));
        let mut action = Action::Stay;
        let id = Id::unique(("footer dialog", dialog.title()));
        let modal = Modal::new(id)
            .area(Modal::default_area(id).fade_in(false))
            .frame(
                Frame::new()
                    .fill(INK)
                    .inner_margin(0)
                    .stroke((1., Color32::from_gray(53))),
            )
            .show(ctx, |ui| {
                ui.set_width(size.x);
                ui.set_height(size.y);
                let (area, pressed) = header(
                    ui,
                    &mut self.manager,
                    dialog,
                    !self.pinned && !ctx.embed_viewports(),
                );
                action = pressed;
                let mut content = sub(ui, area, dialog.title());
                match dialog {
                    Dialog::Overview => self
                        .footer_ui
                        .overview
                        .show(&mut content, &mut self.manager),
                    Dialog::Logs => self.footer_ui.logs.panel(&mut content, &mut self.activity),
                    Dialog::Chat(control) => {
                        let mut body = area.shrink(14.);
                        if control == turns::Control::Usage {
                            let bar =
                                Rect::from_min_max(body.left_bottom() - vec2(0., 26.), body.max);
                            body.max.y = bar.top() - 8.;
                            content
                                .painter()
                                .hline(bar.x_range(), bar.top() - 3., (1., SOFT_LINE));
                            self.usage_actions(&mut sub(&mut content, bar, "usage controls"));
                        }
                        let mut page = sub(&mut content, body, "action");
                        page.spacing_mut().item_spacing.y = 6.;
                        let expanded = control == turns::Control::Agents
                            && self.deck.agents.state().is_some_and(|s| s.detail.is_some());
                        let id = (
                            control.label(),
                            &self.deck.active,
                            self.deck.epoch,
                            expanded,
                        );
                        let id = ui.make_persistent_id(id);
                        ScrollArea::vertical()
                            .id_salt(id)
                            .auto_shrink([false, false])
                            .show(&mut page, |ui| {
                                ui.push_id(id, |ui| self.turn_panel(ui, control));
                            });
                    }
                    Dialog::Kernels | Dialog::Updates => {
                        let mut page = sub(&mut content, area.shrink(13.), "body");
                        page.spacing_mut().item_spacing.y = 6.;
                        ScrollArea::vertical()
                            .auto_shrink([false, false])
                            .show(&mut page, |ui| {
                                if dialog == Dialog::Kernels {
                                    self.kernel_manager(ui);
                                } else {
                                    self.footer_ui.updates.updates(
                                        ui,
                                        &self.logo,
                                        self.application_version.as_deref(),
                                    );
                                }
                            });
                    }
                }
            });
        if matches!(action, Action::PopOut) {
            if dialog == Dialog::Logs {
                self.footer_ui.monitor.show();
            } else {
                self.footer_ui.detached.show();
            }
            self.footer_ui.dialog = None;
            ctx.request_repaint();
        } else if matches!(action, Action::Close)
            || modal.should_close()
            || ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::W))
        {
            if dialog == Dialog::Kernels {
                self.continuity.cancel();
                self.drop_recent();
            }
            self.footer_ui.dialog = None;
            ctx.request_repaint();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_titles_have_separate_clickable_dock_and_pin_targets() {
        for kind in [Dialog::Overview, Dialog::Logs] {
            let ctx = Context::default();
            desktop_style(&ctx);
            let mut manager = sidebar::Manager::default();
            let mut draw = |pin: &mut bool, dockable: bool, click: Option<f32>| {
                let mut input = RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(410., 280.))),
                    ..Default::default()
                };
                if let Some(offset) = click {
                    let pos = pos2(410. - offset, 17.);
                    input.events.push(Event::PointerMoved(pos));
                    for pressed in [true, false] {
                        input.events.push(Event::PointerButton {
                            pos,
                            pressed,
                            button: PointerButton::Primary,
                            modifiers: Modifiers::NONE,
                        });
                    }
                }
                let mut dock = false;
                let mut output = ctx.run_ui(input, |ui| {
                    dock = title_controls(ui, &mut manager, kind, pin, dockable);
                });
                output.textures_delta.clear();
                (dock, output)
            };
            let mut pinned = false;
            let (_, output) = draw(&mut pinned, true, None);
            for title in ["Dock", "Pin"] {
                assert!(
                    output.shapes.iter().any(
                        |s| matches!(&s.shape,Shape::Text(text) if text.galley.text() == title)
                    )
                );
            }
            for expected in [true, false] {
                let (dock, output) = draw(&mut pinned, true, Some(18.));
                assert!(!dock);
                assert_eq!(pinned, expected);
                assert!(
                    output.viewport_output[&ViewportId::ROOT]
                        .commands
                        .contains(&ViewportCommand::WindowLevel(level(expected)))
                );
            }
            assert!(!draw(&mut pinned, false, Some(58.)).0);
            draw(&mut pinned, true, None);
            assert!(draw(&mut pinned, true, Some(58.)).0);
            assert!(!pinned);
        }
    }

    #[test]
    fn docking_preserves_the_other_window_and_never_displaces_a_review() {
        let mut footer = Footer::default();
        footer.detached.show();
        footer.monitor.show();
        footer.monitor.pin = Some(false);
        footer.detached.pin = Some(true);
        footer.dialog = Some(Dialog::Kernels);
        footer.dock_overview();
        footer.dock_logs();
        assert!(footer.managing() && footer.overview_detached() && footer.logs_detached());
        footer.dialog = None;
        footer.dock_overview();
        assert!(footer.dialog == Some(Dialog::Overview) && !footer.overview_detached());
        assert!(footer.logs_detached());
        footer.dialog = None;
        footer.dock_logs();
        assert!(footer.dialog == Some(Dialog::Logs) && !footer.logs_detached());
        assert_eq!(footer.monitor.pin, Some(false));
        assert_eq!(footer.detached.pin, Some(true));
    }
}
