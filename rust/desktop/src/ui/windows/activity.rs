use super::*;
use turns::Control;

impl Desktop {
    fn can_inspect(&self) -> bool {
        self.pinned
            && self.deck.ready()
            && self.deck.supports_turn_controls()
            && !self.attachments.reviewing()
            && !self.footer_ui.blocking()
            && !self.deck.questions.pending(&self.deck.active)
    }

    pub(in crate::ui) fn inspect_window(&mut self, kind: Control) {
        if !self.can_inspect() || !matches!(kind, Control::Agents | Control::Queue | Control::Goal)
        {
            return;
        }
        self.pinned_panel = Some(kind);
        if kind == Control::Agents {
            self.request_agents(None);
        } else {
            self.deck.agents.clear();
        }
    }

    // An inline comparison shares its viewport with the main chat. Keep all
    // controls inside the owning rectangle, including queue recovery.
    pub(super) fn window_activity(&mut self, ui: &mut Ui, toggle: Rect, body: Rect) -> bool {
        let available = self.can_inspect();
        if !available && !self.footer_ui.blocking() {
            self.pinned_panel = None;
            self.deck.agents.clear();
        }
        let open = self.pinned_panel.is_some();
        let label = if open { "Chat" } else { "Activity" };
        let mut buttons = sub(ui, toggle, ("window activity", &self.deck.active));
        if !available {
            buttons.disable();
        }
        let response = buttons.put(toggle, Button::new(label));
        self.manager.watch(label, &response);
        let dismiss = open
            && ui.is_enabled()
            && !Popup::is_any_open(ui.ctx())
            && ui.input_mut(|i| take_key(i, Modifiers::NONE, Key::Escape));
        if response
            .on_hover_text(if open {
                "Back to chat"
            } else {
                "Message queue, child agents and chat goal"
            })
            .clicked()
            || dismiss
        {
            if open {
                self.pinned_panel = None;
                self.deck.agents.clear();
            } else {
                self.inspect_window(Control::Queue);
            }
        }
        let Some(current) = self.pinned_panel else {
            return false;
        };
        let mut panel = sub(
            ui,
            body.shrink(14.),
            ("window work", &self.deck.active, self.deck.epoch),
        );
        panel.spacing_mut().item_spacing = vec2(6., 8.);
        panel.horizontal_wrapped(|ui| {
            for (kind, label) in [
                (Control::Queue, "Queue"),
                (Control::Agents, "Agents"),
                (Control::Goal, "Goal"),
            ] {
                let tab = ui.selectable_label(current == kind, label);
                self.manager.watch(kind.label(), &tab);
                if tab.clicked() && current != kind {
                    self.inspect_window(kind);
                }
            }
        });
        if let Some(chat) = self.deck.current()
            && let Some(turn) = &chat.pending
        {
            let active = !turn.stopping && !turn.run.is_empty() && !turn.admission.is_empty();
            let ready = active && chat.controls.ready() && !chat.goals.writing();
            let running = chat.controls.pause == Pause::Running;
            let status = run_status(chat);
            panel.horizontal_wrapped(|ui| {
                ui.label(RichText::new(status).monospace().color(SECONDARY));
                let label = if running { "Pause" } else { "Resume" };
                let pause = ui.add_enabled(ready, Button::new(label));
                self.manager.watch(label, &pause);
                if pause.clicked() {
                    use crate::deck::turns::Action;
                    let cmd = self.deck.turn_action(if running {
                        Action::Pause
                    } else {
                        Action::Resume
                    });
                    self.post(cmd);
                }
                let stop = ui.add_enabled(active, Button::new("Stop"));
                self.manager.watch("Stop", &stop);
                if stop.on_hover_text("Stop this chat’s active turn").clicked() {
                    let cmd = self.deck.cancel();
                    self.post(cmd);
                }
            });
        }
        panel.separator();
        let detail = self.deck.agents.state().is_some_and(|s| s.detail.is_some());
        let kind = self.pinned_panel.unwrap_or(current);
        ScrollArea::vertical()
            .id_salt((kind.label(), detail))
            .auto_shrink([false, false])
            .show(&mut panel, |ui| self.turn_panel(ui, kind));
        true
    }
}

fn run_status(chat: &crate::deck::Chat) -> &'static str {
    match &chat.pending {
        None => "Idle",
        Some(turn) if turn.stopping => "Stopping",
        Some(turn) if turn.run.is_empty() || turn.admission.is_empty() => "Starting",
        Some(_) => match chat.controls.pause {
            Pause::Running => "Working",
            Pause::Pausing => "Pausing",
            Pause::Paused => "Paused",
        },
    }
}

impl Window {
    pub(super) fn activity_summary(&self) -> String {
        let Some(chat) = self.view.deck.current().filter(|c| self.live() && c.loaded) else {
            return "Checking status…".into();
        };
        let mut status = vec![run_status(chat).to_owned()];
        let queue = &chat.controls;
        if queue.uncertain() || queue.resuming() {
            status.push("Check delivery".into());
        } else if queue.synced && !queue.items.is_empty() {
            let held = queue.items.iter().filter(|i| i.state == "parked").count();
            if held > 0 {
                status.push(format!("{held} on hold"));
            }
            if held < queue.items.len() {
                status.push(format!("{} pending", queue.items.len() - held));
            }
        }
        if chat.goals.synced
            && let Some(goal) = &chat.goals.current
        {
            status.push(format!("Goal {}", goal.status.label()));
        }
        if let Some(active) = self.view.deck.agent_count().filter(|n| *n > 0) {
            status.push(format!("Agents {active} at last check"));
        }
        status.join(" · ")
    }

    pub(super) fn can_show_activity(&self) -> bool {
        self.live() && !self.dock && self.view.can_inspect()
    }

    pub(super) fn show_activity(&mut self) {
        if self.can_show_activity() {
            self.focus = true;
            if self.view.pinned_panel.is_none() {
                self.view.inspect_window(Control::Queue);
            }
        }
    }
}

impl Windows {
    pub(in crate::ui) fn chat_menu_entry(
        &mut self,
        ui: &mut Ui,
        owner: &str,
        title: &str,
        epoch: u64,
    ) -> bool {
        let Some(w) = self.entries.get_mut(owner) else {
            return false;
        };
        if w.handoff.owner != owner || w.handoff.epoch != epoch || epoch == 0 {
            return false;
        }
        ui.push_id(("owner", owner), |ui| {
            let clicked = ui
                .horizontal(|ui| {
                    let focus = ui
                        .add_sized([130., 24.], Button::new(title).truncate())
                        .on_hover_text(title);
                    let activity = ui
                        .add_enabled(w.can_show_activity(), Button::new("Activity"))
                        .on_hover_text("Open queue, agents and goal in this chat’s window");
                    if activity.clicked() {
                        w.show_activity();
                    }
                    w.focus |= focus.clicked();
                    focus.clicked() || activity.clicked()
                })
                .inner;
            let status = w.activity_summary();
            ui.add(
                Label::new(RichText::new(&status).monospace().size(11.).color(MUTED)).truncate(),
            )
            .on_hover_text(status);
            clicked
        })
        .inner
    }
}

#[cfg(test)]
mod tests;
