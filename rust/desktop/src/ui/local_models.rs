mod hub;
mod prewarm;
pub(super) mod rows;

use super::*;
use crate::local_models::{Action, Inventory, Library};
use std::time::Instant;

pub(super) fn size(bytes: u64) -> String {
    match bytes {
        0..=1023 => format!("{bytes} B"),
        1024..=1048575 => format!("{:.1} KiB", bytes as f64 / 1024.),
        1048576..=1073741823 => format!("{:.1} MiB", bytes as f64 / 1048576.),
        _ => format!("{:.1} GiB", bytes as f64 / 1073741824.),
    }
}

fn entry(ui: &mut Ui, path: &str) {
    ui.add(
        Label::new(RichText::new(path).monospace().size(12.))
            .wrap()
            .selectable(true),
    );
}

/// Keep the filename visible even in a long profile path. Reviews always
/// show the full path with wrapping and the list keeps it selectable.
pub(super) fn path_label(ui: &mut Ui, path: &str) {
    ui.add(
        Label::new(RichText::new(path).monospace().size(11.5).color(SECONDARY))
            .wrap()
            .selectable(true),
    )
    .on_hover_text(path);
}

fn review(
    ui: &mut Ui,
    data: &Inventory,
    action: Action,
    manager: &mut sidebar::Manager,
) -> Option<bool> {
    let label = match action {
        Action::Load(index) => {
            let model = &data.models[index];
            ui.strong(format!("Load {}?", model.label));
            ui.label("Start the configured local engine with this file. This changes the shared local model for this profile. Existing chats keep their model choices.");
            rows::inset(ui, |ui| rows::value(ui, "Model file", &model.path));
            if !model.projector.is_empty() {
                rows::inset(ui, |ui| {
                    rows::value(ui, "Vision projector", &model.projector)
                });
            }
            if data.ready {
                ui.label("The running model will stop first.");
                rows::inset(ui, |ui| rows::value(ui, "Current model", &data.current));
            }
            "Load model"
        }
        Action::Eject => {
            ui.strong("Eject the running model?");
            ui.label("Stop this profile’s local engine and release its memory. The files and chat settings stay on disk.");
            rows::inset(ui, |ui| rows::value(ui, "Current model", &data.current));
            "Eject model"
        }
    };
    ui.add_space(10.);
    let mut result = None;
    ui.horizontal_wrapped(|ui| {
        let cancel = ui.button("Cancel");
        manager.watch("Cancel local model change", &cancel);
        if cancel.clicked() {
            result = Some(false);
        }
        let apply = ui.add(Button::new(RichText::new(label).color(INK).strong()).fill(PAPER));
        manager.watch("Confirm local model change", &apply);
        if apply.clicked() {
            result = Some(true);
        }
    });
    result
}

fn capabilities(
    ui: &mut Ui,
    library: &mut Library,
    deck: &Deck,
    manager: &mut sidebar::Manager,
    now: Instant,
) -> bool {
    use crate::local_models::capabilities::State;
    let selected = library.sync_capabilities(deck, now);
    let state = library
        .capabilities
        .as_ref()
        .map(|snapshot| &snapshot.state);
    let loading = matches!(state, Some(State::Loading { .. }));
    let current = if selected {
        deck.current().map(|chat| {
            let source = chat.route["provider"].as_str().unwrap_or_default();
            format!("Current chat  ·  {source}  ·  {}", chat.model_label())
        })
    } else {
        None
    };
    let check = rows::split(
        ui,
        176.,
        |ui| {
            ui.strong("Model capabilities");
            if let Some(current) = current {
                rows::meta(ui, current);
            } else {
                ui.weak("Select a model for the current chat to check its capabilities.");
            }
        },
        |ui| {
            let button = ui.add_enabled(selected && !loading, Button::new("Check capabilities"));
            manager.watch("Check model capabilities", &button);
            button.clicked()
        },
    );
    match state {
        Some(State::Loading { .. }) => {
            ui.weak("Reading the model configuration…");
            ui.ctx().request_repaint_after(Duration::from_millis(250));
        }
        Some(State::Unavailable) => {
            ui.weak("No verified snapshot for this model. Check the selection and try again.");
        }
        Some(State::Ready {
            tools,
            reasoning,
            vision,
            context,
        }) => {
            rows::inset(ui, |ui| {
                for (name, supported) in [
                    ("Tools", *tools),
                    ("Reasoning", *reasoning),
                    ("Vision", *vision),
                ] {
                    rows::value(ui, name, if supported { "Yes" } else { "No" });
                }
                if *context == 0 {
                    ui.weak("Context unknown");
                } else {
                    rows::value(ui, "Context", &format!("{context} tokens"));
                }
            });
        }
        None => {}
    }
    if selected {
        ui.weak("Snapshot of configured support. No prompt is sent to the model.");
    }
    check
}

fn engine_status(ui: &mut Ui, data: &Inventory, manager: &mut sidebar::Manager) -> Option<Action> {
    let mut proposed = None;
    let state = if data.switching {
        "Switching models"
    } else if data.ready {
        "Running"
    } else {
        "Stopped"
    };
    rows::inset(ui, |ui| {
        rows::split(
            ui,
            94.,
            |ui| {
                rows::status(ui, state, data.ready && !data.switching);
                if let Some((free, total)) = data.memory {
                    rows::meta(
                        ui,
                        format!(
                            "{:.1} of {:.1} GiB RAM free",
                            free as f64 / 1024.,
                            total as f64 / 1024.
                        ),
                    );
                }
            },
            |ui| {
                if data.allowed(Action::Eject) {
                    let b = ui.button("Eject…");
                    manager.watch("Eject local model", &b);
                    if b.clicked() {
                        proposed = Some(Action::Eject);
                    }
                }
            },
        );
    });
    if data.ready && !data.models.iter().any(|m| m.path == data.current) {
        rows::inset(ui, |ui| rows::value(ui, "Current model", &data.current));
    }
    if data.warning {
        ui.colored_label(
            Color32::LIGHT_RED,
            "Check the download records before changing files. The host reported a recovery issue.",
        );
    }
    if data.read_only {
        ui.weak(if data.switching {
            "Refresh when the model finishes switching."
        } else if !data.managed {
            "There’s no app-managed engine available for this profile."
        } else {
            "Read-only. The host couldn’t verify the local model controls."
        });
    } else {
        ui.weak("Use the chat’s model picker to change its selection.");
    }
    proposed
}

pub(super) fn draw(
    ui: &mut Ui,
    library: &mut Library,
    deck: &Deck,
    manager: &mut sidebar::Manager,
) -> Option<Value> {
    let now = Instant::now();
    if library.startup.is_some() {
        return prewarm::draw(ui, library, manager, now);
    }
    if let Some(panel) = library.engine.as_mut() {
        let (back, request) = engine::draw(ui, panel, manager, now);
        if back {
            library.engine = None;
            return library.refresh(now);
        }
        return request;
    }
    library.tick(now);
    if let Some(action) = library.review()
        && let Some(data) = &library.data
    {
        ui.ctx().request_repaint_after(Duration::from_secs(1));
        match review(ui, data, action, manager) {
            Some(true) => return library.confirm(now),
            Some(false) => library.cancel(),
            None => {}
        }
        return None;
    }
    if let Some(note) = library.notice {
        ui.label(note);
    }
    if let Some(panel) = library.hub.as_mut() {
        panel.tick(now);
        if !panel.busy() && !panel.blocked && panel.reviewing().is_none() {
            hub::tabs(ui, panel, manager);
        }
        if panel.page != crate::local_models::hub::Page::Installed
            || panel.reviewing().is_some()
            || panel.busy()
            || panel.blocked
        {
            return hub::draw(ui, library, manager, now);
        }
    }
    if library.busy() {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.weak("Waiting for the local runtime…");
        });
        ui.ctx().request_repaint_after(Duration::from_millis(250));
        return None;
    }
    let mut refresh = false;
    let mut engine = false;
    let mut startup = false;
    let show_startup = library.startup_supported && library.data.is_some();
    rows::split(
        ui,
        if show_startup { 254. } else { 168. },
        |ui| {
            forms::section(ui, "Local engine");
        },
        |ui| {
            let b = ui.button("Refresh");
            manager.watch("Refresh local models", &b);
            refresh = b.clicked();
            let button = ui.button("Engine…");
            manager.watch("Engine settings", &button);
            engine = button.clicked();
            if show_startup {
                let button = ui.add_enabled(
                    library.data.as_ref().is_some_and(|v| !v.switching),
                    Button::new("Startup…"),
                );
                manager.watch("Local startup", &button);
                startup = button.clicked();
            }
        },
    );
    if startup {
        return library.review_startup(now);
    }
    if engine {
        library.hub = None;
        let panel = library.engine.insert(Default::default());
        return panel.refresh(now);
    }
    if refresh {
        return library.refresh(now);
    }
    let mut proposed = library
        .data
        .as_ref()
        .and_then(|data| engine_status(ui, data, manager));
    if capabilities(ui, library, deck, manager, now) {
        return library.check_capabilities(deck, now);
    }
    let mut removal = None;
    let data = library.data.as_ref()?;
    forms::section(ui, "Installed models");
    if data.models.is_empty() {
        ui.add_space(12.);
        ui.label("No installed models found.");
        ui.weak(if library.hub.is_some() {
            "Use Find models to download a GGUF file, or place one in models/user and refresh."
        } else {
            "Place a supported GGUF file in models/user in this profile and refresh."
        });
        library.query.clear();
    } else if data.models.len() > 4 || !library.query.is_empty() {
        ui.add(
            TextEdit::singleline(&mut library.query)
                .hint_text("Filter installed models")
                .desired_width(f32::INFINITY)
                .char_limit(256),
        );
    }
    let query = library.query.trim().to_lowercase();
    let mut found = false;
    for (index, model) in data.models.iter().enumerate() {
        if !query.is_empty()
            && !model.label.to_lowercase().contains(&query)
            && !model.path.to_lowercase().contains(&query)
        {
            continue;
        }
        found = true;
        ui.separator();
        rows::split(
            ui,
            185.,
            |ui| {
                ui.add(
                    Label::new(RichText::new(&model.label).font(forms::strong(ui, 13.5))).wrap(),
                );
                ui.horizontal_wrapped(|ui| {
                    if model.path == data.current {
                        ui.colored_label(
                            if data.ready { GREEN } else { SECONDARY },
                            if data.ready { "Loaded" } else { "Selected" },
                        );
                    }
                    rows::meta(ui, size(model.bytes));
                    if !model.projector.is_empty() {
                        rows::meta(ui, "Vision");
                    }
                    if model.downloaded {
                        rows::meta(ui, "Downloaded");
                    }
                });
            },
            |ui| {
                if data.allowed(Action::Load(index)) {
                    let button = ui.button("Load…");
                    manager.watch(&format!("Load model {index}"), &button);
                    if button.clicked() {
                        proposed = Some(Action::Load(index));
                    }
                }
                if let Some(target) = library.hub.as_ref().and_then(|p| p.removable(model)) {
                    let button = ui.button("Remove…");
                    manager.watch(&format!("Remove model {index}"), &button);
                    if button.clicked() {
                        removal = Some(crate::local_models::hub::Operation::Remove(target));
                    }
                }
            },
        );
        path_label(ui, &model.path);
    }
    if !found && !data.models.is_empty() {
        ui.weak("No matching models.");
    }
    if let Some(op) = removal {
        return library.hub.as_mut()?.propose(op, now);
    }
    if let Some(action) = proposed {
        library.choose(action, now);
    }
    None
}
