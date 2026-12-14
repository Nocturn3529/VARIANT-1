use super::*;
use crate::messaging::setup::{Controls, Form, Offer, Operation};

pub(super) fn list(
    ui: &mut Ui,
    m: &mut sidebar::Manager,
    panel: &Panel,
    data: &Snapshot,
) -> Option<Action> {
    let Some(setup) = panel.setup.as_ref() else {
        ui.weak("Refresh to review account setup.");
        return None;
    };
    ui.label("Account setup is available only while an adapter is disabled and disconnected. Enable it separately in Policy.");
    let mut action = None;
    for (name, title) in [("telegram", "Telegram"), ("discord", "Discord")] {
        let Some(row) = data.policies.get(name) else {
            continue;
        };
        ui.separator();
        ui.push_id(name, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.strong(title);
                ui.weak(if !row.idle || row.enabled {
                    "Disable first"
                } else if row.direct_token == Some(true) {
                    "Token saved"
                } else {
                    "No verified token"
                });
            });
            ui.horizontal_wrapped(|ui| {
                for (index, offer) in setup
                    .offers
                    .iter()
                    .enumerate()
                    .filter(|(_, o)| o.adapter == name)
                {
                    let response =
                        ui.add(Button::new(format!("{}…", offer.label())).corner_radius(2.));
                    m.watch(&format!("{name} {}", offer.label()), &response);
                    if response.clicked() {
                        action = Some(Action::Setup(index));
                    }
                }
            });
        });
    }
    ui.separator();
    ui.weak("Token changes require Connected services in Accounts → Credential access and a restart. Existing conversations or pairings can prevent token replacement.");
    action
}

fn endpoint(ui: &mut Ui, adapter: &str) {
    if adapter == "telegram" {
        ui.monospace("https://api.telegram.org");
    } else {
        ui.monospace("https://discord.com");
        ui.monospace("wss://gateway.discord.gg");
        ui.weak("Discord can also supply a gateway for resuming a connection.");
    }
}

fn token(ui: &mut Ui, offer: &Offer, form: &mut Form) {
    endpoint(ui, &offer.adapter);
    if offer.operation == Operation::ClearToken {
        ui.label("This clears the encrypted token from this profile. It does not revoke the token at the service. Existing history may prevent saving a replacement here.");
    } else {
        if offer.configured {
            ui.strong("This replaces the current bot token.");
        }
        ui.label("The token is stored encrypted in this profile. A separate enable decision can allow the bot to use it at these addresses, including after a return to the Python app.");
        if form.reviewed {
            ui.weak("A new token was entered. It stays hidden.");
        } else {
            let mut field = TextEdit::singleline(&mut *form.token)
                .id_salt(("bot-token", &offer.adapter))
                .password(true)
                .hint_text("Bot token")
                .char_limit(4097)
                .desired_width(f32::INFINITY)
                .show(ui);
            field.state.clear_undoer();
            if !form.token.is_empty() && !form.ready(offer) {
                ui.label("Use up to 4,096 letters, digits, dots, colons, underscores or hyphens.");
            }
        }
    }
}

fn edit_rules(ui: &mut Ui, offer: &Offer, form: &mut Form) {
    ui.label("Enter decimal IDs separated by commas or new lines, up to 128 per list.");
    if offer.adapter == "telegram" {
        ui.weak("Telegram conversation IDs may be negative.");
    }
    for (label, buf) in [
        ("Allowed user IDs", &mut form.users),
        ("Allowed conversation IDs", &mut form.rooms),
    ] {
        ui.label(label);
        ui.add(
            TextEdit::multiline(buf)
                .id_salt(label)
                .desired_rows(2)
                .desired_width(f32::INFINITY)
                .font(TextStyle::Monospace),
        );
    }
    ui.label("Required prefix");
    ui.add(
        TextEdit::singleline(&mut form.prefix)
            .desired_width(f32::INFINITY)
            .hint_text("Optional"),
    );
    if offer.adapter == "discord" {
        ui.checkbox(
            &mut form.mentions,
            "Require a mention or reply to this bot in servers",
        );
    }
    if !form.ready(offer) {
        ui.label("Check for duplicate or invalid IDs, leading zeros and the prefix. Use at most 128 bytes for the prefix, with no outer spaces or controls.");
    }
}

fn review_rules(ui: &mut Ui, offer: &Offer, form: &Form, data: &Snapshot, row: &Policy) {
    let show = |s: &str| {
        RichText::new(if s.is_empty() {
            "None".to_owned()
        } else {
            s.split([',', '\n'])
                .map(str::trim)
                .collect::<Vec<_>>()
                .join(", ")
        })
        .monospace()
        .size(12.)
    };
    ui.label("Replace the sender rules in this profile with the following settings.");
    field(ui, "Users", show(&form.users));
    field(ui, "Rooms", show(&form.rooms));
    field(
        ui,
        "Prefix",
        RichText::new(if form.prefix.is_empty() {
            "None".into()
        } else {
            format!("“{}”", form.prefix)
        })
        .monospace(),
    );
    if offer.adapter == "discord" {
        field(
            ui,
            "In servers",
            RichText::new(if form.mentions {
                "Mention or reply required"
            } else {
                "No mention required"
            }),
        );
    }
    let paired = data
        .paired
        .iter()
        .filter(|p| p.platform == offer.adapter)
        .map(|p| p.user.as_str())
        .collect::<Vec<_>>();
    field(ui, "Paired users", show(&paired.join(", ")));
    ui.separator();
    let access = if row.all {
        "Allow all is on. Anyone can pass the user check."
    } else if form.users.is_empty() && !form.rooms.is_empty() {
        "Allow all is off, but anyone in a listed room can pass the user check because the user list is empty."
    } else if form.users.is_empty() {
        "Allow all is off. Only paired users pass the user check."
    } else {
        "Allow all is off. Listed and paired users pass the user check."
    };
    ui.label(access);
    ui.weak("Pairings bypass the user list. Room limits and prefixes still apply. An empty room list removes the room limit.");
}

pub(super) fn edit(
    ui: &mut Ui,
    m: &mut sidebar::Manager,
    setup: &mut Controls,
    data: &Snapshot,
    seconds: u128,
) -> Option<Action> {
    let form = setup.form.as_mut()?;
    let offer = setup.offers.get(form.index)?;
    let row = data.policies.get(&offer.adapter)?;
    ui.strong(format!(
        "{} · {}",
        if offer.adapter == "telegram" {
            "Telegram"
        } else {
            "Discord"
        },
        if form.reviewed {
            "Review setup"
        } else {
            offer.label()
        }
    ));
    ui.separator();
    if offer.operation == Operation::Access {
        if form.reviewed {
            review_rules(ui, offer, form, data, row);
        } else {
            edit_rules(ui, offer, form);
        }
    } else {
        token(ui, offer, form);
    }
    ui.weak("Saving keeps the adapter disabled and leaves pairings unchanged. It makes no connection and sends no messages.");
    ui.weak(format!("Review expires in {seconds} s"));
    let mut action = None;
    ui.horizontal_wrapped(|ui| {
        if button(ui, m, "Cancel") {
            action = Some(Action::Cancel);
        }
        let label = if !form.reviewed {
            "Review setup…"
        } else {
            match offer.operation {
                Operation::Access => "Save sender rules",
                Operation::SetToken => "Save token",
                Operation::ClearToken => "Clear token",
            }
        };
        let approve = ui.add_enabled(form.ready(offer), Button::new(label).corner_radius(2.));
        m.watch(label, &approve);
        if approve.clicked() {
            action = Some(if form.reviewed {
                Action::Confirm
            } else {
                Action::ReviewSetup
            });
        }
    });
    action
}
