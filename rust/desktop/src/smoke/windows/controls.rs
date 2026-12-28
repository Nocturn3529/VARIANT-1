use super::*;
use crate::deck::turns::Pause;
use eframe::egui::{Plugin, RawInput, ViewportId};

// eframe's App::raw_input_hook handles the root viewport only. Deliver fixture
// clicks exclusively to the detached egui viewport, never the OS event queue.
#[derive(Default)]
struct WindowInput(Option<(ViewportId, Vec<Event>)>);

impl Plugin for WindowInput {
    fn debug_name(&self) -> &'static str {
        "Detached chat fixture"
    }

    fn input_hook(&mut self, _: &Context, input: &mut RawInput) {
        if self
            .0
            .as_ref()
            .is_some_and(|(id, _)| *id == input.viewport_id)
        {
            input.focused = true;
            input.events.append(&mut self.0.take().unwrap().1);
        }
    }
}

const STEER: &str = "Prioritize amber.";
const LATER: &str = "Follow with indigo.";
const HELD: &str = "Continue this note.";

pub(super) fn verify(app: &Desktop) {
    let chat = app.deck.current().unwrap();
    assert!(chat.pending.is_none() && chat.controls.items.is_empty());
    assert_eq!(chat.lines[4].text, STEER);
    assert_eq!(chat.lines[6].text, LATER);
    for expected in [STEER, LATER, HELD, "Continued once."] {
        assert_eq!(
            chat.lines
                .iter()
                .filter(|line| line.text == expected)
                .count(),
            1
        );
    }
}

impl Smoke {
    pub(super) fn window_controls(&mut self, app: &mut Desktop, ctx: &Context) -> bool {
        let step = self.answer_step;
        let owner = &self.first.clone();
        if step == 37 {
            if app.windows.count() == 0 && app.deck.active == *owner && app.deck.ready() {
                verify(app);
                assert_eq!(
                    app.deck.chats[&self.second].lines[1].text,
                    "The indigo notebook is here."
                );
                self.snapshot(ctx, "conversation");
                self.step = 14;
                self.answer_step = 0;
            }
            return true;
        }
        let Some(id) = app.windows.input_id(owner) else {
            return true;
        };
        let Some(view) = app.windows.active(owner) else {
            return true;
        };
        let chat = view.deck.current().unwrap();
        let state = &chat.controls;
        let rows = &state.items;
        let last = |text: &str| {
            chat.pending.is_none() && chat.lines.last().is_some_and(|l| l.text == text)
        };
        let base = self.fixture_root();
        let plugin = ctx.plugin_or_default::<WindowInput>();
        if plugin.lock().0.is_some() {
            return true;
        }
        let mut events = Vec::new();
        let target = match step {
            10 if state.ready() && chat.goals.synced => {
                assert_eq!(chat.lines.len(), 2);
                Some("Chat draft")
            }
            11 | 15 | 18 | 27 | 30 => {
                let text = match step {
                    11 => "Hold the first answer.",
                    15 => LATER,
                    18 => STEER,
                    27 => "Hold until stopped.",
                    _ => HELD,
                };
                events.push(Event::Text(text.into()));
                None
            }
            12 if chat.draft == "Hold the first answer." => Some("Send"),
            13 if base.join("waiting-paused").is_file() => Some("Pause"),
            14 if state.ready() && state.pause == Pause::Pausing => Some("Queue"),
            16 if chat.draft == LATER => Some("Queue follow-up"),
            17 if state.ready() && rows.len() == 1 && rows[0].follow_up => Some("Steer"),
            19 if chat.draft == STEER => Some("Send steering message"),
            20 if state.ready() && rows.len() == 2 => {
                assert!(!rows[1].follow_up);
                fs::write(base.join("release-paused"), []).unwrap();
                None
            }
            21 if state.pause == Pause::Paused && self.capture_ready() => {
                app.windows.capture(owner, base.join("window-controls.png"));
                None
            }
            22 if base.join("window-controls.png").is_file() => Some("Queue · 2"),
            23 if view.manager.targets.contains_key("Remove") && self.capture_ready() => {
                app.windows.capture(owner, base.join("window-queue.png"));
                None
            }
            24 if base.join("window-queue.png").is_file() => Some("Chat"),
            25 if view.manager.targets.contains_key("Chat draft") => Some("Resume"),
            26 if last("Indigo next.") && rows.is_empty() && chat.lines.len() == 8 => {
                assert_eq!(chat.lines[4].text, STEER);
                assert_eq!(chat.lines[6].text, LATER);
                Some("Chat draft")
            }
            28 if chat.draft == "Hold until stopped." => Some("Send"),
            29 if base.join("waiting-cancelled").is_file() && chat.pending.is_some() => {
                Some("Queue")
            }
            31 if chat.draft == HELD => Some("Queue follow-up"),
            32 if state.ready() && rows.len() == 1 => Some("Stop"),
            33 if chat.pending.is_none() && rows.len() == 1 && rows[0].state == "parked" => {
                fs::write(base.join("release-cancelled"), []).unwrap();
                Some("Activity")
            }
            34 => Some("Continue"),
            35 if last("Continued once.") && rows.is_empty() => {
                verify(view);
                Some("Chat")
            }
            36 if view.manager.targets.contains_key("Chat draft") => Some("Dock chat"),
            _ => return true,
        };
        if let Some(target) = target {
            let view = app.windows.active(owner).unwrap();
            let pos = if target == "Send" {
                view.send.center()
            } else if let Some(&pos) = view.manager.targets.get(target) {
                pos
            } else {
                return true;
            };
            let begin = self.input.len();
            self.click(pos);
            events = self.input.split_off(begin);
        }
        if !events.is_empty() {
            plugin.lock().0 = Some((id, events));
            ctx.request_repaint_of(id);
        }
        self.answer_step += 1;
        eprintln!("Native smoke detached controls {step}");
        true
    }
}
