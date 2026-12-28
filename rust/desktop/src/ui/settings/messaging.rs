mod live;
mod policy;
mod setup;
use super::*;
use crate::messaging::{Action, Decision, PAGE, Pair, Panel, Policy, Snapshot, Tab};

fn button(ui: &mut Ui, m: &mut sidebar::Manager, label: &str) -> bool {
    let response = ui.add(Button::new(label));
    m.watch(label, &response);
    response.clicked()
}

fn field(ui: &mut Ui, label: &str, text: RichText) {
    ui.horizontal_top(|ui| {
        let width = ui.weak(label).rect.width();
        ui.add_space((94. - width).max(0.));
        ui.add(Label::new(text).wrap().selectable(true));
    });
}

fn person(ui: &mut Ui, pair: &Pair) {
    let id = |s: &str| RichText::new(s).monospace().size(12.);
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 2.;
        field(ui, "Platform", RichText::new(&pair.platform).strong());
        if !pair.name.is_empty() {
            field(ui, "Display name", RichText::new(&pair.name));
        }
        field(ui, "User ID", id(&pair.user));
        if !pair.room.is_empty() {
            field(ui, "Conversation", id(&pair.room));
        }
        if let Some(request) = &pair.request {
            field(ui, "Request ID", id(request));
        }
    });
}

fn room_limit(rooms: usize) -> String {
    if rooms == 1 {
        "Limited to one listed conversation".into()
    } else {
        format!("Limited to {rooms} listed conversations")
    }
}

fn summary(ui: &mut Ui, platform: &str, row: &Policy) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(platform).font(forms::strong(ui, 14.)));
        let status = if !row.enabled {
            "Disabled"
        } else if row.connected {
            "Connected"
        } else {
            "Offline"
        };
        ui.label(
            RichText::new(status)
                .monospace()
                .color(if row.enabled && row.connected {
                    GREEN
                } else {
                    SECONDARY
                }),
        );
        if matches!(platform, "telegram" | "discord") && row.configured == Some(false) {
            ui.weak("Account required");
        }
    });
    let users = if row.all {
        "All users".into()
    } else if row.users.is_empty() && !row.rooms.is_empty() {
        "Anyone in listed conversations".into()
    } else if row.users.is_empty() {
        "Paired users only".into()
    } else if row.users.len() == 1 {
        "Paired users and one listed ID".into()
    } else {
        format!("Paired users and {} listed IDs", row.users.len())
    };
    ui.label(users);
    if !row.rooms.is_empty() {
        ui.weak(room_limit(row.rooms.len()));
    }
    if platform == "discord" && row.mentions {
        ui.weak("Server messages require a mention or reply.");
    }
}

fn review(ui: &mut Ui, m: &mut sidebar::Manager, panel: &Panel, now: Instant) -> Option<Action> {
    let (decision, pair) = panel.review.as_ref()?;
    let config = panel.data.as_ref()?.policies.get(&pair.platform)?;
    let (heading, details, confirm) = match decision {
        Decision::Approve => (
            "Approve this pairing?",
            "Allow future messages from this user across the permitted conversations on this platform. Other platform restrictions still apply.",
            "Approve pairing",
        ),
        Decision::Deny => (
            "Deny this request?",
            "Remove this pending request only. This won’t block the user or change any other allow rules.",
            "Deny request",
        ),
        Decision::Revoke => (
            "Revoke this pairing?",
            "Remove this user’s pairing for future messages on this platform. Other allow rules stay in effect.",
            "Revoke pairing",
        ),
    };
    forms::subheading(ui, heading);
    ui.separator();
    person(ui, pair);
    ui.separator();
    ui.label(details);
    ui.label(config.access(&pair.user));
    if !config.rooms.is_empty() {
        ui.label(room_limit(config.rooms.len()));
        if !pair.room.is_empty() && !config.rooms.contains(&pair.room) {
            ui.label(
                "This conversation is outside the allowed list. Pairing won’t change that limit.",
            );
        }
    }
    ui.weak("This applies to the entire profile. Previously rejected messages won’t be replayed.");
    ui.weak(format!("Review expires in {} s", panel.seconds(now)));
    let mut next = None;
    ui.horizontal_wrapped(|ui| {
        if button(ui, m, "Cancel") {
            next = Some(Action::Cancel);
        }
        if button(ui, m, confirm) {
            next = Some(Action::Confirm);
        }
    });
    next
}

fn list(ui: &mut Ui, m: &mut sidebar::Manager, panel: &Panel, data: &Snapshot) -> Option<Action> {
    let mut action = None;
    let groups = [
        (Tab::Pending, "Pending", data.pending.len()),
        (Tab::Paired, "Paired", data.paired.len()),
        (Tab::Policy, "Policy", data.policies.len()),
        (Tab::Setup, "Setup", 0),
    ];
    let mut total = 0;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 2.;
        for (tab, name, len) in groups {
            if tab == Tab::Setup && panel.setup.is_none() && panel.tab != Tab::Setup {
                continue;
            }
            if tab == panel.tab {
                total = len;
            }
            let title = if tab == Tab::Setup {
                name.into()
            } else {
                format!("{name} ({len})")
            };
            let response = forms::tab(ui, &title, panel.tab == tab);
            m.watch(&format!("Messaging {name}"), &response);
            if response.clicked() && tab != panel.tab {
                action = Some(Action::Tab(tab));
            }
        }
    });
    if total > PAGE {
        ui.horizontal_wrapped(|ui| {
            if panel.page > 0 && ui.small_button("Previous").clicked() {
                action = Some(Action::Page(panel.page - 1));
            }
            ui.weak(format!(
                "Page {} of {}",
                panel.page + 1,
                total.div_ceil(PAGE)
            ));
            if panel.page + 1 < total.div_ceil(PAGE) && ui.small_button("Next").clicked() {
                action = Some(Action::Page(panel.page + 1));
            }
        });
    }
    ui.separator();
    if panel.tab == Tab::Setup {
        return action.or_else(|| setup::list(ui, m, panel, data));
    }
    if total == 0 {
        ui.weak(match panel.tab {
            Tab::Pending => "No pending requests.",
            Tab::Paired => "No paired users.",
            Tab::Policy => "No platforms available.",
            Tab::Setup => return action,
        });
    }
    if panel.tab == Tab::Policy {
        ui.label("Changes apply to this profile. Saving a policy doesn’t start a connection.");
        if let Some(next) = policy::controls(ui, m, panel, "") {
            action = Some(next);
        }
        for (name, row) in data
            .policy_rows()
            .into_iter()
            .skip(panel.page * PAGE)
            .take(PAGE)
        {
            ui.push_id(name, |ui| {
                ui.separator();
                summary(ui, name, row);
                if let Some(next) = policy::controls(ui, m, panel, name) {
                    action = Some(next);
                }
            });
        }
        return action;
    }
    let rows = if panel.tab == Tab::Paired {
        &data.paired
    } else {
        &data.pending
    };
    for (index, row) in rows.iter().enumerate().skip(panel.page * PAGE).take(PAGE) {
        ui.push_id(index, |ui| {
            forms::inset(ui, |ui| person(ui, row));
            if !data.policies.contains_key(&row.platform) {
                ui.weak("Platform policy unavailable. Read-only.");
            } else if panel.editable() {
                ui.horizontal_wrapped(|ui| {
                    if panel.tab == Tab::Pending {
                        if button(ui, m, "Approve…") {
                            action = Some(Action::Review(Decision::Approve, index));
                        }
                        if button(ui, m, "Deny…") {
                            action = Some(Action::Review(Decision::Deny, index));
                        }
                    } else if button(ui, m, "Revoke…") {
                        action = Some(Action::Review(Decision::Revoke, index));
                    }
                });
            }
            ui.separator();
        });
    }
    action
}

pub(super) fn draw(
    ui: &mut Ui,
    panel: &mut Panel,
    epoch: u64,
    manager: &mut sidebar::Manager,
) -> Option<Value> {
    let now = Instant::now();
    panel.tick(epoch, now);
    if panel.waiting() || panel.editable() || !panel.live.idle() {
        ui.ctx().request_repaint_after(Duration::from_millis(300));
    }
    let mut action = None;
    ui.horizontal(|ui| {
        forms::section(ui, "Connections");
        if let Some(data) = &panel.data {
            ui.weak(if data.enabled {
                "Gateway enabled"
            } else {
                "Gateway disabled"
            });
        }
        if !panel.waiting() {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let response = ui.add(Button::new("Refresh"));
                manager.watch("Refresh messaging", &response);
                if response.clicked() {
                    action = Some(Action::Refresh);
                }
            });
        }
    });
    if !panel.notice.is_empty() {
        ui.label(panel.notice);
    }
    if panel.live_owner.is_some() && !panel.live.idle() {
        let event = live::draw(ui, manager, &mut panel.live, now);
        return panel.act(epoch, action.or(event)?, Instant::now());
    }
    if panel.live_owner.is_some()
        && !panel.waiting()
        && panel.review.is_none()
        && panel.policy_review().is_none()
        && panel.setup.as_ref().is_none_or(|s| s.form.is_none())
    {
        action = action.or_else(|| live::controls(ui, manager));
    }
    if panel.waiting() {
        ui.weak(if panel.saving() {
            "Saving messaging settings…"
        } else {
            "Reading messaging settings…"
        });
    } else if let Some(data) = &panel.data {
        if panel.setup.as_ref().is_some_and(|s| s.form.is_some()) {
            let seconds = panel.seconds(now);
            action =
                action.or_else(|| setup::edit(ui, manager, panel.setup.as_mut()?, data, seconds));
        } else if panel.policy_review().is_some() {
            action = action.or_else(|| policy::review(ui, manager, panel, data, now));
        } else if panel.review.is_some() {
            action = action.or_else(|| review(ui, manager, panel, now));
        } else {
            action = action.or_else(|| list(ui, manager, panel, data));
        }
    }
    panel.act(epoch, action?, Instant::now())
}
