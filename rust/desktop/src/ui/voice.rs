mod credentials;
mod options;
#[cfg(target_os = "macos")]
mod sample;
use super::*;
use crate::voice::{Change, Channel, Panel, Settings};
use std::time::Instant;

fn provider(ui: &mut Ui, channel: &Channel, label: &str) -> Option<String> {
    let mut selected = None;
    let active = channel.active();
    let endpoint = active.map_or("", |p| p.endpoint());
    let detail = if channel.available {
        endpoint.to_owned()
    } else if endpoint.is_empty() {
        "Unavailable".into()
    } else {
        format!("{endpoint}  ·  Unavailable")
    };
    forms::row(ui, label, &detail, 182., |ui| {
        ComboBox::from_id_salt(label)
            .selected_text(active.map_or("Choose a provider", |p| &p.name))
            .width(172.)
            .show_ui(ui, |ui| {
                for p in &channel.providers {
                    let title = if p.available {
                        p.name.clone()
                    } else if p.configured {
                        format!("{} · Unavailable", p.name)
                    } else {
                        format!("{} · Setup required", p.name)
                    };
                    let current = p.id == channel.provider;
                    let row = ui.add_enabled(p.available, Button::selectable(current, title));
                    if row.clicked() && !current {
                        selected = Some(p.id.clone());
                    }
                }
            });
    });
    selected
}

fn edit(
    ui: &mut Ui,
    settings: &Settings,
    manager: &mut sidebar::Manager,
    speed: &mut f64,
) -> Option<Change> {
    let tts = &settings.tts;
    let mut change = provider(ui, &tts.channel, "Spoken replies").map(Change::Speaker);
    let mut enabled = tts.enabled;
    let button = forms::row(
        ui,
        "Read replies aloud",
        "Send future replies to the selected speech provider automatically.",
        40.,
        |ui| {
            if !enabled && !tts.channel.available {
                ui.disable();
            }
            forms::switch(ui, "Read replies aloud", &mut enabled)
        },
    );
    manager.watch("Read replies aloud", &button);
    if button.changed() {
        change = Some(Change::Auto(enabled));
    }
    if let Some(row) = tts
        .channel
        .active()
        .filter(|p| p.available && !p.voices.is_empty())
    {
        forms::row(ui, "Voice", "", 182., |ui| {
            ComboBox::from_id_salt("voice-name")
                .selected_text(if tts.voice.is_empty() {
                    "Default"
                } else {
                    &tts.voice
                })
                .width(175.)
                .show_ui(ui, |ui| {
                    for voice in &row.voices {
                        if ui.selectable_label(voice == &tts.voice, voice).clicked()
                            && voice != &tts.voice
                        {
                            change = Some(Change::Voice(voice.clone()));
                        }
                    }
                });
        });
    } else if !tts.voice.is_empty() {
        forms::row(ui, "Voice", "", 182., |ui| {
            ui.label(&tts.voice);
        });
    }
    forms::row(
        ui,
        "Playback speed",
        "Choose a speed from 0.25× to 4×.",
        275.,
        |ui| {
            ui.with_layout(
                Layout::left_to_right(Align::Center).with_main_wrap(true),
                |ui| {
                    if ui.add_enabled(*speed > 0.25, Button::new("−")).clicked() {
                        *speed = (*speed - 0.25).max(0.25);
                    }
                    ui.add(
                        DragValue::new(speed)
                            .range(0.25..=4.)
                            .speed(0.01)
                            .max_decimals(2)
                            .suffix("×"),
                    );
                    let up = ui.add_enabled(*speed < 4., Button::new("+"));
                    manager.watch("Increase voice speed", &up);
                    if up.clicked() {
                        *speed = (*speed + 0.25).min(4.);
                    }
                    let review = ui.add_enabled(
                        Change::Speed(*speed).allowed(settings),
                        Button::new("Review speed…"),
                    );
                    manager.watch("Review speed", &review);
                    if review.clicked() {
                        change = Some(Change::Speed(*speed));
                    }
                },
            );
        },
    );
    ui.add_space(7.);
    forms::section(ui, "Input");
    ui.add_space(5.);
    if let Some(id) = provider(ui, &settings.stt, "Transcription") {
        change = Some(Change::Transcriber(id));
    }
    #[cfg(not(target_os = "macos"))]
    ui.weak("Reply playback is available on macOS.");
    change
}

fn review(ui: &mut Ui, settings: &Settings, change: &Change) {
    let t = &settings.tts;
    let (title, target) = match change {
        Change::Credential(_) => return,
        Change::Options(edit) => return options::review(ui, settings, edit),
        Change::Auto(true) => ("Read future replies aloud".into(), t.channel.active()),
        Change::Auto(false) => ("Turn off automatic speech".into(), t.channel.active()),
        Change::Speed(rate) => (
            format!("Change speed from {}× to {rate}×", t.speed),
            t.channel.active(),
        ),
        Change::Voice(voice) => (format!("Use the voice “{voice}”"), t.channel.active()),
        Change::Speaker(id) => (
            "Change the spoken reply provider".into(),
            t.channel.lookup(id),
        ),
        Change::Transcriber(id) => (
            "Change the transcription provider".into(),
            settings.stt.lookup(id),
        ),
    };
    forms::subheading(ui, title);
    ui.add_space(5.);
    if let Some(p) = target {
        ui.label(format!("{}  ·  {}", p.name, p.id));
        ui.label(p.endpoint());
        if matches!(change, Change::Speaker(_)) && !p.voice.is_empty() {
            ui.label(format!("Voice · {}", p.voice));
        }
    }
    ui.add_space(5.);
    ui.label("This change applies to all chats in this profile.");
    match change {
        Change::Auto(false) => {
            ui.label("New replies will stay silent.");
        }
        Change::Transcriber(_) => {
            ui.label("Audio you choose to transcribe will go to this provider.");
        }
        _ if t.enabled || matches!(change, Change::Auto(true)) => {
            ui.label("Automatic speech sends completed replies to this provider.");
        }
        _ => {
            ui.label("Automatic speech will stay off.");
        }
    }
    if target.is_some_and(|p| p.external()) && !matches!(change, Change::Auto(false)) {
        ui.weak("This service processes data outside the app and may charge for use.");
    }
    ui.add_space(9.);
}

pub(super) fn draw(
    ui: &mut Ui,
    deck: &Deck,
    panel: &mut Panel,
    manager: &mut sidebar::Manager,
) -> Option<Value> {
    let now = Instant::now();
    #[cfg(target_os = "macos")]
    if panel.sample_step().is_some() {
        return sample::draw(ui, deck, panel, manager, now);
    }
    let busy = panel.busy();
    let mut refresh = false;
    ui.horizontal(|ui| {
        forms::section(ui, "Speech and dictation");
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            refresh = ui.add_enabled(!busy, Button::new("Refresh")).clicked();
        });
    });
    if refresh {
        return panel.refresh(now);
    }
    if busy {
        ui.weak("Checking voice settings…");
        ui.ctx().request_repaint_after(Duration::from_millis(250));
    }
    if !panel.notice.is_empty() {
        ui.label(panel.notice);
    }
    ui.add_space(6.);
    let settings = panel.state()?;
    if matches!(panel.review(), Some(Change::Credential(_))) {
        return credentials::review(ui, deck, panel, manager);
    }
    if panel.review().is_none() && settings.editor.is_some() {
        return options::edit(ui, panel, manager, now);
    }
    if panel.review().is_none() && (settings.credentials.is_some() || settings.provider_options) {
        let mut tab = None;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 2.;
            for (keys, options, title) in [
                (false, false, "Voice settings"),
                (false, true, "Provider options"),
                (true, false, "Speech keys"),
            ] {
                if keys && settings.credentials.is_none() || options && !settings.provider_options {
                    continue;
                }
                let selected = (keys, options) == (panel.show_keys, panel.show_options);
                let response = forms::tab(ui, title, selected);
                manager.watch(
                    if !keys && !options {
                        "Voice options"
                    } else {
                        title
                    },
                    &response,
                );
                if response.clicked() && !selected {
                    tab = Some((keys, options));
                }
            }
        });
        if let Some((keys, options)) = tab {
            panel.show_keys = keys;
            panel.show_options = options;
            return None;
        }
        if panel.show_keys {
            if let Some(edit) = credentials::list(ui, settings.credentials.as_ref()?, manager) {
                panel.propose(Change::Credential(edit));
            }
            return None;
        }
        if panel.show_options {
            let target = options::list(ui, settings, manager)?;
            return panel.edit_provider(Some(target), now);
        }
    }
    if let Some(change) = panel.review() {
        review(ui, settings, change);
        let mut command = None;
        ui.horizontal_wrapped(|ui| {
            let save = ui.button("Save voice setting");
            manager.watch("Save voice setting", &save);
            let cancel = ui.button("Cancel");
            manager.watch("Cancel voice change", &cancel);
            if cancel.clicked() {
                panel.cancel();
            } else if save.clicked() {
                command = panel.confirm(deck, now);
            }
        });
        command
    } else {
        forms::section(ui, "Playback");
        #[cfg(target_os = "macos")]
        if panel.sample_available(deck) {
            let review = forms::row(
                ui,
                "Voice sample",
                "Preview the voice before using it for replies.",
                168.,
                |ui| ui.button("Review sample…"),
            );
            manager.watch("Review voice sample", &review);
            if review.clicked() {
                panel.review_sample(deck, now);
                return None;
            }
        }
        let mut speed = panel.speed;
        let change = edit(ui, settings, manager, &mut speed);
        panel.speed = speed;
        if let Some(change) = change {
            panel.propose(change);
        }
        None
    }
}
