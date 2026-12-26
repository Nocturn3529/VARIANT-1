use super::*;
use crate::accounts::{Action, Provider, Stage, fixture};
use serde_json::{Value, json};

#[derive(Default)]
pub(crate) struct Fixture {
    enabled: bool,
    step: u8,
    pending: Option<String>,
    checks: u8,
}

impl Fixture {
    pub(crate) fn load() -> Self {
        let enabled = env::var("VARIANT1_NATIVE_ACCOUNTS").as_deref() == Ok("1");
        if enabled {
            Smoke::load()
                .expect("Disposable account smoke")
                .fixture_root();
        }
        Self {
            enabled,
            ..Default::default()
        }
    }

    pub(crate) fn reply(&mut self, cmd: &Value) -> Option<Value> {
        #[cfg(all(unix, not(feature = "bundled")))]
        if cmd["provider"] == Provider::Google.id()
            || super::google::enabled() && crate::accounts::intercept(cmd)
        {
            assert!(super::google::enabled());
            Smoke::load()
                .expect("Isolated Google fixture")
                .fixture_root();
            let step = self.step;
            self.step += 1;
            return legacy_reply(cmd, step, Provider::Google);
        }
        if (cmd["type"] == "cloud:provider:check" && cmd["provider"] != Provider::ChatGpt.id())
            || cmd.get("check_desktop").is_some()
            || cmd.get("use_saved_key").is_some()
        {
            let helper = super::helper::selected()
                .expect("No desktop probes outside a synthetic helper fixture");
            Smoke::load()
                .expect("Isolated provider fixture")
                .fixture_root();
            assert_ne!(env::var("VARIANT1_NATIVE_RESTORE").as_deref(), Ok("1"));
            let result = super::helper::reply(helper, cmd, self.checks);
            self.checks += 1;
            return Some(result);
        }
        if cmd["type"]
            .as_str()
            .is_some_and(|kind| kind.starts_with("credentials:access"))
        {
            let step = self.step;
            self.step += 1;
            return super::access::reply(cmd, step);
        }
        if !crate::accounts::intercept(cmd) {
            return None;
        }
        let kind = cmd["type"].as_str().unwrap();
        if super::workspace::enabled() || cmd["provider"] == Provider::Workspace.id() {
            assert!(super::workspace::enabled());
            Smoke::load()
                .expect("Isolated Console fixture")
                .fixture_root();
            let step = self.step;
            self.step += 1;
            return legacy_reply(cmd, step, Provider::Workspace);
        }
        if super::endpoints::enabled() || kind.starts_with("cloud:custom-endpoint:") {
            assert!(super::endpoints::enabled());
            Smoke::load()
                .expect("Isolated custom endpoint fixture")
                .fixture_root();
            let step = self.step;
            self.step += 1;
            return super::endpoints::reply(cmd, step);
        }
        if super::keys::enabled() {
            Smoke::load()
                .expect("Isolated API key fixture")
                .fixture_root();
            let step = self.step;
            self.step += 1;
            return super::keys::reply(cmd, step);
        }
        if super::foundry::enabled()
            || kind.starts_with("cloud:foundry:")
            || kind.starts_with("cloud:credential:")
        {
            assert!(
                super::foundry::enabled(),
                "No account writes outside a Foundry fixture"
            );
            Smoke::load()
                .expect("Isolated Foundry fixture")
                .fixture_root();
            let step = self.step;
            self.step += 1;
            return super::foundry::reply(cmd, step);
        }
        if !self.enabled {
            if env::var("VARIANT1_NATIVE_SMOKE").as_deref() == Ok("1") {
                assert_eq!(
                    kind, "config:get",
                    "No account writes in desktop smoke tests"
                );
                if self.checks == 2
                    && super::helper::selected() == Some(crate::accounts::Helper::LmStudio)
                {
                    assert_eq!(self.step, 0);
                    self.step += 1;
                    return Some(super::helper::saved_config(cmd));
                }
            }
            return None;
        }
        let step = self.step;
        self.step += 1;
        let id = cmd["request_id"].as_str().unwrap();
        if step > 0 {
            assert_ne!(env::var("VARIANT1_NATIVE_RESTORE").as_deref(), Ok("1"));
        }
        match step {
            0 | 1 | 4 | 7 | 9 | 11 | 13 => {
                assert_eq!(cmd, &json!({"type":"config:get","request_id":id}));
                assert!(self.pending.is_none());
                if step == 0 {
                    return None;
                }
                let mut frame = fixture::config(id, step >= 4, matches!(step, 7 | 9));
                if step == 11 {
                    fixture::legacy(&mut frame, Provider::Xai);
                }
                Some(frame)
            }
            2 | 5 => {
                assert_eq!(
                    cmd,
                    &json!({"type":"cloud:oauth:start","provider":"chatgpt","request_id":id,"open_browser":false,
                    "registration_id":if step==2 {""} else {fixture::REGISTRATION},"expected_revision":18})
                );
                assert!(self.pending.replace(id.to_owned()).is_none());
                Some(fixture::pending(id, step == 5))
            }
            3 | 6 => {
                assert_eq!(
                    cmd,
                    &json!({"type":"cloud:oauth:cancel","provider":"chatgpt","request_id":self.pending.take().unwrap()})
                );
                Some(
                    json!({"type":"cloud:oauth:cancelled","provider":"chatgpt","request_id":id,"cancelled":true}),
                )
            }
            8 => {
                assert_eq!(
                    cmd,
                    &json!({"type":"cloud:provider:check","provider":"chatgpt","request_id":id,"expected_revision":19})
                );
                Some(
                    json!({"type":"cloud:provider:checked","provider":"chatgpt","request_id":id,"connection":{"state":"ready","checked_at":1.0}}),
                )
            }
            10 => Some(disconnect(cmd, id, Provider::ChatGpt, 19)),
            12 => Some(disconnect(cmd, id, Provider::Xai, 37)),
            _ => panic!("Unexpected account change"),
        }
    }
}

fn disconnect(cmd: &Value, id: &str, provider: Provider, revision: u64) -> Value {
    assert_eq!(
        cmd,
        &json!({"type":"cloud:oauth:disconnect","provider":provider.id(),"request_id":id,"expected_revision":revision})
    );
    json!({"type":"cloud:oauth:disconnected","provider":provider.id(),"request_id":id,"revoked":false})
}

fn legacy_reply(cmd: &Value, step: u8, provider: Provider) -> Option<Value> {
    let id = cmd["request_id"].as_str().unwrap();
    assert!(id.starts_with("native-accounts-"));
    if step > 0 {
        assert_ne!(env::var("VARIANT1_NATIVE_RESTORE").as_deref(), Ok("1"));
    }
    match step {
        0 | 1 | 3 => {
            assert_eq!(cmd, &json!({"type":"config:get","request_id":id}));
            if step == 0 {
                return None;
            }
            let mut frame = fixture::config(id, false, false);
            if step == 1 {
                fixture::legacy(&mut frame, provider);
            }
            Some(frame)
        }
        2 => Some(disconnect(cmd, id, provider, 37)),
        _ => panic!("Unexpected legacy account request"),
    }
}

impl Smoke {
    pub(super) fn accounts(&mut self, app: &Desktop, ctx: &Context) -> bool {
        if !matches!(self.step, 13 | 32) {
            return false;
        }
        if !app.deck.ready() || app.deck.active != self.first {
            return true;
        }
        let panel = app.accounts.as_ref();
        let ready = panel.filter(|a| matches!(a.stage, Stage::Ready));
        let chatgpt = ready.and_then(|a| a.status(Provider::ChatGpt));
        let waiting = panel.is_some_and(|a| {
            matches!(
                &a.stage,
                Stage::Waiting {
                    verification: Some(_),
                    ..
                }
            )
        });
        let review = |provider, action| {
            panel.is_some_and(
                |a| matches!(&a.stage,Stage::Review(r) if r.provider==provider && r.action==action),
            )
        };
        let hit = match (self.step, self.answer_step) {
            (_, 0) | (13, 12) => "Settings",
            (_, 1) | (13, 13) => "Account settings",
            (_, 2) if ready.is_some() => {
                assert!(
                    chatgpt
                        .is_some_and(|s| !s.stored && !s.connected && s.registrations.is_empty()),
                    "Expected passive ChatGPT status"
                );
                assert!(
                    Provider::ALL
                        .iter()
                        .filter(|p| **p != Provider::ChatGpt)
                        .all(|p| ready.unwrap().status(*p).is_none())
                );
                if self.step == 32 {
                    "Close settings"
                } else {
                    "Refresh accounts"
                }
            }
            (13, 3)
                if chatgpt.is_some_and(|s| s.available)
                    && app.manager.targets.contains_key("Continue with ChatGPT") =>
            {
                self.snapshot(ctx, "accounts");
                ""
            }
            (13, 4) if self.output.join("accounts.png").is_file() => "Continue with ChatGPT",
            (13, 5) if review(Provider::ChatGpt, Action::Connect) => {
                self.snapshot(ctx, "chatgpt-review");
                ""
            }
            (13, 6) if self.output.join("chatgpt-review.png").is_file() => "Confirm account change",
            (13, 7) if waiting => {
                self.snapshot(ctx, "chatgpt-browser");
                ""
            }
            (13, 8) if self.output.join("chatgpt-browser.png").is_file() => "Cancel sign-in",
            (13, 9) if chatgpt.is_some_and(|s| !s.stored && s.registrations.len() == 1) => {
                "Continue with ChatGPT"
            }
            (13, 10) if review(Provider::ChatGpt, Action::Connect) => "Confirm account change",
            (13, 11) if waiting => "Close settings",
            (13, 14) if chatgpt.is_some_and(|s| s.stored && s.usable) => "Check ChatGPT…",
            (13, 15) if review(Provider::ChatGpt, Action::Check) => "Confirm account change",
            (13, 16)
                if ready
                    .and_then(|a| a.notice)
                    .is_some_and(|s| s.contains("model list")) =>
            {
                "Disconnect ChatGPT"
            }
            (13, 17) if review(Provider::ChatGpt, Action::Disconnect) => {
                self.snapshot(ctx, "chatgpt-disconnect");
                ""
            }
            (13, 18) if self.output.join("chatgpt-disconnect.png").is_file() => {
                "Confirm account change"
            }
            (13, 19)
                if chatgpt.is_some_and(|s| !s.stored)
                    && ready.is_some_and(|a| a.status(Provider::Xai).is_some()) =>
            {
                assert!(
                    ready
                        .and_then(|a| a.notice)
                        .is_some_and(|s| s.contains("unconfirmed"))
                );
                "Disconnect xAI"
            }
            (13, 20) if review(Provider::Xai, Action::Disconnect) => {
                self.snapshot(ctx, "personal-disconnect");
                ""
            }
            (13, 21) if self.output.join("personal-disconnect.png").is_file() => {
                "Confirm account change"
            }
            (13, 22) if ready.is_some_and(|a| a.status(Provider::Xai).is_none()) => {
                "Close settings"
            }
            (13, 23) | (32, 3) if !app.settings.open && panel.is_none() => return false,
            _ => return true,
        };
        if !hit.is_empty() {
            let Some(&pos) = app.manager.targets.get(hit) else {
                return true;
            };
            if self.target.replace(pos) != Some(pos) {
                return true;
            }
            self.target = None;
            self.click(pos);
        }
        self.answer_step += 1;
        eprintln!(
            "Native smoke step {} accounts {}",
            self.step, self.answer_step
        );
        true
    }
}
