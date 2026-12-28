use super::*;
use crate::accounts::{fixture, parse};
use serde_json::json;
use std::collections::HashMap;

#[test]
fn go_review_only_lists_on_confirmation_and_refreshes_the_local_picker_even_if_closed() {
    let now = Instant::now();
    let tmp = tempfile::tempdir().unwrap();
    for (width, close, epoch, success) in [
        (270., false, 1, true),
        (402., true, 1, true),
        (720., true, 2, true),
        (270., true, 1, false),
    ] {
        let ctx = Context::default();
        let mut app = Desktop::surface(
            Config::fixture(tmp.path()),
            Link::disconnected(),
            logo(&ctx),
            false,
        );
        app.deck.online(1);
        app.deck.active = "a".into();
        app.deck
            .ingest(json!({"type":"chat:session","session":{"id":"a","messages":[]}}));
        let (panel, read) = Accounts::open_go(now);
        assert_eq!(read["type"], "config:get");
        let mut frame = fixture::config(read["request_id"].as_str().unwrap(), false, false);
        fixture::key(
            &mut frame,
            "opencode-go",
            "https://opencode.ai/inference/go",
        );
        let mut screen = Screen::new(panel, width);
        assert!(screen.receive(frame).is_none());
        assert!(matches!(screen.panel.stage, Stage::ReviewGo { .. }));
        let cmd = screen.click("List Go models").unwrap();
        assert_eq!(cmd["type"], "cloud:provider:check");
        assert_eq!(cmd.as_object().unwrap().len(), 5);
        app.accounts = Some(screen.panel);
        if close {
            app.sync_accounts(&ctx, false);
            assert!(app.accounts.is_none());
            app.deck.epoch = epoch;
        }
        let reply = |id: &Value| {
            parse(json!({"type":"cloud:provider:checked","provider":"opencode-go",
            "request_id":id,"connection":{"state":if success {"ready"} else {"unavailable"},"checked_at":1.0}}), now).unwrap()
        };
        let unrelated = json!(format!("native-accounts-{}", uuid::Uuid::new_v4()));
        assert_eq!(app.account_commands(reply(&unrelated), now), [None, None]);
        let result = app.account_commands(reply(&cmd["request_id"]), now);
        if success && epoch == 1 {
            let [Some(options), None] = result else {
                panic!("one local refresh")
            };
            assert_eq!(
                options,
                json!({"type":"model:options","id":"a","request_id":options["request_id"]})
            );
            app.deck.ingest(
                json!({"type":"model:options","request_id":options["request_id"],
                "session_id":"a","current":null,"providers":[{"id":"opencode-go","mode":"cloud",
                "name":"OpenCode Go","models":[{"id":"example"}]}]}),
            );
            assert_eq!(app.deck.catalog.len(), 1);
            assert_eq!(app.deck.catalog[0].key.provider, "opencode-go");
            assert!(app.deck.setting.is_none());
        } else {
            assert_eq!(result, [None, None]);
        }
        assert_eq!(
            app.account_commands(reply(&cmd["request_id"]), now),
            [None, None]
        );
    }
}

fn panel(saved: bool, stored: bool, extra: impl FnOnce(&mut Value)) -> Accounts {
    let now = Instant::now();
    let (mut a, get) = Accounts::open(now);
    let mut frame = fixture::config(get["request_id"].as_str().unwrap(), saved, stored);
    extra(&mut frame);
    assert!(a.receive(parse(frame, now).unwrap(), now).is_none());
    a
}

struct Screen {
    ctx: Context,
    panel: Accounts,
    width: f32,
    labels: HashMap<String, Pos2>,
}

impl Screen {
    fn new(panel: Accounts, width: f32) -> Self {
        Self {
            ctx: Context::default(),
            panel,
            width,
            labels: HashMap::new(),
        }
    }

    fn draw(&mut self, click: Option<Pos2>) -> Option<Value> {
        let mut input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(self.width, 1450.))),
            ..Default::default()
        };
        if let Some(pos) = click {
            input.events.push(Event::PointerMoved(pos));
            for pressed in [true, false] {
                input.events.push(Event::PointerButton {
                    pos,
                    pressed,
                    button: PointerButton::Primary,
                    modifiers: Modifiers::NONE,
                });
            }
        }
        let mut cmd = None;
        let mut out = self.ctx.run_ui(input, |ui| {
            forms::settings_style(ui, false);
            if let Some(v) = actions(
                ui,
                &mut self.panel,
                &mut sidebar::Manager::default(),
                Instant::now(),
            ) {
                assert!(cmd.replace(v).is_none());
            }
        });
        out.textures_delta.clear();
        assert!(out.platform_output.commands.is_empty());
        self.labels.clear();
        for clipped in out.shapes {
            if let Shape::Text(t) = clipped.shape {
                let text = t.galley.text();
                if text.is_empty() {
                    continue;
                }
                for secret in [
                    "authorization?",
                    "authorize?",
                    "code_challenge",
                    "agent_name_hint",
                    "dynamic_agent_client",
                    "synthetic_public_registration",
                    "state=",
                    "127.0.0.1",
                ] {
                    assert!(!text.contains(secret));
                }
                let bounds = t.visual_bounding_rect();
                assert!(
                    bounds.right() <= self.width + 2. && bounds.left() >= -2.,
                    "{text:?} at {bounds:?} for {}pt",
                    self.width
                );
                self.labels.insert(text.into(), bounds.center());
            }
        }
        cmd
    }

    fn show(&mut self) {
        assert!(self.draw(None).is_none());
    }

    fn click(&mut self, label: &str) -> Option<Value> {
        self.show();
        let pos = *self
            .labels
            .get(label)
            .unwrap_or_else(|| panic!("Missing {label} in {:?}", self.labels.keys()));
        self.draw(Some(pos))
    }

    fn receive(&mut self, frame: Value) -> Option<Value> {
        let now = Instant::now();
        self.panel.receive(parse(frame, now).unwrap(), now)
    }
}

#[test]
fn private_link_requires_a_click_and_never_reaches_labels_or_the_clipboard() {
    for width in [270., 402., 720.] {
        for saved in [true, false] {
            let mut ui = Screen::new(panel(saved, false, |_| {}), width);
            assert!(ui.click("Continue with ChatGPT").is_none());
            let start = ui.click("Request private link").unwrap();
            let id = start["request_id"].as_str().unwrap();
            assert_eq!(start["type"], "cloud:oauth:start");
            assert_eq!(start["open_browser"], false);
            assert!(ui.receive(fixture::pending(id, saved)).is_none());
            ui.show();
            assert!(ui.panel.notice.is_none());
            assert!(ui.click("Open ChatGPT sign-in ↗").is_none());
            // The stand-in browser intentionally refuses the handoff in tests.
            assert!(ui.panel.notice.unwrap().contains("default browser"));
            let cmd = ui.click("Cancel sign-in").unwrap();
            assert_eq!(cmd["type"], "cloud:oauth:cancel");
            assert_eq!(cmd["request_id"], id);
        }
    }
}

#[test]
fn first_connection_and_removal_controls_remain_distinct_from_paid_routes() {
    for width in [270., 450., 720.] {
        let mut ui = Screen::new(
            panel(true, true, |f| {
                fixture::key(f, "opencode-go", "https://opencode.ai/inference/go");
                fixture::key(f, "minimax", "https://api.minimax.io/anthropic");
                fixture::key(f, "minimax-cn", "https://api.minimaxi.com/anthropic");
            }),
            width,
        );
        ui.panel.welcome = true;
        assert!(ui.click("Got it").is_none());
        ui.show();
        assert!(!ui.labels.contains_key("Got it"));
        assert!(!ui.labels.contains_key("Continue with ChatGPT"));
        for label in [
            "Using ChatGPT plan",
            "Manage usage ↗",
            "Check…",
            "OpenCode Go",
            "MiniMax",
            "MiniMax (China)",
            "API keys",
        ] {
            assert!(ui.labels.contains_key(label), "{label}");
        }
        assert!(ui.click("Disconnect…").is_none());
        let cmd = ui.click("Disconnect account").unwrap();
        assert_eq!(cmd["type"], "cloud:oauth:disconnect");
        assert_eq!(cmd["provider"], "chatgpt");
    }
}

#[test]
fn go_listing_is_explicit_while_minimax_does_not_offer_a_check() {
    for width in [270., 580.] {
        let mut ui = Screen::new(
            panel(false, false, |f| {
                fixture::key(f, "opencode-go", "https://opencode.ai/inference/go");
                fixture::key(f, "minimax", "https://api.minimax.io/anthropic");
            }),
            width,
        );
        assert!(ui.click("MiniMax").is_none());
        ui.show();
        assert!(!ui.labels.contains_key("List Go models…"));
        assert!(ui.labels.keys().any(|s| s.contains("M Plan key")));
        assert!(ui.click("All providers").is_none());
        assert!(ui.click("Back to accounts").is_none());
        assert!(ui.click("OpenCode Go").is_none());
        assert!(ui.click("List Go models…").is_none());
        ui.show();
        assert!(ui.labels.keys().any(|s| s.contains("Use balance")));
        let cmd = ui.click("List Go models").unwrap();
        assert_eq!(cmd["provider"], "opencode-go");
        assert_eq!(cmd["type"], "cloud:provider:check");
        assert!(cmd.get("key").is_none());
    }
}
#[test]
fn dormant_grok_replacement_explains_per_chat_billing_and_separate_voice_access() {
    let mut ui = Screen::new(
        panel(false, false, |f| {
            fixture::key(f, "xai", "https://api.x.ai/v1");
            f["oauth_by_provider"]["xai"] =
                serde_json::json!({"stored":false,"connected":false,"policy":"subscription_only"});
            let row = &mut f["providers"][1];
            row["configured"] = false.into();
            row["api_key_configured"] = false.into();
            row["api_key_review"]["xai_key_only"] = true.into();
        }),
        270.,
    );
    ui.panel.stage = Stage::ManageKeys("xai");
    ui.show();
    assert!(!ui.labels.contains_key("Add another key…"));
    assert!(ui.click("Replace key…").is_none());
    ui.show();
    for warning in [
        "Voice requires a separate service key",
        "again in each chat",
        "won’t switch automatically",
    ] {
        assert!(ui.labels.keys().any(|label| label.contains(warning)));
    }
    assert!(ui.click("Cancel").is_none());
    assert!(matches!(ui.panel.stage, Stage::ManageKeys("xai")));
}
#[test]
fn inactive_chatgpt_grants_only_offer_reviewed_removal() {
    let mut ui = Screen::new(
        panel(true, true, |f| {
            let view = &mut f["oauth_by_provider"]["chatgpt"];
            view["connected"] = false.into();
            view["usable"] = false.into();
            f["providers"][0]["configured"] = false.into();
        }),
        270.,
    );
    ui.show();
    assert!(ui.labels.keys().any(|s| s.contains("sign-in is inactive")));
    assert!(!ui.labels.contains_key("Check…") && !ui.labels.contains_key("Continue with ChatGPT"));
    assert!(ui.click("Disconnect…").is_none());
    ui.show();
    for warning in [
        "only for a verified sign-in",
        "removed locally only",
        "may be unconfirmed",
    ] {
        assert!(ui.labels.keys().any(|label| label.contains(warning)));
    }
    let cmd = ui.click("Disconnect account").unwrap();
    assert_eq!(
        cmd,
        serde_json::json!({"type":"cloud:oauth:disconnect","request_id":cmd["request_id"],"provider":"chatgpt","expected_revision":19})
    );
}
#[test]
fn unbound_or_invalid_go_keys_offer_replacement_or_removal_without_listing() {
    for (base, status) in [
        ("", "invalid"),
        ("", "ready"),
        ("https://opencode.ai/inference/go", "invalid"),
    ] {
        let mut ui = Screen::new(
            panel(false, false, |f| {
                fixture::key(f, "opencode-go", "https://opencode.ai/inference/go");
                let item = &mut f["credentials_by_provider"]["opencode-go"][0];
                item["base_url"] = base.into();
                item["status"] = status.into();
            }),
            270.,
        );
        assert!(ui.click("OpenCode Go").is_none());
        ui.show();
        assert!(
            ui.labels
                .keys()
                .any(|s| s.contains("Replace or remove invalid Go keys"))
        );
        for name in ["List Go models…", "Add another key…", "Enable…"] {
            assert!(!ui.labels.contains_key(name));
        }
        for name in ["Remove…", "Replace key…"] {
            assert!(ui.click(name).is_none());
            assert!(matches!(ui.panel.stage, Stage::ReviewKey(_)));
            assert!(ui.click("Cancel").is_none());
        }
    }
}
fn damaged(f: &mut Value) {
    let view = &mut f["oauth_by_provider"]["chatgpt"];
    for field in ["connected", "usable", "client_id_set", "account_id_present"] {
        view[field] = false.into();
    }
    view["local_removal_only"] = true.into();
    view["scope"] = "".into();
    view["registrations"] = serde_json::json!([]);
    f["providers"][0]["configured"] = false.into();
}

#[test]
fn only_the_explicit_damaged_offer_sends_the_local_only_disconnect() {
    let mut ui = Screen::new(panel(true, true, damaged), 270.);
    assert!(ui.click("Disconnect…").is_none());
    ui.show();
    assert!(
        ui.labels
            .keys()
            .any(|s| s.contains("Nothing will be sent to OpenAI"))
    );
    let cmd = ui.click("Remove locally").unwrap();
    assert_eq!(
        cmd,
        serde_json::json!({"type":"cloud:oauth:disconnect","provider":"chatgpt","request_id":cmd["request_id"],"expected_revision":19,"local_removal_only":true})
    );
    let reply = serde_json::json!({"type":"cloud:oauth:disconnected","provider":"chatgpt","request_id":cmd["request_id"],"revoked":false});
    assert_eq!(ui.receive(reply).unwrap()["type"], "config:get");
    assert!(ui.panel.notice.unwrap().contains("profile only"));
    for field in [
        "connected",
        "usable",
        "needs_refresh",
        "stored",
        "client_id_set",
        "account_id_present",
        "local_removal_only",
    ] {
        let bad = panel(true, true, |f| {
            damaged(f);
            let v = &mut f["oauth_by_provider"]["chatgpt"][field];
            *v = Value::Bool(*v != true);
        });
        assert!(bad.status(Provider::ChatGpt).is_none(), "{field}");
    }
}
