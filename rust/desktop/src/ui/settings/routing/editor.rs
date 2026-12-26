use super::edit::{Chain, Draft, Reasoning};
use super::*;

pub(super) enum Action {
    Stay,
    Save,
    Discard,
}

fn model_name(row: &Value) -> String {
    format!(
        "{}  /  {}",
        row["provider"].as_str().unwrap_or_default(),
        row["model"].as_str().unwrap_or_default()
    )
}

fn show_row(ui: &mut Ui, d: &Draft, index: usize, row: &Value) {
    ui.add(
        Label::new(format!("{}.   {}", index + 1, model_name(row)))
            .wrap()
            .selectable(true),
    );
    let reasoning = if let Some(effort) = row["reasoning_effort"].as_str() {
        format!("Effort {effort}")
    } else {
        match row["reasoning_enabled"].as_bool() {
            Some(true) => "Reasoning on".into(),
            Some(false) => "Reasoning off".into(),
            None => "Inherit reasoning".into(),
        }
    };
    let mode = if row["mode"] == "local" {
        "Local model"
    } else {
        "Provider model"
    };
    let listed = if d.listed(row) {
        ""
    } else {
        "   ·   Saved only"
    };
    model_rows::meta(ui, format!("{mode}   ·   {reasoning}{listed}"));
}

fn limits(ui: &mut Ui, d: &mut Draft) {
    let mut enabled = d.enabled();
    let mut attempts = d.attempts();
    let name = "Suggest backup models after eligible failures";
    model_rows::toggle(ui, name, &mut enabled);
    ui.horizontal_wrapped(|ui| {
        ui.label("Attempts");
        ui.add(DragValue::new(&mut attempts).range(1..=12));
        ui.label("Max wait (s)");
        ui.add(
            TextEdit::singleline(&mut d.wait)
                .desired_width(86.)
                .char_limit(32),
        );
    });
    d.limits(enabled, attempts);
    if d.wait_value().is_none() {
        ui.label("Enter a number from 0 to 600 without rounding.");
    }
    if attempts == 1 {
        ui.weak("One attempt leaves no room for a backup suggestion.");
    }
    ui.weak("The desktop never waits or retries automatically. With suggestions on, providers can enter a cooldown after a quota or rate limit.");
}

fn order(ui: &mut Ui, d: &mut Draft) {
    ui.horizontal_wrapped(|ui| {
        for chain in Chain::ALL {
            if ui
                .selectable_value(&mut d.chain, chain, chain.name())
                .changed()
            {
                d.selected = None;
                d.reasoning = Reasoning::Inherit;
                d.page = 0;
            }
        }
    });
    if d.chain != Chain::Backups {
        ui.weak("The native desktop saves this route for compatibility and leaves it inactive.");
    }
    if d.rows().is_empty() {
        ui.weak("No models in this list.");
    }
    let mut change = None;
    for (i, row) in d.rows().iter().enumerate() {
        ui.separator();
        model_rows::split(
            ui,
            208.,
            |ui| show_row(ui, d, i, row),
            |ui| {
                if ui.add_enabled(i > 0, Button::new("Up")).clicked() {
                    change = Some((i, i.checked_sub(1)));
                }
                if ui
                    .add_enabled(i + 1 < d.rows().len(), Button::new("Down"))
                    .clicked()
                {
                    change = Some((i, Some(i + 1)));
                }
                if ui.button("Remove").clicked() {
                    change = Some((i, None));
                }
            },
        );
    }
    if let Some((i, to)) = change {
        d.change(i, to);
    }
}

fn select_model(ui: &mut Ui, d: &mut Draft) {
    const PAGE: usize = 8;
    if !d.providers.is_empty() {
        ui.collapsing("Enter a model ID",|ui|{
            ui.label("Provider");
            ComboBox::from_id_salt("explicit-provider")
                .width(ui.available_width().min(280.))
                .selected_text(if d.manual_provider.is_empty() {"Choose provider"}else{&d.manual_provider})
                .show_ui(ui, |ui|{
                    for id in &d.providers {
                        if ui.selectable_value(&mut d.manual_provider,id.clone(),if id=="local" {"Local runtime"}else{id}).changed(){d.manual_model.clear();}
                    }
                });
            ui.label("Model ID");
            ui.add(TextEdit::singleline(&mut d.manual_model).hint_text("Exact model ID").char_limit(512).desired_width(f32::INFINITY));
            ui.weak("Unlisted IDs are saved with default reasoning. A backup must be available before it can be offered.");
            if ui.add_enabled(d.manual_candidate().is_some(),Button::new("Add route")).clicked(){d.add_manual();}
        });
    }
    if d.choices.is_empty() {
        ui.weak("The catalog has no available models.");
        return;
    }
    if d.truncated {
        ui.weak("Only part of the provider catalog is available.");
    }
    if ui
        .add(
            TextEdit::singleline(&mut d.search)
                .hint_text("Filter by provider or model")
                .desired_width(f32::INFINITY)
                .char_limit(512),
        )
        .changed()
    {
        d.selected = None;
        d.reasoning = Reasoning::Inherit;
        d.page = 0;
    }
    let query = d.search.trim().to_lowercase();
    let matches: Vec<_> = d
        .choices
        .iter()
        .enumerate()
        .filter(|(_, choice)| {
            query.is_empty() || model_name(choice).to_lowercase().contains(&query)
        })
        .collect();
    if matches.is_empty() {
        ui.weak("No matching models.");
    }
    let start = d.page * PAGE;
    for (index, row) in matches.iter().skip(start).take(PAGE) {
        if ui
            .add(Button::selectable(d.selected == Some(*index), model_name(row)).wrap())
            .clicked()
        {
            d.selected = Some(*index);
            d.reasoning = Reasoning::Inherit;
        }
    }
    if matches.len() > PAGE {
        ui.horizontal_wrapped(|ui| {
            ui.weak(format!(
                "{}–{} of {}",
                start + 1,
                (start + PAGE).min(matches.len()),
                matches.len()
            ));
            if ui.add_enabled(start > 0, Button::new("Previous")).clicked() {
                d.page = d.page.saturating_sub(1);
            }
            if ui
                .add_enabled(start + PAGE < matches.len(), Button::new("Next"))
                .clicked()
            {
                d.page += 1;
            }
            if start != d.page * PAGE {
                d.selected = None;
                d.reasoning = Reasoning::Inherit;
            }
        });
    }
    let Some(choice) = d.selected.and_then(|i| d.choices.get(i)) else {
        return;
    };
    ui.horizontal_wrapped(|ui| {
        ui.label("Reasoning");
        ui.selectable_value(&mut d.reasoning, Reasoning::Inherit, "Inherit");
        if choice["reasoning_toggle"] == true {
            ui.selectable_value(&mut d.reasoning, Reasoning::Toggle(true), "On");
            ui.selectable_value(&mut d.reasoning, Reasoning::Toggle(false), "Off");
        }
        for (idx, effort) in choice["reasoning_efforts"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            ui.selectable_value(
                &mut d.reasoning,
                Reasoning::Effort(idx),
                format!("Effort {}", effort.as_str().unwrap_or_default()),
            );
        }
    });
    let allowed = d.candidate().is_some();
    if ui.add_enabled(allowed, Button::new("Add model")).clicked() {
        d.add();
    }
    if !allowed {
        ui.weak("This model is already in the list.");
    }
}

fn review(ui: &mut Ui, d: &Draft, config: &Value) {
    forms::section(ui, "Review profile changes");
    ui.label(if config["enabled"] == true {
        "Manual suggestions enabled"
    } else {
        "Manual suggestions off"
    });
    ui.label(format!(
        "{} attempts   ·   {} s maximum wait",
        config["max_attempts"], config["max_wait_seconds"]
    ));
    if config["max_attempts"] == 1 {
        ui.weak("One attempt prevents backup suggestions.");
    }
    for chain in Chain::ALL {
        ui.add_space(6.);
        forms::section(ui, chain.name());
        match chain.rows(config) {
            None => {
                ui.weak("Unconfigured");
            }
            Some([]) => {
                ui.weak("Empty list");
            }
            Some(rows) => {
                for (index, row) in rows.iter().enumerate() {
                    show_row(ui, d, index, row);
                }
            }
        }
    }
    ui.separator();
    ui.label("These choices control manual suggestions for all chats in this profile. Saving won’t retry messages or switch providers.");
    ui.weak("The native desktop keeps internal and vision routes inactive. It never resends a message or switches providers automatically.");
}

pub(super) fn draw(ui: &mut Ui, d: &mut Draft) -> Action {
    let mut action = Action::Stay;
    if let Some(config) = d.reviewing.as_ref() {
        review(ui, d, config);
        ui.horizontal_wrapped(|ui| {
            if ui.button("Back").clicked() {
                d.reviewing = None;
            }
            if ui.button("Save changes").clicked() {
                action = Action::Save;
            }
        });
    } else {
        limits(ui, d);
        ui.separator();
        order(ui, d);
        ui.separator();
        if d.rows().len() < 4 {
            select_model(ui, d);
        } else {
            ui.weak("Each list holds up to four models. Remove one to add another.");
        }
        ui.separator();
        ui.weak("Edit for up to five minutes. Refresh discards unsaved changes.");
        let proposal = d.proposal();
        ui.horizontal_wrapped(|ui| {
            if ui.button("Discard").clicked() {
                action = Action::Discard;
            }
            if ui
                .add_enabled(proposal.is_some(), Button::new("Review changes"))
                .clicked()
            {
                d.reviewing = proposal;
            }
        });
    }
    action
}
