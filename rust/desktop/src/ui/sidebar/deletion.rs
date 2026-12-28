use super::*;
use std::time::Instant;

fn details(ui: &mut Ui, title: &str, branch: bool, count: usize) -> bool {
    let noun = if branch { "branch" } else { "conversation" };
    ui.heading(format!("Delete this {noun}?"));
    ui.add(Label::new(RichText::new(title).strong()).wrap());
    ui.label(if count == 1 {
        "1 chat will be hidden.".to_owned()
    } else {
        format!("{count} chats will be hidden, including related branches.")
    });
    ui.label("This closes their live tabs and retires related activity. Project files and saved browser history remain on disk.");
    ui.separator();
    ui.button(RichText::new(format!("Delete {noun}")).color(Color32::LIGHT_RED))
        .clicked()
}

impl Desktop {
    fn delete_unlocked(&self, id: &str) -> bool {
        #[cfg(target_os = "macos")]
        if self.browser.has_work(id) {
            return false;
        }
        #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
        if self.files.locked(id) {
            return false;
        }
        !self.windows.contains(id)
    }

    pub(super) fn delete_clear(&self) -> bool {
        #[cfg(any(target_os = "linux", windows, test))]
        if self.manager.directory.is_some() {
            return false;
        }
        #[cfg(target_os = "macos")]
        if self.manager.picker.is_some()
            || self.speech.can_stop()
            || self.browser.preferences.busy()
        {
            return false;
        }
        self.project_owner()
            && !self.trial_profile
            && !self.dictating()
            && !self.attachments.busy()
            && !self.continuity.writing()
            && !self.console.writing()
            && !self.console.confirming()
            && self.console.line.is_empty()
            && !self.tools.writing()
            && !self.tools.confirming()
            && !self.tasks.busy()
            && self.reviews.pending.is_none()
            && self.computer.pending.is_none()
            && self.delete_unlocked(&self.deck.active)
            && self
                .deck
                .deletion
                .review()
                .is_none_or(|review| review.affected.iter().all(|id| self.delete_unlocked(id)))
    }

    pub(in crate::ui) fn receive_delete(&mut self, msg: &Value) {
        if !self.project_owner() || self.trial_profile {
            self.deck.deletion.interrupt();
            return;
        }
        let now = Instant::now();
        if let Some(affected) = self.deck.delete_result(msg, now) {
            // Retire the outgoing layout along with its saved branches.
            self.bind_workbench();
            self.dock.forget_chats(&affected);
            #[cfg(any(target_os = "macos", windows))]
            self.browser.close_deleted(&affected);
            #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
            for id in &affected {
                self.files.forget_project(id);
            }
        }
        self.deck.check_delete(self.delete_clear(), now);
    }

    pub(super) fn delete_dialog(&mut self, ctx: &Context) {
        self.deck.check_delete(self.delete_clear(), Instant::now());
        let state = &self.deck.deletion;
        let mut back = false;
        let mut confirm = false;
        let mut refresh = false;
        let modal = Modal::new(Id::unique("delete-reviewed-chat"))
            .frame(Frame::new().fill(PANEL).inner_margin(18).stroke((1., EDGE)))
            .show(ctx, |ui| {
                ui.set_width((ctx.content_rect().width() - 72.).clamp(246., 420.));
                ui.horizontal(|ui| {
                    back = ui
                        .add_enabled(!state.committing(), Button::new("Back"))
                        .clicked();
                    if state.problem().is_some() {
                        refresh = ui
                            .add_enabled(self.deck.epoch > 0, Button::new("Refresh chats"))
                            .clicked();
                    }
                });
                if let Some(message) = state.problem() {
                    ui.label(message);
                } else if let Some(review) = state.review() {
                    ScrollArea::vertical()
                        .max_height((ctx.content_rect().height() - 160.).max(115.))
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            confirm =
                                details(ui, &review.title, review.branch, review.affected.len())
                        });
                } else {
                    ui.label(if state.opening() {
                        "Opening the next chat…"
                    } else if state.committing() {
                        "Waiting for deletion confirmation…"
                    } else if state.refresh_due() {
                        "Refreshing chats…"
                    } else {
                        "Checking affected chats…"
                    });
                }
            });
        if !state.committing() && (back || modal.should_close()) {
            self.deck.deletion.back();
        } else if confirm {
            let cmd = self
                .deck
                .confirm_delete(self.delete_clear(), Instant::now());
            self.post(cmd);
        } else if refresh {
            let cmd = self.deck.deletion.refresh();
            self.post(cmd);
        }
        if self.deck.deletion.active() && self.deck.deletion.problem().is_none() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delete_review_shows_scope_count_and_retention_before_any_click() {
        for (branch, noun, count) in [(false, "conversation", 3), (true, "branch", 1)] {
            for width in [246., 320., 420.] {
                let ctx = Context::default();
                let input = RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 520.))),
                    ..Default::default()
                };
                let mut output = ctx.run_ui(input, |ui| {
                    assert!(!details(ui, "Sample chat", branch, count));
                });
                output.textures_delta.clear();
                let mut labels = Vec::new();
                for shape in output.shapes {
                    if let Shape::Text(t) = shape.shape {
                        if t.galley.text() == format!("Delete {noun}") {
                            let center = t.visual_bounding_rect().center();
                            assert!(shape.clip_rect.contains(center) && center.x < width);
                        }
                        labels.push(t.galley.text().to_owned());
                    }
                }
                assert!(labels.contains(&format!("Delete {noun}")));
                let text = labels.join(" ");
                for expected in [
                    "Sample chat",
                    "Project files",
                    "saved browser history",
                    "live tabs",
                ] {
                    assert!(text.contains(expected));
                }
                assert!(text.contains(&format!("{count} chat")));
            }
        }
    }
}
