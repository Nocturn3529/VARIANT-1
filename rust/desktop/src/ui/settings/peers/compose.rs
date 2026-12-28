use super::*;
use crate::peers::{Composer, Kind, LIMIT, Stage};

fn editor(ui: &mut Ui, draft: &mut Composer, manager: &mut sidebar::Manager) -> Option<Action> {
    let (body, kind) = draft.editor()?;
    ui.horizontal_wrapped(|ui| {
        ui.label("Message type");
        ui.selectable_value(kind, Kind::Notice, "Notice");
        ui.selectable_value(kind, Kind::Result, "Result");
    });
    let response = ScrollArea::vertical()
        .id_salt("peer_message_body")
        .max_height(200.)
        .show(ui, |ui| {
            ui.add(
                TextEdit::multiline(body)
                    .desired_width(f32::INFINITY)
                    .desired_rows(5)
                    .hint_text("Message to this chat")
                    .char_limit(LIMIT),
            )
        })
        .inner;
    manager.watch("Peer message", &response);
    ui.weak(format!("{} / {LIMIT} characters", body.chars().count()));
    let valid = draft.valid_body();
    if !valid && !draft.preview().0.is_empty() {
        ui.weak("Remove hidden control characters before continuing.");
    }
    let mut action = None;
    ui.horizontal_wrapped(|ui| {
        if ui.button("Cancel").clicked() {
            action = Some(Action::Cancel);
        }
        let review = ui.add_enabled(valid, Button::new("Review message"));
        manager.watch("Review peer message", &review);
        if review.clicked() {
            action = Some(Action::ReviewMessage);
        }
    });
    action
}

pub(super) fn draw(
    ui: &mut Ui,
    draft: &mut Composer,
    chat: &str,
    manager: &mut sidebar::Manager,
    now: Instant,
) -> Option<Action> {
    ui.strong(if draft.reply_to.is_some() {
        "Peer reply"
    } else {
        "New peer message"
    });
    code(ui, &format!("From  chat:{chat}"));
    ui.add(Label::new(&draft.name).wrap());
    code(ui, &format!("To  {}", draft.to));
    if let Some(parent) = &draft.reply_to {
        code(ui, &format!("In reply to  {parent}"));
    }
    ui.weak("Inbox delivery only. This won’t wake the chat or steer its work.");
    ui.separator();
    if !draft.notice.is_empty() {
        ui.label(draft.notice);
    }
    if matches!(draft.stage, Stage::Edit) {
        return editor(ui, draft, manager);
    }
    let (body, kind) = draft.preview();
    ui.strong(match kind {
        Kind::Notice => "Notice",
        Kind::Result => "Result",
    });
    if body.is_empty() {
        ui.weak("The lookup keeps no message text. Open Sent or History to read stored messages.");
    } else {
        ScrollArea::vertical()
            .id_salt("peer_message_preview")
            .max_height(200.)
            .show(ui, |ui| {
                ui.add(Label::new(body).wrap().selectable(true));
            });
    }
    if !draft.request().is_empty() {
        ui.add(
            Label::new(
                RichText::new(format!("Request  {}", draft.request()))
                    .monospace()
                    .size(12.),
            )
            .wrap()
            .selectable(true),
        );
    }
    let mut action = None;
    match draft.stage {
        Stage::Review(until) => {
            ui.ctx().request_repaint_after(Duration::from_millis(250));
            ui.weak(format!(
                "Review expires in {} s",
                until.saturating_duration_since(now).as_secs().max(1)
            ));
            ui.horizontal_wrapped(|ui| {
                if ui.button("Edit").clicked() {
                    action = Some(Action::EditMessage);
                }
                if ui.button("Cancel").clicked() {
                    action = Some(Action::Cancel);
                }
                let send = ui.button(if draft.reply_to.is_some() {
                    "Send reply"
                } else {
                    "Send to peer"
                });
                manager.watch("Send peer message", &send);
                if send.clicked() {
                    action = Some(Action::SendMessage);
                }
            });
        }
        Stage::Waiting { operation, .. } => {
            ui.spinner();
            ui.weak(if operation == "inspect" {
                "Checking the saved receipt…"
            } else {
                "Waiting for the inbox receipt…"
            });
        }
        Stage::Stored { .. } | Stage::Unconfirmed => {
            if let Stage::Stored { sequence, replied } = draft.stage {
                ui.label(if replied {
                    format!("Message #{sequence} received a reply. Open History to read it.")
                } else {
                    format!("Message #{sequence} was saved in the recipient’s inbox. Reading is unconfirmed.")
                });
            }
            if matches!(draft.stage, Stage::Unconfirmed) {
                ui.weak("Close to check later in this chat. Forget lookup only clears the local reminder. The message may already have arrived.");
            }
            ui.horizontal_wrapped(|ui| {
                let inspect = ui.button("Check receipt");
                manager.watch("Check peer receipt", &inspect);
                if inspect.clicked() {
                    action = Some(Action::InspectReceipt);
                }
                if ui.button("Close").clicked() {
                    action = Some(Action::Cancel);
                }
                if matches!(draft.stage, Stage::Unconfirmed) && ui.button("Forget lookup").clicked()
                {
                    action = Some(Action::ForgetLookup);
                }
            });
        }
        Stage::Edit => {}
    }
    action
}
