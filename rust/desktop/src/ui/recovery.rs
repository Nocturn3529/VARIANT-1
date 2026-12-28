use super::*;
use crate::deck::recovery::{Phase, Status};
use std::time::Instant;

fn content(
    ui: &mut Ui,
    manager: &mut sidebar::Manager,
    deck: &mut Deck,
    status: Status,
) -> Option<Value> {
    let ready = deck.can_review_reply();
    let mut command = None;
    let now = Instant::now();
    match status {
        Status::Checking => {
            ui.weak("Checking the saved reply…");
        }
        Status::Saving => {
            ui.weak(if deck.recovery.confirmation_only() {
                "Refreshing completion status…"
            } else {
                "Finishing the save…"
            });
        }
        Status::Offered | Status::Unconfirmed => {
            let (message, label) = if deck.recovery.confirmation_only() {
                (
                    "Reply saved. Completion status needs a refresh.",
                    "Review reply",
                )
            } else if status == Status::Offered {
                ("Interrupted reply · Save without rerunning", "Review reply")
            } else {
                (
                    "Reply status unknown. Check before retrying.",
                    "Check status",
                )
            };
            ui.horizontal_wrapped(|ui| {
                ui.label(message);
                let button = ui.add_enabled(ready, Button::new(label));
                manager.watch(label, &button);
                if button.clicked() {
                    command = deck.review_reply(now);
                }
            });
        }
        Status::Review(phase) => {
            ui.strong(match phase {
                Phase::Transcript => "Add the existing reply to this chat?",
                Phase::Settlement => "Finish saving the visible reply?",
                Phase::Confirmation => "Reply saved. Refresh its completion status?",
            });
            let action = if phase == Phase::Confirmation {
                ui.weak("Only the status changes. No work or charges will repeat.");
                "Refresh status"
            } else {
                ui.weak("Saving won’t repeat any work. To run a new task, send a new message.");
                "Finish saving"
            };
            ui.horizontal_wrapped(|ui| {
                let cancel = ui.button("Later");
                manager.watch("Later", &cancel);
                if cancel.clicked() {
                    deck.recovery.cancel();
                }
                let save = ui.add_enabled(
                    ready,
                    Button::new(RichText::new(action).strong().color(INK)).fill(PAPER),
                );
                manager.watch(action, &save);
                if save.clicked() {
                    command = deck.finish_reply(now);
                }
            });
        }
    }
    command
}

impl Desktop {
    pub(super) fn rejected_strip(
        &mut self,
        ui: &mut Ui,
        composer: Rect,
        top: f32,
        min: f32,
    ) -> f32 {
        let active = self.deck.active.clone();
        if self.windows.contains(&active)
            || !self.deck.current().is_some_and(|chat| chat.has_rejected())
        {
            return top;
        }
        let ready = self.deck.ready()
            && !self.deck.questions.pending(&active)
            && !self.attachments.busy()
            && !self.voice_modal_active()
            && !self.dictating()
            && self.deck.recovery.status().is_none();
        let epoch = self.deck.epoch;
        let Some(chat) = self.deck.chats.get_mut(&active) else {
            return top;
        };
        let ready = ready && chat.pending.is_none() && chat.controls_idle();
        if !ready {
            chat.rejected.reviewing = false;
        }
        let reviewing = chat.rejected.reviewing;
        let height = if reviewing { 120. } else { 28. };
        if top - min < 24. {
            return top;
        }
        let rect = Rect::from_min_max(
            pos2(composer.left(), (top - height).max(min)),
            pos2(composer.right(), top),
        );
        let mut strip = sub(ui, rect, ("held-draft", &active, epoch));
        ScrollArea::vertical()
            .auto_shrink([false, true])
            .show(&mut strip, |ui| {
                if !reviewing {
                    let count = chat.rejected.count();
                    if ui
                        .add_enabled(ready, Button::new(format!("Review held drafts ({count})…")))
                        .clicked()
                    {
                        chat.rejected.reviewing = true;
                    }
                    return;
                }
                let Some(saved) = chat.rejected.first() else {
                    return;
                };
                let swapping = chat.has_draft();
                ui.weak(if swapping {
                    "Swapping keeps your current draft here. Nothing will be sent."
                } else {
                    "Restore to the composer for review. Nothing will be sent."
                });
                if !saved.text.is_empty() {
                    ui.add(Label::new(saved.text.chars().take(240).collect::<String>()).truncate());
                }
                for file in saved.files.items() {
                    ui.add(Label::new(&file.chip.name).wrap());
                }
                if !saved.mentions.is_empty() {
                    ui.weak(
                        "Check mentions before sending. Old references must be selected again.",
                    );
                }
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .button(if swapping {
                            "Swap drafts"
                        } else {
                            "Restore draft"
                        })
                        .clicked()
                    {
                        chat.resolve_held(true);
                    } else if ui.button("Discard held draft").clicked() {
                        chat.resolve_held(false);
                    } else if ui.button("Later").clicked() {
                        chat.rejected.reviewing = false;
                    }
                });
            });
        rect.top() - 4.
    }

    pub(super) fn recovery_strip(
        &mut self,
        ui: &mut Ui,
        composer: Rect,
        top: f32,
        min: f32,
    ) -> f32 {
        let Some(status) = self.deck.recovery.status() else {
            return top;
        };
        let narrow = composer.width() < 366.;
        let height: f32 = match status {
            Status::Review(_) if narrow => 132.,
            Status::Review(_) => 84.,
            Status::Offered | Status::Unconfirmed if narrow => 65.,
            _ => 36.,
        };
        let rect = Rect::from_min_max(
            pos2(composer.left(), (top - height).max(min)),
            pos2(composer.right(), top),
        );
        if rect.height() < 16. {
            return top;
        }
        let mut strip = sub(ui, rect, ("reply-save", &self.deck.active));
        let command = ScrollArea::vertical()
            .id_salt("reply-content")
            .auto_shrink([false, true])
            .show(&mut strip, |ui| {
                content(ui, &mut self.manager, &mut self.deck, status)
            })
            .inner;
        self.post(command);
        rect.top() - 4.
    }
}
