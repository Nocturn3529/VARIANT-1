use super::*;
use crate::accounts::{Stage, foundry::ID};
use serde_json::{Value, json};

const BASE: &str = "https://project.example.invalid/Api/v1";
const MODEL: &str = "Test/Deployment-V2:blue";

pub(super) fn enabled() -> bool {
    env::var("VARIANT1_NATIVE_FOUNDRY").as_deref() == Ok("1")
}

pub(super) fn reply(cmd: &Value, step: u8) -> Option<Value> {
    let id = cmd["request_id"].as_str().unwrap();
    assert!(id.starts_with("native-accounts-"));
    if step == 0 {
        assert_eq!(cmd["type"], "config:get");
        return None;
    }
    assert_ne!(env::var("VARIANT1_NATIVE_RESTORE").as_deref(), Ok("1"));
    let revision = step / 2;
    Some(match step {
        1 => {
            assert_eq!(
                cmd,
                &json!({"type":"cloud:foundry:save","provider":ID,"request_id":id,
                "approved":true,"base_url":BASE,"model":MODEL,"expected_revision":0})
            );
            json!({"type":"cloud:foundry:saved","provider":ID,"request_id":id,
                "base_url":BASE,"model":MODEL,"revision":1,"ok":true})
        }
        2 | 4 | 6 => {
            assert_eq!(cmd, &json!({"type":"config:get","request_id":id}));
            let keyed = step == 4;
            json!({"type":"config","request_id":id,"credential_revision_by_provider":{(ID):revision},
                "providers":[{"name":ID,"custom":false,"origin":"builtin","auth_style":"api_key",
                    "api_style":"openai.chat_completions","foundry_setup":true,"base_url":BASE,"model":MODEL,
                    "base_url_editable":true,"auth_methods":["api_key"],"api_key_configured":keyed,
                    "credential_count":u8::from(keyed),"configured":keyed}]})
        }
        3 | 5 => {
            let operation = if step == 3 { "set" } else { "clear" };
            let mut expected = json!({"type":format!("cloud:credential:{operation}"),
                "provider":ID,"request_id":id,"expected_revision":revision});
            if step == 3 {
                expected["key"] = "synthetic-marker".into();
                expected["base_url"] = BASE.into();
            }
            assert!(cmd == &expected, "Unexpected credential action");
            json!({"type":"cloud:credential:accepted","request_id":id,"provider":ID,
                "operation":operation,"revision":revision+1})
        }
        _ => panic!("Foundry command repeated"),
    })
}

impl Smoke {
    pub(super) fn foundry(&mut self, app: &Desktop, ctx: &Context) -> bool {
        if !matches!(self.step, 13 | 32) {
            return false;
        }
        if !app.deck.ready() || app.deck.active != self.first {
            return true;
        }
        let panel = app.accounts.as_ref();
        let ready = panel
            .filter(|p| matches!(p.stage, Stage::Ready))
            .and_then(|p| p.foundry.as_ref());
        let review = panel.and_then(|p| {
            if let Stage::ReviewFoundry(r) = &p.stage {
                Some(r)
            } else {
                None
            }
        });
        let mut input = None;
        let hit = match self.answer_step {
            0 => "Settings",
            1 => "Account settings",
            2 if ready.is_some() => {
                let row = ready.unwrap();
                assert!(row.target.base.is_empty() && row.target.model.is_empty() && row.keys == 0);
                if self.step == 32 {
                    "Close settings"
                } else {
                    "Set up Foundry…"
                }
            }
            3 if self.step == 32 && !app.settings.open => return false,
            3 => "Foundry endpoint",
            4 => {
                input = Some(BASE);
                ""
            }
            5 => "Foundry model",
            6 => {
                input = Some(MODEL);
                ""
            }
            7 => "Review settings",
            8 if review.is_some() => {
                self.snapshot(ctx, "foundry-destination");
                ""
            }
            9 if self.output.join("foundry-destination.png").is_file() => "Save settings",
            10 | 14 if ready.is_some_and(|r| r.target.model == MODEL && r.keys == 0) => {
                "Add API key…"
            }
            11 | 15 if review.is_some_and(|r| r.key.is_empty()) => "Foundry API key",
            12 => {
                input = Some("discard-marker");
                ""
            }
            13 if review.is_some_and(|r| r.ready()) => "Cancel",
            16 => {
                input = Some("synthetic-marker");
                ""
            }
            17 if review.is_some_and(|r| r.ready()) => {
                self.snapshot(ctx, "foundry-key");
                ""
            }
            18 if self.output.join("foundry-key.png").is_file() => "Save key",
            19 if ready.is_some_and(|r| r.configured && r.keys == 1) => "Remove keys…",
            20 if review.is_some() => "Remove all keys",
            21 if ready.is_some_and(|r| r.target.base == BASE && !r.configured && r.keys == 0) => {
                "Close settings"
            }
            22 if !app.settings.open && panel.is_none() => {
                assert!(app.deck.current().unwrap().draft.is_empty());
                return false;
            }
            _ => return true,
        };
        if let Some(text) = input {
            self.input.push(Event::Text(text.into()));
        } else if !hit.is_empty() {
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
            "Native smoke step {} Foundry {}",
            self.step, self.answer_step
        );
        true
    }
}
