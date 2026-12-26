use super::*;
use crate::automations::{Action, Automations, DAYS, Editor, FREQUENCIES, Review, Task};
use std::time::{SystemTime, UNIX_EPOCH};

mod summary;

#[cfg(test)]
#[path = "automation_tests.rs"]
mod tests;

const WARNING: Color32 = Color32::from_rgb(252, 175, 154);

fn primary(text: &str) -> Button<'_> {
    Button::new(RichText::new(text).color(INK).strong()).fill(PAPER)
}

fn small(text: impl Into<String>) -> RichText {
    RichText::new(text).size(12.).color(MUTED)
}

fn choose(ui: &mut Ui, label: &str, value: &mut String, choices: &[(&str, &str)]) {
    let title = choices
        .iter()
        .find(|(id, _)| *id == value)
        .map_or("Select", |(_, text)| *text);
    ComboBox::from_id_salt(label)
        .selected_text(title)
        .width(106.)
        .show_ui(ui, |ui| {
            for &(id, text) in choices {
                if ui.selectable_label(*value == id, text).clicked() {
                    *value = id.into();
                }
            }
        });
}

fn age(finished: f64) -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .saturating_sub(finished as u64);
    match seconds {
        _ if finished <= 0. => String::new(),
        0..60 => "Just now".into(),
        60..3600 => format!("{} min ago", seconds / 60),
        3600..86400 => format!("{} h ago", seconds / 3600),
        _ => format!("{} d ago", seconds / 86400),
    }
}

fn result(status: &str) -> (&'static str, Color32) {
    match status {
        "ok" | "succeeded" => ("Completed", GREEN),
        "skipped" => ("Skipped", MUTED),
        "cancelled" => ("Cancelled", MUTED),
        "interrupted" | "unknown_effect" => ("Interrupted", WARNING),
        "failed" | "error" => ("Failed", WARNING),
        _ => ("Unknown", MUTED),
    }
}

fn history(ui: &mut Ui, tasks: &Automations) {
    if !tasks.busy() && tasks.error.is_empty() {
        if tasks.runs.is_empty() {
            ui.weak("Completed runs will appear here.");
        } else if let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) {
            ui.label(small(summary::recent(&tasks.runs, now.as_secs_f64())));
            ui.separator();
        }
    }
    for run in &tasks.runs {
        let title = tasks
            .tasks
            .iter()
            .find(|t| t.id == run.task)
            .map_or("Deleted automation", |t| t.fields.name.as_str());
        let (text, color) = result(&run.status);
        ui.horizontal_wrapped(|ui| {
            ui.strong(title);
            ui.colored_label(color, text);
            ui.label(small(age(run.finished)));
        });
        if !run.summary.is_empty() {
            ui.label(&run.summary);
        }
        ui.separator();
    }
}

impl sidebar::Manager {
    fn editor(&mut self, ui: &mut Ui, editor: &mut Editor) {
        let f = &mut editor.fields;
        ui.label("Name");
        let name = ui.add(
            TextEdit::singleline(&mut f.name)
                .hint_text("Weekly project summary")
                .desired_width(f32::INFINITY),
        );
        self.watch("Automation name", &name);
        ui.add_space(5.);
        ui.label("Instructions");
        let prompt = ui.add(
            TextEdit::multiline(&mut f.prompt)
                .desired_rows(4)
                .hint_text("Describe the work to do on each run…")
                .desired_width(f32::INFINITY),
        );
        self.watch("Instructions", &prompt);
        ui.add_space(5.);
        if let Some(event) = editor
            .original
            .as_ref()
            .filter(|t| t.fields.frequency == "webhook")
        {
            ui.label("Event · Webhook");
            ui.label(small(if event.enabled {
                "The webhook stays enabled. Future requests will use the saved instructions."
            } else {
                "The webhook stays paused."
            }));
            ui.label(small(
                "Saving preserves the webhook URL, trigger settings and model.",
            ));
        } else {
            self.schedule(ui, f);
        }
        ui.add_space(5.);
        ui.separator();
        if editor.model.is_empty() {
            ui.colored_label(WARNING, "Choose a model in your chat before scheduling.");
        } else {
            ui.label(small(format!("Model   {}", editor.model)));
        }
        if editor.original.is_none() {
            ui.checkbox(&mut editor.enable, "Enable this schedule when saved");
        }
        ui.label(small("Automations run with your account permissions and can use tools without prompting you."));
    }

    fn schedule(&mut self, ui: &mut Ui, f: &mut crate::automations::Fields) {
        ui.label("Schedule");
        ui.horizontal_wrapped(|ui| {
            choose(ui, "Frequency", &mut f.frequency, &FREQUENCIES);
            if f.frequency == "weekly" {
                choose(ui, "Day", &mut f.day, &DAYS);
            }
            match f.frequency.as_str() {
                "cron" => {
                    ui.add(
                        TextEdit::singleline(&mut f.cron)
                            .desired_width(193.)
                            .hint_text("0 9 * * 1-5"),
                    );
                    ui.label(small("Local time"));
                }
                "interval" => {
                    ui.add(TextEdit::singleline(&mut f.seconds).desired_width(86.));
                    ui.label(small("Seconds · minimum 60"));
                }
                _ => {
                    let time = ui.add(
                        TextEdit::singleline(&mut f.time)
                            .desired_width(58.)
                            .hint_text("09:00"),
                    );
                    self.watch("Time", &time);
                    ui.label(small("Local time · 24-hour clock"));
                }
            }
        });
        if let Some(when) = crate::automations::calendar::preview(f) {
            ui.label(small(format!("Next local time · {when}")))
                .on_hover_text("Schedule preview only. Paused automations do not run.");
        }
        ui.checkbox(&mut f.skip, "Skip missed runs");
        if !f.skip {
            ui.label(small(
                "When the app reopens, catch up on the most recent missed run.",
            ));
        }
    }

    fn toolbar(&mut self, ui: &mut Ui, tasks: &mut Automations, deck: &Deck, trial: bool) {
        if trial {
            ui.label("Trial profile · Schedules are read-only. Background jobs are paused.");
        }
        ui.add_enabled_ui(!tasks.busy() && deck.epoch > 0, |ui| {
            ui.horizontal_wrapped(|ui| {
                for (history, label) in [(false, "Schedules"), (true, "Run history")] {
                    let tab = ui.selectable_label(tasks.history == history, label);
                    self.watch(label, &tab);
                    if tab.clicked() && tasks.history != history {
                        tasks.history = history;
                        tasks.refresh();
                    }
                }
                if ui.button("Refresh").clicked() {
                    tasks.refresh();
                }
                if !trial {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let new =
                            ui.add_enabled(deck.ready() && tasks.loaded, primary("New automation"));
                        self.watch("New automation", &new);
                        if new.clicked() {
                            tasks.history = false;
                            tasks.edit(None, deck);
                        }
                    });
                }
            });
        });
        ui.separator();
    }

    fn list(
        &mut self,
        ui: &mut Ui,
        tasks: &mut Automations,
        deck: &Deck,
        trial: bool,
    ) -> Option<String> {
        if !tasks.loaded {
            return None;
        }
        if tasks.tasks.is_empty() {
            if trial {
                ui.weak("No saved schedules in this profile.");
                return None;
            }
            ui.add_space(33.);
            ui.vertical_centered(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(32., 32.), Sense::hover());
                ui.painter().rect_filled(r, 0., EDGE);
                symbol(ui.painter(), r.center(), Icon::Clock, PAPER);
                ui.strong("No automations yet");
                ui.label(small("Schedule a recurring task with this chat’s model."));
            });
            ui.add_space(37.);
            return None;
        }
        let mut review = None;
        let mut edit = None;
        let mut confirm = None;
        let filter = summary::filters(ui, &tasks.tasks, deck.epoch, trial);
        let mut shown = 0;
        for task in tasks.tasks.iter().filter(|task| filter.includes(task)) {
            shown += 1;
            ui.push_id(&task.id, |ui| {
                let (status, color) = if trial {
                    (
                        if task.enabled {
                            "Saved as enabled"
                        } else {
                            "Saved as paused"
                        },
                        MUTED,
                    )
                } else if task.busy {
                    ("Running", GREEN)
                } else if task.invalid {
                    ("Check schedule", WARNING)
                } else if task.enabled {
                    ("Enabled", GREEN)
                } else {
                    ("Paused", MUTED)
                };
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.colored_label(color, RichText::new(status).size(12.));
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.add(
                                Label::new(RichText::new(&task.fields.name).size(15.).strong())
                                    .truncate(),
                            );
                        });
                    });
                });
                ui.horizontal_wrapped(|ui| {
                    ui.label(small(&task.schedule));
                    if let Some(latest) = &tasks.latest {
                        if let Some((status, at)) = latest.get(&task.id) {
                            let (text, color) = result(status);
                            ui.label(small(format!("· Last result · {text} · {}", age(*at))).color(color));
                        } else {
                            ui.label(small("· No saved result"));
                        }
                    } else {
                        ui.label(small("· Last result unavailable"));
                    }
                    if !task.model.is_empty() {
                        ui.label(small(format!("· {}", task.model)));
                    }
                });
                ui.add(Label::new(&task.fields.prompt).truncate());
                if trial {
                    if task.invalid {
                        ui.colored_label(WARNING, "Invalid schedule");
                    }
                    if task.needs_review {
                        ui.label(small("The tool category needs review outside the trial."));
                    }
                } else if task.needs_review {
                    ui.horizontal_wrapped(|ui| {
                        let button =
                            ui.add_enabled(task.can_review(), Button::new("Review category…"));
                        self.watch("Review category", &button);
                        if button.clicked() {
                            review = Some(task.id.clone());
                        }
                        ui.label(small(if task.can_review() {
                            "Python changed the tool category."
                        } else {
                            "Wait for pending work to stop, then refresh."
                        }));
                    });
                }
                if !trial && !task.editable(deck) {
                    ui.label(small("This task could not be verified. Refresh the list before changing or running it."));
                } else if !trial && task.fields.supported() {
                    ui.horizontal_wrapped(|ui| {
                        let button = ui.button("Edit");
                        self.watch("Edit automation", &button);
                        if button.clicked() {
                            edit = Some(task.clone());
                        }
                        let toggle = if task.enabled {
                            Action::Pause
                        } else {
                            Action::Resume
                        };
                        for action in [toggle, Action::Run, Action::Remove] {
                            let enabled = match action {
                                Action::Run => {
                                    !task.needs_review
                                        && !task.busy
                                        && !task.model.is_empty()
                                        && !tasks.has_receipt(&task.id)
                                }
                                Action::Resume => {
                                    !task.needs_review && !task.invalid && !task.model.is_empty()
                                }
                                _ => true,
                            };
                            let label =
                                RichText::new(action.label()).color(if action == Action::Remove {
                                    WARNING
                                } else {
                                    PAPER
                                });
                            let button = ui.add_enabled(enabled, Button::new(label));
                            self.watch(action.label(), &button);
                            if button.clicked() {
                                confirm = Some((action, task.clone()));
                            }
                        }
                    });
                } else if !trial && task.can_edit_webhook(deck) {
                    let button = ui.button("Edit instructions");
                    self.watch("Edit automation", &button);
                    if button.clicked() {
                        edit = Some(task.clone());
                    }
                } else if !trial {
                    ui.label(small("This trigger is read-only here."));
                }
                ui.add_space(6.);
                ui.separator();
                ui.add_space(4.);
            });
        }
        if shown == 0 {
            ui.weak("No matching automations. Choose All to see every saved task.");
        }
        if let Some(item) = edit {
            tasks.edit(Some(item), deck);
        }
        if let Some(action) = confirm {
            tasks.cancel();
            tasks.confirm = Some(action);
        }
        review
    }
}

fn worker_review(ui: &mut Ui, review: &Review) {
    let task = &review.task;
    ui.strong(&task.fields.name);
    ui.label(small(format!(
        "Task {}   ·   {}   ·   {}",
        task.id, task.schedule, task.model
    )));
    let Some(preview) = &review.preview else {
        return;
    };
    ui.add_space(8.);
    ui.separator();
    Grid::new("worker-categories")
        .num_columns(3)
        .min_col_width((ui.available_width() - 46.) / 3.)
        .spacing(vec2(16., 6.))
        .show(ui, |ui| {
            for title in ["Assignment", "Category", "Revision"] {
                ui.label(small(title));
            }
            ui.end_row();
            for (i, (name, category, revision)) in preview.rows.iter().enumerate() {
                if i == 2 {
                    ui.strong(*name);
                    ui.strong(*category);
                } else {
                    ui.label(*name);
                    ui.label(*category);
                }
                ui.monospace(revision.to_string());
                ui.end_row();
            }
        });
    ui.separator();
    ui.add_space(6.);
    ui.label(if preview.native {
        "Keep the current Rust category and revoke earlier tool grants for this task."
    } else {
        "Use the category and revision currently saved in Python for this task."
    });
    ui.label("The task stays paused. Approval leaves Python settings unchanged.");
    let seconds = preview.remaining().as_millis().div_ceil(1000);
    ui.label(small(format!("Review expires in {seconds} s")));
}

fn run_receipts(ui: &mut Ui, tasks: &mut Automations, online: bool) -> Option<String> {
    let mut check = None;
    let mut dismiss = None;
    for (index, row) in tasks.receipts.iter().enumerate() {
        let name = tasks
            .tasks
            .iter()
            .find(|task| task.id == row.id)
            .map(|task| task.fields.name.as_str())
            .unwrap_or_default();
        ui.horizontal_wrapped(|ui| {
            ui.strong("Manual run");
            if !name.is_empty() {
                ui.label(name);
            }
            ui.monospace(&row.id);
        });
        ui.label(row.message);
        ui.horizontal_wrapped(|ui| {
            if row.unresolved() {
                if ui.add_enabled(online, Button::new("Check run")).clicked() {
                    check = Some(row.id.clone());
                }
                ui.weak("Checks the receipt without running again.");
            }
            if ui
                .button("Dismiss")
                .on_hover_text("Forget this receipt. The run is unaffected.")
                .clicked()
            {
                dismiss = Some(index);
            }
        });
        ui.separator();
    }
    if let Some(i) = dismiss {
        tasks.receipts.remove(i);
    }
    check
}

fn panel_title(tasks: &Automations) -> &'static str {
    if tasks.review.is_some() {
        "Review tool category"
    } else if let Some(editor) = &tasks.editor {
        if editor.original.is_none() {
            "New automation"
        } else {
            "Edit automation"
        }
    } else if let Some((op, _)) = &tasks.confirm {
        op.label()
    } else {
        "Automations"
    }
}

fn body_heading(ui: &mut Ui, title: &str, detached: bool) {
    if !detached || !cfg!(target_os = "macos") {
        ui.heading(title);
    }
}

fn confirmation(ui: &mut Ui, action: Action, task: &Task) {
    ui.strong(&task.fields.name);
    ui.label(small(format!("{}   ·   {}", task.schedule, task.model)));
    ui.label(&task.fields.prompt);
    ui.add_space(9.);
    ui.label(match action {
        Action::Run=>"Run once now with your account permissions, including tool access. The schedule stays unchanged.",
        Action::Pause=>"Pause future runs and request cancellation of pending work. Completed changes will remain.",
        Action::Resume=>"Enable automatic runs with your account permissions, including tool access. Missed runs follow the saved schedule policy.",
        Action::Remove=>"Delete this automation and cancel pending work. This cannot be undone.",
    });
}

impl Desktop {
    pub(super) fn automations(&mut self, ctx: &Context) {
        let t = &mut self.tasks;
        if self.pinned || !t.visible() {
            return;
        }
        let window_id = ViewportId::from_hash_of("automations utility");
        let detached = t.window.is_some();
        let mut focus = false;
        if let Some(window) = &mut t.window {
            let present = ctx.input(|input| input.raw.viewports.contains_key(&window_id));
            if ctx.embed_viewports() || (window.listed && !present) {
                t.dock();
                ctx.request_repaint();
                return;
            }
            window.listed |= present;
            focus = std::mem::take(&mut window.focus);
        }
        let online = self.deck.epoch > 0;
        let trial = self.trial_profile;
        let editing = t.editor.is_some() || t.confirm.is_some() || t.review.is_some();
        if trial && editing {
            t.cancel();
        }
        let title = panel_title(t);
        let detail = !trial && editing;
        let mut review = None;
        let mut check = None;
        let mut submit = false;
        let mut close = false;
        let mut cancel = false;
        let mut toggle_window = false;
        let mut contents = |ui: &mut Ui| {
            let ctx = ui.ctx().clone();
            if !detached {
                ui.set_width((ctx.content_rect().width() - 78.).clamp(280., 574.));
                ui.set_max_height(ctx.content_rect().height() - 72.);
            }
            ui.horizontal(|ui| {
                body_heading(ui, title, detached);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if !detail {
                        let button = ui.add(Button::new("Close").frame(false));
                        self.manager.watch("Close automations", &button);
                        close = button.clicked();
                    }
                    if !ctx.embed_viewports() {
                        let (label, title) = if detached {
                            ("Dock", "Return Automations to the main window")
                        } else {
                            ("Pop out", "Open Automations in its own window")
                        };
                        let button = ui.add(Button::new(label).frame(false)).on_hover_text(title);
                        self.manager.watch(title, &button);
                        toggle_window = button.clicked();
                    }
                });
            });
            ui.add_space(6.);
            let waiting = t.busy();
            if !detail {
                self.manager.toolbar(ui, t, &self.deck, trial);
            }
            let limit = if detached {
                (ui.available_height() - 92.).max(100.)
            } else {
                (ctx.content_rect().height() - 224.).clamp(140., 466.)
            };
            ScrollArea::vertical()
                .id_salt(("schedule-scroll", detail, t.history, t.receipts.len()))
                .max_height(limit)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.add_enabled_ui(!waiting, |ui| {
                        if !detail && !t.history {
                            check = run_receipts(ui, t, online);
                        }
                        if let Some(e) = &mut t.editor {
                            self.manager.editor(ui, e);
                        } else if let Some((op, task)) = &t.confirm {
                            confirmation(ui, *op, task);
                        } else if let Some(current) = &t.review {
                            worker_review(ui, current);
                        } else if t.history {
                            history(ui, t);
                        } else {
                            review = self.manager.list(ui, t, &self.deck, trial);
                        }
                    });
                });
            if !online {
                ui.colored_label(WARNING, "Offline. Reconnecting…");
            } else if waiting {
                ui.label(small("Waiting for the host…"));
            } else if !t.error.is_empty() {
                ui.colored_label(WARNING, t.error);
            } else if !t.notice.is_empty() {
                ui.label(small(t.notice));
            }
            if detail {
                ui.add_space(6.);
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let label = t.confirm.as_ref().map_or_else(
                            || {
                                if t.review.is_some() {
                                    "Confirm category"
                                } else if t
                                    .editor
                                    .as_ref()
                                    .is_some_and(|e| e.original.is_none() && !e.enable)
                                {
                                    "Save paused"
                                } else {
                                    "Save"
                                }
                            },
                            |(action, _)| action.label(),
                        );
                        let save = ui.add_enabled(
                            online && !waiting && t.loaded && t.can_confirm(&self.deck),
                            primary(label),
                        );
                        self.manager.watch("Confirm automation", &save);
                        submit = save.clicked();
                        let cancel_button = ui.add_enabled(!waiting, Button::new("Cancel"));
                        self.manager.watch("Cancel automation", &cancel_button);
                        cancel = cancel_button.clicked();
                    });
                });
            }
        };
        let mut dock = false;
        let mut quit = false;
        let dismiss = if detached {
            let builder = crate::ui::windows::utility_viewport(
                ViewportBuilder::default()
                    .with_title("Automations · VARIANT-1")
                    .with_inner_size([680., 620.])
                    .with_min_inner_size([460., 390.]),
            );
            ctx.show_viewport_immediate(window_id, builder, |ui, class| {
                if class != ViewportClass::Immediate {
                    dock = true;
                    return false;
                }
                let view = ui.ctx().clone();
                let requested = view.input(|input| input.viewport().close_requested());
                if requested {
                    view.send_viewport_cmd(ViewportCommand::CancelClose);
                }
                if view.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::Q)) {
                    quit = true;
                    return false;
                }
                if requested
                    || view.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::W))
                {
                    dock = detail;
                    return true;
                }
                if focus {
                    view.send_viewport_cmd(ViewportCommand::Minimized(false));
                    view.send_viewport_cmd(ViewportCommand::Focus);
                }
                ui.painter().rect_filled(ui.max_rect(), 0., PANEL);
                crate::ui::windows::utility_title(ui, title);
                Frame::new().inner_margin(18).show(ui, &mut contents);
                !Popup::is_any_open(&view)
                    && view.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape))
            })
        } else {
            Modal::new(Id::unique("automations-dialog"))
                .frame(Frame::new().fill(PANEL).inner_margin(20).stroke((1., EDGE)))
                .show(ctx, contents)
                .should_close()
        };
        if quit {
            self.request_exit(ctx);
            ctx.request_repaint_of(ViewportId::ROOT);
        } else if dock || toggle_window {
            if detached {
                t.dock();
            } else {
                t.detach();
            }
            ctx.request_repaint_of(ViewportId::ROOT);
        } else if close || (!detail && dismiss) {
            t.close();
            ctx.request_repaint_of(ViewportId::ROOT);
        } else if cancel || ((t.confirm.is_some() || t.review.is_some()) && !t.busy() && dismiss) {
            t.cancel();
        } else if let Some(id) = check {
            let cmd = t.check_run(&id, &self.deck);
            self.post(cmd);
        } else if let Some(id) = review {
            let cmd = t.review_worker(&id, self.deck.epoch);
            self.post(cmd);
        } else if submit {
            let cmd = t.submit(&self.deck);
            self.post(cmd);
        }
    }
}
