use super::*;
use crate::voice::sample::{Step, TEXT};

pub(super) fn draw(
    ui: &mut Ui,
    deck: &Deck,
    panel: &mut Panel,
    manager: &mut sidebar::Manager,
    now: Instant,
) -> Option<Value> {
    panel.play_sample(deck, now);
    ui.strong("Voice sample");
    ui.separator();
    let Some(step) = panel.sample_step() else {
        ui.ctx().request_repaint();
        return None;
    };
    ui.ctx()
        .request_repaint_after(std::time::Duration::from_millis(250));
    match step {
        Step::Review => {
            let t = &panel.state()?.tts;
            let p = t.channel.active()?;
            ui.label(format!("“{TEXT}”"));
            ui.add_space(4.);
            ui.horizontal_wrapped(|ui| {
                ui.strong(&p.name);
                ui.label(format!("{}  ·  {}×", t.voice, t.speed));
            });
            ui.add(Label::new(RichText::new(p.endpoint()).monospace()).wrap());
            ui.add_space(4.);
            if p.destination == "local" {
                ui.label("The local speech engine may start. This sample uses no key.");
            } else if p.id == "kokoro" {
                ui.label(
                    "The local speech server receives the phrase and voice settings without a key.",
                );
            } else {
                ui.label("The address above receives the phrase, voice settings and dedicated speech key for one request. Usage charges may apply.");
            }
            ui.label("Chat messages and reference audio stay out of this request. The sample plays on this Mac.");
            ui.add_space(6.);
            let choice = ui
                .horizontal_wrapped(|ui| {
                    let back = ui.button("Back");
                    let play = ui.button("Play sample");
                    manager.watch("Decline voice sample", &back);
                    manager.watch("Play sample", &play);
                    if back.clicked() {
                        Some(false)
                    } else if play.clicked() {
                        Some(true)
                    } else {
                        None
                    }
                })
                .inner;
            panel.decide_sample(deck, choice?, now)
        }
        Step::Waiting { approved: false } | Step::Cancelling => {
            ui.weak("Cancelling sample…");
            None
        }
        Step::Waiting { approved: true } | Step::Ready(_) | Step::Playing(_) => {
            let playing = matches!(step, Step::Playing(_));
            if playing {
                ui.weak("Playing on this Mac…");
            } else {
                ui.weak("Preparing sample…");
                ui.label("Cancelling can’t recall a request that already reached the provider.");
            }
            let stop = ui.button(if playing {
                "Stop playback"
            } else {
                "Cancel sample"
            });
            manager.watch("Stop voice sample", &stop);
            if stop.clicked() {
                panel.stop_sample(deck, now)
            } else {
                None
            }
        }
    }
}
