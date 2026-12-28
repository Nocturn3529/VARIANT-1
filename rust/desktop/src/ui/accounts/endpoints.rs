use super::*;
use crate::accounts::{
    endpoints::discovery::{Probe, Response, State},
    endpoints::{Action, Draft, Endpoint, Inventory, PROTOCOL, Page, Review},
    keys::KEY_LIMIT,
};

enum Choice {
    Change(Action),
    Discover,
}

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
    model_rows::inset(ui, |ui| {
        ui.add(Label::new(RichText::new(&draft.name).font(forms::strong(ui, 14.))).wrap());
        if !draft.provider_id.is_empty() {
            model_rows::value(ui, "Provider ID", &draft.provider_id);
        }
        model_rows::value(ui, "Endpoint", &draft.base);
        model_rows::value(ui, "Model ID", &draft.model);
        model_rows::meta(ui, format!("{protocol} · {}", context(draft)));
    });
}

fn list_item(
    ui: &mut Ui,
    m: &mut sidebar::Manager,
    row: &Endpoint,
    storage: bool,
) -> Option<Choice> {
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
    model_rows::meta(ui, format!("{} · {usage} · {keys} · {discovery}", row.id));
    if row.protocol != PROTOCOL {
        ui.weak("Only OpenAI Chat Completions endpoints are editable here.");
        return None;
    }
    let mut choice = None;
    ui.horizontal_wrapped(|ui| {
        if row.can_discover(storage) && button(ui, m, "Test endpoint…", true) {
            choice = Some(Choice::Discover);
        }
        for (action, label) in [
            (Action::Activate, "Use for new chats…"),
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
                    choice = Some(Choice::Change(action));
                }
            }
        }
    });
    choice
}

fn discovery_result(
    ui: &mut Ui,
    response: &Response,
    selection: &mut Option<String>,
    editable: bool,
) {
    if let Some(status) = response.status {
        ui.label(match status {
            0 => "Couldn’t reach this endpoint.",
            300..=399 => "The endpoint redirected the request. No redirect was followed.",
            401 | 403 => "Access refused. Check the endpoint key.",
            _ => "The endpoint didn’t return a usable model list.",
        });
        if status != 0 {
            ui.weak(format!("HTTP {status}  ·  {} ms", response.latency_ms));
        }
        return;
    }
    ui.strong(format!("Reachable  ·  {} ms", response.latency_ms));
    ui.label(format!("{} model IDs returned", response.models.len()));
    if editable {
        ui.weak("Choose a model ID to put it in the form. Review the change before saving.");
    } else {
        ui.weak("These results are read-only. The saved list and model selection stay unchanged.");
    }
    ScrollArea::vertical()
        .id_salt("discovered_model_ids")
        .max_height(240.)
        .show(ui, |ui| {
            for model in &response.models {
                if editable
                    && ui
                        .add(
                            Button::new(RichText::new(model).monospace())
                                .wrap()
                                .frame(false),
                        )
                        .clicked()
                {
                    *selection = Some(model.clone());
                }
                if !editable {
                    ui.add(
                        Label::new(RichText::new(model).monospace())
                            .wrap()
                            .selectable(true),
                    );
                }
            }
        });
}

fn discover(
    ui: &mut Ui,
    m: &mut sidebar::Manager,
    probe: &Probe,
    selection: &mut Option<String>,
    editable: bool,
) -> bool {
    forms::section(ui, "Test endpoint and discover models");
    literal(ui, &probe.id);
    identity(ui, &probe.draft, PROTOCOL);
    ui.separator();
    match &probe.state {
        State::Review(_) => {
            ui.label("Send one model list request to this address?");
            literal(ui, &format!("GET {}/models", probe.draft.base));
            ui.label(if probe.keyed {
                "The host will include the saved API key for this endpoint."
            } else {
                "This request uses no key."
            });
            if probe.draft.base.starts_with("http://") {
                ui.label("HTTP is unencrypted. Verify that you control the local service.");
            }
            ui.weak("No prompts or chat data are sent. This won’t update your settings.");
            return button(ui, m, "Request model list", true);
        }
        State::Pending { .. } => {
            ui.spinner();
            ui.label("Waiting for the endpoint’s model list…");
        }
        State::Complete(result) => discovery_result(ui, result, selection, editable),
        State::Unavailable => {
            ui.label("Unable to confirm the model list. Refresh endpoints and check the destination before trying again.");
        }
        State::Expired => {
            ui.label("Review expired. No request was sent.");
        }
    }
    false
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
    inventory: &Inventory,
    test: &mut bool,
) -> bool {
    ui.strong(if original.is_some() {
        "Edit endpoint"
    } else {
        "New endpoint"
    });
    ui.weak("Use an OpenAI Chat Completions server. Save any API key separately.");
    field(ui, m, "Endpoint name", &mut draft.name, "My server", 120);
    if inventory.endpoint_options && original.is_none() {
        field(
            ui,
            m,
            "Provider ID",
            &mut draft.provider_id,
            "Automatic · custom-…",
            80,
        );
    }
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
    if inventory.endpoint_options {
        if original.is_none_or(|row| row.allows(Action::Activate, inventory.can_store_key)) {
            model_rows::toggle(ui, "Use for new chats", &mut draft.make_default);
        }
        model_rows::toggle(ui, "Discover models", &mut draft.discover);
        ui.weak("Allow model-list requests when refreshing the model catalog.");
        if original.is_none() {
            *test = button(ui, m, "Test endpoint…", draft.can_test());
            ui.weak("Preview available model IDs without a key before saving.");
        } else if let Some(row) = original.filter(|r| !r.models.is_empty()) {
            ComboBox::from_id_salt("saved_models")
                .selected_text("Saved model IDs")
                .show_ui(ui, |ui| {
                    for value in &row.models {
                        ui.selectable_value(&mut draft.model, value.clone(), value);
                    }
                });
        }
    }
    let problem = inventory.form_problem(draft, original);
    if let Some(reason) = problem {
        ui.weak(reason);
    }
    button(
        ui,
        m,
        "Review endpoint…",
        problem.is_none() && (draft.make_default || original.is_none_or(|r| r.changed(draft))),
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
        Action::Activate => "Use for new chats",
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
            forms::section(ui, "Current settings");
            identity(ui, &row.draft(), PROTOCOL);
            ui.separator();
            forms::section(ui, "New settings");
        }
    }
    identity(ui, &r.draft, PROTOCOL);
    ui.add_space(6.);
    if r.draft.base.starts_with("http://") {
        ui.label("Verify that you control the local service at this address. HTTP traffic is unencrypted.");
    }
    if matches!(r.action, Action::Create | Action::Edit) {
        ui.label(if r.draft.discover {
            "Model discovery on. A catalog refresh can request the model list."
        } else {
            "Model discovery off."
        });
    }
    if r.draft.make_default {
        ui.label("This will also change the default for new chats. Existing chats keep their model. Requests may incur charges.");
    }
    match r.action {
        Action::Activate => {
            ui.label("Use this provider and model by default for new chats? Future requests may include a saved key and incur charges. Existing chats keep their model.");
        }
        Action::Create => {
            ui.label("Save to this profile without a key.");
        }
        Action::Edit => {
            ui.label("This keeps the saved address and any key.");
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
    let waiting = matches!(panel.page, Page::Saving { .. } | Page::Loading { .. })
        || matches!(&panel.page, Page::Discovery(probe) if matches!(probe.state, State::Pending { .. }));
    forms::section(ui, "Custom endpoints");
    let (back, reload) = ui
        .horizontal_wrapped(|ui| {
            let back = !waiting
                && button(
                    ui,
                    m,
                    if listing {
                        "Back to accounts"
                    } else if matches!(&panel.page, Page::Discovery(p) if p.selected.is_none()) {
                        "Back to draft"
                    } else if matches!(panel.page, Page::Discovery(_)) {
                        "Back to endpoints"
                    } else {
                        "Cancel"
                    },
                    true,
                );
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
            Page::Discovery(p) if p.selected.is_none() => {
                panel.page = Page::Form {
                    selected: None,
                    draft: p.draft.clone(),
                }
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
            ui.weak(
                "Shared by chats in this profile. Saving an endpoint won’t contact its server.",
            );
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
                    match action {
                        Choice::Change(action) => panel.choose(action, Some(i), now),
                        Choice::Discover => panel.review_discovery(i, now),
                    }
                    break;
                }
            }
        }
        Page::Form { selected, draft } => {
            let mut test = false;
            if form(
                ui,
                m,
                draft,
                selected.and_then(|i| panel.inventory.items.get(i)),
                &panel.inventory,
                &mut test,
            ) {
                panel.review_form(now);
            } else if test {
                panel.test_draft(now);
            }
        }
        Page::Review(r) => {
            if review(ui, m, &panel.inventory, r, now) {
                return panel.confirm(now);
            }
        }
        Page::Discovery(probe) => {
            let mut model = None;
            let editable =
                probe.selected.is_none_or(|i| {
                    panel.inventory.items.get(i).is_some_and(|item| {
                        item.allows(Action::Edit, panel.inventory.can_store_key)
                    })
                });
            if discover(ui, m, probe, &mut model, editable) {
                return probe.confirm(&panel.inventory, now);
            }
            if let Some(model) = model {
                let mut draft = probe.draft.clone();
                draft.model = model;
                panel.page = Page::Form {
                    selected: probe.selected,
                    draft,
                };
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
