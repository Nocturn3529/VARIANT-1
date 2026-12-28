mod compose;

use super::*;
use crate::peers::{
    Action, Connection, Controller, Data, Launch, Panel, Permission, Query, Sessions, Setup, Source,
};

fn code(ui: &mut Ui, id: &str) {
    ui.add(Label::new(RichText::new(id).monospace().size(12.).color(MUTED)).wrap());
}

fn tab(ui: &mut Ui, name: &str, active: bool, manager: &mut sidebar::Manager) -> bool {
    let button = forms::tab(ui, name, active);
    manager.watch(&format!("Peers {name}"), &button);
    !active && button.clicked()
}

fn review(ui: &mut Ui, row: &Connection, until: Instant, now: Instant) -> Option<Action> {
    let mut action = None;
    forms::subheading(ui, "Save inbox delivery for this peer?");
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
        if ui.add(Button::new("Cancel")).clicked() {
            action = Some(Action::Cancel);
        }
        if ui
            .add_enabled(seconds > 0, Button::new("Save inbox only"))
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
    if panel.setup_profile().is_some()
        || panel.sessions_profile().is_some()
        || panel.launch_profile().is_some()
    {
        ui.add_space(4.);
        ui.horizontal_wrapped(|ui| {
            if panel.setup_profile().is_some() {
                let review = ui.add(Button::new("Review setup…"));
                manager.watch("Review Grok setup", &review);
                if review.clicked() {
                    action = Some(Action::ReviewSetup);
                }
            }
            if panel.sessions_profile().is_some() {
                let review = ui.add(Button::new("Saved sessions…"));
                manager.watch("Review Grok sessions", &review);
                if review.clicked() {
                    action = Some(Action::ReviewSessions);
                }
            }
            if panel.launch_profile().is_some() {
                let review = ui.add(Button::new("New session…"));
                manager.watch("Review new Grok session", &review);
                if review.clicked() {
                    action = Some(Action::ReviewLaunch(None));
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
                "Bridge active   ·   Inbox only   ·   Connection {}",
                row.epoch
            ));
            if let Some(connected) = panel.controller_connected(index) {
                ui.horizontal_wrapped(|ui| {
                    ui.label(if connected {
                        "This chat is connected"
                    } else {
                        "No session access"
                    });
                    let button = ui.add(
                        Button::new(if connected {
                            "Disconnect…"
                        } else {
                            "Connect…"
                        })
                        .small(),
                    );
                    if button.clicked() {
                        action = Some(Action::ReviewController(index));
                    }
                });
                if panel.permission_offered(index)
                    && ui.add(Button::new("Review permission…")).clicked()
                {
                    action = Some(Action::ReviewPermission(index));
                }
            }
            if row.legacy {
                ui.label("Saved preference · Agent prompt");
                if row.editable() {
                    let hit = ui.add(Button::new("Review inbox only…"));
                    manager.watch("Review inbox delivery", &hit);
                    if hit.clicked() {
                        action = Some(Action::Review(index));
                    }
                } else {
                    ui.weak("This preference is read-only.");
                }
            } else {
                ui.label("Saved preference · Inbox");
            }
        });
    }
    action
}

fn setup(ui: &mut Ui, review: &Setup, now: Instant) -> Option<Action> {
    forms::subheading(ui, "Grok adapter setup");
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
        if ui.add(Button::new("Cancel")).clicked() {
            return Some(Action::Cancel);
        }
        ui.add_enabled(seconds > 0, Button::new(label))
            .clicked()
            .then_some(confirm)
    })
    .inner
}

fn source_fields(ui: &mut Ui, profile: &str, source: &Source) {
    fields(
        ui,
        [
            ("Profile", profile),
            ("Grok executable", &source.executable),
            ("Executable SHA-256", &source.digest),
            ("Grok home", &source.home),
            ("Working directory", &source.cwd),
        ],
    );
}

fn controller(ui: &mut Ui, state: &Controller, now: Instant) -> Option<Action> {
    let target = &state.target;
    let review = state.review();
    if review.is_some() {
        ui.strong("Connect this chat to Grok");
        ui.label("This chat’s runtime will have access to the live Grok session below. It won’t send a prompt, approve permissions or change inbox delivery. Switching chats, transferring the chat or losing the connection ends access.");
    } else {
        ui.strong("Disconnect this chat from Grok");
        ui.label("End this chat’s access to the live session. The Grok session and inbox delivery stay in place.");
    }
    ui.separator();
    fields(
        ui,
        [
            ("Session ID", &target.session),
            ("Connection", &target.epoch.to_string()),
        ],
    );
    if let Some((plan, leader)) = review {
        fields(ui, [("Leader PID", &leader.to_string())]);
        source_fields(ui, &target.profile, &plan.source);
        confirmation(ui, state.until, now, "Connect this chat", Action::Connect)
    } else {
        fields(ui, [("Profile", &target.profile)]);
        confirmation(
            ui,
            state.until,
            now,
            "Disconnect this chat",
            Action::Disconnect,
        )
    }
}

fn permission(ui: &mut Ui, state: &Permission, now: Instant) -> Option<Action> {
    ui.strong(match state.selection() {
        Some(choice) if choice.allow => "Allow this Grok tool call once?",
        Some(_) => "Reject this Grok tool call?",
        None => "Grok tool permission",
    });
    fields(
        ui,
        [
            ("Session", state.target.session.as_str()),
            ("Profile", &state.target.profile),
            ("Connection", &state.target.epoch.to_string()),
        ],
    );
    ui.separator();
    fields(ui, [("Tool request from Grok", state.tool.as_str())]);
    ui.separator();
    ui.label("Allowing this request lets Grok run the tool once with its existing access. Cancel sends no answer.");
    if let Some(choice) = state.selection() {
        fields(
            ui,
            [
                ("Option name from Grok", choice.name.as_str()),
                ("Option ID", &choice.id),
            ],
        );
        return confirmation(
            ui,
            state.until,
            now,
            if choice.allow {
                "Send approval"
            } else {
                "Send rejection"
            },
            Action::ConfirmPermission,
        );
    }
    let seconds = state
        .until
        .saturating_duration_since(now)
        .as_millis()
        .div_ceil(1000);
    ui.weak(format!(
        "Choose a response, then confirm within {seconds} s."
    ));
    ui.horizontal_wrapped(|ui| {
        if ui.add(Button::new("Cancel")).clicked() {
            return Some(Action::Cancel);
        }
        for (index, choice) in state.choices.iter().enumerate() {
            let label = if choice.allow {
                "Allow once"
            } else {
                "Reject once"
            };
            if ui.add_enabled(seconds > 0, Button::new(label)).clicked() {
                return Some(Action::ChoosePermission(index));
            }
        }
        None
    })
    .inner
}

fn launch(ui: &mut Ui, state: &Launch, now: Instant) -> Option<Action> {
    match state {
        Launch::Review {
            review,
            profile,
            session,
            title,
        } => {
            let resume = !session.is_empty();
            ui.strong(if resume {
                "Resume Grok session"
            } else {
                "New Grok session"
            });
            ui.label("Grok will run in this chat’s Terminal. It may read local files and use the selected Grok account. VARIANT-1 won’t send a prompt or approve permission requests.");
            ui.separator();
            if resume {
                fields(
                    ui,
                    [
                        ("Session title", title.as_str()),
                        ("Session ID", session.as_str()),
                    ],
                );
            }
            source_fields(ui, profile, &review.source);
            confirmation(
                ui,
                review.until,
                now,
                if resume {
                    "Resume in Terminal"
                } else {
                    "Start in Terminal"
                },
                Action::ConfirmLaunch,
            )
        }
        Launch::Started {
            session,
            terminal,
            binding,
        } => {
            ui.strong("Grok session started");
            ui.label("Open Terminal in this chat and choose Refresh. Hover over a tab to check its terminal ID.");
            ui.separator();
            fields(
                ui,
                [
                    ("Session ID", session.as_str()),
                    ("Terminal ID", terminal.as_str()),
                    ("Binding ID", binding.as_str()),
                ],
            );
            ui.separator();
            ui.add(Button::new("Back to bridge"))
                .clicked()
                .then_some(Action::Refresh)
        }
    }
}

fn sessions(ui: &mut Ui, state: &Sessions, now: Instant) -> Option<Action> {
    forms::subheading(ui, "Saved Grok sessions");
    if let Some(review) = &state.review {
        ui.label("Listing this page starts a temporary Grok helper. It may access the selected Grok account to read session IDs, titles, directories and update times. It won’t open conversations or send prompts.");
        ui.separator();
        ui.weak(format!("Page {}", state.page + 1));
        source_fields(ui, &state.profile, &review.source);
        return confirmation(ui, review.until, now, "List sessions", Action::ListSessions);
    }
    let mut action = None;
    ui.horizontal_wrapped(|ui| {
        ui.weak(format!(
            "Page {}   ·   {} listed",
            state.page,
            state.rows.len()
        ));
        if ui.add(Button::new("Back to bridge")).clicked() {
            action = Some(Action::CloseSessions);
        }
        if state.more() && ui.add(Button::new("Review next page…")).clicked() {
            action = Some(Action::ReviewSessions);
        }
    });
    if state.rows.is_empty() {
        ui.label("No saved sessions on this page.");
    }
    for (index, row) in state.rows.iter().enumerate() {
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
        if state.resumable(index).is_some()
            && ui
                .push_id(&row.id, |ui| {
                    ui.add(Button::new("Resume…").small()).clicked()
                })
                .inner
        {
            action = Some(Action::ReviewLaunch(Some(index)));
        }
    }
    action
}

fn local_chat<'a>(deck: &Deck, peer: &'a str) -> Option<&'a str> {
    let id = peer.strip_prefix("chat:")?;
    (!id.is_empty()
        && id != deck.active
        && !id.starts_with("childchat_")
        && !id.starts_with("worker:")
        && deck.sessions.iter().any(|s| s.id == id && !s.archived))
    .then_some(id)
}

fn page(
    ui: &mut Ui,
    panel: &mut Panel,
    deck: &Deck,
    manager: &mut sidebar::Manager,
    jump: &mut Option<String>,
) -> Option<Action> {
    let mut action = None;
    let history = matches!(panel.page, Query::History { .. });
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 2.;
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
            "Sent",
            matches!(panel.page, Query::Sent { .. }),
            manager,
        ) {
            action = Some(Action::Show(Query::Sent { before: 0 }));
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
        ui.add_space(6.);
        let refresh = ui.add(Button::new("Refresh"));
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
    for (request, peer) in panel.unconfirmed() {
        ui.push_id(&request, |ui| {
            ui.label("Delivery unconfirmed. Check Sent before retyping.");
            code(ui, &peer);
            if ui.small_button("Review delivery…").clicked() {
                action = Some(Action::ReopenLookup(request.clone()));
            }
        });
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
                    .button(
                        if matches!(panel.page, Query::Inbox { .. } | Query::Sent { .. }) {
                            "Older messages"
                        } else {
                            "Next page"
                        },
                    )
                    .clicked()
            {
                action = Some(Action::Next);
            }
        });
    }
    if let Query::History { peer, .. } = &panel.page {
        forms::subheading(ui, "Message history");
        code(ui, peer);
        ui.weak("Oldest first");
    }
    ui.separator();
    match &panel.data {
        Some(Data::Directory(rows)) => {
            if panel.messaging {
                ui.weak("Send an inbox notice or result to another native chat.");
            }
            if rows.is_empty() {
                ui.label("No peers match this search.");
            }
            for (index, row) in rows.iter().enumerate() {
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
                            if !row.external
                                && !row.archived
                                && !panel.changed
                                && let Some(id) = local_chat(deck, &row.peer)
                            {
                                let open = ui
                                    .small_button("Open chat")
                                    .on_hover_text("Switch to this chat or focus its window");
                                manager.watch("Open peer chat", &open);
                                if open.clicked() {
                                    *jump = Some(id.to_owned());
                                }
                            }
                            if panel.messaging && !row.external && !row.archived {
                                let compose = ui.small_button("Message…");
                                manager.watch("Compose peer message", &compose);
                                if compose.clicked() {
                                    action = Some(Action::Compose(index));
                                }
                            }
                            let history = ui.add(Button::new("History").small());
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
                } else if matches!(panel.page, Query::Sent { .. }) {
                    "No sent messages for this chat."
                } else {
                    "No incoming messages for this chat."
                });
            }
            for (index, row) in rows.iter().enumerate() {
                ui.push_id(row.sequence, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.strong(if row.sent { "Sent" } else { "Received" });
                        ui.weak(format!("{}   ·   #{}", row.kind, row.sequence));
                        if panel.messaging && !row.sent && row.peer.starts_with("chat:") {
                            let reply = ui.small_button("Reply…");
                            manager.watch("Reply to peer", &reply);
                            if reply.clicked() {
                                action = Some(Action::ReplyTo(index));
                            }
                        }
                        if !history && ui.add(Button::new("History").small()).clicked() {
                            action = Some(Action::Show(Query::history(&row.peer)));
                        }
                    });
                    if !history {
                        code(ui, &row.peer);
                    }
                    if let Some(id) = &row.request {
                        ui.add(
                            Label::new(
                                RichText::new(format!("Request  {id}")).small().color(MUTED),
                            )
                            .wrap()
                            .selectable(true),
                        );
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
    jump: &mut Option<String>,
) -> Option<Value> {
    let now = Instant::now();
    panel.tick(deck, now);
    forms::context(ui, "This chat", deck.title());
    ui.add_space(4.);
    if !panel.active(deck) {
        ui.weak("Reopen Peers in the active chat.");
        return None;
    }
    if panel.waiting()
        || panel.reviewing().is_some()
        || panel.setup_review().is_some()
        || panel.controller.is_some()
        || panel.permission_review().is_some()
        || panel.launch.as_deref().and_then(Launch::deadline).is_some()
        || panel.sessions.as_ref().is_some_and(|s| s.review.is_some())
        || matches!(&panel.data, Some(Data::Bridge(b)) if b.rows.iter().enumerate().any(|(i,row)|row.editable() || panel.controller_connected(i).is_some()))
    {
        ui.ctx().request_repaint_after(Duration::from_millis(250));
    }
    let action = if let Some(draft) = &mut panel.composer {
        compose::draw(ui, draft, &deck.active, manager, now)
    } else if let Some((row, until)) = panel.reviewing() {
        review(ui, row, until, now)
    } else if let Some(plan) = panel.setup_review() {
        setup(ui, plan, now)
    } else if let Some(state) = &panel.launch {
        launch(ui, state, now)
    } else if let Some(state) = &panel.controller {
        controller(ui, state, now)
    } else if let Some(state) = panel.permission_review() {
        permission(ui, state, now)
    } else if let Some(state) = &panel.sessions {
        if panel.waiting() {
            ui.weak(panel.waiting_label());
            return None;
        }
        sessions(ui, state, now)
    } else {
        let waiting = panel.waiting();
        ui.add_enabled_ui(!waiting, |ui| page(ui, panel, deck, manager, jump))
            .inner
    };
    panel.act(deck, action?, Instant::now())
}
