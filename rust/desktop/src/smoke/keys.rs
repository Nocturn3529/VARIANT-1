use super::*;
use crate::accounts::Stage;
use serde_json::{Value, json};

const ID: &str = "openai";
const BASE: &str = "https://api.openai.com/v1";
const MARKER: &str = "synthetic-provider-key";

pub(super) fn enabled() -> bool {
    env::var("VARIANT1_NATIVE_KEYS").as_deref() == Ok("1")
}

fn snapshot(id: &str, revision: u8) -> Value {
    let ids: &[&str] = match revision {
        0 | 5 => &[],
        1 => &["key-one"],
        2 => &["key-two"],
        3 => &["key-two", "key-three"],
        4 => &["key-three"],
        _ => panic!("Unknown key revision"),
    };
    let rows=ids.iter().map(|key|json!({"id":key,"label":"Ignored","status":"ready","base_url":BASE,"enabled":true,"priority":0})).collect::<Vec<_>>();
    json!({"type":"config","request_id":id,"credential_revision_by_provider":{(ID):revision},
        "credentials_by_provider":{(ID):rows},
        "providers":[{"name":ID,"custom":false,"origin":"builtin","auth_style":"api_key",
            "base_url":BASE,"base_url_editable":false,"auth_methods":["api_key"],"credential_count":ids.len(),
            "api_key_review":{"count":ids.len(),"base_url":BASE,"revision":revision,"guard":format!("{revision:064x}")}}]})
}

pub(super) fn reply(cmd: &Value, step: u8) -> Option<Value> {
    let id = cmd["request_id"].as_str().unwrap();
    assert!(id.starts_with("native-accounts-"));
    if step == 0 {
        assert!(cmd == &json!({"type":"config:get","request_id":id}));
        return cfg!(feature = "bundled").then(|| snapshot(id, 0));
    }
    assert_ne!(env::var("VARIANT1_NATIVE_RESTORE").as_deref(), Ok("1"));
    let revision = step / 2;
    if step.is_multiple_of(2) {
        assert!(cmd == &json!({"type":"config:get","request_id":id}));
        return Some(snapshot(id, revision));
    }
    let operation = match step {
        1 | 3 => "set",
        5 => "add",
        7 => "remove",
        9 => "clear",
        _ => panic!("Unexpected duplicate account action"),
    };
    let mut expected = json!({"type":"cloud:credential:apply","operation":operation,"request_id":id,
        "provider":ID,"base_url":BASE,"approved":true,"expected_revision":revision,
        "expected_guard":format!("{revision:064x}")});
    if step == 1 && !cfg!(feature = "bundled") {
        let guard = cmd["expected_guard"].as_str().unwrap();
        assert_eq!(guard.len(), 64);
        assert!(
            guard
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        );
        expected["expected_guard"] = guard.into();
    }
    if step <= 5 {
        expected["key"] = MARKER.into();
    }
    if step == 7 {
        expected["credential_id"] = "key-two".into();
    }
    assert!(cmd == &expected, "Incorrect provider key write");
    Some(
        json!({"type":"cloud:credential:accepted","request_id":id,"provider":ID,
        "operation":operation,"revision":revision+1}),
    )
}

impl Smoke {
    pub(super) fn provider_keys(&mut self, app: &Desktop, ctx: &Context) -> bool {
        if !matches!(self.step, 13 | 32) {
            return false;
        }
        if !app.deck.ready() || app.deck.active != self.first {
            return true;
        }
        let panel = app.accounts.as_ref();
        let ready = panel.filter(|p| matches!(p.stage, Stage::Ready));
        let managed = panel
            .filter(|p| matches!(p.stage, Stage::ManageKeys(ID)))
            .and_then(|p| p.keys.iter().find(|r| r.id == ID));
        let review = panel.and_then(|p| match &p.stage {
            Stage::ReviewKey(r) => Some(r),
            _ => None,
        });
        let mut input = None;
        let hit = match self.answer_step {
            0 => "Settings",
            1 => "Account settings",
            2 if ready.is_some() => {
                let p = ready.unwrap();
                let row = p
                    .keys
                    .iter()
                    .find(|r| r.id == ID)
                    .expect("Expected built-in API key review");
                assert!(row.items.is_empty() && row.base == BASE);
                eprintln!("Native smoke provider count {}", p.keys.len());
                if self.step == 32 {
                    "Close settings"
                } else {
                    "Provider API keys…"
                }
            }
            3 if self.step == 32 && !app.settings.open => return false,
            3 => "Find a provider",
            4 => {
                input = Some("OpenAI");
                ""
            }
            5 if panel
                .is_some_and(|p| matches!(&p.stage,Stage::Keys(filter) if filter=="OpenAI")) =>
            {
                "Keys for openai"
            }
            6 | 10 if managed.is_some_and(|p| p.items.is_empty()) => "Add API key…",
            7 | 11 | 16 | 20 if review.is_some_and(|r| r.key.is_empty()) => "Provider key entry",
            8 => {
                input = Some("discard-marker");
                ""
            }
            9 if review.is_some_and(|r| r.ready()) => "Cancel",
            12 => {
                self.input.push(Event::Paste(format!("{MARKER}\r\n")));
                ""
            }
            17 | 21 => {
                input = Some(MARKER);
                ""
            }
            13 if review.is_some_and(|r| r.ready()) => {
                self.snapshot(ctx, "key-review");
                ""
            }
            14 if self.output.join("key-review.png").is_file() => "Save key",
            15 if managed.is_some_and(|p| p.items[0].id == "key-one") => "Replace key…",
            18 if review.is_some_and(|r| r.ready()) => "Replace key",
            19 if managed.is_some_and(|p| p.items[0].id == "key-two") => "Add another key…",
            22 if review.is_some_and(|r| r.ready()) => "Add another key",
            23 if managed.is_some_and(|p| p.items.len() == 2) => {
                self.snapshot(ctx, "provider-keys");
                ""
            }
            24 if self.output.join("provider-keys.png").is_file() => "Remove key key-two",
            25 if review.is_some_and(|r| r.selected.as_deref() == Some("key-two")) => "Remove key",
            26 if managed.is_some_and(|p| p.items.len() == 1 && p.items[0].id == "key-three") => {
                "Remove key key-three"
            }
            27 if review.is_some_and(|r| r.ready()) => "Remove key",
            28 if managed.is_some_and(|p| p.items.is_empty()) => "Close settings",
            29 if !app.settings.open && panel.is_none() => {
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
            "Native smoke step {} Provider keys {}",
            self.step, self.answer_step
        );
        true
    }
}
