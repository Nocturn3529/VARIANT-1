use super::{Action, button, field, sidebar};
use crate::messaging::live::{Adapter, Choice, Review, Start, State};
use eframe::egui::{Button, RichText, TextEdit, Ui};
use std::time::Instant;

pub(super) fn controls(ui: &mut Ui, m: &mut sidebar::Manager) -> Option<Action> {
    let mut next = None;
    ui.horizontal_wrapped(|ui| {
        ui.weak("This launch");
        for (label, adapter) in [
            ("Read Telegram…", Adapter::Telegram),
            ("Read Discord…", Adapter::Discord),
        ] {
            if button(ui, m, label) {
                next = Some(Action::Live(Choice::Read(adapter)));
            }
        }
    });
    ui.separator();
    next
}

fn ids(ui: &mut Ui, label: &str, entries: &[String]) {
    field(
        ui,
        label,
        if entries.is_empty() {
            RichText::new("None").weak()
        } else {
            RichText::new(entries.join(", ")).monospace()
        },
    );
}

#[cfg(test)]
#[test]
fn an_ended_bot_can_be_reviewed_and_dismissed_after_a_broken_gateway_read() {
    use super::super::tests::render;
    use crate::messaging::Panel;
    use eframe::egui::Context;
    use serde_json::json;
    for width in [280., 550.] {
        let ctx = Context::default();
        let now = Instant::now();
        let (mut panel, initial) = Panel::open(1, now).unwrap();
        panel.enable_live("current");
        panel.receive(
            1,
            &json!({"type":"messaging:gateway","config_error":"unreadable",
            "client_request_id":initial["client_request_id"]}),
            now,
        );
        let draw = |panel: &mut Panel, hit| {
            render(&ctx, hit, width, |ui| {
                super::draw(ui, panel, 1, &mut sidebar::Manager::default())
            })
        };
        let (labels, message) = draw(&mut panel, None);
        assert!(message.is_none());
        let read = draw(&mut panel, Some(labels["Read Discord…"])).1.unwrap();
        assert_eq!(read["adapter"], "discord");
        assert_eq!(read["bot_id"], "");
        assert_eq!(read["type"], "messaging:live:review");
        panel.receive(1,&json!({"type":"messaging:live:result","operation":"review","status":"review",
            "adapter":"discord","client_request_id":read["client_request_id"], "action":"stop","bot_id":"123",
            "connection_id":"e".repeat(64),"review_id":"f".repeat(64),"phase":"ended","remaining_ms":120000}),now);
        let (labels, message) = draw(&mut panel, None);
        assert!(message.is_none());
        for label in ["Ended", "123", "Stop connection", "Back"] {
            assert!(labels.contains_key(label), "{label}");
        }
        assert!(
            !labels
                .keys()
                .any(|s| s.contains(&"e".repeat(64)) || s.contains(&"f".repeat(64)))
        );
        assert!(draw(&mut panel, Some(labels["Back"])).1.is_none());
        assert!(panel.live.idle());
    }
}

fn review_start(ui: &mut Ui, adapter: Adapter, start: &Start) {
    let rules = &start.rules;
    ui.label(if start.prior_identity{
        "The saved token must match the previously verified bot ID."
    }else{
        "The saved token must match the public bot ID you entered. A successful check will link this bot to the profile."
    });
    match adapter {
        Adapter::Telegram => {
            ui.label("The app checks the token with getMe at api.telegram.org. After verification it can poll for messages, download attachments and send replies there.");
        }
        Adapter::Discord => {
            ui.label("The app checks the token with discord.com/api/v10/users/@me. After verification it can use discord.com, wss://gateway.discord.gg, verified regional gateway-*.discord.gg hosts, cdn.discordapp.com and media.discordapp.net.");
        }
    }
    ui.separator();
    ui.strong("Who can send messages");
    ui.label(if rules.allow_all {
        "All users can send messages, subject to the conversation and message rules."
    } else if rules.allowed_users.is_empty() && !rules.allowed_conversations.is_empty() {
        "Anyone in the listed conversations can send messages."
    } else if rules.allowed_users.is_empty() {
        "Only paired users can send messages."
    } else {
        "Listed and paired users can send messages. Pairing bypasses the user list."
    });
    ids(ui, "Listed users", &rules.allowed_users);
    ids(ui, "Paired users", &rules.paired_users);
    if rules.allowed_conversations.is_empty() {
        ui.label("No conversation restriction.");
    } else {
        ids(ui, "Conversations", &rules.allowed_conversations);
        ui.label("Everyone is limited to the listed conversations, including paired users.");
    }
    ui.label(if rules.prefix_required {
        "A message prefix is required."
    } else {
        "No message prefix is required."
    });
    if adapter == Adapter::Discord {
        ui.label(if rules.mention_only {
            "Server messages require a mention or a reply to this bot."
        } else {
            "Server messages can reach this bot without a mention."
        });
    }
    ui.separator();
    ui.strong("Saved work on this computer");
    let queue = &start.queue;
    ui.label(format!("{} queued model turns can run. {} previous turn receipts can be checked for replies without rerunning the turns.",queue.model_turns,queue.reconcile));
    ui.label(format!("{} replies can resume from the next unsent part. {} sends have unknown outcomes and won’t be retried. {} items remain on hold.",queue.queued_replies,queue.unconfirmed_sends,queue.held));
    ui.label("The provider may have more messages waiting. Allowed messages and attachments can reach a paid model in an existing messaging chat or a new chat using the default model.");
    ui.label("This connection applies across this profile until stopped or the app exits. It can reconnect automatically and retry known unsent parts. Pairings and delivery records remain saved.");
}

#[cfg(test)]
#[test]
fn start_discloses_access_destinations_and_backlog_without_sending() {
    use crate::messaging::{Panel, tests::fixture};
    use eframe::egui::{Context, Pos2, RawInput, Rect, Shape, vec2};
    use serde_json::json;
    for (adapter, site) in [
        (Adapter::Telegram, "api.telegram.org"),
        (Adapter::Discord, "gateway.discord.gg"),
    ] {
        for width in [280., 550.] {
            let ctx = Context::default();
            let now = Instant::now();
            let mut panel: Box<Panel> = fixture(now);
            panel.enable_live("current");
            let read = panel
                .act(1, Action::Live(Choice::Read(adapter)), now)
                .unwrap();
            panel.receive(1,&json!({"type":"messaging:live:result","operation":"review","status":"review",
                "adapter":read["adapter"],"client_request_id":read["client_request_id"],"bot_id":"123","action":"start","phase":"offline",
                "prior_identity":true,"credential":"saved_bot_token","connection_id":"a".repeat(64),"review_id":"b".repeat(64),"remaining_ms":120000,
                "access":{"allow_all":false,"mention_only":false,"prefix_required":true,"allowed_users":["777"],"allowed_conversations":["999"],"paired_users":["888"]},
                "queue":{"model_turns":11,"reconcile":12,"queued_replies":13,"unconfirmed_sends":14,"held":15}}),now);
            let mut out = ctx.run_ui(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 3800.))),
                    ..Default::default()
                },
                |ui| {
                    assert!(
                        super::draw(ui, &mut panel, 1, &mut sidebar::Manager::default()).is_none()
                    );
                },
            );
            out.textures_delta.clear();
            let mut labels = String::new();
            for shape in &out.shapes {
                if let Shape::Text(text) = &shape.shape {
                    let center = text.visual_bounding_rect().center();
                    assert!(center.x >= 0. && center.x < width && shape.clip_rect.contains(center));
                    labels.push_str(text.galley.text());
                    labels.push('\n');
                }
            }
            for term in [
                site,
                "123",
                "777",
                "888",
                "999",
                "11 queued",
                "12 previous",
                "13 replies",
                "14 sends",
                "15 items",
                "paid model",
                "Back",
                "Connect for this launch",
            ] {
                assert!(labels.contains(term), "{term}");
            }
            assert!(!labels.contains(&"b".repeat(64)));
        }
    }
}

fn review(ui: &mut Ui, m: &mut sidebar::Manager, review: &Review, now: Instant) -> Option<Action> {
    ui.strong(if review.start.is_some() {
        "Connect for this launch?"
    } else {
        "Stop this connection?"
    });
    field(ui, "Service", RichText::new(review.adapter.title()));
    field(
        ui,
        "Public bot ID",
        RichText::new(review.bot_id()).monospace(),
    );
    field(ui, "Status", RichText::new(review.phase));
    let confirm = if let Some(start) = &review.start {
        review_start(ui, review.adapter, start);
        "Connect for this launch"
    } else {
        if review.phase == "Ended" {
            ui.label("This connection has ended. Stop it to clear the previous attempt before reviewing another connection.");
        }
        ui.label("Stop this bot across the profile. Messages and model requests already in flight may still complete. This keeps the saved account, rules and pairings.");
        "Stop connection"
    };
    let remaining = review
        .deadline
        .saturating_duration_since(now)
        .as_millis()
        .div_ceil(1000);
    ui.weak(format!("Review expires in {remaining} s"));
    let mut action = None;
    ui.horizontal_wrapped(|ui| {
        if button(ui, m, "Back") {
            action = Some(Action::Live(Choice::Back));
        }
        if button(ui, m, confirm) {
            action = Some(Action::Live(Choice::Confirm));
        }
    });
    action
}

pub(super) fn draw(
    ui: &mut Ui,
    m: &mut sidebar::Manager,
    state: &mut State,
    now: Instant,
) -> Option<Action> {
    match state {
        State::Idle => None,
        State::Waiting(p) => {
            ui.weak(if p.deciding() {
                "Waiting for the connection result…"
            } else {
                "Reading the saved connection…"
            });
            None
        }
        State::Review(r) => review(ui, m, r, now),
        State::NeedId(adapter, text) => {
            ui.strong(format!("Check the {} bot", adapter.title()));
            ui.label("Enter the bot’s public numeric ID. Keep the bot token private. This check reads local settings only.");
            ui.add(
                TextEdit::singleline(text)
                    .char_limit(32)
                    .hint_text("Public bot ID"),
            );
            let valid = adapter.valid_id(text, false);
            if !text.is_empty() && !valid {
                ui.label("Use the full positive numeric ID without spaces or leading zeros.");
            }
            let mut action = None;
            ui.horizontal_wrapped(|ui| {
                if button(ui, m, "Back") {
                    action = Some(Action::Live(Choice::Back));
                }
                if ui
                    .add_enabled(valid, Button::new("Read connection…").corner_radius(3.))
                    .clicked()
                {
                    action = Some(Action::Live(Choice::UseId));
                }
            });
            action
        }
    }
}
