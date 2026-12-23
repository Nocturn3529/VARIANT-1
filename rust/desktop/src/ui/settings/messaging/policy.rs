use super::*;
use crate::messaging::{Change, Field};

pub(super) fn controls(
    ui: &mut Ui,
    m: &mut sidebar::Manager,
    panel: &Panel,
    adapter: &str,
) -> Option<Action> {
    let mut action = None;
    let mut choices = panel
        .changes()
        .filter(|(_, c)| c.adapter == adapter)
        .peekable();
    if choices.peek().is_some() {
        ui.horizontal_wrapped(|ui| {
            for (i, change) in choices {
                if button(ui, m, &format!("{}…", change.label())) {
                    action = Some(Action::ReviewPolicy(i))
                }
            }
        });
    }
    action
}

#[cfg(test)]
#[test]
fn policy_review_lists_real_scope_and_no_tokens_at_both_widths() {
    use super::super::tests::render;
    for width in [280., 550.] {
        let ctx = Context::default();
        let now = Instant::now();
        let (mut panel, read) = Panel::open(1, now).unwrap();
        let mut data = crate::messaging::tests::snapshot(&read);
        let row = &mut data["adapters"][0];
        row["configured"] = true.into();
        row["running"] = false.into();
        row["credential_required"] = true.into();
        row["credential_configured"] = true.into();
        row["config"]["allowed_users"] = json!([]);
        row["config"]["prefix"] = "ask".into();
        data["policy_review"] = json!({"schema":"variant1.messaging-policy.v1","remaining_ms":115000,
            "activation":"separate","changes":[{"adapter":"telegram","field":"enabled","previous":false,"value":true,"guard":"f".repeat(64)}]});
        panel.receive(1, &data, now);
        let mut draw = |hit| {
            render(&ctx, hit, width, |ui| {
                super::draw(ui, &mut panel, 1, &mut sidebar::Manager::default())
            })
        };
        for label in ["Policy (1)", "Enable adapter…"] {
            let labels = draw(None).0;
            assert!(draw(Some(labels[label])).1.is_none());
        }
        let (labels, cmd) = draw(None);
        assert!(cmd.is_none());
        for expected in [
            "telegram",
            "7",
            "room",
            "“ask”",
            "Off → On",
            "Save policy",
            "Cancel",
        ] {
            assert!(labels.contains_key(expected), "{expected}");
        }
        assert!(labels.keys().any(|s| s.contains("anyone in a listed room")));
        assert!(
            !labels
                .keys()
                .any(|s| s.contains("private") || s.contains(&"f".repeat(64)))
        );
    }
}

fn ids<'a>(ui: &mut Ui, label: &str, values: impl Iterator<Item = &'a str>) {
    let mut values = values.collect::<Vec<_>>();
    values.sort_unstable();
    if values.is_empty() {
        field(ui, label, RichText::new("None").weak());
    } else {
        field(
            ui,
            label,
            RichText::new(values.join(", ")).monospace().size(12.),
        );
    }
}

fn scope(ui: &mut Ui, name: &str, row: &Policy, data: &Snapshot, change: &Change) {
    ui.separator();
    ui.horizontal_wrapped(|ui| {
        ui.strong(name);
        ui.weak(if row.enabled { "Enabled" } else { "Disabled" });
        if row.connected {
            ui.weak("Connected");
        } else if !row.idle {
            ui.weak("Activity unconfirmed");
        }
    });
    let all = if change.field == Field::AllowAll {
        change.value
    } else {
        row.all
    };
    field(
        ui,
        "Allow all",
        RichText::new(if all { "On" } else { "Off" }),
    );
    ids(ui, "Rooms", row.rooms.iter().map(String::as_str));
    ids(ui, "Listed users", row.users.iter().map(String::as_str));
    ids(
        ui,
        "Paired users",
        data.paired
            .iter()
            .filter(|p| p.platform == name)
            .map(|p| p.user.as_str()),
    );
    match row.prefix.as_deref() {
        Some("") => field(ui, "Prefix", RichText::new("None").weak()),
        Some(prefix) => field(
            ui,
            "Prefix",
            RichText::new(format!("“{prefix}”")).monospace().size(12.),
        ),
        None => field(ui, "Prefix", RichText::new("Unavailable")),
    }
    if name == "discord" {
        field(
            ui,
            "Server gate",
            RichText::new(if row.mentions {
                "Mention or reply to this bot required"
            } else {
                "No mention required"
            }),
        );
    }
    ui.label(if all {
        "Anyone can pass the user check. The user list is ignored."
    } else if row.users.is_empty() && !row.rooms.is_empty() {
        "With no user list, anyone in a listed room can pass the user check."
    } else if row.users.is_empty() {
        "Only paired users pass the user check."
    } else {
        "Listed and paired users can pass the user check."
    });
}

pub(super) fn review(
    ui: &mut Ui,
    m: &mut sidebar::Manager,
    panel: &Panel,
    data: &Snapshot,
    now: Instant,
) -> Option<Action> {
    let change = panel.policy_review()?;
    let target = if change.adapter.is_empty() {
        "Messaging gateway"
    } else {
        &change.adapter
    };
    ui.strong(format!("{} · {target}", change.label()));
    ui.separator();
    field(
        ui,
        match change.field {
            Field::Enabled => "Enabled",
            Field::AllowAll => "Allow all",
        },
        RichText::new(if change.value {
            "Off → On"
        } else {
            "On → Off"
        }),
    );
    ui.label(match (change.field,change.value) {
        (Field::Enabled,true)=>"Saving doesn’t start a connection. This takes effect on a later launch with messaging enabled, including in older versions that use this profile.",
        (Field::Enabled,false)=>"Saving can stop a running connection. Account settings and pairings stay in place.",
        (Field::AllowAll,true)=>"This opens access to everyone once enabled. The adapter stays disabled until you enable it separately.",
        (Field::AllowAll,false)=>"Future messages use the existing user and pairing rules. Check the room rules below.",
    });
    let mut affected = 0;
    for (id, row) in &data.policies {
        if (change.adapter.is_empty() && row.enabled) || &change.adapter == id {
            scope(ui, id, row, data, change);
            affected += 1;
        }
    }
    if affected == 0 {
        ui.label("No adapters are enabled.");
    } else {
        ui.weak("Pairings bypass the user list. Room limits, prefixes and server mention rules still apply. An empty room list means no room limit.");
    }
    ui.separator();
    ui.weak(format!(
        "Entire profile · Future messages only · Review expires in {} s",
        panel.seconds(now)
    ));
    let mut action = None;
    ui.horizontal_wrapped(|ui| {
        if button(ui, m, "Cancel") {
            action = Some(Action::Cancel);
        }
        if button(ui, m, "Save policy") {
            action = Some(Action::Confirm);
        }
    });
    action
}
