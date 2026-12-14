use super::*;

fn access(row: &Choice) -> &'static str {
    match row.access {
        Access::Disabled => "Search off",
        Access::Unavailable => "Unavailable",
        Access::Saved => "Saved search key",
        Access::Anonymous => "Anonymous",
    }
}

fn column(ui: &mut Ui, width: f32, text: RichText) {
    ui.allocate_ui_with_layout(
        vec2(width, 26.),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_width(width);
            ui.add(Label::new(text).wrap());
        },
    );
}

fn details(ui: &mut Ui, row: &Choice) {
    for address in &row.origins {
        ui.add(
            Label::new(RichText::new(address).monospace().size(12.))
                .wrap()
                .selectable(true),
        );
    }
    match row.access {
        Access::Saved => {
            ui.label(
                "Future searches will use this provider’s saved search key and may incur charges.",
            );
        }
        Access::Anonymous => {
            ui.label("Searches use anonymous access.");
        }
        Access::Unavailable => {
            ui.label("This provider is currently unavailable.");
        }
        Access::Disabled => {
            ui.label("Chats will have no web search provider.");
        }
    }
    if row.autostart {
        ui.label(
            "VARIANT-1 can start the managed SearXNG service automatically on a regular launch.",
        );
    } else if row.managed {
        ui.label("VARIANT-1 manages this SearXNG service. Automatic startup is off.");
    }
}

fn review(
    ui: &mut Ui,
    manager: &mut sidebar::Manager,
    active: usize,
    chosen: usize,
    row: &Choice,
) -> Option<bool> {
    ui.strong("Review web search");
    ui.horizontal_wrapped(|ui| {
        ui.weak("Current");
        ui.label(PROVIDERS[active].1);
    });
    ui.separator();
    ui.strong(PROVIDERS[chosen].1);
    details(ui, row);
    ui.separator();
    ui.label("This change applies to all chats and cancels any searches in progress.");
    ui.weak("Saving these settings does not run a search or change your keys.");
    ui.add_space(5.);
    ui.horizontal_wrapped(|ui| {
        let cancel = ui.button("Cancel");
        manager.watch("Cancel search choice", &cancel);
        let apply = ui.button(if row.access == Access::Disabled {
            "Disable web search"
        } else {
            "Use provider"
        });
        manager.watch("Apply search choice", &apply);
        if cancel.clicked() {
            Some(false)
        } else if apply.clicked() {
            Some(true)
        } else {
            None
        }
    })
    .inner
}

impl Panel {
    pub(in crate::ui::settings) fn draw(
        &mut self,
        ui: &mut Ui,
        manager: &mut sidebar::Manager,
        now: Instant,
    ) -> Option<Value> {
        if self.service.is_some() {
            return self.show_service(ui, now);
        }
        self.tick(now);
        if let Some(p) = &self.pending {
            ui.weak(if p.selection.is_some() {
                "Saving search settings…"
            } else {
                "Reading search settings…"
            });
            ui.ctx().request_repaint_after(Duration::from_millis(250));
            return None;
        }
        if let Some(list) = &self.list {
            ui.ctx()
                .request_repaint_after(list.expires.saturating_duration_since(now));
            if let Some(index) = self.chosen {
                let answer = review(ui, manager, self.active?, index, list.rows.get(index)?)?;
                return self.decide(answer, now);
            }
        }
        let mut selected = None;
        let refresh = ui
            .horizontal(|ui| {
                ui.strong("Web search");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let refresh = ui.button("Refresh");
                    manager.watch("Refresh search choices", &refresh);
                    if self.available(0) {
                        let disable = ui.button("Disable…");
                        manager.watch("Search provider disabled", &disable);
                        if disable.clicked() {
                            selected = Some(0);
                        }
                    }
                    refresh.clicked()
                })
                .inner
            })
            .inner;
        if refresh {
            return self.refresh(now);
        }
        if self.service_available && ui.small_button("SearXNG status").clicked() {
            return self.open_service(now);
        }
        if let Some(note) = self.notice {
            ui.label(note);
        }
        let current = self.active?;
        ui.horizontal_wrapped(|ui| {
            ui.weak("Current provider");
            ui.strong(PROVIDERS[current].1);
        });
        let list = self.list.as_ref()?;
        details(ui, &list.rows[current]);
        ui.separator();
        let width = ui.available_width();
        let wide = width >= 524.;
        let area = width - 355.;
        if wide {
            ui.horizontal(|ui| {
                column(ui, 115., RichText::new("Provider").color(MUTED));
                column(ui, 125., RichText::new("Access").color(MUTED));
                column(ui, area, RichText::new("Destination").color(MUTED));
            });
        } else {
            ui.weak("Review a provider to see its destinations.");
        }
        for (i, row) in list.rows.iter().enumerate().skip(1) {
            if i == current {
                continue;
            }
            ui.horizontal_wrapped(|ui| {
                if wide {
                    column(ui, 115., RichText::new(PROVIDERS[i].1));
                    column(ui, 125., RichText::new(access(row)).color(MUTED));
                    if !row.origins.is_empty() {
                        column(
                            ui,
                            area,
                            RichText::new(row.origins.join("\n")).monospace().size(11.5),
                        );
                    }
                } else {
                    ui.label(PROVIDERS[i].1);
                    ui.weak(access(row));
                }
                if self.available(i) {
                    let action = ui.button("Review…");
                    manager.watch(&format!("Search provider {}", row.provider), &action);
                    if action.clicked() {
                        selected = Some(i);
                    }
                }
            });
            if !wide {
                ui.separator();
            }
        }
        if let Some(i) = selected {
            self.review(i, now);
        }
        None
    }
}
