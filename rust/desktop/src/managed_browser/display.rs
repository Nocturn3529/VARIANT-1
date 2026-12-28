use super::*;
use crate::widgets::forms;
use eframe::egui::Ui;

impl Panel {
    pub fn draw(
        &mut self,
        ui: &mut Ui,
        deck: &Deck,
        now: Instant,
        mut watch: impl FnMut(&str, &eframe::egui::Response),
    ) -> Option<Value> {
        if self
            .waiting
            .as_ref()
            .is_some_and(|(_, r)| now >= r.deadline)
        {
            self.waiting = None;
        }
        if !self.valid(deck) {
            self.reviewing = false;
            self.current = None;
            self.waiting = None;
            return None;
        }
        let mut refresh = false;
        forms::context(ui, "This chat", deck.title());
        ui.horizontal_wrapped(|ui| {
            forms::subheading(ui, "Managed browser");
            if self.waiting.is_none() && !self.reviewing {
                let button = ui.button("Refresh");
                watch("Refresh managed browser", &button);
                refresh = button.clicked();
            }
        });
        if refresh {
            return self.request(deck, Step::Settings, now);
        }
        if let Some((step, r)) = &self.waiting {
            ui.weak(match step {
                Step::Save { .. } => "Saving this chat’s browser choice…",
                Step::Revoke { .. } => "Closing this chat’s managed browser…",
                _ => "Reading browser settings…",
            });
            ui.ctx()
                .request_repaint_after(r.deadline.saturating_duration_since(now));
            return None;
        }
        ui.add_space(5.);
        let (review, confirm, step) = match self.current {
            Some(Status::Unavailable) => {
                ui.label("This installation has no managed browser.");
                ui.weak("Browser access is unavailable for this chat.");
                return None;
            }
            Some(Status::Revoked) => {
                ui.label("Browser access revoked for this chat.");
                ui.weak("The saved choice remains. Refresh to review access again.");
                return None;
            }
            Some(Status::Approved(revision, summary)) => {
                forms::inset(ui, |ui| {
                    ui.label(summary);
                });
                ui.weak("Access applies only to this chat. Video recording is off. Approval ends at disconnect or quit.");
                if !deck.managed_browser.revoke {
                    return None;
                }
                (
                    "Revoke access…",
                    "Close tabs and revoke",
                    Step::Revoke { revision },
                )
            }
            Some(Status::Required(revision)) => {
                ui.label("This chat needs browser approval.");
                (
                    "Use managed browser…",
                    "Allow for this chat",
                    Step::Save { revision },
                )
            }
            None => {
                ui.label("Couldn’t confirm this chat’s browser access. Refresh to check.");
                return None;
            }
        };
        if !self.idle(deck) {
            self.reviewing = false;
            ui.weak("Finish the current request before changing browser access.");
            return None;
        }
        if !self.reviewing {
            let button = ui.button(review);
            if matches!(step, Step::Save { .. }) {
                watch("Review managed browser", &button);
            }
            self.reviewing = button.clicked();
            return None;
        }
        if matches!(step, Step::Revoke { .. }) {
            ui.label("This closes all managed tabs in this chat. Unsaved page data may be lost. The saved choice stays in place, but future use needs your approval.");
        } else {
            ui.label("The agent can visit sites in a separate browser without a visible window. It starts on the next browser request. Video recording is off.");
            ui.weak("This replaces the saved browser choice for this chat only. Approval ends at disconnect or quit.");
        }
        ui.add_space(5.);
        ui.horizontal_wrapped(|ui| {
            let back = ui.button("Back");
            watch("Back from browser review", &back);
            if back.clicked() {
                self.reviewing = false;
            } else if ui.button(confirm).clicked() {
                return self.request(deck, step, now);
            }
            None
        })
        .inner
    }
}
