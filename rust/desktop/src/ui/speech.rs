use super::*;

impl Desktop {
    pub(super) fn speech_stop(&mut self, ui: &Ui, footer: Rect, left: f32) {
        if !self.speech.can_stop() {
            return;
        }
        let rect = Rect::from_min_size(
            footer.left_top() + vec2(left, 1.),
            vec2(100., footer.height() - 2.),
        );
        let hit = ui
            .interact(rect, Id::unique("speech-stop"), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        ui.painter()
            .rect_filled(rect, 0., if hit.hovered() { EDGE } else { PANEL });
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
