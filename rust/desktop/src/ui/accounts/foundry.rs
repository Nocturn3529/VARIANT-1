use super::*;
use crate::accounts::foundry::{KEY_LIMIT, Operation, Target};

fn button(ui: &mut Ui, m: &mut sidebar::Manager, name: &str, enabled: bool) -> bool {
    let response = ui.add_enabled(enabled, Button::new(name));
    m.watch(name, &response);
    response.clicked()
}

fn target(ui: &mut Ui, t: &Target) {
    ui.weak("Endpoint");
    ui.add(Label::new(RichText::new(&t.base).monospace()).wrap());
    ui.weak("Deployment or model ID");
    ui.add(Label::new(RichText::new(&t.model).monospace()).wrap());
}

pub(super) fn row(
    ui: &mut Ui,
    panel: &mut Accounts,
    m: &mut sidebar::Manager,
    now: Instant,
) -> bool {
    let Some(row) = &panel.foundry else {
        return false;
    };
    ui.add_space(5.);
    ui.separator();
    let saved = !row.target.base.is_empty();
    let has_key = row.keys > 0;
    let label = if !saved {
        "No endpoint"
    } else if row.configured {
        "Configured"
    } else if row.usable {
        "Key saved"
    } else if has_key {
        "Saved key unavailable"
    } else {
        "No key"
    };
    ui.horizontal_wrapped(|ui| {
        ui.strong("Azure AI Foundry");
        ui.weak(label);
    });
    if saved {
        ui.add(Label::new(format!("{} · {}", row.target.model, row.target.base)).truncate())
            .on_hover_ui(|ui| target(ui, &row.target));
    }
    let (edit, key, clear) = ui
        .horizontal_wrapped(|ui| {
            let edit = button(
                ui,
                m,
                if has_key {
                    "Edit model…"
                } else if saved {
                    "Edit endpoint…"
                } else {
                    "Set up Foundry…"
                },
                true,
            );
            let key = row.editable
                && button(
                    ui,
                    m,
                    if has_key {
                        "Replace API key…"
                    } else {
                        "Add API key…"
                    },
                    true,
                );
            let clear = row.editable && has_key && button(ui, m, "Remove keys…", true);
            (edit, key, clear)
        })
        .inner;
    if saved && !row.editable {
        ui.weak("Key management requires credential storage for this profile.");
    }
    if edit {
        panel.edit_foundry();
    } else if key {
        panel.review_foundry(Operation::SetKey, now);
    } else if clear {
        panel.review_foundry(Operation::Clear, now);
    }
    edit || key || clear
}

pub(super) fn actions(
    ui: &mut Ui,
    panel: &mut Accounts,
    m: &mut sidebar::Manager,
    now: Instant,
) -> Option<Value> {
    let row = panel.foundry.as_ref()?;
    match &mut panel.stage {
        Stage::EditFoundry(draft) => {
            ui.strong("Azure AI Foundry");
            ui.weak("Enter your deployment settings. Save the API key separately.");
            ui.add_space(6.);
            ui.label("HTTPS endpoint");
            let endpoint = ui.add_enabled(
                row.keys == 0,
                TextEdit::singleline(&mut draft.base)
                    .hint_text("https://your-resource.services.ai.azure.com/models")
                    .desired_width(f32::INFINITY)
                    .char_limit(501),
            );
            m.watch("Foundry endpoint", &endpoint);
            if row.keys > 0 {
                ui.weak("Remove the saved keys before changing the endpoint.");
            }
            ui.label("Deployment or model ID");
            let model = ui.add(
                TextEdit::singleline(&mut draft.model)
                    .desired_width(f32::INFINITY)
                    .char_limit(301),
            );
            m.watch("Foundry model", &model);
            let problem = draft.problem();
            if let Some(text) = problem {
                ui.weak(text);
            }
            let ready = problem.is_none() && *draft != row.target;
            ui.add_space(8.);
            ui.horizontal_wrapped(|ui| {
                if button(ui, m, "Cancel", true) {
                    panel.cancel(now);
                } else if button(ui, m, "Review settings", ready) {
                    panel.review_foundry(Operation::Save, now);
                }
            });
        }
        Stage::ReviewFoundry(review) => {
            ui.strong("Review Azure AI Foundry");
            target(ui, &review.target);
            ui.add_space(8.);
            let title = match review.operation {
                Operation::Save => {
                    ui.label("Save this endpoint and model for this profile. This won’t send a request to Azure or change the default model.");
                    if !row.target.base.is_empty() {
                        ui.weak(
                            "Switch any chats and defaults using Foundry before saving a change.",
                        );
                    }
                    "Save settings"
                }
                Operation::SetKey => {
                    ui.label("Check that you trust this endpoint. Chats using Foundry will send the saved API key and their requests to this address. Usage may incur charges.");
                    if row.keys > 0 {
                        ui.label(format!(
                            "This will replace all saved Foundry keys in this profile ({}).",
                            row.keys
                        ));
                    }
                    let mut field = TextEdit::singleline(&mut *review.key)
                        .password(true)
                        .hint_text("Foundry API key")
                        .desired_width(f32::INFINITY)
                        .char_limit(KEY_LIMIT + 1)
                        .show(ui);
                    field.state.clear_undoer();
                    m.watch("Foundry API key", &field.response.response);
                    if !review.key.is_empty() && !review.ready() {
                        ui.weak("Enter a valid API key without spaces, commas or line breaks.");
                    }
                    if row.keys == 0 {
                        "Save key"
                    } else {
                        "Replace all keys"
                    }
                }
                Operation::Clear => {
                    ui.label(format!("Remove all saved Foundry keys in this profile ({})? Chats using Foundry will need a new key.",row.keys));
                    "Remove all keys"
                }
            };
            let ready = review.ready();
            let fill = if review.operation == Operation::Clear {
                Color32::LIGHT_RED
            } else {
                PAPER
            };
            ui.add_space(8.);
            return ui
                .horizontal_wrapped(|ui| {
                    if button(ui, m, "Cancel", true) {
                        return panel.cancel(now);
                    }
                    let submit = ui.add_enabled(
                        ready,
                        Button::new(RichText::new(title).color(INK).strong()).fill(fill),
                    );
                    m.watch(title, &submit);
                    if submit.clicked() {
                        return panel.confirm_foundry(now);
                    }
                    None
                })
                .inner;
        }
        Stage::SavingFoundry { .. } => {
            ui.weak("Saving Foundry settings…");
        }
        _ => {}
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::{foundry::ID, parse};
    use serde_json::json;

    #[test]
    fn compact_key_review_keeps_destination_intact_and_the_marker_masked() {
        for width in [280., 580.] {
            let now = Instant::now();
            let (mut panel, get) = Accounts::open(now);
            let base = format!("https://test.invalid/{}/v1", "Long-".repeat(12));
            let model = "Example/Deployment-01:V2";
            let frame = json!({"type":"config","request_id":get["request_id"],
                "providers":[{"name":ID,"origin":"builtin","custom":false,"api_style":"openai.chat_completions",
                    "auth_style":"api_key","base_url_editable":true,"foundry_setup":true,"credential_count":2,
                    "api_key_configured":true,"configured":true,"auth_methods":["api_key"],"model":model,"base_url":base}],
                "credential_revision_by_provider":{(ID):12}});
            panel.receive(parse(frame, now).unwrap(), now);
            panel.review_foundry(Operation::SetKey, now);
            let Stage::ReviewFoundry(review) = &mut panel.stage else {
                panic!()
            };
            review.key.push_str("MASKED_MARKER");
            let ctx = Context::default();
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 620.))),
                ..RawInput::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                assert!(actions(ui, &mut panel, &mut sidebar::Manager::default(), now).is_none());
            });
            out.textures_delta.clear();
            let mut labels = Vec::new();
            for item in out.shapes {
                if let Shape::Text(text) = item.shape {
                    assert!(
                        item.clip_rect
                            .contains(text.visual_bounding_rect().center())
                    );
                    assert!(!text.galley.text().contains("MASKED_MARKER"));
                    labels.push(text.galley.text().to_string());
                }
            }
            assert!(labels.contains(&base));
            assert!(labels.contains(&model.to_owned()));
            assert!(labels.contains(&"Replace all keys".to_owned()));
        }
    }
}
