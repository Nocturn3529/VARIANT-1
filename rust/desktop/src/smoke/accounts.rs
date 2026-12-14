use super::*;
use crate::accounts::{Provider, Stage};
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
        if cmd["provider"] == crate::accounts::google::ID
            || super::google::enabled() && crate::accounts::intercept(cmd)
        {
            assert!(super::google::enabled());
            Smoke::load()
                .expect("Isolated Google fixture")
                .fixture_root();
            let step = self.step;
            self.step += 1;
            return super::google::reply(cmd, step, &mut self.pending);
        }
        if cmd["type"] == "cloud:provider:check"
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
        if super::workspace::enabled() || cmd["provider"] == crate::accounts::workspace::ID {
            assert!(super::workspace::enabled());
            Smoke::load()
                .expect("Isolated Console fixture")
                .fixture_root();
            let step = self.step;
            self.step += 1;
            return super::workspace::reply(cmd, step, &mut self.pending);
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
        #[cfg(not(feature = "bundled"))]
        if step >= 12 {
            return Some(self.personal(step, cmd, id));
        }
        let global = "minimax-oauth";
        let china = "minimax-oauth-cn";
        let codex = "openai-codex";
        let (provider, address, revision) = match step {
            0..=4 => (
                global,
                "https://api.minimax.io/verify?user_code=ABCD-1234",
                41,
            ),
            5..=9 => (
                china,
                "https://api.minimaxi.com/verify?user_code=ABCD-1234",
                92,
            ),
            _ => (codex, "https://auth.openai.com/codex/device", 6),
        };
        match step {
            0 => {
                assert_eq!(kind, "config:get");
                None
            }
            1 | 4 | 7 | 9 | 12 => {
                assert_eq!(kind, "config:get");
                assert!(self.pending.is_none());
                let connected = step < 9;
                Some(json!({"type":"config","request_id":id,
                    "providers":[{"name":global,"auth_methods":["oauth"]},{"name":china,"auth_methods":["oauth"]},{"name":codex,"auth_methods":["oauth"],"api_style":"openai_codex.responses"}],
                    "credential_revision_by_provider":{(global):41,(codex):6,(china):if connected {92} else {93}},
                    "oauth_by_provider":{
                        (codex):{"stored":false,"connected":false,"usable":false,"needs_refresh":false,
                            "adapter":"openai_codex.responses","transport":"responses","managed_external":false,"auth_flow":""},
                        (global):{"stored":false,"connected":false,"usable":false,"needs_refresh":false},
                        (china):{"stored":connected,"connected":connected,"usable":connected,"needs_refresh":false}
                    }
                }))
            }
            2 | 5 | 10 => {
                assert_eq!(
                    cmd,
                    &json!({"type":"cloud:oauth:start","provider":provider,"request_id":id,"open_browser":false,"expected_revision":revision})
                );
                assert!(self.pending.replace(id.to_owned()).is_none());
                Some(
                    json!({"type":"cloud:oauth:pending","provider":provider,"request_id":id,
                    "verification_url":address,
                    "user_code":"ABCD-1234","expires_in":300}),
                )
            }
            3 | 6 | 11 => {
                assert_eq!(
                    cmd,
                    &json!({"type":"cloud:oauth:cancel","provider":provider,"request_id":self.pending.take().unwrap()})
                );
                Some(
                    json!({"type":"cloud:oauth:cancelled","provider":provider,"request_id":id,"cancelled":true}),
                )
            }
            8 => {
                assert_eq!(
                    cmd,
                    &json!({"type":"cloud:oauth:disconnect","provider":provider,"request_id":id,"expected_revision":revision})
                );
                Some(json!({"type":"cloud:oauth:disconnected","provider":provider,"request_id":id}))
            }
            _ => panic!("Account action replayed"),
        }
    }

    #[cfg(not(feature = "bundled"))]
    fn personal(&mut self, step: u8, cmd: &Value, id: &str) -> Value {
        use crate::accounts::personal_fixture;
        match step {
            12 | 15 | 17 => {
                assert_eq!(cmd["type"], "config:get");
                assert!(self.pending.is_none());
                personal_fixture::config(id, step != 17)
            }
            13 => {
                assert_eq!(
                    cmd,
                    &json!({"type":"cloud:oauth:start","provider":"xai",
                    "request_id":id,"open_browser":false,"expected_revision":37,
                    "expected_policy":"subscription_first","personal_use_confirmed":true})
                );
                assert!(self.pending.replace(id.to_owned()).is_none());
                personal_fixture::pending(id)
            }
            14 => {
                assert_eq!(
                    cmd,
                    &json!({"type":"cloud:oauth:cancel","provider":"xai",
                    "request_id":self.pending.take().unwrap()})
                );
                json!({"type":"cloud:oauth:cancelled","provider":"xai","request_id":id,"cancelled":true})
            }
            16 => {
                assert_eq!(
                    cmd,
                    &json!({"type":"cloud:oauth:disconnect","provider":"xai",
                    "request_id":id,"expected_revision":37,"expected_policy":"subscription_first",
                    "personal_use_confirmed":true,"accept_key_fallback":true})
                );
                json!({"type":"cloud:oauth:disconnected","provider":"xai","request_id":id})
            }
            _ => panic!("Personal account change replayed"),
        }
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
        let ready = panel.is_some_and(|a| matches!(a.stage, Stage::Ready));
        let waiting=panel.is_some_and(|a|matches!(&a.stage,Stage::Waiting{verification:Some(device),..} if device.code.as_ref().is_some_and(|code| code.as_str()=="ABCD-1234")));
        let hit = match (self.step, self.answer_step) {
            (_, 0) | (13, 11) => "Settings",
            (_, 1) | (13, 12) => "Account settings",
            (_, 2) if ready => {
                for provider in Provider::ALL {
                    if provider==Provider::Workspace {continue;}
                    #[cfg(all(unix, not(feature = "bundled")))]
                    if provider==Provider::Google {
                        assert!(panel.unwrap().status(provider).is_none());
                        continue;
                    }
                    let status = panel
                        .unwrap()
                        .status(provider)
                        .expect("Native provider status");
                    assert!(!status.stored && !status.connected);
                    #[cfg(not(feature = "bundled"))]
                    if provider == Provider::Xai {
                        assert!(status.available && status.personal.is_some());
                    }
                }
                if self.step == 32 {
                    "Close settings"
                } else {
                    "Refresh accounts"
                }
            }
            (13, 3) if ready && app.manager.targets.contains_key("MiniMax Global") => {
                self.snapshot(ctx, "accounts");
                ""
            }
            (13, 4) if self.output.join("accounts.png").is_file() => "MiniMax Global",
            (13, 5 | 9 | 14 | 16) => "Confirm account change",
            (13, 6) if waiting => {
                self.snapshot(ctx, "device");
                ""
            }
            (13, 7) if self.output.join("device.png").is_file() => "Cancel sign-in",
            (13, 8) if ready => "MiniMax China",
            (13, 10) if waiting => "Close settings",
            (13, 13) if ready => "Disconnect MiniMax China",
            (13, 15) if ready => {
                assert!(
                    !panel
                        .unwrap()
                        .status(Provider::MiniMaxChina)
                        .unwrap()
                        .stored
                );
                "OpenAI Codex"
            }
            (13, 17) if waiting => {
                self.snapshot(ctx, "codex-device");
                ""
            }
            (13, 18) if self.output.join("codex-device.png").is_file() => "Cancel sign-in",
            #[cfg(not(feature = "bundled"))]
            (13, 19) if ready => "xAI",
            #[cfg(not(feature = "bundled"))]
            (13, 20 | 24) if panel.is_some_and(|a| matches!(a.stage, Stage::Review(_))) => {
                self.snapshot(ctx, if self.answer_step == 20 {"personal-review"} else {"personal-disconnect"});
                ""
            }
            #[cfg(not(feature = "bundled"))]
            (13, 21) if self.output.join("personal-review.png").is_file() => "Confirm account change",
            #[cfg(not(feature = "bundled"))]
            (13, 22) if panel.is_some_and(|a| matches!(&a.stage, Stage::Waiting{verification:Some(v),..} if v.code.is_none())) => "Cancel sign-in",
            #[cfg(not(feature = "bundled"))]
            (13, 23) if ready => "Disconnect xAI",
            #[cfg(not(feature = "bundled"))]
            (13, 25) if self.output.join("personal-disconnect.png").is_file() => "Confirm account change",
            #[cfg(not(feature = "bundled"))]
            (13, 26) if ready => {
                assert!(!panel.unwrap().status(Provider::Xai).unwrap().stored);
                "Close settings"
            }
            #[cfg(feature = "bundled")]
            (13, 19) if ready => "Close settings",
            (13, 20 | 27) | (32, 3) if !app.settings.open && panel.is_none() => return false,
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
