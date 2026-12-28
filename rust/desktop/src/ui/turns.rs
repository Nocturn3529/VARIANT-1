use super::*;
use crate::deck::turns::Action;
use crate::goals::{Action as Change, Goals, Status};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Control {
    Usage,
    Queue,
    Goal,
    Tools,
    Agents,
}

impl Control {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Usage => "Context usage",
            Self::Queue => "Message queue",
            Self::Goal => "Chat goal",
            Self::Tools => "Tool catalog",
            Self::Agents => "Agents",
        }
    }
}

fn button(ui: &mut Ui, manager: &mut sidebar::Manager, label: &str, enabled: bool) -> bool {
    let response = ui.add_enabled(enabled, Button::new(label));
    manager.watch(label, &response);
    response.clicked()
}

fn delivery_tabs(
    ui: &mut Ui,
    manager: &mut sidebar::Manager,
    delivery: &mut composer::Delivery,
    ready: bool,
    compact: bool,
) {
    let width = (ui.available_width() - 102.).clamp(126., if compact { 170. } else { 248. });
    let (bar, _) =
        ui.allocate_exact_size(vec2(width, if compact { 39. } else { 27. }), Sense::hover());
    let p = ui.painter();
    p.rect(bar, 0., PANEL, (1., EDGE), StrokeKind::Inside);
    let half = width / 2.;
    let enabled = ready && ui.is_enabled();
    for (queue, label, timing, description) in [
        (
            false,
            "Steer",
            "Next step",
            "Guide the current turn at its next step",
        ),
        (
            true,
            "Queue",
            "After reply",
            "Send a follow-up after the current reply",
        ),
    ] {
        let r = Rect::from_min_size(
            if queue { bar.center_top() } else { bar.min },
            vec2(half, bar.height()),
        );
        let response = ui.interact(
            r,
            ui.make_persistent_id(("delivery", queue)),
            if enabled {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        let selected = delivery.queued == queue;
        response.widget_info(|| {
            WidgetInfo::selected(Role::Tab, enabled, selected, format!("{label} · {timing}"))
        });
        if selected || response.has_focus() || (enabled && response.hovered()) {
            p.rect_filled(r.shrink(1.), 0., if selected { RAISED } else { SOFT_LINE });
        }
        let text = if enabled && selected {
            PAPER
        } else if enabled {
            SECONDARY
        } else {
            MUTED
        };
        p.text(
            r.center()
                + if compact {
                    vec2(0., -7.)
                } else {
                    vec2(-29., 0.)
                },
            Align2::CENTER_CENTER,
            label,
            if selected {
                semibold(12.5)
            } else {
                FontId::proportional(12.5)
            },
            text,
        );
        p.text(
            r.center() + if compact { vec2(0., 8.) } else { vec2(21., 0.) },
            Align2::CENTER_CENTER,
            timing,
            FontId::proportional(10.5),
            if selected && enabled {
                SECONDARY
            } else {
                MUTED
            },
        );
        if enabled {
            manager.watch(label, &response);
        }
        if response
            .on_hover_text(description)
            .on_hover_cursor(CursorIcon::PointingHand)
            .clicked()
            && enabled
        {
            delivery.queued = queue;
            delivery.focus_draft = true;
        }
    }
    let selected = if settings::reduced_motion(ui.ctx()) {
        if delivery.queued { 1. } else { 0. }
    } else {
        ui.ctx().animate_bool_with_time(
            ui.make_persistent_id("delivery line"),
            delivery.queued,
            0.12,
        )
    };
    let line = Rect::from_min_size(
        bar.left_bottom() + vec2(half * selected + 1., -2.),
        vec2(half - 2., 2.),
    );
    p.rect_filled(line, 0., if enabled { GREEN } else { MUTED });
}

impl Desktop {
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
        let held = controls
            .items
            .iter()
            .filter(|i| i.state == "parked")
            .count();
        let uncertain = controls.pending_text().is_some()
            || controls.resuming()
            || !controls.synced && !controls.error.is_empty();
        let goal = chat.goals.current.as_ref();
        let agents = self.deck.agent_count();
        let processes = if self.console.active(&self.deck) && self.console.ready() {
            self.console
                .rows
                .iter()
                .filter(|r| r.key.kind == crate::console::Kind::Process && r.live())
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        if !active
            && count == 0
            && goal.is_none()
            && !uncertain
            && processes.is_empty()
            && agents.unwrap_or_default() == 0
        {
            return top;
        }
        let narrow = active && composer.width() < 540.;
        let rect = Rect::from_min_max(
            pos2(composer.left(), top - if narrow { 42. } else { 30. }),
            pos2(composer.right(), top),
        );
        let mut row = sub(ui, rect, ("turn-strip", &self.deck.active));
        let mut action = None;
        let mut control = None;
        let mut terminal = false;
        let mut process = None;
        let ready = self.deck.ready() && controls.ready() && !chat.goals.writing();
        row.spacing_mut().button_padding = vec2(7., 4.);
        row.spacing_mut().item_spacing.x = 5.;
        row.horizontal_centered(|row| {
            if active {
                let running = controls.pause == Pause::Running;
                let title = if running { "Pause" } else { "Resume" };
                if button(row, &mut self.manager, title, ready) {
                    action = Some(if running {
                        Action::Pause
                    } else {
                        Action::Resume
                    });
                }
                delivery_tabs(
                    row,
                    &mut self.manager,
                    &mut self.compose.delivery,
                    ready,
                    narrow,
                );
            }
            let compact = row.available_width() < 187.;
            if (self.pinned || !compact) && (count > 0 || uncertain || active) {
                let title = format!("Queue · {count}");
                let label = if uncertain && controls.checking() {
                    "Checking…".into()
                } else if uncertain {
                    "Check".into()
                } else if held != 0 {
                    format!("On hold {held}")
                } else {
                    format!("Pending {count}")
                };
                let pending = row.add(
                    Button::new(RichText::new(label).monospace().size(11.))
                        .frame(false)
                        .truncate(),
                );
                self.manager.watch(&title, &pending);
                if pending.on_hover_text("Open the message queue").clicked() {
                    control = Some(Control::Queue)
                }
            }
            if self.pinned {
                if let Some(g) = goal
                    && row.available_width() > 145.
                {
                    let title = format!("Goal · {}", g.status.label());
                    if button(row, &mut self.manager, &title, true) {
                        control = Some(Control::Goal);
                    }
                }
                return;
            }
            let title = if compact {
                format!("Work · {count}")
            } else if let Some(agents) = agents {
                format!("Agents · {agents}")
            } else {
                "Activity".to_string()
            };
            row.menu_button(title, |ui| {
                ui.set_max_width(300.);
                if ui.button(format!("Message queue · {count}")).clicked() {
                    control = Some(Control::Queue);
                    ui.close();
                }
                if ui.button("Chat goal").clicked() {
                    control = Some(Control::Goal);
                    ui.close();
                }
                let label = agents.map_or_else(
                    || "Inspect agents".to_string(),
                    |n| format!("Inspect agents · {n} active at last check"),
                );
                if ui.button(label).clicked() {
                    control = Some(Control::Agents);
                    ui.close();
                }
                ui.separator();
                for entry in processes.iter().take(8) {
                    if ui
                        .add(Button::new(format!("Process · {}", entry.label)).truncate())
                        .clicked()
                    {
                        process = Some(entry.key.clone());
                        terminal = true;
                        ui.close();
                    }
                }
                if ui.button("Background processes in Terminal").clicked() {
                    terminal = true;
                    ui.close();
                }
            });
            if let Some(g) = goal
                && row.available_width() > 145.
            {
                let title = format!("Goal · {}", g.status.label());
                let current = row.button(&title);
                self.manager.watch("Current goal", &current);
                if current.clicked() {
                    control = Some(Control::Goal)
                }
                if row.available_width() > 75. {
                    row.add(Label::new(RichText::new(&g.objective).weak()).truncate());
                }
            }
        });
        if terminal {
            if !self.dock.visible(Pane::Terminal) {
                self.toggle_pane(Pane::Terminal);
            } else {
                self.dock.reveal(Pane::Terminal);
            }
            if let Some(key) = process
                && self.console.active(&self.deck)
            {
                self.console.select(&key);
            }
        }
        if let Some(kind) = control {
            if self.pinned {
                self.inspect_window(kind);
            } else {
                self.open_control(kind);
            }
        }
        if let Some(action) = action {
            let cmd = self.deck.turn_action(action);
            self.post(cmd);
        }
        rect.top() - 4.
    }

    pub(super) fn turn_panel(&mut self, ui: &mut Ui, control: Control) {
        match control {
            Control::Usage => return self.context_usage(ui),
            Control::Tools => return self.tools_panel(ui),
            Control::Agents => return self.agents_panel(ui),
            Control::Goal | Control::Queue => (),
        }
        let available = self.deck.ready() && !self.deck.questions.pending(&self.deck.active);
        let catalog_ready =
            !self.pinned && crate::tool_catalog::available(&self.deck) && !self.trial_profile;
        let Some(chat) = self.deck.chats.get_mut(&self.deck.active) else {
            return;
        };
        let idle = chat.pending.is_none();
        let state = &mut chat.controls;
        let mut action = None;
        let mut change = None;
        let mut refresh = false;
        let mut open_tools = false;
        if control == Control::Goal {
            let editable = idle && state.items.is_empty() && state.ready();
            change = goals(
                ui,
                &mut self.manager,
                &mut chat.goals,
                available,
                editable,
                self.pinned,
            );
        } else {
            let ready = state.ready() && available && !chat.goals.writing();
            ui.weak("Steer takes priority at the next step. Queue waits until after the reply.");
            if let Some(text) = state.pending_text() {
                ui.add_space(5.);
                ui.strong(if state.uncertain() {
                    "Delivery unconfirmed"
                } else {
                    "Checking delivery…"
                });
                ui.add(Label::new(text).truncate());
                ui.weak("Status checks use the original ticket. The message won’t be sent again.");
            } else if state.resuming() {
                ui.strong("Continuation unconfirmed");
                ui.weak("Refresh status to check the held message. Continue won’t run again automatically.");
            }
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
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(delivery.to_uppercase())
                            .monospace()
                            .size(11.)
                            .color(SECONDARY),
                    );
                    ui.label(RichText::new(status).size(12.).color(MUTED));
                });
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
                if self.pinned && !state.items.is_empty() {
                    ui.weak("Dock this chat to review tools or change models.");
                }
            }
            if catalog_ready && !state.items.is_empty() {
                open_tools = button(ui, &mut self.manager, "Review tools", true);
            }
            if state.uncertain() {
                ui.weak("Delivery is uncertain. Check the conversation before resending.");
                if button(ui, &mut self.manager, "Restore as draft", available) {
                    state.restore_uncertain(&mut chat.draft);
                }
            }
        }
        ui.add_space(12.);
        let can_refresh = if control == Control::Queue {
            !state.checking()
        } else {
            !chat.goals.waiting()
        };
        if button(
            ui,
            &mut self.manager,
            "Refresh status",
            available && can_refresh,
        ) {
            refresh = true;
        }
        if let Some(action) = action {
            let cmd = self.deck.turn_action(action);
            self.post(cmd);
        } else if let Some(action) = change {
            let cmd = self.deck.goal_action(action);
            self.post(cmd);
        } else if open_tools {
            self.open_control(Control::Tools);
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
    read_only: bool,
) -> Option<Change> {
    let mut change = None;
    let ready = available && goals.synced && !goals.waiting();
    let mut edit = None;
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
        if !read_only && g.status == Status::Active && !idle {
            ui.weak("Pausing the goal stops future turns. Use Pause above the composer to pause this turn.");
        }
        ui.add_space(6.);
        if !read_only && goals.editor.is_none() {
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
    if read_only {
        if goals.waiting() {
            ui.weak("Checking the current goal…");
        } else if !goals.error.is_empty() {
            ui.colored_label(Color32::LIGHT_RED, goals.error);
        } else if goals.synced && goals.current.is_none() {
            ui.weak("This chat has no goal.");
        }
        ui.weak("Dock this chat to manage its goal.");
        return None;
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
