use super::*;
use crate::accounts::keys::{KEY_LIMIT, Operation, Profile, Review};

fn header(ui: &mut Ui, profile: &Profile) {
    ui.strong(profile.name);
    ui.add(Label::new(RichText::new(profile.base).monospace()).wrap());
    ui.add_space(6.);
}

fn choices(
    ui: &mut Ui,
    m: &mut sidebar::Manager,
    profile: &Profile,
) -> Option<(Operation, Option<String>)> {
    header(ui, profile);
    let mut selected = None;
    let count = profile.items.len();
    if count == 0 {
        ui.weak("This profile has no API key for this provider.");
        if button(ui, m, "Add API key…", true) {
            selected = Some((Operation::Set, None));
        }
    } else {
        ui.horizontal_wrapped(|ui| {
            if count == 1 && button(ui, m, "Replace key…", true) {
                selected = Some((Operation::Set, None));
            }
            if button(ui, m, "Add another key…", true) {
                selected = Some((Operation::Add, None));
            }
        });
        ui.add_space(6.);
        ui.weak("Saved key IDs");
        for item in &profile.items {
            ui.separator();
            ui.add(Label::new(RichText::new(&item.id).monospace()).wrap());
            ui.horizontal_wrapped(|ui| {
                ui.weak(format!("{} · Priority {}", item.status, item.priority));
                let response = ui.push_id(&item.id, |ui| ui.button("Remove…")).inner;
                m.watch(&format!("Remove key {}", item.id), &response);
                if response.clicked() {
                    selected = Some(if count == 1 {
                        (Operation::Clear, None)
                    } else {
                        (Operation::Remove, Some(item.id.clone()))
                    });
                }
            });
        }
    }
    selected
}

fn review_key(ui: &mut Ui, m: &mut sidebar::Manager, review: &mut Review) -> &'static str {
    let profile = &review.original;
    header(ui, profile);
    let replace = review.operation == Operation::Set && !profile.items.is_empty();
    let title = match review.operation {
        Operation::Set if replace => "Replace key",
        Operation::Set => "Save key",
        Operation::Add => "Add another key",
        Operation::Clear | Operation::Remove => "Remove key",
    };
    ui.strong(title);
    if replace || !review.operation.needs_key() {
        let id = review
            .selected
            .as_deref()
            .unwrap_or_else(|| &profile.items[0].id);
        ui.weak("Affected key ID");
        ui.add(Label::new(RichText::new(id).monospace()).wrap());
    }
    if review.operation.needs_key() {
        ui.label("Chats using this provider can send the saved key and their requests to this address. Usage may incur charges.");
        if review.operation == Operation::Add {
            ui.weak("This keeps the other keys in this profile.");
        }
        let mut field = TextEdit::singleline(&mut *review.key)
            .id_salt(("provider_key", profile.id))
            .password(true)
            .hint_text("API key")
            .desired_width(f32::INFINITY)
            .char_limit(KEY_LIMIT + 1)
            .show(ui);
        field.state.clear_undoer();
        m.watch("Provider key entry", &field.response.response);
        if !review.key.is_empty() && !review.ready() {
            ui.colored_label(
                Color32::LIGHT_RED,
                "Use up to 16,384 printable ASCII characters without spaces or commas.",
            );
        } else {
            ui.weak("Saving won’t contact the provider or change your model selection.");
        }
    } else {
        ui.label("This removes the key from this profile. It remains valid at the provider.");
        if review.operation == Operation::Clear {
            ui.weak("Chats using this provider may need a new key.");
        } else {
            ui.weak("Other saved keys will stay available.");
        }
    }
    title
}

pub(super) fn actions(
    ui: &mut Ui,
    panel: &mut Accounts,
    m: &mut sidebar::Manager,
    now: Instant,
) -> Option<Value> {
    match &mut panel.stage {
        Stage::Keys(filter) => {
            if button(ui, m, "Back to accounts", true) {
                return panel.cancel(now);
            }
            ui.add_space(6.);
            ui.strong("Provider API keys");
            let search = ui.add(
                TextEdit::singleline(filter)
                    .hint_text("Find a provider")
                    .desired_width(f32::INFINITY)
                    .char_limit(128),
            );
            m.watch("Find a provider", &search);
            let query = filter.trim().to_ascii_lowercase();
            let mut found = false;
            for profile in &panel.keys {
                if !profile.name.to_ascii_lowercase().contains(&query)
                    && !profile.id.contains(&query)
                {
                    continue;
                }
                found = true;
                ui.separator();
                let selected = ui
                    .horizontal_wrapped(|ui| {
                        let response = ui.button(profile.name);
                        m.watch(&format!("Keys for {}", profile.id), &response);
                        match profile.items.len() {
                            0 => {
                                ui.weak("No keys");
                            }
                            1 => {
                                ui.label("1 key");
                            }
                            n => {
                                ui.label(format!("{n} keys"));
                            }
                        }
                        response.clicked()
                    })
                    .inner;
                if selected {
                    panel.notice = None;
                    panel.stage = Stage::ManageKeys(profile.id);
                    break;
                }
            }
            if !found {
                ui.weak("No matching providers.");
            }
        }
        Stage::ManageKeys(id) => {
            if button(ui, m, "All providers", true) {
                panel.notice = None;
                return panel.cancel(now);
            }
            ui.add_space(8.);
            let row = panel.keys.iter().find(|p| p.id == *id)?;
            if let Some((operation, selected)) = choices(ui, m, row) {
                panel.review_key(operation, selected, now);
            }
        }
        Stage::ReviewKey(review) => {
            let title = review_key(ui, m, review);
            let ready = review.ready();
            let fill = if review.operation.needs_key() {
                PAPER
            } else {
                Color32::LIGHT_RED
            };
            ui.add_space(8.);
            return ui
                .horizontal_wrapped(|ui| {
                    if button(ui, m, "Cancel", true) {
                        return panel.cancel(now);
                    }
                    let confirm = ui.add_enabled(
                        ready,
                        Button::new(RichText::new(title).color(INK).strong()).fill(fill),
                    );
                    m.watch(title, &confirm);
                    if confirm.clicked() {
                        return panel.confirm_key(now);
                    }
                    None
                })
                .inner;
        }
        Stage::SavingKey { .. } => {
            ui.weak("Saving key changes…");
        }
        _ => {}
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::parse;
    use serde_json::json;

    #[test]
    fn compact_reviews_show_the_entire_endpoint_and_id_but_never_the_key() {
        let now = Instant::now();
        let base = "https://dashscope-intl.aliyuncs.com/compatible-mode/v1";
        let id = "legacy_key-".repeat(14);
        let (mut panel, command) = Accounts::open(now);
        let frame = json!({"type":"config","request_id":command["request_id"],
            "providers":[{"name":"alibaba","custom":false,"origin":"builtin","auth_style":"api_key",
                "auth_methods":["api_key"],"credential_count":1,"base_url_editable":false,"base_url":base,
                "api_key_review":{"guard":"ab".repeat(32),"base_url":base,"count":1,"revision":2}}],
            "credential_revision_by_provider":{"alibaba":2},
            "credentials_by_provider":{"alibaba":[{"id":id,"enabled":true,"priority":0,"status":"ready","label":"UNTRUSTED_NAME"}]}});
        panel.receive(parse(frame, now).unwrap(), now);
        panel.stage = Stage::ManageKeys("alibaba");
        panel.review_key(Operation::Set, None, now);
        let Stage::ReviewKey(review) = &mut panel.stage else {
            panic!()
        };
        review.key.push_str("SYNTHETIC_MARKER");
        for width in [260., 580.] {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 640.))),
                ..RawInput::default()
            };
            let mut output = Context::default().run_ui(input, |ui| {
                assert!(actions(ui, &mut panel, &mut sidebar::Manager::default(), now).is_none());
            });
            output.textures_delta.clear();
            let mut labels = Vec::new();
            for item in output.shapes {
                if let Shape::Text(text) = item.shape {
                    let label = text.galley.text();
                    assert!(
                        !label.contains("SYNTHETIC_MARKER") && !label.contains("UNTRUSTED_NAME")
                    );
                    if label == id || label == base {
                        let bounds = text.visual_bounding_rect();
                        assert!(item.clip_rect.expand(1.).contains_rect(bounds));
                    }
                    labels.push(label.to_owned());
                }
            }
            assert!(labels.contains(&id) && labels.iter().any(|text| text == base));
        }
    }
}
