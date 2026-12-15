use super::*;
use crate::deck::turns::Action;
use crate::goals::{Action as Change, Goals, Status};

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Tab {
    #[default]
    Details,
    Queue,
    Goal,
    Tools,
    Python,
    Agents,
}

fn button(ui: &mut Ui, manager: &mut sidebar::Manager, label: &str, enabled: bool) -> bool {
    let response = ui.add_enabled(enabled, Button::new(label));
    manager.watch(label, &response);
    response.clicked()
}

impl Desktop {
    pub(super) fn open_tab(&mut self, tab: Tab) {
        if !self.inspector || !self.dock.visible(Pane::Details) {
            self.toggle_details()
        }
        self.inspector_tab = tab;
    }

    pub(super) fn turn_strip(&mut self, ui: &mut Ui, composer: Rect, top: f32) -> f32 {
        if !self.deck.supports_turn_controls() || self.deck.questions.pending(&self.deck.active) {
            return top;
        }
        let Some(chat) = self.deck.current() else {
            return top;
        };
        let controls = &chat.controls;
        let active = chat
            .pending
            .as_ref()
            .is_some_and(|p| !p.run.is_empty() && !p.admission.is_empty() && !p.stopping);
        let count = controls.items.len();
        let goal = chat.goals.current.as_ref();
        if (!active || !controls.synced) && count == 0 && goal.is_none() && !controls.uncertain() {
            return top;
        }
        let rect = Rect::from_min_max(
            pos2(composer.left(), top - 30.),
            pos2(composer.right(), top),
        );
        let mut row = sub(ui, rect, ("turn-strip", &self.deck.active));
        let mut action = None;
        let mut tab = None;
        let ready = self.deck.ready() && controls.ready() && !chat.goals.writing();
        row.spacing_mut().button_padding = vec2(7., 4.);
        row.spacing_mut().item_spacing.x = 5.;
        row.horizontal_centered(|row| {
            if active && controls.synced {
                let running = controls.pause == Pause::Running;
                let title = if running { "Pause" } else { "Resume" };
                if button(row, &mut self.manager, title, ready) {
                    action = Some(if running {
                        Action::Pause
                    } else {
                        Action::Resume
                    });
                }
                let typed = ready
                    && chat.files.is_empty()
                    && chat.mentions.is_empty()
                    && !chat.draft.trim().is_empty();
                if button(row, &mut self.manager, "Steer", typed) {
                    action = Some(Action::Steer);
                }
                if button(row, &mut self.manager, "Follow up", typed) {
                    action = Some(Action::FollowUp);
                }
            }
            if count > 0 || controls.uncertain() || (active && row.available_width() > 90.) {
                let title = format!("Queue · {count}");
                if button(row, &mut self.manager, &title, true) {
                    tab = Some(Tab::Queue)
                }
            }
            if let Some(g) = goal
                && row.available_width() > 145.
            {
                let title = format!("Goal · {}", g.status.label());
                if button(row, &mut self.manager, &title, true) {
                    tab = Some(Tab::Goal)
                }
                if row.available_width() > 75. {
                    row.add(Label::new(RichText::new(&g.objective).weak()).truncate());
                }
            }
        });
        if let Some(tab) = tab {
            self.open_tab(tab)
        }
        if let Some(action) = action {
            let cmd = self.deck.turn_action(action);
            self.post(cmd);
        }
        rect.top() - 4.
    }

    pub(super) fn detail_tabs(&mut self, ui: &mut Ui) {
        if !self.deck.supports_turn_controls() {
            self.inspector_tab = Tab::Details;
            return;
        }
        ui.add_space(6.);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().button_padding = vec2(7., 4.);
            ui.spacing_mut().item_spacing.x = 3.;
            for (label, tab) in [
                ("Details", Tab::Details),
                ("Queue", Tab::Queue),
                ("Goal", Tab::Goal),
                ("Tools", Tab::Tools),
                ("Python", Tab::Python),
                ("Agents", Tab::Agents),
            ] {
                if matches!(tab, Tab::Tools | Tab::Python | Tab::Agents)
                    && self.config.runtime != Runtime::Native
                {
                    continue;
                }
                let selected = self.inspector_tab == tab;
                let hit = if self.details_detached() {
                    let hit = ui.add(Button::selectable(selected, label).corner_radius(1.));
                    if selected {
                        ui.painter().hline(
                            hit.rect.x_range(),
                            hit.rect.bottom(),
                            (1.5, Color32::from_rgb(139, 177, 203)),
                        );
                    }
                    hit
                } else {
                    ui.selectable_label(selected, label)
                };
                self.manager.watch(&format!("{label} tab"), &hit);
                if hit.clicked() && !selected {
                    self.inspector_tab = tab;
                    if tab == Tab::Agents {
                        self.request_agents(None);
                    } else {
                        self.deck.agents.clear();
                    }
                }
            }
        });
        ui.separator();
    }

    pub(super) fn turn_panel(&mut self, ui: &mut Ui) {
        ui.add_space(6.);
        if !self.details_detached() {
            ui.add(Label::new(RichText::new(self.deck.title()).strong()).truncate());
            ui.add_space(8.);
        }
        if self.inspector_tab == Tab::Python {
            return self.continuity_panel(ui);
        }
        if self.inspector_tab == Tab::Agents {
            return self.agents_panel(ui);
        }
        if self.inspector_tab == Tab::Tools {
            return self.tools_panel(ui);
        }
        let available = self.deck.ready() && !self.deck.questions.pending(&self.deck.active);
        let Some(chat) = self.deck.chats.get_mut(&self.deck.active) else {
            return;
        };
        let idle = chat.pending.is_none();
        let state = &mut chat.controls;
        let mut action = None;
        let mut change = None;
        let mut refresh = false;
        if self.inspector_tab == Tab::Goal {
            let editable = idle && state.items.is_empty() && state.ready();
            change = goals(ui, &mut self.manager, &mut chat.goals, available, editable);
        } else {
            let ready = state.ready() && available && !chat.goals.writing();
            ui.heading("Message queue");
            ui.weak("Steering takes priority at the next step. Follow-ups wait for the current response.");
            if state.items.is_empty() {
                ui.add_space(12.);
                ui.label(if state.synced {
                    "No queued messages."
                } else {
                    "Waiting for the queue…"
                });
            }
            for item in &state.items {
                ui.add_space(6.);
                ui.separator();
                let delivery = if item.follow_up { "Follow-up" } else { "Steer" };
                let status = match item.state.as_str() {
                    "parked" => "On hold",
                    "queued" => "Queued",
                    _ => "Starting",
                };
                ui.weak(format!("{delivery} · {status}"));
                ui.add(Label::new(&item.text).wrap());
                ui.push_id(&item.ticket, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        if item.state == "parked"
                            && button(ui, &mut self.manager, "Continue", idle && ready)
                        {
                            action = Some(Action::Continue(item.ticket.clone()));
                        }
                        if item.removable() && button(ui, &mut self.manager, "Remove", ready) {
                            action = Some(Action::Remove(item.ticket.clone()));
                        }
                    })
                });
            }
            if !state.error.is_empty() {
                ui.colored_label(Color32::LIGHT_RED, state.error);
            }
            if state.uncertain() {
                ui.weak("Delivery is uncertain. Check the conversation before resending.");
                if button(ui, &mut self.manager, "Restore as draft", available) {
                    state.restore_uncertain(&mut chat.draft);
                }
            }
        }
        ui.add_space(12.);
        if ui
            .add_enabled(
                available && !chat.goals.waiting(),
                Button::new("Refresh status").small(),
            )
            .clicked()
        {
            refresh = true;
        }
        if let Some(action) = action {
            let cmd = self.deck.turn_action(action);
            self.post(cmd);
        } else if let Some(action) = change {
            let cmd = self.deck.goal_action(action);
            self.post(cmd);
        } else if refresh {
            for cmd in self.deck.refresh_control_state() {
                self.post(Some(cmd))
            }
        }
    }
}

fn goals(
    ui: &mut Ui,
    manager: &mut sidebar::Manager,
    goals: &mut Goals,
    available: bool,
    idle: bool,
) -> Option<Change> {
    let mut change = None;
    let ready = available && goals.synced && !goals.waiting();
    let mut edit = None;
    ui.heading("Chat goal");
    if let Some(g) = &goals.current {
        ui.strong(g.status.label());
        ui.add(Label::new(&g.objective).wrap());
        let used = token_count(g.used);
        if let Some(budget) = g.budget {
            ui.weak(format!("{used} of {} tokens", token_count(budget)));
            ui.add(
                ProgressBar::new((g.used as f32 / budget as f32).min(1.))
                    .fill(GREEN)
                    .desired_height(4.),
            );
        } else {
            ui.weak(format!("{used} tokens used"));
        }
        if !g.reason.is_empty() {
            ui.weak(&g.reason);
        }
        if g.status == Status::Active && !idle {
            ui.weak("Pausing the goal stops future turns. Use Pause above the composer to pause this turn.");
        }
        ui.add_space(6.);
        if goals.editor.is_none() {
            ui.horizontal_wrapped(|ui| {
                if g.status == Status::Active && button(ui, manager, "Pause goal", ready) {
                    change = Some(Change::Pause);
                }
                if matches!(g.status, Status::Paused | Status::Blocked | Status::Usage)
                    && button(ui, manager, "Resume goal", ready && idle)
                {
                    change = Some(Change::Resume);
                }
                for (label, action) in [
                    ("Edit", Change::Edit),
                    ("Replace", Change::Replace),
                    ("Clear", Change::Clear),
                ] {
                    if action == Change::Edit && g.status == Status::Complete {
                        continue;
                    }
                    if button(ui, manager, label, ready && idle) {
                        edit = Some(action);
                    }
                }
            });
        }
    }
    if let Some(action) = edit {
        goals.begin(action)
    }
    if !goals.synced {
        ui.weak("Waiting for the current goal…");
    } else if goals.editor == Some(Change::Clear) {
        ui.label("Clear this goal? Your messages will stay in the chat.");
        ui.horizontal_wrapped(|ui| {
            if button(ui, manager, "Clear goal", ready && idle) {
                change = Some(Change::Clear)
            }
            if button(ui, manager, "Cancel", !goals.waiting()) {
                goals.cancel_edit()
            }
        });
    } else if goals.current.is_none() || goals.editor.is_some() {
        let op = goals.editor.unwrap_or(Change::Submit);
        ui.weak("The agent can continue across turns until it finishes, reaches a limit or you stop it.");
        ui.add_space(6.);
        ui.label("Objective");
        ui.add_enabled_ui(!goals.writing(), |ui| {
            let response = ui.add(
                TextEdit::multiline(&mut goals.objective)
                    .desired_width(f32::INFINITY)
                    .desired_rows(4)
                    .hint_text("What should the agent accomplish?"),
            );
            manager.watch("Objective", &response);
            if op != Change::Edit {
                ui.label("Token budget");
                let response = ui.add(
                    TextEdit::singleline(&mut goals.budget)
                        .hint_text("Optional")
                        .desired_width(f32::INFINITY),
                );
                manager.watch("Budget", &response);
                ui.weak("Checked between requests. The final request may exceed the budget.");
            }
        });
        ui.horizontal_wrapped(|ui| {
            let label = match op {
                Change::Edit => "Save changes",
                Change::Replace => "Replace goal",
                _ => "Start goal",
            };
            if button(
                ui,
                manager,
                label,
                ready && idle && !goals.objective.trim().is_empty(),
            ) {
                change = Some(op);
            }
            if goals.editor.is_some() && button(ui, manager, "Cancel", !goals.waiting()) {
                goals.cancel_edit()
            }
        });
        if !idle {
            ui.weak("Finish this turn and empty the queue before starting a goal.");
        }
    }
    if !goals.error.is_empty() {
        ui.colored_label(Color32::LIGHT_RED, goals.error);
    }
    change
}
