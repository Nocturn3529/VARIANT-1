mod credentials;
#[cfg(target_os = "macos")]
mod sample;
use super::*;
use crate::voice::{Change, Channel, Panel, Settings};
use std::time::Instant;

fn provider(ui: &mut Ui, channel: &Channel, label: &str) -> Option<String> {
    let mut selected = None;
    let active = channel.active();
    ui.horizontal_wrapped(|ui| {
        ui.strong(label);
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
        if !channel.available {
            ui.weak("Unavailable");
        }
    });
    if let Some(p) = active {
        ui.weak(p.endpoint());
    }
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
    let button = ui.add_enabled(
        enabled || tts.channel.available,
        Checkbox::new(&mut enabled, "Read replies aloud"),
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
        ui.horizontal_wrapped(|ui| {
            ui.label("Voice");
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
        ui.weak(format!("Voice · {}", tts.voice));
    }
    ui.horizontal_wrapped(|ui| {
        ui.label("Speed");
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
    });
    ui.add_space(7.);
    ui.separator();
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
    ui.strong(title);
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
        ui.strong("Voice");
        ui.weak("All chats");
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
    if panel.review().is_none()
        && let Some(list) = &settings.credentials
    {
        let mut switch = false;
        ui.horizontal_wrapped(|ui| {
            for (active, title) in [(false, "Voice settings"), (true, "Speech keys")] {
                let response =
                    ui.add(Button::selectable(active == panel.show_keys, title).corner_radius(2.));
                manager.watch(
                    if active {
                        "Speech keys"
                    } else {
                        "Voice options"
                    },
                    &response,
                );
                if response.clicked() && active != panel.show_keys {
                    switch = true;
                }
            }
        });
        ui.separator();
        if switch {
            panel.show_keys = !panel.show_keys;
            return None;
        }
        if panel.show_keys {
            if let Some(edit) = credentials::list(ui, list, manager) {
                panel.propose(Change::Credential(edit));
            }
            return None;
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
        #[cfg(target_os = "macos")]
        if panel.sample_available(deck) {
            let review = ui.add(
                Button::new("Review voice sample…")
                    .small()
                    .corner_radius(3.),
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
