use super::*;
use crate::accounts::{
    endpoints::{Action, Draft, Endpoint, Inventory, PROTOCOL, Page, Review},
    keys::KEY_LIMIT,
};

fn literal(ui: &mut Ui, text: &str) {
    ui.add(Label::new(RichText::new(text).monospace()).wrap());
}

fn context(draft: &Draft) -> String {
    match draft.tokens() {
        Some(0) | None => "Default context window".into(),
        Some(value) => format!("{value} tokens"),
    }
}

fn identity(ui: &mut Ui, draft: &Draft, protocol: &str) {
    ui.add(Label::new(RichText::new(&draft.name).strong()).wrap());
    literal(ui, &draft.base);
    literal(ui, &draft.model);
    ui.weak(format!("{protocol} · {}", context(draft)));
}

fn list_item(
    ui: &mut Ui,
    m: &mut sidebar::Manager,
    row: &Endpoint,
    storage: bool,
) -> Option<Action> {
    ui.separator();
    if !row.displayable() {
        ui.weak("This saved endpoint has unsupported fields and is read-only.");
        return None;
    }
    identity(ui, &row.draft(), &row.protocol);
    let keys = match row.credential_count {
        0 => "No key",
        1 => "One saved key",
        _ => "Multiple keys · Read-only",
    };
    let usage = if row.is_current {
        "Default provider"
    } else if row.in_use {
        "In use"
    } else {
        "Available"
    };
    let discovery = if row.discover_models {
        "Discovery on"
    } else {
        "Discovery off"
    };
    ui.weak(format!("{} · {usage} · {keys} · {discovery}", row.id));
    if row.protocol != PROTOCOL {
        ui.weak("Only OpenAI Chat Completions endpoints are editable here.");
        return None;
    }
    let mut choice = None;
    ui.horizontal_wrapped(|ui| {
        for (action, label) in [
            (Action::Edit, "Edit endpoint…"),
            (
                Action::SetKey,
                if row.credential_count == 0 {
                    "Add key…"
                } else {
                    "Replace key…"
                },
            ),
            (Action::ClearKey, "Clear key…"),
            (Action::Remove, "Remove endpoint…"),
        ] {
            if row.allows(action, storage) {
                let response = ui.button(label);
                m.watch(&format!("{label} {}", row.id), &response);
                if response.clicked() {
                    choice = Some(action);
                }
            }
        }
    });
    choice
}

fn field(
    ui: &mut Ui,
    m: &mut sidebar::Manager,
    label: &str,
    value: &mut String,
    hint: &str,
    limit: usize,
) {
    ui.label(label);
    let field = ui.add(
        TextEdit::singleline(value)
            .id_salt(label)
            .hint_text(hint)
            .desired_width(f32::INFINITY)
            .char_limit(limit + 1),
    );
    m.watch(label, &field);
}

fn form(
    ui: &mut Ui,
    m: &mut sidebar::Manager,
    draft: &mut Draft,
    original: Option<&Endpoint>,
) -> bool {
    ui.strong(if original.is_some() {
        "Edit endpoint"
    } else {
        "New endpoint"
    });
    ui.weak("Use an OpenAI Chat Completions server. Save any API key separately.");
    field(ui, m, "Endpoint name", &mut draft.name, "My server", 120);
    if original.is_some() {
        ui.label("Fixed base URL");
        literal(ui, &draft.base);
    } else {
        field(
            ui,
            m,
            "Base URL",
            &mut draft.base,
            "https://example.org/v1",
            2000,
        );
    }
    field(
        ui,
        m,
        "Primary model ID",
        &mut draft.model,
        "Exact model ID",
        300,
    );
    field(
        ui,
        m,
        "Context window (tokens)",
        &mut draft.context,
        "Use default",
        10,
    );
    let problem = draft.problem();
    if let Some(reason) = problem {
        ui.weak(reason);
    }
    button(
        ui,
        m,
        "Review endpoint…",
        problem.is_none() && original.is_none_or(|r| r.changed(draft)),
    )
}

fn review(
    ui: &mut Ui,
    m: &mut sidebar::Manager,
    data: &Inventory,
    r: &mut Review,
    now: Instant,
) -> bool {
    let row = r.selected.and_then(|i| data.items.get(i));
    let label = match r.action {
        Action::Create => "Save endpoint",
        Action::Edit => "Update endpoint",
        Action::SetKey if row.is_some_and(|r| r.credential_count == 1) => "Replace key",
        Action::SetKey => "Save key",
        Action::ClearKey => "Clear key",
        Action::Remove => "Remove endpoint",
    };
    ui.heading(label);
    if let Some(row) = row {
        literal(ui, &row.id);
        if r.action == Action::Edit {
            ui.weak("Current settings");
            identity(ui, &row.draft(), PROTOCOL);
            ui.separator();
            ui.weak("New settings");
        }
    }
    identity(ui, &r.draft, PROTOCOL);
    ui.add_space(6.);
    if r.draft.base.starts_with("http://") {
        ui.label("Verify that you control the local service at this address. HTTP traffic is unencrypted.");
    }
    match r.action {
        Action::Create => {
            ui.label("Save to this profile without a key. Model discovery stays off and your default model stays the same.");
        }
        Action::Edit => {
            ui.label("This keeps the saved address, any key and the existing discovery setting.");
            if let Some(item) = row.filter(|r| !r.models.is_empty()) {
                ui.weak(format!(
                    "{} other saved model IDs will be retained.",
                    item.models.len()
                ));
            }
        }
        Action::Remove => {
            ui.label("Remove this endpoint from the profile? This cannot be undone.");
        }
        Action::SetKey => {
            ui.label("Chats using this endpoint can send the saved key and their requests to this address. Usage may incur charges.");
            if row.is_some_and(|r| r.credential_count == 1) {
                ui.label("This replaces the existing API key across this profile.");
            }
            let mut field = TextEdit::singleline(&mut *r.key)
                .id_salt(("custom_key", row.map(|r| r.id.as_str())))
                .password(true)
                .hint_text("API key")
                .desired_width(f32::INFINITY)
                .char_limit(KEY_LIMIT + 1)
                .show(ui);
            field.state.clear_undoer();
            m.watch("Custom key entry", &field.response.response);
            if !r.key.is_empty() && !r.ready(data, now) {
                ui.weak("Use a separate API key without spaces or commas.");
            }
        }
        Action::ClearKey => {
            ui.label("Remove the saved API key from this profile? Chats using this endpoint may stop working.");
        }
    }
    ui.add_space(6.);
    button(ui, m, label, r.ready(data, now))
}

pub(super) fn actions(
    ui: &mut Ui,
    accounts: &mut Accounts,
    m: &mut sidebar::Manager,
    now: Instant,
) -> Option<Value> {
    let Stage::Endpoints(panel) = &mut accounts.stage else {
        return None;
    };
    let listing = matches!(panel.page, Page::List | Page::Unavailable);
    let waiting = matches!(panel.page, Page::Saving { .. } | Page::Loading { .. });
    let (back, reload) = ui
        .horizontal_wrapped(|ui| {
            let back = !waiting
                && button(
                    ui,
                    m,
                    if listing {
                        "Back to accounts"
                    } else {
                        "Cancel"
                    },
                    true,
                );
            ui.strong("Custom endpoints");
            let reload = listing && button(ui, m, "Refresh endpoints", true);
            (back, reload)
        })
        .inner;
    if back {
        match &panel.page {
            Page::Review(review) if matches!(review.action, Action::Create | Action::Edit) => {
                panel.page = Page::Form {
                    selected: review.selected,
                    draft: review.draft.clone(),
                };
            }
            _ if listing => accounts.stage = Stage::Ready,
            _ => panel.page = Page::List,
        }
        return None;
    }
    if reload {
        return Some(panel.load(now, None));
    }
    if let Some(note) = panel.notice {
        ui.colored_label(PAPER, note);
    }
    match &mut panel.page {
        Page::Loading { .. } => {
            ui.weak("Reading saved endpoints…");
        }
        Page::Saving { .. } => {
            ui.weak("Saving changes…");
        }
        Page::Unavailable => {
            ui.label("Couldn’t verify the saved endpoints. Refresh with a compatible host before making changes.");
        }
        Page::List => {
            ui.weak("Shared by chats in this profile. Saving changes won’t contact a server or switch models.");
            if !panel.inventory.can_store_key {
                ui.weak("Enable model credential access to manage API keys.");
            }
            if button(ui, m, "New endpoint…", panel.inventory.can_create()) {
                panel.choose(Action::Create, None, now);
                return None;
            }
            if panel.inventory.items.is_empty() {
                ui.weak("No saved endpoints.");
            }
            for (i, row) in panel.inventory.items.iter().enumerate() {
                if let Some(action) = ui
                    .push_id(&row.id, |ui| {
                        list_item(ui, m, row, panel.inventory.can_store_key)
                    })
                    .inner
                {
                    panel.choose(action, Some(i), now);
                    break;
                }
            }
        }
        Page::Form { selected, draft } => {
            if form(
                ui,
                m,
                draft,
                selected.and_then(|i| panel.inventory.items.get(i)),
            ) {
                panel.review_form(now);
            }
        }
        Page::Review(r) => {
            if review(ui, m, &panel.inventory, r, now) {
                return panel.confirm(now);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::parse;
    use serde_json::json;

    #[test]
    fn key_consent_wraps_the_exact_destination_and_masks_input_in_narrow_views() {
        for width in [280., 580.] {
            let now = Instant::now();
            let (mut accounts, get) = Accounts::open(now);
            let cfg = json!({"type":"config","request_id":get["request_id"],"providers":[]});
            accounts.receive(parse(cfg, now).unwrap(), now);
            let read = accounts.open_endpoints(now).unwrap();
            let base = format!("https://api.example.invalid/{}/v1", "long-path-".repeat(6));
            let model = "Model-ID:exact";
            let listed = json!({"type":"cloud:custom-endpoint:reviewed","request_id":read["request_id"],
                "operation":"review","revision":"1".repeat(64),"guarded_controls":true,"can_store_key":true,
                "items":[{"id":"custom-1","name":"Tea","model":model,"models":[],"base_url":base,"context_length":0,"in_use":true,
                    "editable":false,"can_remove":false,"is_current":true,"discover_models":false,"credential_count":1,"has_api_key":true,
                    "protocol":PROTOCOL,"can_replace_key":true}]});
            accounts.receive(parse(listed, now).unwrap(), now);
            let Stage::Endpoints(panel) = &mut accounts.stage else {
                panic!()
            };
            panel.choose(Action::SetKey, Some(0), now);
            let Page::Review(r) = &mut panel.page else {
                panic!()
            };
            r.key.push_str("PRIVATE_INPUT_MARKER");
            let ctx = Context::default();
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 700.))),
                ..RawInput::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                assert!(
                    actions(ui, &mut accounts, &mut sidebar::Manager::default(), now).is_none()
                );
            });
            out.textures_delta.clear();
            let mut labels = Vec::new();
            for item in out.shapes {
                if let Shape::Text(text) = item.shape {
                    assert!(
                        item.clip_rect
                            .contains(text.visual_bounding_rect().center())
                    );
                    assert!(!text.galley.text().contains("PRIVATE_INPUT_MARKER"));
                    labels.push(text.galley.text().to_string());
                }
            }
            assert!(labels.contains(&base));
            assert!(labels.contains(&model.to_owned()));
            assert!(labels.contains(&"custom-1".to_owned()));
            assert!(labels.contains(&"Replace key".to_owned()));
        }
    }
}
