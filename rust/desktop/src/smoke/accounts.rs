use super::*;
use crate::accounts::{Region, Stage};
use serde_json::{Value, json};

#[derive(Default)]
pub(crate) struct Fixture {
    enabled: bool,
    step: u8,
    pending: Option<String>,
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
        if !crate::accounts::intercept(cmd) {
            return None;
        }
        let kind = cmd["type"].as_str().unwrap();
        if !self.enabled {
            if env::var("VARIANT1_NATIVE_SMOKE").as_deref() == Ok("1") {
                assert_eq!(
                    kind, "config:get",
                    "No account writes in desktop smoke tests"
                );
            }
            return None;
        }
        let step = self.step;
        self.step += 1;
        let id = cmd["request_id"].as_str().unwrap();
        let global = "minimax-oauth";
        let china = "minimax-oauth-cn";
        let (region, host, revision) = if step < 5 {
            (global, "api.minimax.io", 41)
        } else {
            (china, "api.minimaxi.com", 92)
        };
        match step {
            0 => {
                assert_eq!(kind, "config:get");
                None
            }
            1 | 4 | 7 | 9 => {
                assert_eq!(kind, "config:get");
                assert!(self.pending.is_none());
                let connected = step != 9;
                Some(json!({"type":"config","request_id":id,
                    "providers":[{"name":global,"auth_methods":["oauth"]},{"name":china,"auth_methods":["oauth"]}],
                    "credential_revision_by_provider":{(global):41,(china):if connected {92} else {93}},
                    "oauth_by_provider":{
                        (global):{"stored":false,"connected":false,"usable":false,"needs_refresh":false},
                        (china):{"stored":connected,"connected":connected,"usable":connected,"needs_refresh":false}
                    }
                }))
            }
            2 | 5 => {
                assert_eq!(
                    cmd,
                    &json!({"type":"cloud:oauth:start","provider":region,"request_id":id,"open_browser":false,"expected_revision":revision})
                );
                assert!(self.pending.replace(id.to_owned()).is_none());
                Some(
                    json!({"type":"cloud:oauth:pending","provider":region,"request_id":id,
                    "verification_url":format!("https://{host}/verify?user_code=ABCD-1234"),
                    "user_code":"ABCD-1234","expires_in":300}),
                )
            }
            3 | 6 => {
                assert_eq!(
                    cmd,
                    &json!({"type":"cloud:oauth:cancel","provider":region,"request_id":self.pending.take().unwrap()})
                );
                Some(
                    json!({"type":"cloud:oauth:cancelled","provider":region,"request_id":id,"cancelled":true}),
                )
            }
            8 => {
                assert_eq!(
                    cmd,
                    &json!({"type":"cloud:oauth:disconnect","provider":region,"request_id":id,"expected_revision":revision})
                );
                Some(json!({"type":"cloud:oauth:disconnected","provider":region,"request_id":id}))
            }
            _ => panic!("Account action replayed"),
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
        let waiting=panel.is_some_and(|a|matches!(&a.stage,Stage::Waiting{device:Some(device),..} if device.code.as_str()=="ABCD-1234"));
        let hit = match (self.step, self.answer_step) {
            (_, 0) | (13, 11) => "Settings",
            (_, 1) | (13, 12) => "Account settings",
            (_, 2) if ready => {
                for region in Region::ALL {
                    let status = panel
                        .unwrap()
                        .status(region)
                        .expect("Native provider status");
                    assert!(!status.stored && !status.connected);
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
            (13, 5 | 9 | 14) => "Confirm account change",
            (13, 6) if waiting => {
                self.snapshot(ctx, "device");
                ""
            }
            (13, 7) if self.output.join("device.png").is_file() => "Cancel sign-in",
            (13, 8) if ready => "MiniMax China",
            (13, 10) if waiting => "Close settings",
            (13, 13) if ready => "Disconnect MiniMax China",
            (13, 15) if ready => {
                assert!(!panel.unwrap().status(Region::China).unwrap().stored);
                "Close settings"
            }
            (13, 16) | (32, 3) if !app.settings.open && panel.is_none() => return false,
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
