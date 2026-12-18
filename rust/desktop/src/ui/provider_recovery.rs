use super::*;

impl Desktop {
    pub(super) fn provider_offer(
        &mut self,
        ui: &mut Ui,
        composer: Rect,
        top: f32,
        min: f32,
    ) -> f32 {
        if self.deck.recovery.status().is_some()
            || self
                .deck
                .current()
                .is_none_or(|chat| chat.pending.is_some())
        {
            return top;
        }
        let Some(offer) = self.deck.suggestions.visible.as_mut() else {
            return top;
        };
        let height = if offer.expanded {
            148.
        } else if composer.width() < 460. {
            64.
        } else {
            38.
        };
        let rect = Rect::from_min_max(
            pos2(composer.left(), (top - height).max(min)),
            pos2(composer.right(), top),
        );
        if rect.height() < 20. {
            return top;
        }
        let mut strip = sub(ui, rect, ("provider offer", &self.deck.active));
        let mut close = false;
        ScrollArea::vertical()
        .id_salt(("offer details", offer.expanded))
        .auto_shrink([false, true])
        .show(&mut strip, |ui| {
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                ui.label(offer.reason);
                let label = if offer.expanded { "Hide details" } else { "Backup models" };
                if ui.small_button(label).clicked() {
                    offer.expanded = !offer.expanded;
                }
                close = ui.small_button("Dismiss").clicked();
            });
            if offer.expanded {
                if offer.alternatives.is_empty() {
                    ui.weak("No backup was available for this request.");
                } else {
                    ui.weak("Available at failure. Choose a model and send a new message to use it.");
                    for row in &offer.alternatives { ui.label(row); }
                }
                if offer.unavailable > 0 {
                    ui.weak(format!("Unavailable at failure   ·   {}", offer.unavailable));
                }
                if offer.cooldown > 0 {
                    ui.weak(format!("Original provider cooldown   ·   {} s", offer.cooldown));
                }
            }
        });
        if close {
            self.deck.suggestions.clear();
        }
        rect.top() - 4.
    }
}
