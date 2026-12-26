use super::*;
use crate::recipes::{Action, Panel};
use crate::ui::local_models::rows as model_rows;
use std::time::Instant;

fn detail(ui: &mut Ui, s: &str) {
    ui.add(
        Label::new(RichText::new(s).monospace().size(12.))
            .wrap()
            .selectable(true),
    );
}

fn queued_launch(ui: &mut Ui, panel: &Panel) {
    if let Some(job) = panel.queued() {
        model_rows::inset(ui, |ui| {
            ui.strong(&job.name);
            model_rows::meta(ui, format!("{} · {}", job.category, job.runtime));
            model_rows::value(ui, "Recipe ID", &job.id);
            model_rows::value(ui, "Job ID", &job.job);
        });
    }
}

fn review(
    ui: &mut Ui,
    p: &mut Panel,
    action: Action,
    manager: &mut sidebar::Manager,
) -> Option<Value> {
    let book = p.book.as_ref()?;
    let row = action
        .row()
        .or(book.starting)
        .and_then(|i| book.rows.get(i));
    let (title, description, label) = match action {
        Action::Save(i) => (
            if i.is_some() {
                "Update recipe?"
            } else {
                "Save new recipe?"
            },
            "This saves a model choice for the profile. The engine stays as it is.",
            "Save recipe",
        ),
        Action::Remove(_) => (
            "Remove this recipe?",
            "This deletes the saved settings for this profile, including any private launch options. Model files stay on disk.",
            "Remove recipe",
        ),
        Action::Launch(_) => (
            "Launch recipe?",
            "This starts the shared local engine and changes its selected model. Existing chats keep their own model choices.",
            "Launch",
        ),
        Action::Restart(_) => (
            "Restart the local engine?",
            "This stops the current process before loading the model again. Other chats using the engine may be interrupted.",
            "Restart",
        ),
        Action::Stop(_) => (
            "Stop this recipe?",
            "This stops the engine for every chat using it. The recipe and model stay on disk.",
            "Stop engine",
        ),
        Action::Cancel => (
            "Cancel the pending launch?",
            "Only the job shown below will be cancelled. A launch that has already finished may still be running.",
            "Cancel launch",
        ),
        Action::CancelQueued => (
            "Cancel this queued launch?",
            "Only this pending job will be cancelled. Your recipe and startup settings stay the same. The previous app can queue another launch if automatic startup is enabled.",
            "Cancel queued launch",
        ),
    };
    ui.label(RichText::new(title).font(forms::strong(ui, 15.)));
    ui.label(description);
    if matches!(action, Action::Launch(_) | Action::Restart(_)) {
        ui.label("The current engine settings apply. Saved extra arguments and environment variables are ignored.");
    }
    ui.add_space(8.);
    if action == Action::CancelQueued {
        queued_launch(ui, p);
    } else if let Some(row) = row {
        ui.strong(&row.name);
        detail(ui, &row.model);
        if matches!(action, Action::Launch(_) | Action::Restart(_))
            && let Some(model) = p
                .models
                .as_ref()?
                .models
                .iter()
                .find(|m| m.path == row.model && !m.projector.is_empty())
        {
            ui.weak("Vision projector");
            detail(ui, &model.projector);
        }
    }
    if let Action::Save(_) = action {
        let draft = p.draft.as_ref()?;
        if row.is_some() {
            forms::section(ui, "New settings");
        }
        ui.strong(draft.name.trim());
        let model = &p.models.as_ref()?.models[draft.model?];
        detail(ui, &model.path);
        if !model.projector.is_empty() {
            ui.weak("Vision projector");
            detail(ui, &model.projector);
        }
    }
    if matches!(action, Action::Stop(_) | Action::Restart(_)) {
        model_rows::meta(ui, format!("Running process {}", book.pid?));
    } else if action == Action::Cancel {
        ui.weak("Job");
        detail(ui, &book.job);
    }
    ui.add_space(12.);
    ui.horizontal_wrapped(|ui| {
        let back = ui.button("Back");
        manager.watch("Back from recipe review", &back);
        if back.clicked() {
            p.back();
        }
        let confirm = ui.add(Button::new(RichText::new(label).color(INK).strong()).fill(PAPER));
        manager.watch("Confirm recipe", &confirm);
        if confirm.clicked() {
            return p.confirm(Instant::now());
        }
        None
    })
    .inner
}

fn edit(ui: &mut Ui, p: &mut Panel, manager: &mut sidebar::Manager) {
    let (Some(draft), Some(inventory)) = (&mut p.draft, &p.models) else {
        return;
    };
    forms::section(
        ui,
        if draft.index.is_some() {
            "Edit local recipe"
        } else {
            "New local recipe"
        },
    );
    ui.label("Recipe name");
    let response = ui.add(
        TextEdit::singleline(&mut draft.name)
            .hint_text("e.g. Writing")
            .char_limit(120)
            .desired_width(f32::INFINITY),
    );
    manager.watch("Recipe name", &response);
    ui.add_space(6.);
    forms::section(ui, "Installed model");
    if inventory.models.is_empty() {
        ui.weak("No installed GGUF models found.");
    }
    for (i, model) in inventory.models.iter().enumerate() {
        let response = ui.add_enabled(
            model.verified(),
            Button::selectable(draft.model == Some(i), &model.label)
                .min_size(vec2(ui.available_width(), 32.))
                .wrap(),
        );
        manager.watch(&format!("Recipe file {i}"), &response);
        if response.clicked() {
            draft.model = Some(i);
        }
        local_models::path_label(ui, &model.path);
    }
    ui.add_space(8.);
    let valid = draft.valid(inventory);
    let index = draft.index;
    ui.horizontal_wrapped(|ui| {
        let cancel = ui.button("Cancel");
        manager.watch("Cancel recipe edit", &cancel);
        if cancel.clicked() {
            p.back();
        }
        let save = ui.add_enabled(valid, Button::new("Review…"));
        manager.watch("Review recipe", &save);
        if save.clicked() {
            p.choose(Action::Save(index), Instant::now());
        }
    });
}

pub(super) fn draw(ui: &mut Ui, p: &mut Panel, manager: &mut sidebar::Manager) -> Option<Value> {
    let now = Instant::now();
    if let Some(cmd) = p.tick(now) {
        return Some(cmd);
    }
    if p.waiting() || p.review().is_some() || p.polling() {
        ui.ctx().request_repaint_after(Duration::from_millis(250));
    }
    if p.waiting() {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.weak(if p.queued().is_some() {
                "Waiting for cancellation confirmation…"
            } else {
                "Checking the local engine…"
            });
        });
        return None;
    }
    if let Some(action) = p.review() {
        return review(ui, p, action, manager);
    }
    if p.draft.is_some() {
        edit(ui, p, manager);
        return None;
    }
    let refresh = model_rows::split(
        ui,
        92.,
        |ui| forms::section(ui, "Saved recipes"),
        |ui| {
            let b = ui.button("Refresh");
            manager.watch("Refresh recipes", &b);
            b.clicked()
        },
    );
    if refresh {
        return p.refresh(now);
    }
    if let Some(note) = p.notice {
        ui.label(note);
    }
    let (Some(book), Some(inventory)) = (&p.book, &p.models) else {
        return None;
    };
    let mut chosen = None;
    let mut editing = None;
    if let Some(job) = p.queued() {
        ui.ctx()
            .request_repaint_after(job.expires.saturating_duration_since(now));
        ui.label("The previous app queued this launch. It blocks other recipe launches here.");
        queued_launch(ui, p);
        let cancel = ui.button("Review cancellation…");
        manager.watch("Review queued launch cancellation", &cancel);
        if cancel.clicked() {
            chosen = Some(Action::CancelQueued);
        }
    } else if !book.guarded {
        ui.weak("Read-only. Refresh to check the saved versions and engine status.");
    } else if let Some(i) = book.starting {
        ui.horizontal_wrapped(|ui| {
            ui.spinner();
            ui.label(format!("Starting {}", book.rows[i].name));
            if book.allowed(inventory, Action::Cancel) {
                let cancel = ui.button("Cancel launch…");
                manager.watch("Cancel recipe launch", &cancel);
                if cancel.clicked() {
                    chosen = Some(Action::Cancel);
                }
            }
        });
    } else if book.busy {
        ui.weak("Waiting for the local engine to finish switching.");
    } else {
        if inventory.ready && book.active.is_none() {
            ui.weak("Eject the current model in Local models before launching a recipe.");
        } else if book.active.is_some() {
            ui.weak("Stop the running recipe before launching another.");
        } else if inventory.read_only {
            ui.weak("Launch requires a verified app-managed local engine.");
        }
        if book.failed {
            ui.weak("The last engine operation could not finish.");
        }
        let new = ui.add_enabled(
            inventory.models.iter().any(|m| m.verified()),
            Button::new("New recipe…"),
        );
        manager.watch("New recipe", &new);
        if new.clicked() {
            editing = Some(None);
        }
    }
    if book.rows.is_empty() {
        model_rows::inset(ui, |ui| {
            ui.strong("No saved recipes.");
            ui.weak("Save a local model choice to launch it later from any chat in this profile.");
        });
    }
    if book.rows.len() > 5 || !p.filter.is_empty() {
        ui.add(
            TextEdit::singleline(&mut p.filter)
                .hint_text("Filter by name or file")
                .char_limit(160)
                .desired_width(f32::INFINITY),
        );
    }
    let filter = p.filter.trim().to_lowercase();
    let mut found = false;
    for (i, row) in book.rows.iter().enumerate() {
        let active = book.active == Some(i);
        if !active
            && !filter.is_empty()
            && !row.name.to_lowercase().contains(&filter)
            && !row.model.to_lowercase().contains(&filter)
        {
            continue;
        }
        found = true;
        ui.separator();
        ui.add(Label::new(RichText::new(&row.name).font(forms::strong(ui, 14.))).wrap());
        if active {
            if let Some(pid) = book.pid {
                model_rows::status(ui, &format!("Running · PID {pid}"), true);
            }
        } else if !row.local || row.automatic {
            model_rows::meta(ui, format!("{} · Read only", row.runtime));
        }
        if !row.model.is_empty() {
            local_models::path_label(ui, &row.model);
        }
        if row.local && !row.automatic && !row.available {
            ui.weak("The saved file is unavailable. Choose an installed model to use this recipe.");
        }
        let paused = row.local && !row.automatic && row.blocked;
        if paused {
            ui.label("Launch paused after repeated failures. Wait a few minutes, then refresh.");
        }
        ui.horizontal_wrapped(|ui| {
            if paused {
                ui.add_enabled(
                    false,
                    Button::new(if active { "Restart…" } else { "Launch…" }),
                );
            }
            for (label, action) in [
                ("Launch", Action::Launch(i)),
                ("Restart", Action::Restart(i)),
                ("Stop", Action::Stop(i)),
                ("Edit", Action::Save(Some(i))),
                ("Remove", Action::Remove(i)),
            ] {
                if book.allowed(inventory, action) {
                    let button = ui.button(format!("{label}…"));
                    manager.watch(&format!("{label} recipe {i}"), &button);
                    if button.clicked() {
                        if matches!(action, Action::Save(_)) {
                            editing = Some(Some(i));
                        } else {
                            chosen = Some(action);
                        }
                    }
                }
            }
        });
    }
    if !found && !book.rows.is_empty() {
        ui.weak("No matching recipes.");
    }
    if let Some(index) = editing {
        p.edit(index);
    }
    if let Some(action) = chosen {
        p.choose(action, now);
    }
    None
}
