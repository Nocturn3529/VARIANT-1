use super::*;
use crate::peers::{Action, Connection, Data, Panel, Query, Sessions, Setup};

fn code(ui: &mut Ui, id: &str) {
    ui.add(Label::new(RichText::new(id).monospace().size(12.).color(MUTED)).wrap());
}

fn tab(ui: &mut Ui, name: &str, active: bool, manager: &mut sidebar::Manager) -> bool {
    let button = ui.add(Button::new(name).selected(active).corner_radius(3.));
    manager.watch(&format!("Peers {name}"), &button);
    !active && button.clicked()
}

fn review(ui: &mut Ui, row: &Connection, until: Instant, now: Instant) -> Option<Action> {
    let mut action = None;
    ui.strong("Save inbox delivery for this peer?");
    code(ui, &row.peer);
    ui.separator();
    Grid::new("delivery-preference")
        .num_columns(2)
        .spacing(vec2(12., 5.))
        .show(ui, |ui| {
            for (field, value) in [
                ("Current delivery", "Inbox"),
                ("Saved preference", "Agent prompt"),
                ("New preference", "Inbox"),
            ] {
                ui.label(field);
                ui.label(value);
                ui.end_row();
            }
            ui.label("Connection");
            ui.monospace(row.epoch.to_string());
            ui.end_row();
            ui.label("Revision");
            ui.monospace(row.revision.to_string());
            ui.end_row();
        });
    ui.separator();
    ui.label("This changes the saved preference for this peer across chats in this profile. The native bridge already uses inbox delivery. Saving won’t send a message or wake an agent.");
    let seconds = until
        .saturating_duration_since(now)
        .as_millis()
        .div_ceil(1000);
    ui.weak(format!("Connection review expires in {seconds} s"));
    ui.horizontal_wrapped(|ui| {
        if ui.add(Button::new("Cancel").corner_radius(3.)).clicked() {
            action = Some(Action::Cancel);
        }
        if ui
            .add_enabled(
                seconds > 0,
                Button::new("Save inbox only").corner_radius(3.),
            )
            .clicked()
        {
            action = Some(Action::Confirm);
        }
    });
    action
}

fn bridge(ui: &mut Ui, panel: &Panel, manager: &mut sidebar::Manager) -> Option<Action> {
    let Data::Bridge(page) = panel.data.as_ref()? else {
        return None;
    };
    let mut action = None;
    if !page.published {
        ui.label("The peer bridge is off for this profile.");
    } else if page.rows.is_empty() {
        ui.label("No active Grok connections.");
    } else {
        ui.label("The bridge delivers to the inbox only. Agents stay idle.");
    }
    if page.rows.is_empty() {
        ui.weak("Refresh checks existing connections. It won’t install or launch a service.");
    }
    if panel.setup_profile().is_some() || panel.sessions_profile().is_some() {
        ui.add_space(4.);
        ui.horizontal_wrapped(|ui| {
            if panel.setup_profile().is_some() {
                let review = ui.add(Button::new("Review setup…").corner_radius(3.));
                manager.watch("Review Grok setup", &review);
                if review.clicked() {
                    action = Some(Action::ReviewSetup);
                }
            }
            if panel.sessions_profile().is_some() {
                let review = ui.add(Button::new("Saved sessions…").corner_radius(3.));
                manager.watch("Review Grok sessions", &review);
                if review.clicked() {
                    action = Some(Action::ReviewSessions);
                }
            }
        });
    }
    for (index, row) in page.rows.iter().enumerate() {
        ui.separator();
        ui.push_id(index, |ui| {
            ui.label(RichText::new(&row.peer).monospace());
            if row.conflicted {
                ui.label("Conflicting connections. Delivery is paused.");
                return;
            }
            ui.weak(format!(
                "Connected   ·   Inbox only   ·   Connection {}",
                row.epoch
            ));
            if row.legacy {
                ui.label("Saved preference · Agent prompt");
                if row.editable() {
                    let hit = ui.add(Button::new("Review inbox only…").corner_radius(3.));
                    manager.watch("Review inbox delivery", &hit);
                    if hit.clicked() {
                        action = Some(Action::Review(index));
                    }
                } else {
                    ui.weak("This connection is read-only.");
                }
            } else {
                ui.label("Saved preference · Inbox");
            }
        });
    }
    action
}

fn setup(ui: &mut Ui, review: &Setup, now: Instant) -> Option<Action> {
    ui.strong("Grok adapter setup");
    ui.label("Grok will trust and enable the VARIANT-1 peer adapter on this computer. Future connections will use the profile below. Setup won’t start a chat or send a message.");
    ui.separator();
    if !review.previous.is_empty() && review.previous != review.profile {
        ui.weak("Profile to replace");
        code(ui, &review.previous);
    }
    fields(
        ui,
        [
            ("Profile", &review.profile),
            ("Grok executable", &review.executable),
            ("Executable SHA-256", &review.digest),
            ("Adapter directory", &review.adapter_path),
            ("Bridge executable", &review.bridge),
            ("Discovery directory", &review.discovery),
        ],
    );
    confirmation(
        ui,
        review.until,
        now,
        review.confirm_label,
        Action::ConfirmSetup,
    )
}

fn fields<const N: usize>(ui: &mut Ui, fields: [(&str, &str); N]) {
    for (label, value) in fields {
        ui.weak(label);
        ui.add(
            Label::new(RichText::new(value).monospace().size(12.))
                .wrap()
                .selectable(true),
        );
    }
}

fn confirmation(
    ui: &mut Ui,
    until: Instant,
    now: Instant,
    label: &str,
    confirm: Action,
) -> Option<Action> {
    ui.separator();
    let seconds = until
        .saturating_duration_since(now)
        .as_millis()
        .div_ceil(1000);
    ui.weak(format!("Review expires in {seconds} s"));
    ui.horizontal_wrapped(|ui| {
        if ui.add(Button::new("Cancel").corner_radius(3.)).clicked() {
            return Some(Action::Cancel);
        }
        ui.add_enabled(seconds > 0, Button::new(label).corner_radius(3.))
            .clicked()
            .then_some(confirm)
    })
    .inner
}

fn sessions(ui: &mut Ui, state: &Sessions, now: Instant) -> Option<Action> {
    ui.strong("Saved Grok sessions");
    if let Some(review) = &state.review {
        ui.label("Listing this page starts a temporary Grok helper. It may access the selected Grok account to read session IDs, titles, directories and update times. It won’t open conversations or send prompts.");
        ui.separator();
        fields(
            ui,
            [
                ("Page", &(state.page + 1).to_string()),
                ("Profile", &state.profile),
                ("Grok executable", &review.executable),
                ("Executable SHA-256", &review.digest),
                ("Grok home", &review.home),
                ("Working directory", &review.cwd),
            ],
        );
        return confirmation(ui, review.until, now, "List sessions", Action::ListSessions);
    }
    let mut action = None;
    ui.horizontal_wrapped(|ui| {
        ui.weak(format!(
            "Page {}   ·   {} listed",
            state.page,
            state.rows.len()
        ));
        if ui
            .add(Button::new("Back to bridge").corner_radius(3.))
            .clicked()
        {
            action = Some(Action::CloseSessions);
        }
        if state.more()
            && ui
                .add(Button::new("Review next page…").corner_radius(3.))
                .clicked()
        {
            action = Some(Action::ReviewSessions);
        }
    });
    if state.rows.is_empty() {
        ui.label("No saved sessions on this page.");
    }
    for row in &state.rows {
        ui.separator();
        ui.add(
            Label::new(RichText::new(&row.title).strong())
                .wrap()
                .selectable(true),
        );
        if row.id != row.title {
            code(ui, &row.id);
        }
        if !row.cwd.is_empty() {
            code(ui, &row.cwd);
        }
        if !row.updated_at.is_empty() {
            ui.weak(format!("Updated   {}", row.updated_at));
        }
    }
    action
}

fn page(
    ui: &mut Ui,
    panel: &mut Panel,
    deck: &Deck,
    manager: &mut sidebar::Manager,
) -> Option<Action> {
    let mut action = None;
    let history = matches!(panel.page, Query::History { .. });
    ui.horizontal_wrapped(|ui| {
        if tab(
            ui,
            "Inbox",
            matches!(panel.page, Query::Inbox { .. }),
            manager,
        ) {
            action = Some(Action::Show(Query::inbox()));
        }
        if tab(
            ui,
            "Directory",
            matches!(panel.page, Query::Directory { .. }),
            manager,
        ) {
            action = Some(Action::Show(Query::directory(&panel.search)));
        }
        if tab(ui, "Grok bridge", panel.page == Query::Bridge, manager) {
            action = Some(Action::Show(Query::Bridge));
        }
        let refresh = ui.add(Button::new("Refresh").corner_radius(3.));
        manager.watch("Refresh peers", &refresh);
        if refresh.clicked() {
            action = Some(Action::Refresh);
        }
    });
    if !panel.notice.is_empty() {
        ui.label(panel.notice);
    }
    if panel.changed {
        ui.label("Peer activity changed. Refresh for new messages.");
    }
    if panel.waiting() {
        ui.weak(panel.waiting_label());
        return None;
    }
    if matches!(panel.page, Query::Directory { .. }) {
        ui.horizontal(|ui| {
            let edit = ui.add(
                TextEdit::singleline(&mut panel.search)
                    .hint_text("Search peers")
                    .char_limit(200)
                    .desired_width((ui.available_width() - 75.).max(80.)),
            );
            if ui.button("Search").clicked()
                || (edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)))
            {
                action = Some(Action::Show(Query::directory(&panel.search)));
            }
        });
    }
    if !panel.back.is_empty() || panel.next.is_some() {
        ui.horizontal_wrapped(|ui| {
            if !panel.back.is_empty() {
                let back = ui.button("Back");
                manager.watch("Peer page back", &back);
                if back.clicked() {
                    action = Some(Action::Back);
                }
            }
            if panel.next.is_some()
                && ui
                    .button(if matches!(panel.page, Query::Inbox { .. }) {
                        "Older messages"
                    } else {
                        "Next page"
                    })
                    .clicked()
            {
                action = Some(Action::Next);
            }
        });
    }
    if let Query::History { peer, .. } = &panel.page {
        ui.strong("Message history");
        code(ui, peer);
        ui.weak("Oldest first");
    }
    ui.separator();
    match &panel.data {
        Some(Data::Directory(rows)) => {
            if rows.is_empty() {
                ui.label("No peers match this search.");
            }
            for row in rows {
                ui.push_id(&row.peer, |ui| {
                    let current = row.peer == format!("chat:{}", deck.active);
                    ui.add(Label::new(RichText::new(&row.name).strong()).wrap());
                    code(ui, &row.peer);
                    ui.horizontal_wrapped(|ui| {
                        ui.weak(if current {
                            "This chat"
                        } else if row.external {
                            "External"
                        } else if row.archived {
                            "Archived chat"
                        } else {
                            "Chat"
                        });
                        ui.label(&row.status);
                        if !current {
                            let history = ui.add(Button::new("History").small().corner_radius(3.));
                            manager.watch("Peer history", &history);
                            if history.clicked() {
                                action = Some(Action::Show(Query::history(&row.peer)));
                            }
                        }
                    });
                    ui.separator();
                });
            }
        }
        Some(Data::Messages(rows)) => {
            if rows.is_empty() {
                ui.label(if history {
                    "No messages with this peer."
                } else {
                    "No incoming messages for this chat."
                });
            }
            for row in rows {
                ui.push_id(row.sequence, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.strong(if row.sent { "Sent" } else { "Received" });
                        ui.weak(format!("{}   ·   #{}", row.kind, row.sequence));
                        if !history
                            && ui
                                .add(Button::new("History").small().corner_radius(3.))
                                .clicked()
                        {
                            action = Some(Action::Show(Query::history(&row.peer)));
                        }
                    });
                    if !history {
                        code(ui, &row.peer);
                    }
                    let expanded = panel.expanded == Some(row.sequence);
                    let cutoff = row.body.char_indices().nth(240).map(|p| p.0);
                    if let Some(end) = cutoff
                        && !expanded
                    {
                        ui.add(Label::new(format!("{}…", &row.body[..end])).wrap());
                    } else {
                        ui.add(Label::new(&row.body).wrap().selectable(true));
                    }
                    if cutoff.is_some()
                        && ui
                            .small_button(if expanded {
                                "Collapse"
                            } else {
                                "Show full message"
                            })
                            .clicked()
                    {
                        panel.expanded = (!expanded).then_some(row.sequence);
                    }
                    ui.separator();
                });
            }
        }
        Some(Data::Bridge(_)) => {
            if let Some(clicked) = bridge(ui, panel, manager) {
                action = Some(clicked);
            }
        }
        None => (),
    }
    action
}

pub(super) fn draw(
    ui: &mut Ui,
    panel: &mut Panel,
    deck: &Deck,
    manager: &mut sidebar::Manager,
) -> Option<Value> {
    let now = Instant::now();
    panel.tick(deck, now);
    ui.strong("Peers");
    ui.add(Label::new(deck.title()).truncate());
    ui.add_space(4.);
    if !panel.active(deck) {
        ui.weak("Reopen Peers in the active chat.");
        return None;
    }
    if panel.waiting()
        || panel.reviewing().is_some()
        || panel.setup_review().is_some()
        || panel.sessions.as_ref().is_some_and(|s| s.review.is_some())
        || matches!(&panel.data, Some(Data::Bridge(b)) if b.rows.iter().any(Connection::editable))
    {
        ui.ctx().request_repaint_after(Duration::from_millis(250));
    }
    let action = if let Some((row, until)) = panel.reviewing() {
        review(ui, row, until, now)
    } else if let Some(plan) = panel.setup_review() {
        setup(ui, plan, now)
    } else if let Some(state) = &panel.sessions {
        if panel.waiting() {
            ui.weak(panel.waiting_label());
            return None;
        }
        sessions(ui, state, now)
    } else {
        let waiting = panel.waiting();
        ui.add_enabled_ui(!waiting, |ui| page(ui, panel, deck, manager))
            .inner
    };
    panel.act(deck, action?, Instant::now())
}
