use super::*;
use crate::accounts::{Connection, Helper, Stage};
use serde_json::{Value, json};

pub(super) fn selected() -> Option<Helper> {
    let id = env::var("VARIANT1_NATIVE_HELPER").ok()?;
    Some(
        Helper::ALL
            .into_iter()
            .find(|h| h.id() == id)
            .expect("Unknown helper fixture"),
    )
}

pub(super) fn saved_config(cmd: &Value) -> Value {
    let id = cmd["request_id"].as_str().unwrap();
    assert!(id.starts_with("native-accounts-"));
    assert_eq!(cmd, &json!({"type":"config:get","request_id":id}));
    json!({"type":"config","request_id":id,"credential_revision_by_provider":{"lmstudio":17},
        "providers":[{"name":"lmstudio","custom":false,"origin":"builtin","auth_style":"desktop",
            "api_style":"openai.chat_completions","desktop_check":true,"base_url":"http://127.0.0.1:1234/v1",
            "base_url_editable":false,"auth_methods":["api_key"],"api_key_configured":true,"credential_count":1,
            "connection":{"state":"unchecked","checked_at":0}}]})
}

pub(super) fn reply(helper: Helper, cmd: &Value, checks: u8) -> Value {
    let id = cmd["request_id"].as_str().unwrap();
    assert!(id.starts_with("native-accounts-") && id.len() <= 128);
    let mut expected = json!({"type":"cloud:provider:check","request_id":id,
        "provider":helper.id(),"check_desktop":true});
    let state = match checks {
        0 => "service_ready",
        1 => "unavailable",
        2 if helper == Helper::LmStudio => {
            expected["expected_revision"] = json!(17);
            expected["use_saved_key"] = true.into();
            "service_ready"
        }
        _ => panic!("Desktop helper check repeated"),
    };
    assert_eq!(cmd, &expected);
    json!({"type":"cloud:provider:checked","provider":helper.id(),"request_id":id,
        "connection":{"state":state,"detail":"Synthetic response","checked_at":123.5}})
}

impl Smoke {
    pub(super) fn helper(&mut self, app: &Desktop, ctx: &Context, helper: Helper) -> bool {
        if !matches!(self.step, 13 | 32) {
            return false;
        }
        if !app.deck.ready() || app.deck.active != self.first {
            return true;
        }
        let panel = app.accounts.as_ref();
        let reviewing =
            panel.is_some_and(|a| matches!(a.stage, Stage::ReviewLmStudio { revision: 17, .. }));
        let state = panel
            .filter(|a| matches!(a.stage, Stage::Ready))
            .and_then(|a| a.helper(helper));
        let hit = match self.answer_step {
            0 => "Settings",
            1 => "Account settings",
            2 if state == Some(Connection::Unchecked) => {
                assert!(!panel.unwrap().uses_saved_key(helper));
                assert!(
                    app.deck
                        .catalog
                        .iter()
                        .all(|c| c.key.provider != helper.id())
                );
                if self.step == 32 {
                    "Close settings"
                } else {
                    self.catalog_revision = app.deck.catalog_revision;
                    helper.label()
                }
            }
            3 if self.step == 32 && !app.settings.open => return false,
            3 if state == Some(Connection::Listed)
                && app.deck.catalog_revision > self.catalog_revision =>
            {
                assert!(
                    app.deck
                        .catalog
                        .iter()
                        .all(|c| c.key.provider != helper.id())
                );
                self.snapshot(ctx, "helper-listed");
                ""
            }
            4 if self.output.join("helper-listed.png").is_file() => {
                self.catalog_revision = app.deck.catalog_revision;
                helper.label()
            }
            5 if state == Some(Connection::Unavailable)
                && app.deck.catalog_revision > self.catalog_revision =>
            {
                self.snapshot(ctx, "helper-unavailable");
                ""
            }
            6 if self.output.join("helper-unavailable.png").is_file() => {
                if helper == Helper::LmStudio {
                    "Refresh accounts"
                } else {
                    "Close settings"
                }
            }
            7 | 10
                if state == Some(Connection::Unchecked)
                    && panel.unwrap().uses_saved_key(helper) =>
            {
                helper.label()
            }
            8 if reviewing => {
                self.snapshot(ctx, "helper-review");
                ""
            }
            9 if reviewing && self.output.join("helper-review.png").is_file() => {
                "Cancel key review"
            }
            11 if reviewing => {
                self.catalog_revision = app.deck.catalog_revision;
                "Use saved key"
            }
            12 if state == Some(Connection::Listed)
                && app.deck.catalog_revision > self.catalog_revision =>
            {
                assert!(panel.unwrap().uses_saved_key(helper));
                "Close settings"
            }
            7 | 13 if !app.settings.open && app.accounts.is_none() => return false,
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
            "Native smoke step {} desktop provider {}",
            self.step, self.answer_step
        );
        true
    }
}
