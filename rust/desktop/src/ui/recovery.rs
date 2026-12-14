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
                ("An interrupted reply needs saving.", "Review reply")
            } else {
                ("Reply status unconfirmed.", "Check status")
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
                ui.weak("This won’t resend your message or run any tools.");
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
