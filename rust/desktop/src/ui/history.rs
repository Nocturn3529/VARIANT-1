use super::*;
use crate::deck::history::Action;
use std::time::Instant;

impl Desktop {
    pub(super) fn history_bar(&mut self, ui: &mut Ui, bounds: Rect) -> Rect {
        let now = Instant::now();
        let Some(status) = self.deck.history_header(now) else {
            return bounds;
        };
        if status.waiting {
            ui.ctx().request_repaint_after(Duration::from_millis(250));
        }
        let height = 32_f32.min(bounds.height());
        let bar = Rect::from_min_size(bounds.min, vec2(bounds.width(), height));
        ui.painter().rect_filled(bar, 0., PANEL);
        ui.painter()
            .hline(bar.x_range(), bar.bottom(), Stroke::new(1., EDGE));
        let mut strip = sub(
            ui,
            bar.shrink2(vec2(8., 4.)),
            ("history-bar", &self.deck.active),
        );
        let mut action = None;
        let enabled = self.deck.ready() && !status.waiting;
        strip.with_layout(Layout::left_to_right(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 6.;
            let mut button = |ui: &mut Ui, label: &str, kind| {
                let response = ui.add_enabled(
                    enabled,
                    Button::new(RichText::new(label).size(12.)).corner_radius(2),
                );
                self.manager.watch(label, &response);
                if response.clicked() {
                    action = Some(kind);
                }
            };
            if status.earlier {
                button(ui, "Earlier messages", Action::Earlier);
            }
            if status.viewing {
                button(ui, "Back to latest", Action::Latest);
            }
            if status.stale {
                button(ui, "Reload history", Action::Reload);
            }
            if ui.available_width() > 35. {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add(
                        Label::new(RichText::new(status.label).color(MUTED).size(12.)).truncate(),
                    );
                });
            }
        });
        if let Some(action) = action {
            let cmd = self.deck.history_action(action, now);
            self.post(cmd);
        }
        Rect::from_min_max(pos2(bounds.left(), bar.bottom()), bounds.max)
    }
}
