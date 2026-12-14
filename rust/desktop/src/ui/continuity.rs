use super::*;
mod recent;
mod release;
use crate::{
    continuity::{Change, Setting},
    tool_catalog::idle,
};
use std::time::Instant;

impl Setting {
    fn label(self) -> &'static str {
        match self {
            Self::Off => "No checkpoints",
            Self::Save => "Save checkpoints",
            Self::Restore => "Save and restore",
        }
    }

    fn explanation(self) -> &'static str {
        match self {
            Self::Off => "Python won’t save new checkpoints or restore state automatically.",
            Self::Save => {
                "Python will save eligible variables locally when a session closes. The next session starts fresh."
            }
            Self::Restore => {
                "Python will save eligible variables locally when a session closes and try to restore them when it starts again."
            }
        }
    }
}

impl crate::continuity::Preview {
    pub(crate) fn show(&self, ui: &mut Ui) -> (Response, Response) {
        ui.strong("Restore this chat’s checkpoint?");
        ui.label("Python will start a new session with compatible values only. Earlier commands and tool calls won’t run again.");
        ui.separator();
        Grid::new("checkpoint-review")
            .num_columns(2)
            .spacing(vec2(12., 4.))
            .show(ui, |ui| {
                for (name, value) in [
                    ("Saved values", self.values),
                    ("Excluded at save", self.excluded),
                    ("Saved generation", self.checkpoint),
                    ("New generation", self.target),
                    ("Mount revision", self.mount),
                    ("Workspace revision", self.workspace),
                ] {
                    ui.label(name);
                    ui.monospace(value.to_string());
                    ui.end_row();
                }
            });
        ui.separator();
        for (label, id) in [
            ("Saved tool catalog", &self.source_catalog),
            ("Current tool catalog", &self.target_catalog),
        ] {
            ui.label(RichText::new(label).size(12.).color(MUTED));
            ui.add(Label::new(RichText::new(id).monospace().size(11.5)).wrap());
        }
        ui.add_space(6.);
        let left = self.seconds_left();
        ui.weak(format!("Review expires in {left} s"));

        ui.horizontal_wrapped(|ui| {
            let cancel = ui.add(Button::new("Cancel").corner_radius(3.));
            let apply = ui.add_enabled(left > 0, Button::new("Restore values").corner_radius(3.));
            (cancel, apply)
        })
        .inner
    }
}

impl Desktop {
    pub(super) fn tick_continuity(&mut self, ctx: &Context) {
        let visible = !self.pinned
            && !self.windows.contains(&self.deck.active)
            && self.details_visible()
            && self.inspector_tab == turns::Tab::Python
            && self.config.runtime == Runtime::Native
            && self.deck.supports_turn_controls()
            && !self.list_only
            && !self.settings.open
            && !self.tasks.open
            && !self.menu
            && self.deck.library.edit.is_none()
            && self.reviews.pending.is_none()
            && self.computer.pending.is_none()
            && !self.tools.writing();
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let visible = visible && !self.files.quitting;
        self.tick_recent(ctx, visible && !self.trial_profile);
        for command in self
            .continuity
            .update(&mut self.deck, visible, Instant::now())
        {
            self.post(Some(command));
        }
        if self.continuity.waiting()
            || self.continuity.release_preview().is_some()
            || self.continuity.reviewing().is_some()
            || self.continuity.preview().is_some()
            || self
                .continuity
                .policy
                .as_ref()
                .is_some_and(|p| p.offers(Change::Recover))
        {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    pub(super) fn continuity_panel(&mut self, ui: &mut Ui) {
        if self.recent_panel(ui) {
            return;
        }
        if self.release_panel(ui) {
            return;
        }
        let mut request_inventory = false;
        let mut request_recent = false;
        let recent_available = self.recent_available();
        let controller = &mut self.continuity;
        let ready = controller.active(&self.deck) && idle(&self.deck);
        ui.horizontal_wrapped(|ui| {
            ui.heading("Python state");
            let refresh = ui.add_enabled(
                ready && !controller.waiting(),
                Button::new("Refresh").small(),
            );
            self.manager.watch("Refresh Python", &refresh);
            if recent_available {
                let recent = ui.add(Button::new("Recent cells…").small().corner_radius(3.));
                self.manager.watch("Recent cells", &recent);
                request_recent = recent.clicked();
            }
            if refresh.clicked() {
                controller.refresh();
                if self.deck.kernel_release_review && !self.trial_profile && !self.pinned {
                    request_inventory = true;
                }
            }
        });
        if request_recent {
            self.request_recent();
            return;
        }
        if request_inventory {
            let cmd = self.deck.inventory();
            self.post(cmd);
            return;
        }
        if let Some(result) = &controller.outcome {
            ui.strong(format!("Restored Python session {}", result.generation));
            ui.label(format!(
                "{} restored   ·   {} skipped",
                result.restored, result.skipped
            ));
            if !result.lineage_saved {
                ui.label("Restore succeeded, but the link to the original checkpoint couldn’t be saved. Don’t repeat the restore.");
            }
            ui.separator();
        }
        if !controller.note.is_empty() {
            ui.label(controller.note);
        }
        if controller.waiting() {
            ui.weak(if controller.inspecting() {
                "Inspecting the saved checkpoint…"
            } else if controller.restoring() {
                "Starting Python and restoring compatible values…"
            } else if controller.writing() {
                "Saving settings…"
            } else {
                "Checking settings…"
            });
            return;
        }
        if !ready {
            ui.weak("Settings are available when this chat is idle and its queue is empty.");
            return;
        }
        let Some(policy) = controller.policy.as_ref() else {
            return;
        };
        ui.add_space(6.);
        if let Some(action) = controller.reviewing() {
            let reset = action == Change::Recover;
            ui.strong(match action {
                Change::Defaults => "Follow the app defaults for this chat?",
                Change::Set(_) => "Change this chat’s Python settings?",
                Change::Recover => "Reset Python settings for this chat?",
            });
            if reset {
                ui.label("Resetting replaces the unverified settings. Checkpoints and automatic restore will both be off.");
                ui.weak("No Python state will be restored. You can change these settings later.");
            } else {
                let setting = if let Change::Set(s) = action {
                    s
                } else {
                    policy.defaults
                };
                ui.label(setting.explanation());
                ui.weak(
                    "This leaves existing checkpoints and the current Python session in place.",
                );
            }
            ui.add_space(8.);
            let mut confirm = false;
            ui.horizontal_wrapped(|ui| {
                let cancel = ui.button("Cancel");
                self.manager.watch("Cancel Python settings", &cancel);
                let save = ui.button(if reset {
                    "Reset settings"
                } else {
                    "Apply settings"
                });
                self.manager.watch("Confirm Python settings", &save);
                if cancel.clicked() {
                    controller.cancel();
                }
                confirm = save.clicked();
            });
            if confirm {
                let command = controller.confirm(&self.deck, Instant::now());
                self.post(command);
            }
            return;
        }
        if let Some(p) = controller.preview() {
            let (cancel, apply) = p.show(ui);
            self.manager.watch("Cancel checkpoint restore", &cancel);
            self.manager.watch("Confirm checkpoint restore", &apply);
            if cancel.clicked() {
                controller.cancel();
            } else if apply.clicked() {
                let command = controller.confirm_restore(&self.deck, Instant::now());
                self.post(command);
            }
            return;
        }
        if controller.can_inspect() {
            ui.strong("Tool catalog changed");
            ui.label("Python couldn’t load this chat’s checkpoint automatically. Review the checkpoint or turn off automatic restore below to start empty.");
            let inspect = ui.add(Button::new("Review checkpoint…").corner_radius(3.));
            self.manager.watch("Review checkpoint", &inspect);
            if inspect.clicked() {
                let command = controller.inspect(&self.deck, Instant::now());
                self.post(command);
                return;
            }
            ui.add_space(6.);
            ui.separator();
        }
        let mut review = None;
        if policy.blocked {
            ui.colored_label(
                Color32::LIGHT_YELLOW,
                "Couldn’t verify this chat’s Python settings.",
            );
            ui.label("Checkpoints and automatic restore are off.");
            ui.add_space(5.);
            if policy.offers(Change::Recover) {
                let hit = ui.button("Review reset…");
                self.manager.watch("Review Python reset", &hit);
                if hit.clicked() {
                    review = Some(Change::Recover);
                }
            } else {
                ui.weak("A verified reset is unavailable. Refresh to check again.");
            }
        } else {
            ui.weak("Choose how Python handles variables between sessions in this chat.");
            ui.add_space(6.);
            let defaults = match policy.defaults {
                Setting::Off => "Use app defaults · Off",
                Setting::Save => "Use app defaults · Save",
                Setting::Restore => "Use app defaults · Save and restore",
            };
            let choices = [
                (Change::Defaults, defaults),
                (Change::Set(Setting::Off), Setting::Off.label()),
                (Change::Set(Setting::Save), Setting::Save.label()),
                (Change::Set(Setting::Restore), Setting::Restore.label()),
            ];
            for (action, label) in choices {
                let active = !policy.offers(action);
                let hit = ui.selectable_label(active, label);
                self.manager.watch(label, &hit);
                if !active && hit.clicked() {
                    review = Some(action);
                }
            }
            ui.add_space(8.);
            ui.separator();
            ui.label(policy.effective.explanation());
        }
        if let Some(action) = review {
            controller.review(&self.deck, action, Instant::now());
        }
    }
}
