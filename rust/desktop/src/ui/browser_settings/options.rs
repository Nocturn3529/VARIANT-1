use super::*;
use crate::browser::preferences::options::{ENGINES, Editor, Mode, TIMEOUTS};

fn toggle(ui: &mut Ui, title: &str, detail: &str, enabled: bool, value: &mut bool) {
    forms::row(ui, title, detail, 44., |ui| {
        ui.add_enabled_ui(enabled, |ui| forms::switch(ui, title, value));
    });
}

fn provider(id: &str) -> &'static str {
    match id {
        "browserbase" => "Browserbase",
        "browser-use" => "Browser Use",
        "firecrawl" => "Firecrawl",
        _ => "Choose a provider",
    }
}

fn target(ui: &mut Ui, editor: &mut Editor) {
    let mode = editor.draft.mode;
    let executable = editor.field("executable_path", mode);
    let recording = editor.field("record_sessions", mode);
    let draft = &mut editor.draft;
    match mode {
        Mode::Managed => {
            ui.weak("Use a persistent browser profile reserved for this chat.");
            if executable {
                forms::subheading(ui, "Browser executable");
                ComboBox::from_id_salt("engine")
                    .selected_text(draft.engine.unwrap_or("Bundled Chromium"))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut draft.engine, None, "Bundled Chromium");
                        for name in ENGINES {
                            ui.selectable_value(&mut draft.engine, Some(name), name);
                        }
                    });
                if editor.custom_saved {
                    ui.weak("A custom executable was saved. Select it again or review the switch to bundled Chromium.");
                }
                if let Some(name) = draft.engine {
                    ui.label(format!("/Applications/{name}.app/Contents/MacOS/{name}"));
                    ui.weak("The host verifies this system installation before saving. It uses a separate profile.");
                }
            }
            toggle(
                ui,
                "Show browser window",
                "Run visibly on this Mac instead of headless.",
                true,
                &mut draft.headed,
            );
            toggle(
                ui,
                "Record sessions",
                if recording {
                    "Save this chat’s browser video locally. It can include secrets."
                } else {
                    "The recorder is unavailable for this launch."
                },
                recording || draft.recording,
                &mut draft.recording,
            );
        }
        Mode::Personal => {
            ui.weak("Only verified VARIANT-1 copies for this chat appear here. The original browser profile stays closed. Each copy keeps its original settings.");
            for (index, copy) in editor.copies.iter().enumerate() {
                ui.push_id(index, |ui| {
                    let browser = copy["browser_id"].as_str().unwrap_or_default();
                    let profile = copy["profile_id"].as_str().unwrap_or_default();
                    ui.radio_value(
                        &mut draft.profile,
                        Some(index),
                        format!("{browser}  /  {profile}"),
                    );
                });
            }
            if let Some(copy) = draft.profile.and_then(|i| editor.copies.get(i)) {
                summary(ui, copy);
            }
        }
        Mode::Cdp => {
            forms::subheading(ui, "Debugging endpoint");
            ui.add(
                TextEdit::singleline(&mut draft.endpoint)
                    .hint_text("http://127.0.0.1:9222")
                    .char_limit(4096)
                    .desired_width(f32::INFINITY),
            );
            ui.weak("Enter the full loopback address of a browser you already run. Use a separate profile. Never paste credentials or tokens. Re-enter the endpoint when reviewing a saved choice.");
        }
        Mode::Cloud => {
            forms::subheading(ui, "Provider");
            ui.horizontal_wrapped(|ui| {
                for &id in &editor.providers {
                    ui.selectable_value(&mut draft.provider, id, provider(id));
                }
            });
            if draft.provider == "browserbase" {
                ui.label("Browserbase project ID");
                ui.add(
                    TextEdit::singleline(&mut draft.project)
                        .char_limit(200)
                        .desired_width(f32::INFINITY),
                );
            }
            ui.weak("The selected provider needs a saved browser credential. Credentials are checked when the session starts. Never paste an API key here.");
        }
    }
}

fn summary(ui: &mut Ui, value: &Value) {
    forms::inset(ui, |ui| {
        if value["mode"] == "personal" {
            ui.label(format!(
                "Browser {}  ·  Profile {}",
                value["browser_id"].as_str().unwrap_or_default(),
                value["profile_id"].as_str().unwrap_or_default()
            ));
        }
        for key in ["executable_path", "cdp_url", "project_id"] {
            if let Some(text) = value[key].as_str() {
                ui.add(
                    Label::new(RichText::new(text).monospace())
                        .wrap()
                        .selectable(true),
                );
            }
        }
        if let Some(id) = value["cloud_provider"].as_str() {
            ui.label(provider(id));
        }
        if matches!(value["mode"].as_str(), Some("managed" | "personal")) {
            if value["mode"] == "managed" && value.get("executable_path").is_none() {
                ui.label("Bundled Chromium");
            }
            ui.label(if value["headed"] == false {
                "No visible window"
            } else {
                "Visible browser window"
            });
            if value["record_sessions"] == true {
                ui.label(
                    "Recording on. Video may contain passwords, private pages and typed input.",
                );
            } else {
                ui.label("Recording off");
            }
        }
        ui.label(if value["allow_private_urls"] == false {
            "Restrict private URLs"
        } else {
            "Allow private URLs, including local services"
        });
        ui.label(if value["dialog_policy"] == "auto_accept" {
            "Automatically accept page dialogs, including confirmations"
        } else {
            "Automatically dismiss page dialogs"
        });
        ui.horizontal_wrapped(|ui| {
            for (key, title, default) in TIMEOUTS {
                ui.weak(format!(
                    "{title} {} s",
                    value[key].as_u64().unwrap_or(default)
                ));
            }
        });
    });
}

fn confirm(
    ui: &mut Ui,
    manager: &mut sidebar::Manager,
    editor: &mut Editor,
    waiting: bool,
) -> bool {
    let mode = editor.draft.mode;
    forms::section(ui, "Review access for this chat");
    forms::subheading(ui, mode.title());
    ui.label(match mode {
        Mode::Managed=>"The agent can use a separate persistent profile. This browser can stay signed in between sessions.",
        Mode::Personal=>"The agent can use sign-ins, site data and account access in this saved copy. Changes stay in the copy.",
        Mode::Cdp=>"The agent will connect to an existing debugging endpoint. Its browser may contain open tabs, private data and signed-in accounts. Only approve a browser you control.",
        Mode::Cloud=>"The provider can receive page contents, navigation and input. Running a remote browser can incur charges.",
    });
    if let Some(value) = &editor.review {
        summary(ui, value);
    }
    ui.weak("Saving replaces this chat’s previous browser connection and can close its managed tabs. The choice is saved locally. Access ends when the host exits. A new session starts only on a browser request.");
    if waiting {
        ui.label("Choose Retry separately to continue the waiting action.");
    }
    ui.horizontal_wrapped(|ui| {
        if hit(ui, manager, "Edit options", true) {
            editor.review = None;
            return false;
        }
        if hit(ui, manager, "Cancel", true) {
            editor.close();
            return false;
        }
        hit(ui, manager, "Confirm for this chat", true)
    })
    .inner
}

pub(super) fn show(
    ui: &mut Ui,
    manager: &mut sidebar::Manager,
    editor: &mut Editor,
    waiting: bool,
) -> bool {
    if editor.review.is_some() {
        return confirm(ui, manager, editor, waiting);
    }
    forms::section(ui, "Browser options");
    ui.horizontal_wrapped(|ui| {
        for mode in Mode::ALL {
            let enabled = editor.supports(mode);
            ui.add_enabled_ui(enabled, |ui| {
                if ui
                    .selectable_label(editor.draft.mode == mode, mode.title())
                    .clicked()
                    && mode != editor.draft.mode
                {
                    editor.reset();
                    editor.draft.mode = mode;
                    editor.draft.accept = false;
                    editor.draft.private = editor.local_only;
                    editor.draft.recording = false;
                }
            });
        }
    });
    if !editor.supports(Mode::Personal) {
        ui.weak(if editor.copies_verified {
            "No compatible personal profile copy is available for this chat."
        } else {
            "Couldn’t verify this chat’s profile copies. Go back and refresh to check again."
        });
    }
    let mode = editor.draft.mode;
    if editor.supports(mode) {
        ui.push_id(editor.edit_id, |ui| target(ui, editor));
        if mode != Mode::Personal {
            forms::section(ui, "Page actions");
            let draft = &mut editor.draft;
            toggle(
                ui,
                "Accept page dialogs",
                "Off dismisses dialogs. On automatically accepts page confirmations.",
                true,
                &mut draft.accept,
            );
            toggle(
                ui,
                "Allow private URLs",
                if editor.local_only {
                    "This host only allows loopback pages."
                } else {
                    "Allow requests to localhost and private addresses. This control cannot isolate an entire network."
                },
                !editor.local_only,
                &mut draft.private,
            );
            forms::subheading(ui, "Timeouts in seconds");
            ui.horizontal_wrapped(|ui| {
                for ((key, title, _), seconds) in TIMEOUTS.iter().zip(&mut draft.seconds) {
                    ui.push_id(key, |ui| {
                        ui.label(*title);
                        ui.add(DragValue::new(seconds).range(1..=300).speed(1.));
                    });
                }
            });
        }
    }
    ui.weak("Custom JavaScript from the agent is unavailable. Websites and the browser’s built-in page tools can still run scripts.");
    let selection = editor.selection();
    if let Err(message) = &selection {
        ui.label(*message);
    }
    ui.horizontal_wrapped(|ui| {
        if hit(ui, manager, "Back", true) {
            editor.close();
        } else if hit(ui, manager, "Reset options", true) {
            editor.reset();
        } else if hit(ui, manager, "Review browser access…", selection.is_ok()) {
            editor.review = selection.ok();
        }
    });
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_displays_full_target_private_policy_and_timeouts_on_small_and_wide_sheets() {
        let address = format!("ws://[::1]:9222/devtools/browser/{}", "a".repeat(100));
        let value = serde_json::json!({"mode":"cdp","cdp_url":address,"dialog_policy":"auto_accept",
            "command_timeout_s":77,"click_timeout_s":13,"navigation_timeout_s":123,"allow_private_urls":false});
        for width in [245., 660.] {
            let context = Context::default();
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 900.))),
                ..Default::default()
            };
            let mut output = context.run_ui(input, |ui| {
                forms::settings_style(ui, false);
                summary(ui, &value);
            });
            output.textures_delta.clear();
            let labels: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    Shape::Text(t) => Some(t.galley.text()),
                    _ => None,
                })
                .collect();
            for text in [
                &address[..],
                "Restrict private URLs",
                "Command 77 s",
                "Click 13 s",
                "Navigation 123 s",
                "Automatically accept page dialogs, including confirmations",
            ] {
                assert!(labels.contains(&text), "{text} not in {labels:?}");
            }
        }
    }
}
