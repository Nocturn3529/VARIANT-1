use super::*;
use crate::local_models::prewarm::State;
use std::time::Duration;

pub(super) fn draw(
    ui: &mut Ui,
    library: &mut Library,
    manager: &mut sidebar::Manager,
    now: Instant,
) -> Option<Value> {
    let panel = library.startup.as_mut()?;
    panel.tick(now);
    forms::section(ui, "Local model startup");
    match panel.as_ref() {
        State::Complete(note) => {
            library.notice = Some(note);
            library.startup = None;
            ui.ctx().request_repaint();
        }
        State::Reading { .. } | State::Saving { .. } => {
            ui.weak(if matches!(panel.as_ref(), State::Reading { .. }) {
                "Checking startup settings…"
            } else {
                "Waiting for confirmation…"
            });
            ui.ctx().request_repaint_after(Duration::from_millis(250));
        }
        State::Notice(message) => {
            ui.label(*message);
            let back = ui.button("Back to local models");
            manager.watch("Back to local models", &back);
            if back.clicked() {
                library.startup = None;
            }
        }
        State::Review(review) => {
            ui.label(if review.enabled{
                "Prewarming is on. Turn it off to skip loading the managed model on future regular launches."
            }else{
                "Prewarming is off. Turn it on to load this managed model on future regular launches, even when using a cloud model. This can increase startup time and memory use."
            });
            ui.weak("This changes only the startup preference for this profile. It won’t load or eject a model now. Chats can still request a local model.");
            rows::inset(ui, |ui| {
                for (name, file) in [
                    ("llama.cpp", &review.binary),
                    ("Model", &review.model),
                    ("Projector", &review.projector),
                ] {
                    if !file.is_empty() {
                        rows::value(ui, name, file);
                    }
                }
            });
            if review.enabled && (review.binary.is_empty() || review.model.is_empty()) {
                ui.weak(
                    "The saved files could not be verified. You can still turn prewarming off.",
                );
            }
            ui.separator();
            let remaining = (review.expires - now).as_millis().div_ceil(1000);
            rows::meta(ui, format!("Review expires in {remaining} s"));
            ui.ctx().request_repaint_after(Duration::from_millis(500));
            let mut decision = None;
            ui.horizontal_wrapped(|ui| {
                let back = ui.button("Back");
                manager.watch("Cancel startup review", &back);
                if back.clicked() {
                    decision = Some(false)
                }
                let label = if review.enabled {
                    "Turn off prewarming"
                } else {
                    "Turn on prewarming"
                };
                let save = ui.add(Button::new(label));
                manager.watch("Confirm startup preference", &save);
                if save.clicked() {
                    decision = Some(true)
                }
            });
            return panel.decide(decision?, now);
        }
    }
    None
}
