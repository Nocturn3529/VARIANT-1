use super::*;

fn tabs_table(ui: &mut Ui, tabs: &[Tab], manager: &mut sidebar::Manager) -> Option<Choice> {
    let mut choice = None;
    ui.label("Choose a tab to preview its visible page before adding an image to this draft.");
    ui.separator();
    ScrollArea::vertical()
        .max_height((ui.ctx().content_rect().height() - 230.).clamp(90., 384.))
        .id_salt("managed tab selection")
        .show(ui, |ui| {
            for (index, tab) in tabs.iter().enumerate() {
                if index > 0 {
                    ui.separator();
                }
                ui.horizontal(|ui| {
                    ui.weak(format!("{:02}", index + 1));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let button = ui.add(Button::new("Preview…"));
                        if index == 0 {
                            manager.watch("Preview managed tab", &button);
                        }
                        if button.clicked() {
                            choice = Some(Choice::Capture(index));
                        }
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.add(Label::new(RichText::new(&tab.origin).monospace()).wrap());
                        });
                    });
                });
            }
        });
    choice
}

impl Session {
    fn show(&mut self, ctx: &Context, app: &mut Desktop) -> Checked<Option<Choice>> {
        self.valid(app, Instant::now())?;
        if let Step::Preview(_, _, stage) = &mut self.step {
            stage.poll(ctx, &app.deck.current().ok_or(INVALID)?.files)?;
        }
        ctx.request_repaint_after(Duration::from_millis(200));
        #[cfg(target_os = "macos")]
        app.browser.hide();
        let modal = Modal::new(Id::unique("managed browser tabs"))
            .frame(Frame::new().fill(PANEL).inner_margin(16).stroke((1., EDGE)))
            .show(ctx, |ui| {
                ui.set_width((ctx.content_rect().width() - 72.).clamp(248., 620.));
                if let Step::Preview(tab, _, stage @ Stage::Ready { .. }) = &self.step {
                    return review(
                        ui,
                        stage,
                        &tab.origin,
                        self.expires,
                        app.deck.title(),
                        &mut app.manager,
                    )
                    .map(|action| match action {
                        Action::Add => Choice::Add,
                        Action::Cancel => Choice::Cancel,
                    });
                }
                ui.horizontal(|ui| {
                    ui.strong("Managed browser tabs");
                    ui.separator();
                    ui.add(Label::new(app.deck.title()).truncate());
                });
                ui.separator();
                let mut choice = None;
                match &self.step {
                    Step::Listing => {
                        ui.weak("Checking open tabs…");
                    }
                    Step::List(tabs) if tabs.is_empty() => {
                        ui.weak("No web pages are open in this chat’s managed browser.");
                    }
                    Step::List(tabs) => choice = tabs_table(ui, tabs, &mut app.manager),
                    Step::Capturing(_) | Step::Preview(..) => {
                        ui.weak("Preparing the preview…");
                    }
                    Step::Confirming(..) => {
                        ui.weak("Verifying the tab before adding the image…");
                    }
                }
                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    if ui.add(Button::new("Cancel")).clicked() {
                        choice = Some(Choice::Cancel);
                    }
                    let seconds = self
                        .expires
                        .saturating_duration_since(Instant::now())
                        .as_millis()
                        .div_ceil(1000);
                    ui.weak(format!("Expires in {seconds} s"));
                });
                choice
            });
        Ok(if modal.should_close() {
            Some(Choice::Cancel)
        } else {
            modal.inner
        })
    }
}

impl Desktop {
    pub(super) fn can_capture_managed(&self) -> bool {
        #[cfg(target_os = "macos")]
        let registered = self.browser.registered() && self.attachments.tab.is_none();
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        let registered = self.deck.managed_browser.ready() && self.deck.history_error().is_none();
        #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
        let registered = false;
        registered
            && self.attachments.managed_available
            && !self.pinned
            && !self.windows.contains(&self.deck.active)
            && self.attachments_allowed()
            && !self.dock.dragging()
            && self.dock.visible(Pane::Chat)
    }

    #[cfg(target_os = "macos")]
    pub(in crate::ui) fn managed_tab_button(&mut self, ui: &mut Ui) {
        if self.can_capture_managed() && self.managed_button(ui, true) {
            ui.close();
            self.review_managed_tabs(None);
        }
    }

    #[cfg(any(windows, target_os = "linux"))]
    pub(in crate::ui) fn managed_review_button(&mut self, ui: &mut Ui) -> bool {
        self.managed_button(ui, false)
    }
    fn managed_button(&mut self, ui: &mut Ui, menu: bool) -> bool {
        let available = self.deck.can_attach()
            && !self.attachments.busy()
            && self.dock.visible(Pane::Chat)
            && self
                .deck
                .current()
                .is_some_and(|c| filename(&c.files).is_some());
        let button = if menu {
            attachments::tool_row(ui, Icon::Windows, "Review managed tabs", available)
        } else {
            ui.add_enabled(available, Button::new("Review managed tabs…"))
        }
        .on_hover_text("List web pages already open in this chat’s managed browser.")
        .on_disabled_hover_text(
            if self.dock.visible(Pane::Chat) && self.deck.can_attach() {
                "Remove an attachment to make room."
            } else {
                "Open an idle chat that accepts images."
            },
        );
        self.manager.watch("Review managed tabs", &button);
        button.clicked()
    }

    pub(in crate::ui) fn review_managed_tabs(&mut self, revision: Option<u64>) {
        if !self.can_capture_managed() || self.attachments.busy() {
            return;
        }
        if let Some(chat) = self.deck.chats.get_mut(&self.deck.active)
            && matches!(chat.notice.as_str(), FAILED | INVALID | UNAVAILABLE | STALE)
        {
            chat.notice.clear()
        }
        let (session, command) =
            Session::open(&self.deck.active, self.deck.epoch, Instant::now(), revision);
        self.attachments.managed = Some(session);
        self.post(Some(command));
    }

    #[cfg(any(target_os = "windows", target_os = "linux"))]
    pub(in crate::ui) fn permits_managed_preview(&self, command: &Value, now: Instant) -> bool {
        let Some(mut pending) = self
            .attachments
            .managed
            .as_ref()
            .filter(|s| s.scoped && s.valid(self, now).is_ok())
            .and_then(|s| s.outgoing())
        else {
            return false;
        };
        let matches = pending == *command;
        erase(&mut pending);
        matches
    }

    fn managed_notice(&mut self, session: &Session, error: &'static str) {
        if session.owner == self.deck.active
            && session.epoch == self.deck.epoch
            && let Some(chat) = self.deck.chats.get_mut(&session.owner)
        {
            chat.notice = error.into();
        }
    }

    pub(in crate::ui) fn managed_failed(&mut self, receipt: &Value) -> bool {
        if let Some(s) = self.attachments.managed.take_if(|s| s.matches(receipt)) {
            self.managed_notice(&s, UNAVAILABLE);
            return true;
        }
        false
    }

    pub(in crate::ui) fn managed_response(&mut self, ctx: &Context, msg: &mut Value) -> bool {
        if msg["type"] == "error" {
            return self.managed_failed(msg);
        }
        if !matches!(
            msg["type"].as_str(),
            Some("browser:managed:tabs" | "browser:managed:captured" | "browser:managed:confirmed")
        ) {
            return false;
        }
        if let Some(mut state) = self.attachments.managed.take_if(|s| s.matches(msg)) {
            let now = Instant::now();
            let result = state.valid(self, now).and_then(|()| {
                let files = &mut self.deck.chats.get_mut(&state.owner).ok_or(INVALID)?.files;
                if let Some(file) = state.receive(msg, ctx, files, now)? {
                    files.add(vec![file])?;
                    return Ok(true);
                }
                Ok(false)
            });
            match result {
                Ok(true) => (),
                Ok(false) => self.attachments.managed = Some(state),
                Err(error) => self.managed_notice(&state, error),
            }
        }
        erase(msg);
        true
    }

    pub(in crate::ui) fn managed_modal(&mut self, ctx: &Context, blocked: bool) {
        let Some(mut state) = self.attachments.managed.take() else {
            return;
        };
        if blocked {
            return;
        }
        match state.show(ctx, self) {
            Err(reason) => self.managed_notice(&state, reason),
            Ok(Some(Choice::Cancel)) => (),
            Ok(None) => self.attachments.managed = Some(state),
            Ok(Some(choice)) => {
                let now = Instant::now();
                match state
                    .valid(self, now)
                    .and_then(|()| state.command(now, choice))
                {
                    Ok(message) => {
                        self.attachments.managed = Some(state);
                        self.post(Some(message));
                    }
                    Err(reason) => self.managed_notice(&state, reason),
                }
            }
        }
    }
}
