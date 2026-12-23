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

impl Window {
    fn render(
        &mut self,
        ctx: &Context,
        kind: Dialog,
        pin: bool,
        mut body: impl FnMut(&mut Ui) -> Action,
    ) -> bool {
        if !self.open {
            return false;
        }
        let id = ViewportId::from_hash_of(("footer window", kind.title()));
        let present = ctx.input(|i| i.raw.viewports.contains_key(&id));
        if ctx.embed_viewports() || (self.listed && !present) {
            *self = Self::default();
            return true;
        }
        self.listed |= present;
        let focus = std::mem::take(&mut self.focus);
        let builder = ViewportBuilder::default()
            .with_title(format!("{} · VARIANT-1", kind.title()))
            .with_inner_size(kind.size())
            .with_min_inner_size(if kind == Dialog::Logs {
                vec2(480., 280.)
            } else {
                vec2(410., 330.)
            })
            .with_window_level(if pin {
                WindowLevel::AlwaysOnTop
            } else {
                WindowLevel::Normal
            });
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
            body(ui)
        });
        if !matches!(outcome, Action::Stay) {
            *self = Self::default();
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
    if pop && kind == Dialog::Overview {
        let popout = tool(
            ui,
            "Open Overview in its own window",
            x.translate(vec2(-29., 0.)),
            Icon::Detach,
            false,
        );
        manager.watch("Pop out Overview", &popout);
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
        if !self.pinned && !self.trial_profile && self.config.runtime == Runtime::Native {
            let state = &mut self.footer_ui;
            if state
                .monitor
                .render(ctx, Dialog::Logs, state.logs.pin, |ui| {
                    state.logs.panel(ui, &mut self.activity, true);
                    Action::Stay
                })
                && !hidden
            {
                state.open(Dialog::Logs);
            }
        } else {
            self.footer_ui.monitor = Default::default();
        }
        let state = &mut self.footer_ui;
        if state.detached.render(ctx, Dialog::Overview, false, |ui| {
            let rect = ui.max_rect();
            let top = Rect::from_min_size(rect.min, vec2(rect.width(), 32.));
            ui.painter().rect_filled(rect, 0., INK);
            ui.painter()
                .hline(top.x_range(), top.bottom(), (1., SOFT_LINE));
            fit_font(
                ui.painter(),
                top.shrink2(vec2(12., 0.)),
                "Overview",
                semibold(13.),
                PAPER,
            );
            let dock = tool(
                ui,
                "Return Overview to main window",
                Rect::from_center_size(top.right_center() - vec2(22., 0.), Vec2::splat(25.)),
                Icon::Dock,
                false,
            );
            self.manager.watch("Return Overview", &dock);
            let mut body = sub(
                ui,
                Rect::from_min_max(top.left_bottom(), rect.max),
                "overview window",
            );
            state.overview.show(&mut body, &mut self.manager);
            if dock.clicked() {
                Action::Return
            } else {
                Action::Stay
            }
        }) && !hidden
        {
            state.open(Dialog::Overview);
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
        let modal = Modal::new(Id::unique(("footer dialog", dialog.title())))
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
                    Dialog::Logs => {
                        self.footer_ui
                            .logs
                            .panel(&mut content, &mut self.activity, false)
                    }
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
            self.footer_ui.detached.show();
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
