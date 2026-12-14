use super::*;
use form::{Binding, Transport};

fn button(ui: &mut Ui, m: &mut sidebar::Manager, label: &str, enabled: bool) -> bool {
    let response = ui.add_enabled(enabled, Button::new(label));
    m.watch(label, &response);
    response.clicked()
}
fn edit(ui: &mut Ui, m: &mut sidebar::Manager, text: &mut String, name: &str, limit: usize) {
    let r = ui.add(
        TextEdit::singleline(text)
            .hint_text(name)
            .char_limit(limit)
            .desired_width(f32::INFINITY),
    );
    m.watch(name, &r);
}
fn secret(ui: &mut Ui, field: &mut form::Secret) -> Response {
    let mut output = TextEdit::singleline(&mut *field.value)
        .password(true)
        .char_limit(8192)
        .desired_width(f32::INFINITY)
        .hint_text("Enter credential")
        .show(ui);
    output.state.clear_undoer();
    output.response.response
}
fn review(ui: &mut Ui, check: &mut Check, m: &mut sidebar::Manager) -> (bool, bool) {
    ui.strong("Review server");
    ui.add(Label::new(RichText::new(&check.server).monospace()).wrap());
    let (submit, ready) = match &mut check.review {
        Review::Connect(plan) => {
            let spec = &plan.spec;
            if let Some(argv) = spec["command"].as_array() {
                ui.label("This program runs with your account permissions.");
                for (i, arg) in argv.iter().enumerate() {
                    ui.monospace(format!("{i}  {arg}"));
                }
            } else {
                ui.label(if spec["transport"] == "sse" {
                    "Server-sent events"
                } else {
                    "Streamable HTTP"
                });
                ui.monospace(spec["url"].as_str().unwrap_or_default());
            }
            ui.weak("Connecting saves or replaces this server configuration for the profile. This connection belongs to the current chat.");
            if !plan.secrets.is_empty() {
                ui.label(
                    "Only this connection gets these credentials. Enter them again to reconnect.",
                );
                for field in &mut plan.secrets {
                    let label = if field.prefix.is_empty() {
                        field.name.clone()
                    } else {
                        format!("{} · {}", field.name, field.prefix.trim())
                    };
                    ui.monospace(label);
                    let response = ui
                        .push_id((&plan.digest, field.key.clone()), |ui| secret(ui, field))
                        .inner;
                    m.watch("MCP credential", &response);
                }
            }
            ("Connect", plan.filled())
        }
        Review::Disconnect => {
            ui.label("Close this chat’s connection and release its credentials? The server configuration stays in this profile.");
            ("Disconnect server", true)
        }
        Review::Remove => {
            ui.label("Remove this server from the entire profile? This also closes its connection in this chat.");
            ("Remove from profile", true)
        }
    };
    ui.add_space(6.);
    ui.horizontal_wrapped(|ui| (button(ui, m, "Cancel", true), button(ui, m, submit, ready)))
        .inner
}
fn setup(ui: &mut Ui, form: &mut Form, m: &mut sidebar::Manager) {
    ui.horizontal_wrapped(|ui| {
        for (t, text) in [
            (Transport::Local, "Local"),
            (Transport::Http, "HTTP"),
            (Transport::Sse, "SSE"),
        ] {
            let choice = ui.selectable_label(form.transport == t, text);
            m.watch(text, &choice);
            if choice.clicked() && form.transport != t {
                form.transport = t;
                form.destination.clear();
                form.arguments.clear();
                form.bindings.clear();
            }
        }
    });
    let local = form.transport.local();
    edit(
        ui,
        m,
        &mut form.destination,
        if local {
            "Absolute executable path"
        } else {
            "HTTPS endpoint"
        },
        8192,
    );
    if local {
        let args = ui.add(
            TextEdit::multiline(&mut form.arguments)
                .desired_rows(2)
                .desired_width(f32::INFINITY)
                .char_limit(128 * 1024)
                .hint_text("Arguments, one per line"),
        );
        m.watch("MCP arguments", &args);
    }
    ui.weak("Enter names only here. Add secret values at the review step.");
    let mut drop_index = None;
    for (i, field) in form.bindings.iter_mut().enumerate() {
        ui.push_id(i, |ui| {
            ui.horizontal_wrapped(|ui| {
                if !local {
                    ComboBox::from_id_salt("prefix")
                        .selected_text(if field.prefix.is_empty() {
                            "No prefix"
                        } else {
                            field.prefix.trim()
                        })
                        .width(90.)
                        .show_ui(ui, |ui| {
                            for p in ["", "Bearer ", "Basic ", "Token "] {
                                ui.selectable_value(
                                    &mut field.prefix,
                                    p,
                                    if p.is_empty() { "No prefix" } else { p.trim() },
                                );
                            }
                        });
                }
                let response = ui.add(
                    TextEdit::singleline(&mut field.name)
                        .char_limit(160)
                        .desired_width((ui.available_width() - 34.).max(95.))
                        .hint_text(if local {
                            "Environment variable"
                        } else {
                            "Header name"
                        }),
                );
                m.watch("MCP credential name", &response);
                if ui.button("×").on_hover_text("Remove field").clicked() {
                    drop_index = Some(i);
                }
            });
        });
    }
    if let Some(i) = drop_index {
        form.bindings.remove(i);
    }
}
impl Panel {
    pub(in crate::ui) fn draw(
        &mut self,
        ui: &mut Ui,
        deck: &Deck,
        m: &mut sidebar::Manager,
    ) -> Option<Value> {
        let now = Instant::now();
        if !self.tick(deck, now) {
            ui.label("Reopen MCP settings for the current chat.");
            return None;
        }
        ui.horizontal(|ui| {
            ui.strong("MCP servers");
            ui.add(Label::new(RichText::new(deck.title()).weak()).truncate());
        });
        if self.trial {
            self.check = None;
            ui.weak("Trial profile · Read only");
            ui.label("Refresh to view saved servers. Open a regular profile to change connections or use tools.");
        }
        if let Some(check) = &mut self.check {
            ui.ctx().request_repaint_after(Duration::from_millis(250));
            let (cancel, accept) = review(ui, check, m);
            if cancel {
                self.check = None;
            } else if accept {
                return self.confirm(deck, now);
            }
            return None;
        }
        if let Some(req) = &self.pending {
            ui.ctx().request_repaint_after(Duration::from_millis(250));
            ui.label(match req.action {
                Action::List => "Reading servers…",
                Action::Preview => "Checking configuration…",
                Action::Connect => "Connecting…",
                Action::Disconnect => "Disconnecting…",
                Action::Remove => "Removing…",
            });
            return None;
        }
        if !self.status.is_empty() {
            ui.label(self.status);
        }
        if button(ui, m, "Refresh servers", deck.ready()) {
            return self.prepare(deck, Action::List, now);
        }
        if let Some(entries) = &self.entries {
            if entries.is_empty() {
                ui.weak("No configured servers.");
            }
            for entry in entries {
                if self.trial {
                    ui.horizontal_wrapped(|ui| {
                        ui.monospace(&entry.id);
                        ui.weak(entry.state);
                    });
                    continue;
                }
                ui.horizontal(|ui| {
                    ui.weak(entry.state);
                    if ui
                        .add(
                            Button::new(&entry.id)
                                .selected(entry.id == self.form.server)
                                .truncate(),
                        )
                        .clicked()
                        && self.form.server != entry.id
                    {
                        self.form = Form {
                            server: entry.id.clone(),
                            ..Default::default()
                        };
                        self.status = "";
                    }
                });
            }
        }
        if self.trial {
            return None;
        }
        ui.separator();
        let active = idle(deck) && !self.uncertain;
        if !idle(deck) {
            ui.weak("Finish the current turn to change connections.");
        }
        edit(ui, m, &mut self.form.server, "Server ID", 512);
        let mut action = None;
        if let Some(entry) = self
            .entries
            .as_ref()
            .and_then(|rows| rows.iter().find(|r| r.id == self.form.server))
        {
            ui.horizontal_wrapped(|ui| {
                if entry.state == "Connected" && button(ui, m, "Disconnect…", active) {
                    action = Some(Action::Disconnect);
                }
                if button(ui, m, "Remove…", active) {
                    action = Some(Action::Remove);
                }
            });
        }
        setup(ui, &mut self.form, m);
        ui.horizontal_wrapped(|ui| {
            if button(ui, m, "Add credential", self.form.bindings.len() < 32) {
                self.form.bindings.push(Binding::default());
            }
            if button(ui, m, "Review connection", active) {
                action = Some(Action::Preview);
            }
        });
        self.prepare(deck, action?, now)
    }
}
