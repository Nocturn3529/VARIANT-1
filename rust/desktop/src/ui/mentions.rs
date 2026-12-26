use super::*;
use crate::deck::mentions::{Directory, Draft, Reference};
use std::time::Instant;

#[cfg(target_os = "macos")]
pub(super) mod tabs;

enum Action {
    Read(bool),
    Choose(Reference),
    Close,
}

fn directory(ui: &mut Ui, panel: &mut Directory, draft: &Draft) -> Option<Action> {
    let mut action = None;
    ui.horizontal_wrapped(|ui| {
        ui.strong("Mention a peer");
        if ui.button("Cancel").clicked() {
            action = Some(Action::Close);
        }
    });
    ui.label("Sending includes the peer’s name and ID in your message to the model. A mention never contacts the peer.");
    ui.horizontal(|ui| {
        let edit = ui.add(
            TextEdit::singleline(&mut panel.search)
                .hint_text("Filter peers")
                .char_limit(200)
                .desired_width((ui.available_width() - 80.).max(80.)),
        );
        if edit.changed() {
            panel.search_changed();
        }
        if ui
            .add_enabled(!panel.loading(), Button::new("Search"))
            .clicked()
            || !panel.loading() && edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter))
        {
            action = Some(Action::Read(false));
        }
    });
    if panel.loading() {
        ui.weak("Reading the peer directory…");
        ui.ctx().request_repaint_after(Duration::from_millis(250));
    }
    if !panel.notice.is_empty() {
        ui.weak(panel.notice);
    }
    ScrollArea::vertical()
        .id_salt("mention-peers")
        .max_height((ui.ctx().content_rect().height() - 260.).clamp(112., 410.))
        .show(ui, |ui| {
            for choice in &panel.rows {
                ui.separator();
                ui.add(Label::new(&choice.label).wrap());
                ui.add(Label::new(RichText::new(&choice.detail).monospace().weak()).wrap());
                let added = draft.contains(choice);
                if ui
                    .add_enabled(
                        !added,
                        Button::new(if added { "Added" } else { "Add to draft" }),
                    )
                    .clicked()
                {
                    action = Some(Action::Choose(choice.clone()));
                }
            }
        });
    if panel.has_more() && ui.button("Next page").clicked() {
        action = Some(Action::Read(true));
    }
    action
}

impl Desktop {
    pub(super) fn validate_mentions(&mut self) -> bool {
        if self
            .deck
            .current()
            .is_none_or(|chat| chat.mentions.is_empty())
        {
            return true;
        }
        if self.pinned || self.trial_profile || self.windows.contains(&self.deck.active) {
            return false;
        }
        #[cfg(target_os = "macos")]
        if self
            .deck
            .current()
            .is_some_and(|chat| chat.mentions.has_tabs())
        {
            let live = self.browser.mention_tabs(&self.deck.active);
            if let Some(chat) = self.deck.chats.get_mut(&self.deck.active)
                && !chat.mentions.tabs_current(&live)
            {
                chat.mentions.invalidate();
                chat.notice =
                    "A tab changed. Remove the old mentions and choose them again before sending."
                        .into();
                return false;
            }
        }
        true
    }

    pub(super) fn mentions_allowed(&self) -> bool {
        !self.pinned
            && !self.trial_profile
            && !self.windows.contains(&self.deck.active)
            && self.deck.can_mention()
            && self.attachments_allowed()
    }

    pub(super) fn close_inline_peers(&mut self) {
        if std::mem::take(&mut self.attachments.inline_directory) {
            self.attachments.directory = None;
        }
    }

    pub(super) fn inline_peers(&mut self, ctx: &Context) {
        let now = Instant::now();
        if self.attachments.inline_directory
            && self
                .attachments
                .directory
                .as_ref()
                .is_none_or(|d| !d.current(&self.deck))
        {
            self.close_inline_peers();
        }
        // Read the same local directory as the explicit picker. Do not send any
        // surrounding draft text or keystrokes as a search query.
        if self.attachments.directory.is_none()
            && let Some((directory, read)) = Directory::open(&self.deck, now)
        {
            self.attachments.directory = Some(Box::new(directory));
            self.attachments.inline_directory = true;
            self.post(Some(read));
        }
        if let Some(panel) = self.attachments.directory.as_mut() {
            panel.tick(now);
            if panel.loading() {
                ctx.request_repaint_after(Duration::from_millis(250));
            }
        }
    }

    pub(super) fn mention_button(&mut self, ui: &mut Ui) {
        if !self.mentions_allowed() || self.attachments.busy() {
            return;
        }
        #[cfg(target_os = "macos")]
        self.tab_mention_button(ui);
        if attachments::tool_row(ui, Icon::Chat, "Mention a peer", true).clicked()
            && let Some((panel, read)) = Directory::open(&self.deck, Instant::now())
        {
            ui.close();
            self.attachments.inline_directory = false;
            self.attachments.directory = Some(Box::new(panel));
            self.post(Some(read));
        }
    }

    pub(super) fn mention_modal(&mut self, ctx: &Context, blocked: bool) {
        #[cfg(target_os = "macos")]
        self.tab_mention_modal(ctx, blocked);
        if self.attachments.inline_directory {
            if blocked
                || !self.mentions_allowed()
                || !self
                    .attachments
                    .directory
                    .as_ref()
                    .is_some_and(|d| d.current(&self.deck))
            {
                self.close_inline_peers();
            }
            return;
        }
        let Some(mut panel) = self.attachments.directory.take() else {
            return;
        };
        if blocked || !self.mentions_allowed() || !panel.current(&self.deck) {
            return;
        }
        let Some(chat) = self.deck.current() else {
            return;
        };
        panel.tick(Instant::now());
        let modal = Modal::new(Id::unique(("mention-directory", &self.deck.active)))
            .frame(Frame::new().fill(PANEL).inner_margin(16).stroke((1., EDGE)))
            .show(ctx, |ui| {
                ui.set_width((ctx.content_rect().width() - 80.).clamp(248., 480.));
                directory(ui, &mut panel, &chat.mentions)
            });
        if modal.should_close() {
            return;
        }
        let request = match modal.inner {
            Some(Action::Close) => return,
            Some(Action::Choose(reference)) => {
                self.deck.add_mention(reference, panel.epoch);
                return;
            }
            Some(Action::Read(next)) => panel.request(next, Instant::now()),
            None => None,
        };
        self.attachments.directory = Some(panel);
        self.post(request);
    }
}
