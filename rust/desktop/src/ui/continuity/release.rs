use super::*;

impl Desktop {
    pub(super) fn release_panel(&mut self, ui: &mut Ui) -> bool {
        if self.pinned
            || self.trial_profile
            || self.windows.contains(&self.deck.active)
            || !self.deck.kernel_release_review
            || self.config.runtime != Runtime::Native
        {
            return false;
        }
        if self.continuity.release_waiting() {
            ui.strong("Python process");
            ui.weak(if self.continuity.writing() {
                "Waiting for Python to close…"
            } else {
                "Checking the idle process…"
            });
            return true;
        }
        if let Some(review) = self.continuity.release_preview() {
            ui.strong("Close Python for this chat?");
            ui.separator();
            Grid::new("release-review")
                .num_columns(2)
                .spacing(vec2(12., 4.))
                .show(ui, |ui| {
                    for (name, value) in [
                        ("Process ID", review.pid),
                        ("Generation", review.generation),
                        ("History sequence", review.sequence),
                    ] {
                        ui.label(name);
                        ui.monospace(value.to_string());
                        ui.end_row();
                    }
                });
            ui.separator();
            ui.label("Closing Python stops background work in this process. You may lose variables and other in-memory state.");
            ui.label("The chat’s checkpoint settings apply. Recovery isn’t guaranteed. The next Python call starts a new process.");
            let left = review
                .until
                .saturating_duration_since(Instant::now())
                .as_millis()
                .div_ceil(1000);
            ui.weak(format!("Review expires in {left} s"));
            let action = ui
                .horizontal_wrapped(|ui| {
                    let back = ui.add(Button::new("Back").corner_radius(3.));
                    let close =
                        ui.add_enabled(left > 0, Button::new("Close Python").corner_radius(3.));
                    self.manager.watch("Cancel Python close", &back);
                    self.manager.watch("Confirm Python close", &close);
                    if back.clicked() {
                        Some(false)
                    } else if close.clicked() {
                        Some(true)
                    } else {
                        None
                    }
                })
                .inner;
            if let Some(approved) = action {
                let command = self
                    .continuity
                    .decide_release(&self.deck, approved, Instant::now());
                self.post(command);
            }
            return true;
        }
        if let Some((pid, generation)) = self.continuity.reviewable_worker(&self.deck) {
            ui.strong("Idle Python process");
            ui.monospace(format!("PID {pid}   ·   Generation {generation}"));
            let review = ui.add(Button::new("Review close…").small().corner_radius(3.));
            self.manager.watch("Review Python close", &review);
            if review.clicked() {
                let command = self.continuity.review_release(&self.deck, Instant::now());
                self.post(command);
                return true;
            }
            ui.separator();
        }
        false
    }
}
