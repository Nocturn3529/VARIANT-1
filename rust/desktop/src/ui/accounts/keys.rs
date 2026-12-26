use super::*;
use crate::accounts::keys::{KEY_LIMIT, LABELS, Operation, Profile, Review};

fn header(ui: &mut Ui, profile: &Profile) {
    model_rows::inset(ui, |ui| {
        ui.strong(profile.name);
        model_rows::value(ui, "Endpoint", profile.base);
    });
    let billing = match profile.id {
        "opencode-go" => {
            "Use a Go key from your OpenCode workspace. Turn off Use balance in Console to avoid paying from your balance beyond plan limits. OpenCode determines which requests qualify."
        }
        "opencode-zen" => {
            "OpenCode Zen requests use your Console balance. Choose OpenCode Go for a Go plan key."
        }
        "minimax" | "minimax-cn" => {
            "Use a MiniMax M Plan key for plan quota. Further usage may consume credits. Standard API keys use pay-as-you-go billing. VARIANT-1 can’t verify the key’s plan."
        }
        "openai" => {
            "This key uses OpenAI API billing. For ChatGPT plan usage, choose Continue with ChatGPT in Accounts."
        }
        "xai" if profile.xai_key_only => {
            "An xAI key uses paid API billing, separate from a Grok plan. Voice requires a separate service key in this mode."
        }
        "xai" => {
            "xAI API billing is separate from a Grok plan. Keys set after removing an old Grok sign-in require a model choice in each chat. Only eligible keys can be shared with Voice."
        }
        "gemini" => {
            "Gemini API usage has separate quotas and billing. A Google AI subscription alone does not grant this key."
        }
        "anthropic" => {
            "The Anthropic API has separate billing. Claude app sign-in is unavailable here."
        }
        _ => return,
    };
    ui.label(billing);
}

fn key_provider(ui: &mut Ui, name: &str, count: usize) -> Response {
    let width = ui.available_width();
    let title = ui.painter().layout(
        name.into(),
        forms::strong(ui, 13.5),
        PAPER,
        (width - 112.).max(48.),
    );
    let (rect, response) =
        ui.allocate_exact_size(vec2(width, (title.size().y + 16.).max(36.)), Sense::click());
    let count = match count {
        0 => "No keys".to_owned(),
        1 => "1 key".to_owned(),
        n => format!("{n} keys"),
    };
    response.widget_info(|| {
        WidgetInfo::labeled(Role::Button, response.enabled(), format!("{name}, {count}"))
    });
    let p = ui.painter();
    let active = response.hovered() || response.has_focus();
    if active {
        p.rect_filled(rect, 0., RAISED);
    }
    p.galley(
        rect.left_center() + vec2(8., -title.size().y / 2.),
        title,
        PAPER,
    );
    p.text(
        rect.right_center() - vec2(36., 0.),
        Align2::RIGHT_CENTER,
        count,
        FontId::monospace(11.5),
        SECONDARY,
    );
    symbol(
        p,
        rect.right_center() - vec2(14., 0.),
        Icon::ChevronRight,
        if active { GREEN } else { SECONDARY },
    );
    p.hline(rect.x_range(), rect.bottom(), (1., SOFT_LINE));
    response.on_hover_cursor(CursorIcon::PointingHand)
}

fn choices(
    ui: &mut Ui,
    m: &mut sidebar::Manager,
    profile: &Profile,
) -> Option<(Operation, Option<String>)> {
    header(ui, profile);
    links::key(ui, profile.id);
    if matches!(profile.id, "minimax" | "minimax-cn") {
        ui.weak("Choose a supported model in the picker after saving a key. VARIANT-1 can’t request an M Plan model list.");
    }
    let mut selected = None;
    let count = profile.items.len();
    if profile.repair_go {
        ui.label("Replace or remove invalid Go keys before listing models. Older keys without a verified destination can’t be reused automatically.");
    }
    if profile.xai_key_only {
        let guidance = if count > 1 {
            "Saved keys are inactive. Remove keys until at most one remains before setting a fresh key."
        } else {
            "Paid API access is off. Save a fresh key and select an xAI model in each chat to use it."
        };
        ui.weak(guidance);
    }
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
            if !profile.xai_key_only
                && !profile.repair_go
                && button(ui, m, "Add another key…", true)
            {
                selected = Some((Operation::Add, None));
            }
        });
        ui.add_space(6.);
        if let Some(strategy) = profile.strategy
            && (count > 1 || profile.single_key_strategy)
        {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!("Key selection · {}", strategy.label()));
                if ui
                    .button(format!("Use {}…", strategy.other().label()))
                    .clicked()
                {
                    selected = Some((Operation::Strategy, None));
                }
            });
        }
        forms::section(ui, "Saved key IDs");
        for item in &profile.items {
            ui.separator();
            if let Some(label) = item.label.or(item.nickname.as_deref()) {
                ui.strong(label);
            }
            ui.add(Label::new(RichText::new(&item.id).monospace()).wrap());
            ui.horizontal_wrapped(|ui| {
                if profile.xai_key_only {
                    model_rows::meta(ui, "Inactive");
                } else {
                    model_rows::meta(ui, format!("{} · Priority {}", item.status, item.priority));
                }
                if profile.strategy.is_some() {
                    ui.push_id(("pool", &item.id), |ui| {
                        if ui
                            .small_button(if item.enabled {
                                "Disable…"
                            } else {
                                "Enable…"
                            })
                            .clicked()
                        {
                            selected = Some((Operation::Enable, Some(item.id.clone())));
                        }
                        if ui.small_button("Set priority…").clicked() {
                            selected = Some((Operation::Priority, Some(item.id.clone())));
                        }
                    });
                }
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
        Operation::Set if profile.xai_key_only && replace => "Replace paid xAI key",
        Operation::Set if profile.xai_key_only => "Save paid xAI key",
        Operation::Set if replace => "Replace key",
        Operation::Set => "Save key",
        Operation::Add => "Add another key",
        Operation::Clear | Operation::Remove => "Remove key",
        Operation::Enable if review.item().is_some_and(|item| item.enabled) => "Disable key",
        Operation::Enable => "Enable key",
        Operation::Priority => "Save priority",
        Operation::Strategy => "Change key selection",
    };
    ui.strong(title);
    if review.operation == Operation::Strategy {
        if let Some(strategy) = profile.strategy {
            ui.label(format!(
                "{} → {} for {} saved keys",
                strategy.label(),
                strategy.other().label(),
                profile.items.len()
            ));
            if profile.items.len() == 1 {
                ui.weak("This takes effect when you add another eligible key.");
            }
            ui.weak("Priority tries lower numbers first. Round robin rotates eligible keys. Changing this affects future requests across this profile and resets the rotation.");
        }
        return title;
    }
    if replace || !review.operation.needs_key() {
        let id = review
            .selected
            .as_deref()
            .unwrap_or_else(|| &profile.items[0].id);
        ui.weak("Affected key ID");
        ui.add(Label::new(RichText::new(id).monospace()).wrap());
    }
    if review.operation == Operation::Priority {
        if let Some(item) = review.item() {
            ui.label(format!("Current priority · {}", item.priority));
        }
        ui.horizontal_wrapped(|ui| {
            ui.label("New priority");
            ui.add(DragValue::new(&mut review.priority).range(-10000..=10000));
        });
        ui.weak("Lower numbers come first. Ties use the key ID. This updates ordering for future requests and resets rotation.");
        return title;
    }
    if review.operation == Operation::Enable {
        ui.label(if review.item().is_some_and(|item| item.enabled) {
            "This profile will skip this key on future requests. Disabling a key leaves it saved and does not revoke it at the provider."
        } else {
            "Future requests from any chat using this provider can use this key at the address above. Usage may incur charges."
        });
        return title;
    }
    if review.operation.needs_key() {
        ui.label("Chats using this provider can send the saved key and their requests to this address. Usage may incur charges.");
        if profile.xai_key_only {
            ui.strong("After saving, select an xAI model again in each chat to use the paid API. Existing chats won’t switch automatically.");
        }
        if review.operation == Operation::Add {
            ui.weak("This keeps the other keys in this profile.");
        }
        if profile.strategy.is_some() {
            if profile.custom_nickname {
                ui.label("Key label");
                let edit = ui.add(
                    TextEdit::singleline(&mut review.nickname)
                        .hint_text("Optional · e.g. Studio projects")
                        .desired_width(f32::INFINITY)
                        .char_limit(80),
                );
                m.watch("Key label", &edit);
                if !review.nickname.is_empty() {
                    ui.weak("Use a short public name. Keep secrets out of the label.");
                }
            } else {
                ComboBox::from_id_salt("local provider label")
                    .selected_text(review.label.unwrap_or("No label"))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut review.label, None, "No label");
                        for label in LABELS {
                            ui.selectable_value(&mut review.label, Some(label), label);
                        }
                    });
                ui.weak("Optional label for this profile.");
            }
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
            ui.weak(if profile.xai_key_only {
                "Other saved keys will stay inactive."
            } else {
                "Other saved keys will stay available."
            });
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
            forms::section(ui, "Provider API keys");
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
                let response = key_provider(ui, profile.name, profile.items.len());
                m.watch(&format!("Keys for {}", profile.id), &response);
                if response.clicked() {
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
            let (back, reload) = ui
                .horizontal_wrapped(|ui| {
                    (
                        button(ui, m, "All providers", true),
                        button(ui, m, "Refresh keys", true),
                    )
                })
                .inner;
            if reload {
                return panel.refresh_keys(now);
            }
            if back {
                panel.notice = None;
                return panel.cancel(now);
            }
            ui.add_space(8.);
            let row = panel.keys.iter().find(|p| p.id == *id)?;
            if row.list_go && button(ui, m, "List Go models…", true) {
                panel.review_go(now);
                return None;
            }
            if let Some((operation, selected)) = choices(ui, m, row) {
                panel.review_key(operation, selected, now);
            }
        }
        Stage::ReviewGo { original, .. } => {
            ui.strong("List Go models?");
            header(ui, original);
            ui.label("Send a saved Go key to OpenCode to request the model list. No prompt is sent and no model runs.");
            ui.weak("This list cannot confirm that the key works for inference or that you have quota remaining.");
            return ui
                .horizontal_wrapped(|ui| {
                    if button(ui, m, "Cancel", true) {
                        return panel.cancel(now);
                    }
                    if button(ui, m, "List Go models", true) {
                        return panel.list_go(now);
                    }
                    None
                })
                .inner;
        }
        Stage::ListingGo { .. } => {
            ui.weak("Requesting the Go model list…");
        }
        Stage::ReviewKey(review) => {
            let title = review_key(ui, m, review);
            let ready = review.ready();
            let fill = if matches!(review.operation, Operation::Clear | Operation::Remove) {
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
