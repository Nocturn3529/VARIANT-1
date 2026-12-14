use super::*;

impl Desktop {
    pub(super) fn recent_control(&mut self, ui: &mut Ui) -> bool {
        let Some(panel) = self.recent.as_ref().filter(|p| p.valid(&self.deck)) else {
            return false;
        };
        let State::Control(control) = &panel.state else {
            return false;
        };
        let Some(until) = control.expires() else {
            ui.strong("Python process");
            ui.weak(if control.submitting() {
                "Waiting for confirmation…"
            } else {
                "Checking the current process…"
            });
            return true;
        };
        let target = &control.target;
        let interrupt = target.interrupt();
        ui.strong(if interrupt {
            "Interrupt the current Python cell?"
        } else {
            "Restart Python for this chat?"
        });
        ui.add(Label::new(self.deck.title()).wrap());
        ui.separator();
        Grid::new("recent-python-review")
            .num_columns(2)
            .spacing(vec2(12., 4.))
            .show(ui, |ui| {
                for (label, value) in [
                    ("Process ID", target.pid),
                    ("Generation", target.generation),
                    ("History sequence", target.sequence),
                ] {
                    ui.label(label);
                    ui.monospace(value.to_string());
                    ui.end_row();
                }
            });
        ui.separator();
        let confirm = if interrupt {
            ui.label("This asks the current cell to stop. The chat turn can continue. If the cell does not stop in time, the Python process may end.");
            "Request interrupt"
        } else {
            ui.label("This closes the current Python process. The next Python call starts a new one. Checkpoint settings apply and recovery isn’t guaranteed.");
            "Restart Python"
        };
        ui.label("Closing Python stops background work in this process. You may lose variables and other in-memory state.");
        let left = until
            .saturating_duration_since(Instant::now())
            .as_millis()
            .div_ceil(1000);
        ui.weak(format!("Review expires in {left} s"));
        let choice = ui
            .horizontal_wrapped(|ui| {
                let back = ui.add(Button::new("Back").corner_radius(3.));
                let apply = ui.add_enabled(left > 0, Button::new(confirm).corner_radius(3.));
                self.manager.watch("Cancel Python action", &back);
                self.manager.watch(confirm, &apply);
                if back.clicked() {
                    Some(false)
                } else if apply.clicked() {
                    Some(true)
                } else {
                    None
                }
            })
            .inner;
        if let Some(approved) = choice {
            let cmd = self
                .recent
                .as_mut()
                .and_then(|p| p.decide(&self.deck, approved, Instant::now()));
            if approved && cmd.is_some() {
                self.deck.release_worker = None;
            }
            self.post(cmd);
        }
        true
    }
}
