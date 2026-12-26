use super::*;
use crate::voice::{
    credentials::Capability,
    options::{Options, Target},
};

fn label(field: &str) -> &'static str {
    match field {
        "voice" => "Voice",
        "model" => "Model",
        "model_file" => "Whisper model file",
        "base_url" => "API base URL",
        "language" => "Language",
        "device" => "Device",
        "ref_text" => "Reference transcript",
        "ref_audio" => "Reference audio",
        "model_path" => "Voice model path",
        _ => "Unknown",
    }
}

fn hint(field: &str, provider: &str) -> &'static str {
    match field {
        "voice" => "Provider voice name or ID",
        "model_file" => "Model filename in the Whisper folder (.bin)",
        "base_url" if provider == "kokoro" => "http://127.0.0.1:8880/v1",
        "base_url" => "Use the provider’s default endpoint",
        "language" if provider == "xai" => "Language code",
        "language" => "auto",
        "model_path" => "Absolute path to a .onnx voice",
        "ref_audio" => "Absolute path to a recording (.wav or .flac)",
        "ref_text" => "Absolute path to a UTF-8 transcript (.txt)",
        _ => "Provider default",
    }
}

pub(super) fn list(ui: &mut Ui, s: &Settings, manager: &mut sidebar::Manager) -> Option<Target> {
    ui.weak("Configure a provider without selecting it. Use Speech keys to manage credentials.");
    let mut target = None;
    for cap in [Capability::Stt, Capability::Tts] {
        let channel = cap.channel(s);
        ui.add_space(6.);
        forms::section(ui, cap.title());
        for row in &channel.providers {
            let id = Target {
                capability: cap,
                provider: row.id.clone(),
            };
            if !id.available(s) {
                continue;
            }
            let active = row.id == channel.provider;
            let status = match (row.available, row.configured) {
                (true, _) => "Ready",
                (_, false) => "Credential needed",
                _ if row.id == "kokoro" => "Set up a server or local runtime",
                _ => "Runtime or setup needed",
            };
            let title = if active {
                format!("{}  ·  Selected", row.name)
            } else {
                row.name.clone()
            };
            let button = ui
                .push_id((cap, &row.id), |ui| {
                    forms::row(ui, &title, status, 88., |ui| ui.button("Edit…"))
                })
                .inner;
            manager.watch(&format!("{} {} options", cap.title(), row.id), &button);
            if button.clicked() {
                target = Some(id);
            }
        }
    }
    target
}

fn show_entry(ui: &mut Ui, key: &str, entry: &mut String, target: &Target, settings: &Settings) {
    let provider = &target.provider;
    let locked = key == "base_url" && target.locked_endpoint(settings);
    forms::row(ui, label(key), "", 315., |ui| {
        if key == "device" {
            ui.horizontal_wrapped(|ui| {
                for (id, name) in [("cpu", "CPU"), ("cuda", "CUDA"), ("mps", "MPS")] {
                    ui.selectable_value(entry, id.into(), name);
                }
            });
        } else {
            let mut field = ui
                .add_enabled_ui(!locked, |ui| {
                    TextEdit::singleline(entry)
                        .id_salt((target.capability, provider, key))
                        .hint_text(hint(key, provider))
                        .desired_width(ui.available_width())
                        .char_limit(if matches!(key, "ref_audio" | "ref_text" | "model_path") {
                            4097
                        } else {
                            257
                        })
                        .show(ui)
                })
                .inner;
            if matches!(key, "ref_audio" | "ref_text" | "model_path") {
                field.state.clear_undoer();
            }
        }
    });
    match key {
        "voice" => {
            let Some(row) = target.capability.channel(settings).lookup(provider) else {
                return;
            };
            ui.horizontal_wrapped(|ui| {
                ui.weak("Type a custom voice name or ID.");
                if !row.voices.is_empty() {
                    ComboBox::from_id_salt("provider voice suggestions")
                        .selected_text("Suggestions")
                        .show_ui(ui, |ui| {
                            for choice in &row.voices {
                                ui.selectable_value(entry, choice.clone(), choice);
                            }
                        });
                }
            });
        }
        "base_url" if locked => {
            ui.weak("Turn off Read replies aloud before changing this destination.");
        }
        "base_url" => {
            if provider == "kokoro" {
                ui.weak("Enter your own Kokoro server URL or leave blank for the local engine. The model setting applies to the server.");
            }
            ui.weak("Use the default or an exact loopback IP with no path, /v1 or /api/v1. Keys stay bound to their approved destination.");
        }
        "model_file" => {
            ui.weak("Choose a .bin filename under models/speech/whisper. Leave blank for automatic discovery.");
        }
        "language" => {
            ui.weak("Use a language code such as en or fr-CA.");
        }
        _ => {}
    }
}

pub(super) fn edit(
    ui: &mut Ui,
    panel: &mut Panel,
    manager: &mut sidebar::Manager,
    now: Instant,
) -> Option<Value> {
    let mut draft = panel.draft.take()?;
    let target = draft.target();
    let s = panel.state()?;
    let provider = target.capability.channel(s).lookup(&target.provider)?;
    forms::subheading(
        ui,
        format!("{}  ·  {}", target.capability.title(), provider.name),
    );
    ui.weak(provider.endpoint());
    if provider.id == "neutts" {
        ui.weak("Use matching audio and transcript files only with the speaker’s permission. You supply the engine and model.");
    } else if provider.id == "local" {
        ui.weak("Supply whisper-server and your model in the Whisper folder. Include the required DLLs on Windows.");
    }
    for &key in target.fields() {
        if let Some(entry) = draft.fields.get_mut(key) {
            show_entry(ui, key, entry, &target, s);
        } else {
            ui.weak(format!(
                "{} has an unsupported saved value. This edit leaves it unchanged.",
                label(key)
            ));
        }
    }
    let change = draft.changed(s);
    if change.as_ref().is_some_and(|c| !c.allowed(s)) {
        ui.weak("Check the edited values, including file paths, destination and any leading or trailing spaces.");
    }
    let mut back = false;
    let mut review = false;
    ui.add_space(7.);
    ui.horizontal_wrapped(|ui| {
        back = ui.button("Back").clicked();
        let button = ui.add_enabled(
            change.as_ref().is_some_and(|c| c.allowed(s)),
            Button::new("Review provider settings…"),
        );
        manager.watch("Review provider settings", &button);
        review = button.clicked();
    });
    panel.draft = Some(draft);
    if back {
        return panel.edit_provider(None, now);
    }
    if review && let Some(change) = change {
        panel.propose(Change::Options(change));
    }
    None
}

pub(super) fn review(ui: &mut Ui, s: &Settings, change: &Options) {
    let channel = change.capability.channel(s);
    let Some(row) = channel.lookup(&change.provider) else {
        return;
    };
    forms::subheading(
        ui,
        format!("{}  ·  {}", change.capability.title(), row.name),
    );
    let endpoint = match change.fields.get("base_url").map(String::as_str) {
        Some("") => {
            crate::voice::credentials::fixed(&change.provider).unwrap_or("On this computer")
        }
        Some(url) => url,
        None => row.endpoint(),
    };
    ui.label(format!("Destination · {endpoint}"));
    ui.separator();
    for (k, value) in &change.fields {
        ui.strong(label(k));
        let text = if value.is_empty() {
            "Reset to default"
        } else {
            value
        };
        ui.add(Label::new(RichText::new(text).monospace()).wrap());
    }
    ui.separator();
    ui.label("These changes apply to this profile. Saving won’t make a test call or change providers or credentials.");
    if matches!(row.id.as_str(), "neutts" | "kittentts") {
        ui.weak("The installed runtime may download model files on first use.");
    }
    if row.id == channel.provider && change.capability == Capability::Tts && s.tts.enabled {
        ui.label("Read replies aloud is on. Future completed replies will use these settings automatically.");
    }
    if change.fields.contains_key("base_url") || row.external() {
        ui.weak("A speech service can receive audio or text and may forward it or charge for use.");
    }
    ui.add_space(7.);
}
