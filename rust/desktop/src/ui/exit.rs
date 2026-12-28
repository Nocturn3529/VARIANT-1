use super::*;
use review::{LABELS, Local, Report, Review};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

#[cfg(target_os = "macos")]
mod macos;
mod review;
#[cfg(target_os = "macos")]
pub(crate) use macos::install_quit;
#[cfg(test)]
mod tests;

pub(super) const RESULT: &str = review::RESULT;

#[derive(Default)]
pub(super) struct Exit {
    pub(super) available: Option<bool>,
    pub(super) signal: Arc<AtomicBool>,
    state: Review,
}

impl Exit {
    pub(super) fn receive(&mut self, frame: &Value) {
        self.state.receive(frame, Instant::now());
    }
}

impl Local {
    fn count_chats(&mut self, deck: &Deck) {
        for (id, chat) in &deck.chats {
            self.drafts += usize::from(chat.has_draft() || chat.has_rejected());
            self.edits += usize::from(chat.goals.editor.is_some());
            self.pending += usize::from(
                chat.pending.is_some()
                    || !chat.controls_idle()
                    || !chat.controls.items.is_empty()
                    || chat.mutation.writing()
                    || deck.questions.pending(id),
            );
        }
        self.edits += usize::from(
            deck.library
                .edit
                .as_ref()
                .is_some_and(|e| e.title != e.original.title || e.root != e.original.root),
        );
        self.pending += usize::from(
            deck.library.edit.as_ref().is_some_and(|e| e.busy())
                || deck.deletion.active()
                || deck.setting.is_some(),
        );
    }

    fn count(&mut self, app: &Desktop) {
        self.count_chats(&app.deck);
        self.edits += app.deck.notebook.dirty_count();
        self.pending += usize::from(app.deck.notebook.writing());
        self.count_settings(&app.settings, app.accounts.as_ref());
        self.pending += usize::from(app.settings_receipts.pending());
        if app.exit.available != Some(true)
            && app
                .settings
                .local
                .as_ref()
                .and_then(|p| p.hub.as_ref())
                .is_some_and(|h| h.jobs.iter().any(|j| j.status == "running"))
        {
            self.pending += 1;
        }
        self.drafts += usize::from(!app.console.line.is_empty());
        self.edits += usize::from(app.tasks.editor.is_some());
        self.pending += usize::from(
            app.console.writing()
                || app.console.direct.pending()
                || app.server.as_ref().is_some_and(|s| s.saving())
                || app.attachments.busy()
                || app.dictating()
                || app.computer.pending.is_some()
                || app.reviews.pending.is_some()
                || app.tasks.busy()
                || app.continuity.writing()
                || app.tools.writing(),
        );
        #[cfg(target_os = "macos")]
        {
            use crate::voice::{reply, sample};
            self.pending += usize::from(
                app.manual_reply
                    .as_ref()
                    .is_some_and(|p| matches!(p.step, reply::Step::Waiting))
                    || matches!(
                        app.settings.voice.as_ref().and_then(|p| p.sample_step()),
                        Some(sample::Step::Waiting { .. } | sample::Step::Cancelling)
                    ),
            );
        }
        #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
        {
            self.files += app.files.dirty_count();
            self.file_busy |= app.files.busy();
        }
    }

    fn count_settings(
        &mut self,
        settings: &settings::Settings,
        accounts: Option<&crate::accounts::Accounts>,
    ) {
        use crate::accounts::{Stage, endpoints::Page};
        self.edits += usize::from(settings.editing());
        self.pending += usize::from(settings.saving());
        if let Some(account) = accounts {
            self.pending += usize::from(account.saving());
            match &account.stage {
                Stage::EditAccess(edit) => {
                    self.edits += usize::from(edit.next != edit.status.saved)
                }
                Stage::ReviewAccess { .. }
                | Stage::ReviewKey(_)
                | Stage::EditFoundry(_)
                | Stage::ReviewFoundry(_) => self.edits += 1,
                Stage::Endpoints(panel)
                    if matches!(panel.page, Page::Form { .. } | Page::Review(_)) =>
                {
                    self.edits += 1
                }
                _ => (),
            }
        }
    }
}

impl Desktop {
    fn exit_risk(&self) -> Local {
        let mut totals = Local::default();
        totals.count(self);
        for view in self.windows.for_exit() {
            totals.detached += 1;
            totals.count(view);
        }
        totals
    }

    pub(crate) fn quit_active(&self) -> bool {
        self.exit.state.active()
    }

    #[cfg(feature = "smoke")]
    pub(crate) fn scripted_exit(&self, ctx: &Context) {
        self.exit.signal.store(true, Ordering::Release);
        ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Close);
    }

    fn ask_to_exit(&mut self) {
        if self.pinned || self.quit_active() {
            return;
        }
        let available = self.exit.available;
        let risk = self.exit_risk();
        if let Some(message) = self.exit.state.begin(
            self.deck.epoch,
            &self.deck.active,
            risk,
            available,
            Instant::now(),
        ) && !Link::send(self.link.as_ref(), self.deck.epoch, message)
        {
            self.exit.state.failed();
        }
    }

    pub(super) fn request_exit(&mut self, ctx: &Context) {
        self.ask_to_exit();
        self.settle_exit(ctx);
    }

    pub(super) fn observe_exit(&mut self, ctx: &Context) {
        if self.pinned || ctx.viewport_id() != ViewportId::ROOT {
            return;
        }
        let shortcut = self.windows.take_quit();
        #[cfg(target_os = "macos")]
        let shortcut = macos::take_request() || shortcut;
        #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
        let action = self.status_menu.poll();
        #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
        let shortcut = action.is_some_and(|a| a.request_quit(ctx, self.quit_active())) || shortcut;
        let direct = self.exit.signal.swap(false, Ordering::AcqRel);
        let closing = shortcut || ctx.input(|i| i.viewport().close_requested());
        if direct {
            self.exit.state.direct(self.exit_risk());
        } else if closing {
            self.ask_to_exit();
        }
        #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
        if !direct
            && !closing
            && !self.quit_active()
            && let Some(action) = action
        {
            self.menu_preferences(action);
        }
    }

    pub(super) fn settle_exit(&mut self, ctx: &Context) {
        if self.pinned || !self.quit_active() || ctx.viewport_id() != ViewportId::ROOT {
            return;
        }
        let local = self.exit_risk();
        let s = &mut self.exit.state;
        s.advance(self.deck.epoch, &self.deck.active, local, Instant::now());
        if ctx.input(|i| i.viewport().close_requested()) {
            if !s.permitted() {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            }
        } else if s.send_close() {
            ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Close);
        }
        if s.wake() {
            crate::host::activation::show_root(ctx);
        }
        if s.checking() || s.finishing_file() {
            ctx.request_repaint_after(Duration::from_millis(60));
        }
    }

    pub(super) fn exit_dialog(&mut self, ctx: &Context) {
        if self.exit.state.permitted() {
            return;
        }
        let local = self.exit_risk();
        let report = self.exit.state.report();
        match decision(ctx, local, report, &mut self.manager) {
            Some(Choice::Keep) => self.exit.state.cancel(),
            Some(Choice::Minimize) => {
                self.exit.state.cancel();
                ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Minimized(true));
            }
            Some(Choice::Quit) => {
                self.exit.state.confirm(local);
                self.settle_exit(ctx);
            }
            None => (),
        }
    }
}

#[derive(PartialEq, Eq, Debug)]
enum Choice {
    Keep,
    Minimize,
    Quit,
}

fn decision(
    ctx: &Context,
    local: Local,
    report: Option<Report>,
    manager: &mut sidebar::Manager,
) -> Option<Choice> {
    let mut keep = false;
    let mut minimize = false;
    let mut quit = false;
    let prompt = Modal::new(Id::unique("desktop-exit")).show(ctx, |ui| {
        ui.set_width(380_f32.min((ctx.content_rect().width() - 52.).max(220.)));
        ui.heading(if report.is_some() {
            "Quit VARIANT-1?"
        } else if local.file_busy {
            "Finishing file operation…"
        } else {
            "Checking activity…"
        });
        ui.add_space(4.);
        ScrollArea::vertical()
            .auto_shrink([false, true])
            .max_height((ctx.content_rect().height() - 164.).clamp(96., 410.))
            .show(ui, |ui| {
                describe(ui, local, report);
            });
        ui.add_space(8.);
        ui.horizontal_wrapped(|ui| {
            let response = ui.button("Keep working");
            manager.watch("Keep editing", &response);
            keep = response.clicked();
            minimize = ui.button("Minimize").clicked();
            if report.is_some() {
                let label = if local.files > 0 || local.drafts > 0 || local.edits > 0 {
                    "Discard and quit"
                } else {
                    "Quit"
                };
                quit = ui
                    .add_enabled(!local.file_busy, Button::new(label))
                    .clicked();
            }
        });
    });
    if keep || prompt.should_close() {
        Some(Choice::Keep)
    } else if minimize {
        Some(Choice::Minimize)
    } else if quit {
        Some(Choice::Quit)
    } else {
        None
    }
}

fn describe(ui: &mut Ui, local: Local, report: Option<Report>) {
    if local.files > 0 {
        ui.label(format!("Files with unsaved changes · {}", local.files));
    }
    if local.drafts > 0 {
        ui.label(format!("Unsent drafts · {}", local.drafts));
    }
    if local.edits > 0 {
        ui.label(format!("Open edits · {}", local.edits));
    }
    if local.pending > 0 {
        ui.label("Some input or work is still pending.");
    }
    if local.detached > 0 {
        ui.label(format!(
            "Other chat windows that will close · {}",
            local.detached
        ));
    }
    if local.file_busy {
        ui.label("Wait for file operations to finish before quitting.");
    }
    match report {
        Some(Report::Missing) => {
            ui.label(
                "The desktop couldn’t confirm activity in this profile. Work may still be running.",
            );
        }
        Some(Report::Counts(counts)) if counts != [0; 8] => {
            ui.separator();
            ui.strong("Across this profile");
            for (name, value) in LABELS.into_iter().zip(counts) {
                if value > 0 {
                    ui.label(format!("{name} · {value}"));
                }
            }
            ui.weak("The same work can appear in more than one count.");
        }
        None => return,
        _ => (),
    }
    ui.add_space(4.);
    ui.label("Quitting discards unsaved work and can interrupt running tasks. Requests already sent may still take effect.");
    ui.weak("Minimize keeps the app running.");
}
