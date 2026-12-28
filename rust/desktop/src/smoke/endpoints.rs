use super::*;
use crate::accounts::{
    Stage,
    endpoints::{Action, Page},
};
use serde_json::{Value, json};

const ID: &str = "custom-tea";
const BASE: &str = "https://api.example.invalid/test/v1";
const MODEL: &str = "Example/model-1:free";
const KEY: &str = "synthetic-endpoint-key";

pub(super) fn enabled() -> bool {
    env::var("VARIANT1_NATIVE_CUSTOM_ENDPOINTS").as_deref() == Ok("1")
}

pub(super) fn reply(cmd: &Value, step: u8) -> Option<Value> {
    let request = cmd["request_id"].as_str().unwrap();
    assert!(request.starts_with("native-accounts-"));
    if step == 0 {
        assert!(cmd == &json!({"type":"config:get","request_id":request}));
        return None;
    }
    if !step.is_multiple_of(2) {
        assert!(cmd == &json!({"type":"cloud:custom-endpoint:review","request_id":request}));
        if step == 1 {
            return None;
        }
        let revision = step / 2;
        let has_key = (3..=4).contains(&revision);
        let items = if revision == 6 {
            json!([])
        } else {
            json!([{"id":ID,"name":"Tea","model":MODEL,"base_url":BASE,"models":[],"context_length":if revision>1 {8192}else{0},
                "protocol":"openai.chat_completions","is_current":false,"discover_models":false,"in_use":false,"editable":true,
                "credential_count":u8::from(has_key),"has_api_key":has_key,"can_replace_key":true,"can_remove":!has_key}])
        };
        return Some(
            json!({"type":"cloud:custom-endpoint:reviewed","operation":"review","request_id":request,
            "items":items,"guarded_controls":true,"endpoint_options":true,"revision":format!("{revision:064x}"),"can_store_key":true}),
        );
    }
    assert_ne!(env::var("VARIANT1_NATIVE_RESTORE").as_deref(), Ok("1"));
    let action = match step {
        2 => "create",
        4 => "edit",
        6 | 8 => "set_key",
        10 => "clear_key",
        12 => "remove",
        _ => panic!("Unexpected custom endpoint write"),
    };
    let revision = step / 2 - 1;
    let mut expected = json!({"type":"cloud:custom-endpoint:apply","request_id":request,"action":action,"approved":true,"expected_revision":format!("{revision:064x}")});
    if step == 2 {
        let guard = cmd["expected_revision"].as_str().unwrap();
        assert!(
            guard.len() == 64
                && guard
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        );
        expected["expected_revision"] = guard.into();
    }
    if step <= 4 {
        expected["endpoint"] = json!({"name":"Tea","model":MODEL,"base_url":BASE,"context_length":if step==4 {8192}else{0}});
        expected["options"] = json!({"discover_models":false});
        if step == 4 {
            expected["endpoint"]["id"] = ID.into();
        } else {
            expected["options"]["provider_id"] = "".into();
        }
    } else {
        expected["id"] = ID.into();
        expected["base_url"] = BASE.into();
        if action == "set_key" {
            expected["key"] = KEY.into();
        }
    }
    assert!(cmd == &expected, "Incorrect custom endpoint write");
    Some(
        json!({"type":"cloud:custom-endpoint:applied","operation":"apply","action":action,"id":ID,"base_url":BASE,"request_id":request}),
    )
}

impl Smoke {
    pub(super) fn custom_endpoints(&mut self, app: &Desktop, ctx: &Context) -> bool {
        if !matches!(self.step, 13 | 32) {
            return false;
        }
        if !app.deck.ready() || app.deck.active != self.first {
            return true;
        }
        let panel = app.accounts.as_ref();
        let custom = panel.and_then(|a| match &a.stage {
            Stage::Endpoints(p) => Some(p),
            _ => None,
        });
        let listing = custom.filter(|p| matches!(p.page, Page::List));
        let row = listing.and_then(|p| p.inventory.items.first());
        let form = custom.and_then(|p| match &p.page {
            Page::Form { draft, .. } => Some(draft),
            _ => None,
        });
        let review = custom.and_then(|p| match &p.page {
            Page::Review(r) => Some(r),
            _ => None,
        });
        let mut input = None;
        let hit = match self.answer_step {
            0 => "Settings",
            1 => "Account settings",
            2 if panel.is_some_and(|a| matches!(a.stage, Stage::Ready)) => "Custom endpoints…",
            3 if row.is_some() => {
                let r = row.unwrap();
                assert_eq!(r.id, "custom-restart-test");
                assert!(
                    r.in_use && !r.allows(Action::Edit, true) && !r.allows(Action::Remove, true)
                );
                if self.step == 32 {
                    "Close settings"
                } else {
                    "New endpoint…"
                }
            }
            4 if self.step == 32 && !app.settings.open => return false,
            _ if self.step == 32 => return true,
            4 if form.is_some() => "Endpoint name",
            5 => {
                input = Some("Tea");
                ""
            }
            6 => "Base URL",
            7 => {
                input = Some(BASE);
                ""
            }
            8 => "Primary model ID",
            9 => {
                input = Some(MODEL);
                ""
            }
            10 | 16 if form.is_some_and(|f| f.problem().is_none()) => "Review endpoint…",
            11 if review.is_some_and(|r| r.action == Action::Create) => {
                self.snapshot(ctx, "endpoint-review");
                ""
            }
            12 if self.output.join("endpoint-review.png").is_file() => "Save endpoint",
            13 if row.is_some_and(|r| r.id == ID) => "Edit endpoint… custom-tea",
            14 if form.is_some() => "Context window (tokens)",
            15 => {
                input = Some("8192");
                ""
            }
            17 if review.is_some_and(|r| r.draft.tokens() == Some(8192)) => "Update endpoint",
            18 | 22 if row.is_some_and(|r| r.credential_count == 0) => "Add key… custom-tea",
            19 | 23 | 28
                if review.is_some_and(|r| r.action == Action::SetKey && r.key.is_empty()) =>
            {
                "Custom key entry"
            }
            20 | 24 | 29 => {
                input = Some(KEY);
                ""
            }
            21 if review.is_some_and(|r| r.key.as_str() == KEY) => "Cancel",
            25 if review.is_some_and(|r| r.key.as_str() == KEY) => {
                self.snapshot(ctx, "endpoint-key");
                ""
            }
            26 if self.output.join("endpoint-key.png").is_file() => "Save key",
            27 if row.is_some_and(|r| r.credential_count == 1) => "Replace key… custom-tea",
            30 if review.is_some_and(|r| r.key.as_str() == KEY) => "Replace key",
            31 if row.is_some_and(|r| r.credential_count == 1) => "Clear key… custom-tea",
            32 if review.is_some_and(|r| r.action == Action::ClearKey) => "Clear key",
            33 if row.is_some_and(|r| r.credential_count == 0) => "Remove endpoint… custom-tea",
            34 if review.is_some_and(|r| r.action == Action::Remove) => "Remove endpoint",
            35 if listing.is_some_and(|p| p.inventory.items.is_empty()) => "Close settings",
            36 if !app.settings.open && panel.is_none() => {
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
            "Native smoke step {} Custom endpoints {}",
            self.step, self.answer_step
        );
        true
    }
}
