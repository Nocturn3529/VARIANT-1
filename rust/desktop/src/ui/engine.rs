use super::*;
use crate::engine::{Panel, Plan, Platform};
use std::time::Instant;

fn backend(name: &str) -> &str {
    match name {
        "metal" => "Metal",
        "cuda" => "CUDA",
        "vulkan" => "Vulkan",
        "cpu" => "CPU",
        _ => name,
    }
}

fn selected(ui: &mut Ui, data: &Platform) {
    if !data.selected.is_empty() {
        ui.weak(if data.custom {
            "Current custom engine"
        } else {
            "Selected engine"
        });
        ui.add(
            Label::new(RichText::new(&data.selected).monospace().size(12.))
                .wrap()
                .selectable(true),
        );
    }
}

fn review(
    ui: &mut Ui,
    data: &Platform,
    plan: &Plan,
    manager: &mut sidebar::Manager,
) -> Option<bool> {
    ui.strong(format!(
        "{} llama.cpp {} for {}?",
        plan.action.name(),
        plan.tag,
        backend(&plan.backend)
    ));
    ui.label("VARIANT-1 will download the pinned build from GitHub if needed, verify it and select it for this profile. Model files stay on disk.");
    selected(ui, data);
    if data.custom {
        ui.label("This will switch the profile away from your custom executable.");
    }
    ui.label("Any running local model will restart. This may interrupt other chats.");
    ui.add_space(8.);
    let mut decision = None;
    ui.horizontal_wrapped(|ui| {
        let back = ui.button("Back");
        manager.watch("Back from engine review", &back);
        if back.clicked() {
            decision = Some(false);
        }
        let go = ui.add(
            Button::new(
                RichText::new(format!("{} and activate", plan.action.name()))
                    .strong()
                    .color(INK),
            )
            .fill(PAPER),
        );
        manager.watch("Confirm engine install", &go);
        if go.clicked() {
            decision = Some(true);
        }
    });
    decision
}

pub(super) fn draw(
    ui: &mut Ui,
    panel: &mut Panel,
    manager: &mut sidebar::Manager,
    now: Instant,
) -> (bool, Option<Value>) {
    let mut request = panel.tick(now);
    if panel.waiting()
        || panel.review().is_some()
        || panel.data.as_ref().and_then(Platform::active).is_some()
    {
        ui.ctx().request_repaint_after(Duration::from_millis(300));
    }
    if let (Some(data), Some(plan)) = (&panel.data, panel.review()) {
        match review(ui, data, plan, manager) {
            Some(false) => panel.back(),
            Some(true) => request = panel.confirm(now),
            None => {}
        }
        return (false, request);
    }
    let mut back = false;
    ui.horizontal(|ui| {
        let button = ui.button("‹ Models");
        manager.watch("Back to local models", &button);
        back = button.clicked();
        ui.strong("Local engine");
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let b = ui.add_enabled(!panel.waiting(), Button::new("Refresh"));
            manager.watch("Refresh engine", &b);
            if b.clicked() {
                request = panel.refresh(now);
            }
        });
    });
    if back {
        return (true, None);
    }
    ui.separator();
    if let Some(note) = panel.notice {
        ui.label(note);
    }
    if panel.waiting() {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.weak("Checking engine status…");
        });
    }
    let Some(data) = panel.data.as_ref() else {
        return (false, request);
    };
    ui.horizontal_wrapped(|ui| {
        ui.strong(format!("llama.cpp {}", data.tag));
        ui.weak(if data.installed {
            "Installed"
        } else {
            "Pinned release"
        });
        if data.running {
            ui.colored_label(GREEN, "Engine running");
        }
    });
    selected(ui, data);
    if let Some(job) = &data.job {
        ui.collapsing("Installation output", |ui| {
            let log = format!("llama.cpp {}\n{}\n{}%", data.tag, job.output, job.progress);
            ui.add(
                Label::new(RichText::new(&log).monospace().size(12.))
                    .wrap()
                    .selectable(true),
            );
            let copy = ui.button("Copy log");
            manager.watch("Copy engine log", &copy);
            if copy.clicked() {
                ui.ctx().copy_text(log);
            }
        });
    }
    if let Some(job) = data.active() {
        ui.separator();
        ui.label(&job.step);
        ui.add(
            ProgressBar::new(job.progress as f32 / 100.)
                .fill(GREEN)
                .show_percentage(),
        );
        if let Some((done, total)) = job.bytes {
            ui.weak(format!(
                "{} of {}",
                local_models::size(done),
                local_models::size(total)
            ));
        }
        if panel.can_cancel() {
            let id = job.id.clone();
            let button = ui.push_id(&id, |ui| ui.button("Cancel installation")).inner;
            manager.watch("Cancel engine install", &button);
            if button.clicked() {
                request = panel.cancel(&id, now);
            }
        }
        return (false, request);
    }
    if let Some(last) = &data.job {
        match last.status.as_str() {
            "error" if last.outcome_unconfirmed => {
                ui.colored_label(
                    Color32::LIGHT_YELLOW,
                    "The previous engine change is unconfirmed. Check the installation before trying again.",
                );
            }
            "error" => {
                ui.colored_label(
                    Color32::LIGHT_RED,
                    "The last installation failed. Check the local logs for details.",
                );
            }
            "cancelled" => {
                ui.weak("The last installation was cancelled.");
            }
            _ => {}
        }
    }
    let Some(action) = data.action() else {
        ui.weak("This host doesn’t support managed installation for this profile.");
        return (false, request);
    };
    ui.separator();
    ui.add_enabled_ui(!panel.waiting(), |ui| {
        ui.label("Compute backend");
        ui.horizontal_wrapped(|ui| {
            for value in &data.backends {
                let name = backend(value);
                let caption = if *value == data.recommended {
                    format!("{name} · Recommended")
                } else {
                    name.to_owned()
                };
                ui.selectable_value(&mut panel.backend, value.clone(), caption);
            }
        });
    });
    ui.add_space(5.);
    let open = ui.add_enabled(
        !panel.waiting(),
        Button::new(format!("{} engine…", action.name())),
    );
    manager.watch("Review engine install", &open);
    if open.clicked() {
        panel.choose(now);
    }
    (false, request)
}
