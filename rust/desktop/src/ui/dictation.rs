use super::*;
use crate::voice::dictation::{Dictation, Phase};
use std::time::Instant;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Record,
    Stop,
    Send,
    Insert,
    Close,
}

fn recording_meter(ui: &mut Ui, panel: &Dictation, start: Instant) {
    let quiet = settings::reduced_motion(ui.ctx());
    let elapsed = start.elapsed().as_secs_f32();
    ui.horizontal(|ui| {
        ui.label(RichText::new("Recording").font(semibold(15.)).color(PAPER));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let seconds = elapsed as u32;
            ui.label(
                RichText::new(format!("{:02}:{:02} / 02:00", seconds / 60, seconds % 60))
                    .monospace()
                    .size(12.)
                    .color(GREEN),
            );
        });
    });
    if !quiet && let Some(peaks) = panel.peaks() {
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 64.), Sense::hover());
        let p = ui.painter();
        p.rect_filled(rect, 0., INK);
        let field = rect.shrink(10.);
        let step = field.width() / peaks.len() as f32;
        for (i, level) in peaks.into_iter().enumerate() {
            let h = ((level as f32 / 32768.).sqrt() * field.height())
                .round()
                .max(1.);
            let center = field.left_center() + vec2((i as f32 + 0.5) * step, 0.);
            let tone = if level == 0 { EDGE } else { GREEN };
            p.rect_filled(
                Rect::from_center_size(center, vec2((step * 0.53).round(), h)),
                0.,
                tone,
            );
        }
    }
    ui.weak("Switching away or cancelling discards the recording.");
    ui.ctx()
        .request_repaint_after(Duration::from_millis(if quiet { 500 } else { 100 }));
}

impl Desktop {
    pub(super) fn tick_dictation(&mut self, ctx: &Context) {
        let quitting = self.quit_active();
        let Some(panel) = &mut self.dictation else {
            return;
        };
        if quitting {
            panel.stop();
        }
        let lost_focus = matches!(panel.phase, Phase::Recording(_)) && !ctx.input(|i| i.focused);
        if lost_focus
            || self.speech.can_stop()
            || !panel.bound(&self.deck)
            || self.computer.pending.is_some()
            || self.reviews.pending.is_some()
            || self.deck.questions.pending(&self.deck.active)
        {
            let cancel = panel.cancel(&self.deck);
            self.dictation = None;
            self.post(cancel);
            return;
        }
        let cmd = panel.tick(&self.deck, Instant::now());
        self.post(cmd);
    }

    pub(super) fn dictation_button(&mut self, ui: &mut Ui, waiting: bool) -> f32 {
        let right = self.send.left();
        if waiting || right - self.model.right() < 39. {
            return right;
        }
        let bounds =
            Rect::from_center_size(self.send.left_center() - vec2(22., 0.), vec2(32., 32.));
        let enabled = ui.is_enabled()
            && self.deck.ready()
            && !self.speech.can_stop()
            && !self.menu
            && !self.settings.open
            && !self.tasks.open
            && self.deck.library.edit.is_none()
            && !self.deck.questions.pending(&self.deck.active)
            && self.deck.recovery.status().is_none()
            && !self.attachments.busy()
            && !Popup::is_any_open(ui.ctx());
        let hit = ui.interact(
            bounds,
            Id::unique(("dictate", &self.deck.active)),
            if enabled {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        hit.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, "Dictate a message"));
        self.manager.watch("Dictate", &hit);
        if enabled && (hit.hovered() || hit.has_focus()) {
            ui.painter().rect_filled(bounds, 0., RAISED);
        }
        let color = if (hit.hovered() || hit.has_focus()) && enabled {
            PAPER
        } else if enabled {
            MUTED
        } else {
            Color32::from_gray(67)
        };
        for (i, h) in [2., 6., 10., 5., 2.].into_iter().enumerate() {
            let c = bounds.center() + vec2((i as f32 - 2.) * 4., 0.);
            ui.painter()
                .line_segment([c - vec2(0., h), c + vec2(0., h)], (2., color));
        }
        if enabled && hit.on_hover_text("Dictate a message").clicked() {
            let (panel, read) = Dictation::open(&self.deck, Instant::now());
            self.dictation = Some(panel);
            self.post(Some(read));
        }
        bounds.left()
    }

    pub(super) fn dictation_modal(&mut self, ctx: &Context) {
        let Some(panel) = &self.dictation else { return };
        let mut action = None;
        let modal = Modal::new(Id::unique("dictation"))
            .frame(composer::popup_frame(20))
            .show(ctx, |ui| {
                ui.set_width((ctx.content_rect().width() - 72.).clamp(210., 416.));
                ui.spacing_mut().item_spacing = vec2(8., 10.);
                ui.horizontal(|ui| {
                    let (dash, _) = ui.allocate_exact_size(vec2(13.,3.), Sense::hover());
                    ui.painter().rect_filled(dash, 0., GREEN);
                    ui.label(RichText::new("VOICE").monospace().size(11.).color(SECONDARY));
                });
                ui.label(RichText::new("Dictation").font(semibold(22.)).color(PAPER));
                if let Some(provider) = panel.provider() {
                    ui.add(Label::new(RichText::new(&provider.name).font(semibold(14.))).wrap());
                    ui.add(Label::new(RichText::new(provider.endpoint()).monospace().size(11.).color(SECONDARY)).wrap());
                }
                ui.separator();
                let primary = match &panel.phase {
                    Phase::Loading => {
                        ui.label("Checking the transcription provider…");
                        ctx.request_repaint_after(Duration::from_millis(250));
                        None
                    }
                    Phase::Ready => {
                        ui.label("Record up to two minutes. You can review the destination before sending any audio.");
                        if !panel.notice.is_empty(){ui.weak(panel.notice);}
                        Some((Action::Record, "Record"))
                    }
                    Phase::Recording(start) => {
                        recording_meter(ui, panel, *start);
                        Some((Action::Stop, "Stop recording"))
                    }
                    Phase::Review(clip) => {
                        ui.label(format!("Send this {:.1} s recording to the transcription provider shown above?", clip.seconds()));
                        if panel.provider().is_some_and(|p|p.external()) {
                            ui.weak("This provider processes audio remotely and may charge for use.");
                        }
                        ui.weak("You can read the transcript before adding it to your draft.");
                        Some((Action::Send, "Transcribe"))
                    }
                    Phase::Pending{..} => {
                        ui.label("Transcribing…");
                        ui.weak("Cancelling may not stop processing at the provider.");
                        ctx.request_repaint_after(Duration::from_millis(300));
                        None
                    }
                    Phase::Transcript(text) => {
                        ScrollArea::vertical().max_height((ctx.content_rect().height()-280.).clamp(54.,220.)).show(ui, |ui| {
                            ui.add(Label::new(text.as_str()).selectable(true).wrap());
                        });
                        ui.weak("Add this text to the current draft. You can edit it before sending.");
                        Some((Action::Insert, "Add to draft"))
                    }
                    Phase::Failed(message) => { ui.label(*message); None }
                };
                ui.add_space(4.);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().button_padding=vec2(13.,8.);
                    if let Some((kind, label)) = primary {
                        let hit = ui.add(Button::new(RichText::new(label).font(semibold(13.)).color(INK)).fill(PAPER));
                        self.manager.watch(label, &hit);
                        if hit.clicked(){ action=Some(kind); }
                    }
                    let cancel=ui.button(if matches!(panel.phase,Phase::Failed(_)){"Close"}else{"Cancel"});
                    self.manager.watch("Cancel dictation", &cancel);
                    if cancel.clicked(){action=Some(Action::Close);}
                });
            });
        let Some(panel) = &mut self.dictation else {
            return;
        };
        if modal.should_close() || !panel.bound(&self.deck) {
            action = Some(Action::Close);
        }
        let now = Instant::now();
        match action {
            Some(Action::Record) => panel.start(&self.deck, now),
            Some(Action::Stop) => panel.stop(),
            Some(Action::Send) => {
                let message = panel.transcribe(&self.deck, now);
                self.post(message);
            }
            Some(Action::Insert) => {
                if panel.insert(&mut self.deck) {
                    self.dictation = None;
                    ctx.memory_mut(|mem| {
                        mem.request_focus(Id::unique(("draft", &self.deck.active)))
                    });
                }
            }
            Some(Action::Close) => {
                let cancel = panel.cancel(&self.deck);
                self.dictation = None;
                self.post(cancel);
            }
            None => {}
        }
    }
}
