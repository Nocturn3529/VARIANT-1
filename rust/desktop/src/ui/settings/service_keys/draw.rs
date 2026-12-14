use super::*;

fn group(service: &str) -> &'static str {
    match service {
        "models" => "Model library",
        "web" => "Web search",
        _ => "Browser",
    }
}

fn control(ui: &mut Ui, m: &mut sidebar::Manager, label: &str, enabled: bool) -> bool {
    let response = ui.add_enabled(enabled, Button::new(label).corner_radius(2.));
    m.watch(label, &response);
    response.clicked()
}

fn choices(ui: &mut Ui, m: &mut sidebar::Manager, review: &Review) -> Option<Action> {
    if !review.access {
        ui.label("Open Models → Accounts → Credential access, enable Connected services, then quit and reopen the app.");
        return None;
    }
    if review.rows.is_empty() {
        ui.label("No service keys are available to edit in this profile.");
        return None;
    }
    ui.weak("Keys apply to this profile. Saving a key does not switch providers or test the connection.");
    let mut service = "";
    let mut action = None;
    for (index, row) in review.rows.iter().enumerate() {
        if service != row.service {
            service = row.service;
            ui.add_space(6.);
            ui.strong(group(service));
        }
        ui.separator();
        ui.push_id((row.service, row.provider), |ui| {
            let aligned = ui.available_width() >= 420.;
            ui.horizontal_wrapped(|ui| {
                let start = ui.cursor().left();
                ui.label(row.name);
                if aligned {
                    ui.add_space((start + 138. - ui.cursor().left()).max(0.));
                }
                ui.weak(if row.stored { "Saved" } else { "No key" });
                if row.active {
                    ui.weak("· Selected");
                }
                let mut button = |ui: &mut Ui, label: &str, clear: bool| {
                    let hit = ui.add(
                        Button::new(label)
                            .min_size(vec2(76., 22.))
                            .corner_radius(2.),
                    );
                    m.watch(&format!("{} {} {label}", row.service, row.provider), &hit);
                    if hit.clicked() {
                        action = Some(Action::Edit(index, clear))
                    }
                };
                let edit = if row.stored { "Replace…" } else { "Add…" };
                if aligned {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if row.stored {
                            button(ui, "Clear…", true);
                        }
                        button(ui, edit, false);
                    });
                } else {
                    button(ui, edit, false);
                    if row.stored {
                        button(ui, "Clear…", true);
                    }
                }
            });
            ui.label(RichText::new(row.destination).monospace().size(12.).weak());
        });
    }
    action
}

fn form(ui: &mut Ui, m: &mut sidebar::Manager, edit: &mut Edit, row: Row) -> Option<Action> {
    let change = if edit.clear {
        "Clear key"
    } else if row.stored {
        "Replace key"
    } else {
        "Save key"
    };
    ui.strong(format!("{} · {}", group(row.service), row.name));
    ui.monospace(row.destination);
    ui.separator();
    ui.label(match (edit.clear,row.stored){
        (true,_)=>"This removes the saved key from this profile. It does not revoke the key at the provider.",
        (false,true)=>"This replaces the key saved in this profile.",
        _=>"This saves the service key in this profile."
    });
    if row.active {
        ui.strong("Changing this key cancels ongoing searches across all chats.");
    }
    match row.service {
        "web" => {
            if !edit.clear {
                ui.label("A search provider that you chose to use anonymously stays anonymous until you disable it and select it again. An older provider selection may use the key on the next search.");
            } else if row.active {
                ui.label("Keyed searches may be unavailable until you review Web search.");
            }
        }
        "models" => {
            ui.label("In Find models, choose whether to use a saved key for each search, file list or download.");
        }
        _ => {
            ui.label("This edits only the browser service key. Browser access still requires separate approval.");
        }
    }
    ui.weak("This change makes no network request and leaves the provider selection in place.");
    ui.add_space(5.);
    if !edit.reviewed {
        let mut field = TextEdit::singleline(&mut *edit.key)
            .id_salt(("service-key", row.service, row.provider))
            .char_limit(8193)
            .password(true)
            .hint_text("API key")
            .desired_width(f32::INFINITY)
            .show(ui);
        field.state.clear_undoer();
        if !edit.key.is_empty() && !edit.ready() {
            ui.label("Use 1 to 8,192 printable ASCII characters with no spaces.");
        }
    } else if !edit.clear {
        ui.weak("A new key was entered. It stays hidden.");
    }
    let mut action = None;
    ui.horizontal_wrapped(|ui| {
        if control(ui, m, "Cancel", true) {
            action = Some(Action::Cancel);
        }
        let label = if edit.reviewed {
            change
        } else {
            "Review key…"
        };
        if control(ui, m, label, edit.ready()) {
            action = Some(if edit.reviewed {
                Action::Confirm
            } else {
                Action::Review
            })
        }
    });
    action
}
impl Panel {
    pub(in crate::ui::settings) fn draw(
        &mut self,
        ui: &mut Ui,
        m: &mut sidebar::Manager,
        now: Instant,
    ) -> Option<Value> {
        self.tick(now);
        let mut refresh = false;
        ui.horizontal_wrapped(|ui| {
            ui.strong("Service keys");
            if let Some(review) = self.review.as_ref().filter(|r| r.access) {
                let seconds = (review.expires - now).as_millis().div_ceil(1000);
                ui.weak(format!("Review expires in {seconds} s"));
                ui.ctx().request_repaint_after(Duration::from_millis(500));
            }
            if self.edit.is_none() {
                if ui.available_width() >= 90. {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        refresh = control(ui, m, "Refresh", self.pending.is_none());
                    });
                } else {
                    refresh = control(ui, m, "Refresh", self.pending.is_none());
                }
            }
        });
        ui.separator();
        if refresh {
            return self.act(Action::Refresh, now);
        }
        if !self.notice.is_empty() {
            ui.label(self.notice);
        }
        if let Some(p) = self.pending.as_ref() {
            ui.weak(if p.row.is_none() {
                "Reading settings…"
            } else {
                "Waiting for confirmation…"
            });
            ui.ctx().request_repaint_after(Duration::from_millis(250));
            return None;
        }
        let review = self.review.as_ref()?;
        let action = if let Some(edit) = self.edit.as_mut() {
            form(ui, m, edit, *review.rows.get(edit.index)?)
        } else {
            choices(ui, m, review)
        };
        self.act(action?, now)
    }
}
