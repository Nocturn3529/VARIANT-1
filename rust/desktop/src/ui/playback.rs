use super::*;
use crate::voice::reply::{Panel as Reply, Step as Phase};
use std::time::Instant;

#[cfg(test)]
#[test]
fn playback_modal_is_inert_for_long_unicode_replies_and_narrow_windows() {
    let ctx = Context::default();
    let body = "📦".repeat(12000);
    let p = crate::voice::reply::fixture(&body);
    for (width, height) in [(316., 320.), (720., 640.)] {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, height))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            assert!(dialog(ui.ctx(), &p).is_none());
        });
        out.textures_delta.clear();
        assert!(out.platform_output.commands.is_empty());
        assert!(!out.shapes.is_empty());
        assert_eq!(p.review().unwrap().0, body);
    }
}

#[derive(PartialEq)]
enum Action {
    Dismiss,
    Approve,
}

fn dialog(ctx: &Context, panel: &Reply) -> Option<Action> {
    let mut action = None;
    let modal = Modal::new(Id::unique("saved-reply-voice"))
        .frame(
            Frame::new()
                .fill(PANEL)
                .corner_radius(14.)
                .inner_margin(20)
                .stroke((1., EDGE)),
        )
        .show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 64.).clamp(210., 470.));
            ui.heading("Play reply");
            ui.add_space(8.);
            let review = panel.review();
            ScrollArea::vertical()
                .max_height((ctx.content_rect().height() - 180.).clamp(68., 440.))
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    if let Some((text, choice)) = review {
                        let voice = choice["voice"].as_str().unwrap_or_default();
                        let provider = choice["provider"].as_str().unwrap_or_default();
                        let destination = choice["destination"].as_str().unwrap_or_default();
                        let speed = choice["speed"].as_f64().unwrap_or_default();
                        ui.strong(format!("{provider}  ·  {voice}  ·  {speed}×"));
                        if destination == "local" {
                            ui.label("Use the voice engine on this Mac.");
                        } else {
                            ui.label("Send the text below to the configured voice service.");
                            ui.add(Label::new(destination).wrap().selectable(true));
                        }
                        ui.weak(if choice["credential"] == "dedicated" {
                            "Uses the saved speech credential. Provider charges may apply."
                        } else {
                            "No provider credential is used."
                        });
                        ui.add_space(10.);
                        ui.weak(format!(
                            "Text for this request  ·  {} characters  ·  {} bytes",
                            text.chars().count(),
                            text.len()
                        ));
                        ui.add(Label::new(text).selectable(true).wrap());
                    } else {
                        ui.label(match &panel.step {
                            Phase::Loading => "Checking this saved reply and the current voice…",
                            Phase::Waiting | Phase::Ready(_) => {
                                "Preparing audio. Stopping here can’t recall text already sent."
                            }
                            Phase::Playing(_) => "Playing the saved reply on this Mac.",
                            Phase::Notice(notice) => notice,
                            Phase::Review => return,
                        });
                    }
                });
            ui.add_space(12.);
            ui.horizontal_wrapped(|ui| {
                let back = match panel.step {
                    Phase::Playing(_) | Phase::Waiting | Phase::Ready(_) => "Stop",
                    Phase::Notice(_) => "Close",
                    _ => "Cancel",
                };
                if ui.button(back).clicked() {
                    action = Some(Action::Dismiss);
                }
                if review.is_some() && ui.button("Approve and play").clicked() {
                    action = Some(Action::Approve);
                }
            });
        });
    if modal.should_close() {
        Some(Action::Dismiss)
    } else {
        action
    }
}

impl Desktop {
    pub(super) fn can_play_reply(&self) -> bool {
        !cfg!(feature = "smoke")
            && self.config.runtime == Runtime::Native
            && !self.trial_profile
            && !self.pinned
            && self.deck.speech_lines().is_some()
            && !self.windows.contains(&self.deck.active)
            && !self.settings.open
            && !self.speech.busy()
            && !self.speech.can_stop()
            && !self.tasks.open
            && !self.menu
            && self.deck.library.edit.is_none()
            && !self.quit_active()
            && self.dictation.is_none()
            && !self.attachments.busy()
            && self.computer.pending.is_none()
            && self.reviews.pending.is_none()
            && !self.trace_reviewing()
            && !self.deck.questions.pending(&self.deck.active)
            && self.deck.recovery.status().is_none()
    }

    pub(super) fn begin_reply(&mut self, index: usize) {
        if self.manual_reply.is_none()
            && self.can_play_reply()
            && let Some((mut panel, command)) = Reply::begin(&self.deck, index, Instant::now())
        {
            if !Link::send(self.link.as_ref(), self.deck.epoch, command) {
                panel.failed();
            }
            self.manual_reply = Some(panel);
        }
    }

    fn dismiss_reply(&mut self) {
        if let Some(panel) = self.manual_reply.take()
            && let Some(cancel) = panel.cancel(&self.deck)
            && !self.pinned
            && !self.trial_profile
            && self.config.runtime == Runtime::Native
            && self.deck.speech_reply
            && !cfg!(feature = "smoke")
        {
            Link::send(self.link.as_ref(), self.deck.epoch, cancel);
        }
    }

    pub(super) fn reply_event(&mut self, value: &mut Value) -> bool {
        let kind = value["type"].as_str().unwrap_or_default();
        if matches!(kind, "speech:reply:reviewed" | "speech:reply:result") {
            if let Some(panel) = self.manual_reply.as_mut() {
                panel.receive(&self.deck, value, Instant::now());
            }
            for key in [
                "audio",
                "expected_revision",
                "revision",
                "text_sha256",
                "node_id",
            ] {
                if let Some(Value::String(data)) = value.get_mut(key) {
                    zeroize::Zeroize::zeroize(data);
                }
            }
            return true;
        }
        if self.manual_reply.is_some()
            && (matches!(
                kind,
                "chat:session" | "speech:settings:saved" | "speech:credential:saved"
            ) || (kind == "chat:window:state" && value["session_id"] == self.deck.active)
                || (kind == "engine" && value.get("voice").is_some()))
        {
            self.dismiss_reply();
        }
        false
    }

    pub(super) fn tick_reply(&mut self, ctx: &Context) {
        if self.manual_reply.is_none() {
            return;
        }
        if !self.can_play_reply()
            || !self
                .manual_reply
                .as_mut()
                .is_some_and(|p| p.tick(&self.deck, Instant::now()))
        {
            self.dismiss_reply();
        } else {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    pub(super) fn reply_modal(&mut self, ctx: &Context) {
        let Some(panel) = &self.manual_reply else {
            return;
        };
        if !self.can_play_reply() || !panel.bound(&self.deck) {
            self.dismiss_reply();
            return;
        }
        match dialog(ctx, panel) {
            Some(Action::Dismiss) => self.dismiss_reply(),
            Some(Action::Approve) => {
                if let Some(panel) = self.manual_reply.as_mut()
                    && let Some(command) = panel.approve(&self.deck, Instant::now())
                    && !Link::send(self.link.as_ref(), self.deck.epoch, command)
                {
                    panel.failed();
                }
            }
            None => {}
        }
    }
}
