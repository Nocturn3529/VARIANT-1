use super::*;
use std::time::Instant;

impl Desktop {
    pub(super) fn speech_options(&mut self, ui: &mut Ui) {
        ui.strong("Spoken replies");
        let busy = self.speech.busy() || self.deck.epoch == 0;
        if let Some(status) = &self.speech.voice {
            ui.weak(format!("Automatic speech sends completed replies from all chats to the configured {} service.",status.provider));
            if !status.available {
                ui.weak("This speech provider is unavailable.");
            }
            let mut enabled = status.enabled;
            let toggle = ui.add_enabled(
                !busy && (enabled || status.available),
                Checkbox::new(&mut enabled, "Read replies aloud"),
            );
            self.manager.watch("Read replies aloud", &toggle);
            if toggle.changed() {
                let command = self.speech.set(enabled, Instant::now());
                self.post(command)
            }
        } else if busy {
            ui.weak(if self.deck.epoch == 0 {
                "Offline"
            } else {
                "Checking speech settings…"
            });
        } else if ui.small_button("Refresh speech settings").clicked() {
            let command = self.speech.refresh(Instant::now());
            self.post(command);
        }
        if !self.speech.notice.is_empty() {
            ui.label(self.speech.notice);
        }
        ui.add_space(6.);
    }

    pub(super) fn speech_stop(&mut self, ui: &Ui, footer: Rect) {
        if !self.speech.can_stop() {
            return;
        }
        let rect = Rect::from_min_size(
            footer.left_top() + vec2(176., 1.),
            vec2(100., footer.height() - 2.),
        );
        let hit = ui
            .interact(rect, Id::unique("speech-stop"), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        ui.painter()
            .rect_filled(rect, 4., if hit.hovered() { EDGE } else { PANEL });
        let label = if self.speech.playing() {
            "Stop speech"
        } else {
            "Skip speech"
        };
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional(11.),
            PAPER,
        );
        hit.widget_info(|| WidgetInfo::labeled(Role::Button, hit.enabled(), label));
        self.manager.watch(label, &hit);
        if hit.clicked() {
            let command = self.speech.stop();
            self.post(command);
        }
    }
}
