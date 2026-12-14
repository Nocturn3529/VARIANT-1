use super::*;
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

impl Desktop {
    pub(super) fn tick_continuity(&mut self, ctx: &Context) {
        let visible = self.inspector
            && self.inspector_tab == turns::Tab::Python
            && self.config.runtime == Runtime::Native
            && self.deck.supports_turn_controls()
            && !self.list_only
            && !self.web_open()
            && !self.files_open()
            && !self.settings.open
            && !self.tasks.open
            && !self.menu
            && self.deck.library.edit.is_none()
            && self.reviews.pending.is_none()
            && self.computer.pending.is_none()
            && !self.tools.writing();
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let visible = visible && !self.files.quitting;
        for command in self
            .continuity
            .update(&mut self.deck, visible, Instant::now())
        {
            self.post(Some(command));
        }
        if self.continuity.waiting()
            || self.continuity.reviewing().is_some()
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
        let controller = &mut self.continuity;
        let ready = controller.active(&self.deck) && idle(&self.deck);
        ui.horizontal_wrapped(|ui| {
            ui.heading("Python state");
            let refresh = ui.add_enabled(
                ready && !controller.waiting(),
                Button::new("Refresh").small(),
            );
            self.manager.watch("Refresh Python", &refresh);
            if refresh.clicked() {
                controller.refresh();
            }
        });
        if !controller.note.is_empty() {
            ui.label(controller.note);
        }
        if controller.waiting() {
            ui.weak(if controller.writing() {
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
