use super::*;
use crate::messaging::schema::{Field, Kind, Schema};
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
    ui.label("Edit an account while it’s disabled and disconnected. Enable it in Policy, then connect separately.");
    let mut action = None;
    for (name, title) in [("telegram", "Telegram"), ("discord", "Discord")] {
        let Some(row) = data.policies.get(name) else {
            continue;
        };
        ui.separator();
        ui.push_id(name, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.strong(title);
                if let Some(address) = row.schema.as_ref().and_then(|s| s.guide(name)) {
                    ui.hyperlink_to(
                        if name == "telegram" {
                            "BotFather ↗"
                        } else {
                            "Developer Portal ↗"
                        },
                        address,
                    );
                }
                ui.weak(if !row.idle || row.enabled {
                    "Disable first"
                } else if row.direct_token == Some(true) {
                    "Token saved"
                } else {
                    "No verified token"
                });
            });
            let Some(schema) = row.schema.as_ref() else {
                ui.weak("The host didn’t supply a supported setup form.");
                return;
            };
            if let Some(token) = schema.get(Kind::Token) {
                ui.weak(format!(
                    "{}{}  ·  {}",
                    token.label,
                    if token.required { " required" } else { "" },
                    if token.placeholder.is_empty() {
                        "Use a dedicated bot account."
                    } else {
                        &token.placeholder
                    }
                ));
            }
            ui.horizontal_wrapped(|ui| {
                for (index, offer) in setup
                    .offers
                    .iter()
                    .enumerate()
                    .filter(|(_, o)| o.adapter == name)
                {
                    let response = ui.add(Button::new(format!("{}…", offer.label())));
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
    ui.weak("Sender rules include advanced fields. Revoke a token at the service to invalidate it everywhere.");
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

fn token(ui: &mut Ui, offer: &Offer, form: &mut Form, spec: &Field) {
    endpoint(ui, &offer.adapter);
    if offer.operation == Operation::ClearToken {
        ui.label("This clears the encrypted token from this profile. It does not revoke the token at the service. Existing history may prevent saving a replacement here.");
    } else {
        if offer.configured {
            ui.strong("This replaces the current bot token.");
        }
        ui.label("The token is stored encrypted in this profile. Enabling the bot separately can allow it to use the token at these addresses, including in older versions that use this profile.");
        if form.reviewed {
            ui.weak("A new token was entered. It stays hidden.");
        } else {
            ui.label(format!(
                "{}{}",
                spec.label,
                if spec.required { " *" } else { "" }
            ));
            let mut field = TextEdit::singleline(&mut *form.token)
                .id_salt(("bot-token", &offer.adapter))
                .password(true)
                .hint_text(if spec.placeholder.is_empty() {
                    spec.label.as_str()
                } else {
                    &spec.placeholder
                })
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

fn ids(ui: &mut Ui, label: &str, buf: &mut String, hint: &str) {
    ui.label(label);
    ui.add(
        TextEdit::multiline(buf)
            .id_salt(label)
            .hint_text(hint)
            .desired_rows(2)
            .desired_width(f32::INFINITY)
            .font(TextStyle::Monospace),
    );
}

fn setting(ui: &mut Ui, field: &Field, form: &mut Form) {
    let label = &field.label;
    match field.kind {
        Kind::Users => ids(ui, label, &mut form.users, &field.placeholder),
        Kind::Prefix => {
            ui.label(label);
            ui.add(
                TextEdit::singleline(&mut form.prefix)
                    .desired_width(f32::INFINITY)
                    .hint_text(if field.placeholder.is_empty() {
                        "Optional"
                    } else {
                        &field.placeholder
                    }),
            );
        }
        Kind::Mentions => {
            ui.checkbox(&mut form.mentions, label);
            ui.weak("Replies to the bot also qualify.");
        }
        Kind::Poll => {
            if let Some(seconds) = &mut form.poll {
                ui.horizontal_wrapped(|ui| {
                    ui.label(label);
                    ui.add(DragValue::new(seconds).range(5..=50).suffix(" s"));
                    if ui.small_button("Reset to 25 s").clicked() {
                        *seconds = 25;
                    }
                });
                ui.weak("Telegram waits 5–50 seconds for new messages per request.");
            }
        }
        Kind::Token => {}
    }
}

fn edit_rules(ui: &mut Ui, offer: &Offer, form: &mut Form, schema: &Schema) {
    ui.label("Enter decimal IDs separated by commas or new lines, up to 128 per list.");
    if offer.adapter == "telegram" {
        ui.weak("Telegram conversation IDs may be negative.");
    }
    ids(
        ui,
        "Allowed conversation IDs",
        &mut form.rooms,
        "All conversations if blank",
    );
    let public = || schema.fields.iter().filter(|f| f.kind != Kind::Token);
    for f in public().filter(|f| !f.advanced) {
        setting(ui, f, form);
    }
    let count = public().filter(|f| f.advanced).count();
    if count > 0 {
        CollapsingHeader::new(format!("Advanced fields ({count})"))
            .id_salt(("messaging advanced", &offer.adapter))
            .default_open(true)
            .show(ui, |ui| {
                for f in public().filter(|f| f.advanced) {
                    setting(ui, f, form);
                }
            });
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
    if let Some(seconds) = form.poll {
        field(ui, "Long poll", RichText::new(format!("{seconds} s")));
    }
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
            edit_rules(ui, offer, form, row.schema.as_ref()?);
        }
    } else {
        token(ui, offer, form, row.schema.as_ref()?.get(Kind::Token)?);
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
        let approve = ui.add_enabled(form.ready(offer), Button::new(label));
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
