use super::{sidebar::Manager, *};
use crate::console::{Console, Kind, Mode};
use std::time::Instant;

impl Desktop {
    pub(super) fn tick_console(&mut self, ctx: &Context) {
        let visible = self.console.open
            && self.config.runtime == Runtime::Native
            && !self.pinned
            && !self.windows.contains(&self.deck.active)
            && self.dock.visible(Pane::Terminal)
            && !self.list_only
            && !self.settings.open
            && !self.tasks.open
            && self.deck.library.edit.is_none()
            && !self.menu
            && self.computer.pending.is_none()
            && self.reviews.pending.is_none();
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let visible = visible && !self.files.quitting;
        let request = self.console.update(&mut self.deck, visible, Instant::now());
        self.post(request);
        if visible {
            ctx.request_repaint_after(Duration::from_millis(200));
        }
    }

    pub(super) fn console_panel(&mut self, ui: &mut Ui, rect: Rect) {
        let ui = &mut sub(
            ui,
            rect.shrink2(vec2(12., 10.)),
            ("console", &self.deck.active),
        );
        let console = &mut self.console;
        let mut command = None;
        let now = Instant::now();
        let active =
            console.active(&self.deck) && !self.pinned && !self.windows.contains(&self.deck.active);
        if active && console.reviewing_size() {
            let action = resize(ui, &mut self.manager, console, &self.deck, now);
            self.post(action);
            return;
        }
        let enabled = active && !console.writing() && !console.confirming();
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), 22.),
            Layout::right_to_left(Align::Center),
            |ui| {
                let refresh = ui.add_enabled(enabled, Button::new("Refresh").frame(false));
                self.manager.watch("Refresh terminals", &refresh);
                if refresh.clicked() {
                    console.refresh();
                }
                if console.controls() && !console.rows.is_empty() {
                    let new = ui.add_enabled(enabled && console.ready(), Button::new("+ New"));
                    self.manager.watch("New terminal", &new);
                    if new.clicked() {
                        command = console.start(&self.deck, now);
                    }
                }
            },
        );
        if !active || !console.open {
            ui.weak("Waiting for the current chat…");
            return;
        }
        ui.add_space(5.);
        if !console.note.is_empty() {
            ui.colored_label(Color32::LIGHT_YELLOW, console.note);
        }
        if !console.ready() {
            if console.note.is_empty() {
                ui.weak("Checking sessions…");
            }
            return;
        }
        if !console.controls() {
            ui.weak("Read only. This host can’t verify process changes.");
        }
        if console.rows.is_empty() {
            ui.separator();
            ui.add_space(22.);
            ui.vertical_centered(|ui| {
                ui.strong("No sessions in this chat");
                if !console.controls() {
                    return;
                }
                ui.add_space(5.);
                let folder = self
                    .deck
                    .sessions
                    .iter()
                    .find(|s| s.id == self.deck.active)
                    .map(|s| s.root.as_str())
                    .filter(|s| !s.is_empty());
                if let Some(path) = folder {
                    ui.weak("New terminals start in the project folder.");
                    ui.add(Label::new(path).truncate()).on_hover_text(path);
                } else {
                    ui.weak("New terminals start in this chat’s workspace.");
                }
                ui.add_space(10.);
                let create = ui.add_enabled(enabled, Button::new("+ New terminal"));
                self.manager.watch("New terminal", &create);
                if create.clicked() {
                    command = console.start(&self.deck, now);
                }
            });
        } else {
            tabs(ui, &mut self.manager, console);
            let Some(entry) = console.selected() else {
                return;
            };
            let key = entry.key.clone();
            let terminal = key.kind == Kind::Terminal;
            let running = console.controls() && entry.running();
            let cwd = entry.cwd.clone();
            let dimensions = console.dimensions();
            let mut summary = match entry.mode {
                Mode::Pty => "PTY".to_owned(),
                Mode::Pipes => "Pipes".to_owned(),
                Mode::Process => "Process".to_owned(),
            };
            if let Some(code) = entry.code {
                summary.push_str(&format!(" · Exit {code}"));
            } else {
                summary.push_str(&format!(" · {}", entry.state.replace('_', " ")));
            }
            ui.horizontal_wrapped(|ui| {
                ui.label(summary);
                if running && !console.confirming() {
                    if let Some(size) = dimensions {
                        let button = ui
                            .add_enabled(enabled, Button::new("Resize…").small())
                            .on_hover_text(format!("{} columns × {} rows", size.cols, size.rows));
                        self.manager.watch("Review terminal size", &button);
                        if button.clicked() {
                            console.review_resize(now);
                        }
                    }
                    let interrupt = ui.add_enabled(enabled, Button::new("Interrupt").small());
                    self.manager.watch("Interrupt terminal", &interrupt);
                    if interrupt.clicked() {
                        command = console.interrupt(&self.deck, now);
                    }
                    let stop = ui.add_enabled(
                        enabled,
                        Button::new(if terminal { "Close…" } else { "Stop…" }).small(),
                    );
                    self.manager.watch("Review terminal stop", &stop);
                    if stop.clicked() {
                        console.review_stop(now);
                    }
                }
            });
            let folder = std::path::Path::new(&cwd)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(&cwd);
            ui.add(
                Label::new(RichText::new(format!("Folder · {folder}")).small().weak()).truncate(),
            )
            .on_hover_text(&cwd);
            ui.add_space(5.);
            if console.reviewing_size() {
                ui.ctx().request_repaint();
                return;
            }
            if console.confirming() {
                ui.strong(if terminal {
                    "Close this terminal and stop its running command?"
                } else {
                    "Stop this process?"
                });
                ui.horizontal_wrapped(|ui| {
                    let cancel = ui.button("Cancel");
                    self.manager.watch("Cancel terminal stop", &cancel);
                    if cancel.clicked() {
                        console.cancel();
                    }
                    let stop = ui.button(if terminal {
                        "Close terminal"
                    } else {
                        "Stop process"
                    });
                    self.manager.watch("Confirm terminal stop", &stop);
                    if stop.clicked() {
                        command = console.stop(&self.deck, now);
                    }
                });
            }
            let input = terminal && running && !console.confirming();
            let space = ui.available_height() - if input { 76. } else { 12. };
            let size = vec2(ui.available_width(), space.max(44.));
            let rect = ui.allocate_space(size).1;
            ui.painter().rect_filled(rect, 6., INK);
            let log = &mut sub(ui, rect.shrink(8.), ("output", &key));
            let area = ScrollArea::vertical()
                .auto_shrink([false, false])
                .stick_to_bottom(true);
            area.show(log, |ui| {
                if console.output.clipped {
                    ui.weak("Showing recent output");
                }
                if console.output.text.is_empty() {
                    ui.weak(if running {
                        "Waiting for output…"
                    } else {
                        "No output"
                    });
                } else {
                    ui.add(
                        Label::new(RichText::new(&console.output.text).monospace().color(PAPER))
                            .wrap()
                            .selectable(true),
                    );
                }
            });
            if input {
                ui.add_space(4.);
                ui.horizontal(|ui| {
                    let edit = ui.add_enabled(
                        !console.writing(),
                        TextEdit::singleline(&mut *console.line)
                            .id_salt(("input", &key))
                            .font(TextStyle::Monospace)
                            .hint_text("Send one line")
                            .desired_width((ui.available_width() - 68.).max(40.)),
                    );
                    self.manager.watch("Terminal input", &edit);
                    let send = ui.add_enabled(console.can_send(), Button::new("Send"));
                    self.manager.watch("Send terminal line", &send);
                    if send.clicked()
                        || (edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)))
                    {
                        command = console.submit(&self.deck, now);
                    }
                });
                ui.label(
                    RichText::new("Input and output may be saved. Avoid secrets.")
                        .small()
                        .weak(),
                );
            }
        }
        self.post(command);
    }
}

fn resize(
    ui: &mut Ui,
    manager: &mut Manager,
    console: &mut Console,
    deck: &Deck,
    now: Instant,
) -> Option<Value> {
    let row = console.selected()?;
    let title = format!("PID {}  ·  {}", row.pid?, row.label);
    let (before, after) = console.resize_draft()?;
    let mut answer = None;
    ScrollArea::vertical().show(ui, |ui| {
        ui.strong("Resize terminal");
        ui.add(Label::new(&title).truncate()).on_hover_text(title);
        ui.weak(format!(
            "Current size  ·  {} columns × {} rows",
            before.cols, before.rows
        ));
        ui.add_space(5.);
        ui.horizontal_wrapped(|ui| {
            ui.label("Columns");
            let cols = ui.add(DragValue::new(&mut after.cols).range(2..=1000));
            manager.watch("Terminal columns", &cols);
            ui.label("Rows");
            let rows = ui.add(DragValue::new(&mut after.rows).range(1..=500));
            manager.watch("Terminal rows", &rows);
        });
        ui.add_space(4.);
        ui.label("Programs in this terminal may redraw or wrap text differently.");
        ui.horizontal_wrapped(|ui| {
            let back = ui.button("Back");
            let apply = ui.add_enabled(*after != before, Button::new("Resize"));
            manager.watch("Cancel terminal resize", &back);
            manager.watch("Confirm terminal resize", &apply);
            if back.clicked() {
                answer = Some(false);
            } else if apply.clicked() {
                answer = Some(true);
            }
        });
    });
    if answer? {
        console.resize(deck, now)
    } else {
        console.cancel();
        None
    }
}

fn tabs(ui: &mut Ui, manager: &mut Manager, console: &mut Console) {
    let mut choice = None;
    let selected = console.selected().map(|row| &row.key);
    ScrollArea::horizontal().max_height(32.).show(ui, |ui| {
        ui.horizontal(|ui| {
            for (index, row) in console.rows.iter().enumerate() {
                let active = selected == Some(&row.key);
                let kind = if row.key.kind == Kind::Process {
                    "Process"
                } else {
                    "Terminal"
                };
                let title = if row.label.is_empty() {
                    kind
                } else {
                    &row.label
                };
                let label = format!(
                    "{} · {}",
                    title,
                    row.pid
                        .map_or_else(|| (index + 1).to_string(), |pid| pid.to_string())
                );
                let response =
                    ui.add_enabled(!console.writing(), Button::new(label).selected(active));
                manager.watch(&format!("Session {index}"), &response);
                if response.clicked() {
                    choice = Some(row.key.clone());
                }
                let mut details = format!("{kind} · {}\n{}", row.state, row.cwd);
                if row.key.kind == Kind::Terminal
                    && row
                        .key
                        .id
                        .strip_prefix("term_")
                        .is_some_and(|id| crate::local_models::hex(id, 32))
                {
                    details.push('\n');
                    details.push_str(&row.key.id);
                }
                response.on_hover_text(details);
            }
        });
    });
    if let Some(key) = choice {
        console.select(&key);
    }
    ui.separator();
}
