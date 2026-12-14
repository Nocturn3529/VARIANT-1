use super::*;
use crate::voice::credentials::{Capability, Edit, KEY_LIMIT, Listing};

pub(super) fn list(ui: &mut Ui, list: &Listing, manager: &mut sidebar::Manager) -> Option<Edit> {
    if !list.access {
        ui.label("To save speech keys, open Accounts → Credential access, enable Connected services and restart the app.");
        return None;
    }
    if list.items.is_empty() {
        ui.label("No providers have an eligible destination and key store.");
        return None;
    }
    ui.weak("Each key applies to one service in this profile. Changing a key keeps your provider selection.");
    let mut pending = None;
    for capability in [Capability::Stt, Capability::Tts] {
        let mut rows = list
            .items
            .iter()
            .filter(|r| r.capability == capability)
            .peekable();
        if rows.peek().is_none() {
            continue;
        }
        ui.add_space(5.);
        ui.strong(capability.title());
        ui.separator();
        for row in rows {
            ui.push_id((row.capability.title(), &row.provider), |ui| {
                ui.horizontal_wrapped(|ui| {
                    let id = ui.monospace(&row.provider);
                    ui.add_space((96. - id.rect.width()).max(0.));
                    let state = ui.weak(if row.stored {
                        "Dedicated key"
                    } else {
                        "No dedicated key"
                    });
                    ui.add_space((114. - state.rect.width()).max(0.));
                    for clear in [false, true] {
                        if clear && !row.stored {
                            continue;
                        }
                        let text = if clear {
                            "Clear…"
                        } else if row.stored {
                            "Replace…"
                        } else {
                            "Add key…"
                        };
                        let response = ui.add(Button::new(text).corner_radius(2.));
                        manager.watch(
                            &format!("{} {} {text}", capability.title(), row.provider),
                            &response,
                        );
                        if response.clicked() {
                            pending = Some(Edit {
                                target: row.clone(),
                                clear,
                            });
                        }
                    }
                });
            });
        }
    }
    pending
}

pub(super) fn review(
    ui: &mut Ui,
    deck: &Deck,
    panel: &mut Panel,
    manager: &mut sidebar::Manager,
) -> Option<Value> {
    let Change::Credential(edit) = panel.review()?.clone() else {
        return None;
    };
    let row = &edit.target;
    let settings = panel.state()?;
    ui.strong(format!("{} · {}", row.capability.title(), edit.action()));
    ui.separator();
    ui.monospace(&row.provider);
    ui.add(
        Label::new(RichText::new(&row.destination).monospace())
            .wrap()
            .selectable(true),
    );
    ui.label("This changes the dedicated key for this service across all chats. It leaves model account keys unchanged.");
    if row.selected(settings) {
        ui.label(match row.capability {
            Capability::Tts if settings.tts.enabled=>"This is the active voice provider. Read replies aloud is on, so future replies can be sent here automatically.",
            Capability::Tts=>"This is the selected voice provider. Read replies aloud is off.",
            Capability::Stt=>"This is the selected transcription provider. Recordings you submit for transcription can go here.",
        });
    } else {
        ui.label("This provider is not selected. Saving keeps your current choice.");
    }
    if edit.clear {
        if row.shared_provider.is_empty() {
            ui.label("Clearing the key can make this service unavailable.");
        } else {
            ui.label(format!("Clearing this key may restore use of the shared {} model account. Speech requests may then be charged to that account.",row.shared_provider));
        }
    } else {
        ui.label("When used, this service receives your key and speech requests at the address above. Usage may incur charges.");
        if row.stored {
            ui.strong("This replaces the current dedicated key.");
        }
        let mut input = TextEdit::singleline(&mut *panel.key)
            .id_salt(("speech_key", row.capability.title(), &row.provider))
            .password(true)
            .hint_text("Dedicated API key")
            .desired_width(f32::INFINITY)
            .char_limit(KEY_LIMIT + 1)
            .show(ui);
        input.state.clear_undoer();
        manager.watch("Speech key entry", &input.response.response);
        if !panel.key.is_empty() && !edit.ready(&panel.key) {
            ui.label("Use 1 to 8,192 printable ASCII characters without spaces.");
        }
    }
    ui.weak("Saving makes no test request and plays no audio.");
    ui.separator();
    let mut action = None;
    ui.horizontal_wrapped(|ui| {
        let back = ui.add(Button::new("Cancel").corner_radius(2.));
        manager.watch("Cancel speech key", &back);
        let submit = ui.add_enabled(
            edit.ready(&panel.key),
            Button::new(edit.action()).corner_radius(2.),
        );
        if back.clicked() {
            panel.cancel();
        } else if submit.clicked() {
            action = panel.confirm(deck, Instant::now());
        }
    });
    ui.ctx().request_repaint_after(Duration::from_secs(1));
    action
}
