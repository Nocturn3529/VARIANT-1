use super::foundry::{ID, KEY_LIMIT, Operation, Target};
use super::*;

const BASE: &str = "https://project.example.invalid/Model_1/Chat-v1";
const MODEL: &str = "Group/Test.V3:alpha";

fn provider(endpoint: bool, keys: u64) -> Value {
    json!({"name":ID,"origin":"builtin","custom":false,"api_style":"openai.chat_completions",
        "auth_style":"api_key","base_url_editable":true,"foundry_setup":true,"credential_count":keys,
        "api_key_configured":keys>0,"configured":keys>0,"auth_methods":if endpoint{json!(["api_key"])}else{json!([])},
        "model":if endpoint {MODEL}else{""},"base_url":if endpoint{BASE}else{""}})
}

fn ready(now: Instant, rows: Value, revision: Value) -> Accounts {
    let (mut panel, cmd) = Accounts::open(now);
    let body = json!({"type":"config","request_id":cmd["request_id"],"providers":rows,
        "credential_revision_by_provider":{(ID):revision},"credentials_by_provider":{(ID):["untrusted"]}});
    assert!(panel.receive(parse(body, now).unwrap(), now).is_none());
    assert!(matches!(panel.stage, Stage::Ready));
    panel
}

fn review(now: Instant) -> Accounts {
    let mut panel = ready(now, json!([provider(false, 0)]), json!(0));
    panel.edit_foundry();
    let Stage::EditFoundry(draft) = &mut panel.stage else {
        panic!()
    };
    draft.base = BASE.into();
    draft.model = MODEL.into();
    panel.review_foundry(Operation::Save, now);
    assert!(matches!(panel.stage, Stage::ReviewFoundry(_)));
    panel
}

fn saved(command: &Value) -> Value {
    json!({"type":"cloud:foundry:saved","provider":ID,"request_id":command["request_id"],
        "revision":1,"ok":true,"base_url":BASE,"model":MODEL})
}

#[test]
fn destination_and_deployment_must_be_canonical() {
    let mut target = Target {
        base: BASE.into(),
        model: MODEL.into(),
    };
    for suffix in ["", "/v1", "/path.v2/~Test/foo_bar-2"] {
        target.base = format!("https://test.example.invalid{suffix}");
        assert!(target.problem().is_none());
    }
    for address in [
        "",
        "HTTP://project.invalid",
        "https://LOCAL.example",
        "https://example.invalid/",
        "https://example.invalid/b?x",
        "https://example.invalid/#a",
        "https://example.invalid//c",
        "https://127.0.0.1",
        "https://[::1]",
        "https://self",
        "https://invalid-.test",
        "https://example.invalid:443",
        "https://example.invalid:987",
        "https://abc@project.invalid",
        "https://example.invalid/a%2Fb",
        "https://example.invalid/a/../b",
        "https://example.invalid/.",
        "https://example.invalid/aa\\bb",
        "https://example.invalid/🔑",
        "https://example.invalid/path;x",
    ] {
        target.base = address.into();
        assert!(target.problem().is_some(), "{address}");
    }
    target.base = format!("https://test.invalid/{}", "x".repeat(480));
    assert!(target.problem().is_some());
    target.base = BASE.into();
    for invalid in [
        "",
        " spaced",
        "bad\n",
        "x@bad",
        "α",
        "FERNET:abc",
        "plaintext/Plain:test",
        "dPaPi:abc",
    ] {
        target.model = invalid.into();
        assert!(target.problem().is_some());
    }
    target.model = "x".repeat(300);
    assert!(target.problem().is_none());
    target.model.push('x');
    assert!(target.problem().is_some());
}

#[test]
fn foundry_needs_an_exact_current_builtin_projection() {
    let now = Instant::now();
    let row = provider(true, 1);
    for (name, value) in [
        ("name", json!("azure")),
        ("foundry_setup", json!(false)),
        ("api_style", json!("responses")),
        ("base_url_editable", json!(false)),
        ("auth_style", json!("desktop")),
        ("auth_methods", json!(["oauth"])),
        ("base_url", json!("http://test.invalid")),
        ("custom", json!(true)),
        ("origin", json!("custom")),
        ("credential_count", json!(0)),
        ("api_key_configured", json!(false)),
        ("configured", Value::Null),
    ] {
        let mut malformed = row.clone();
        malformed[name] = value;
        assert!(
            ready(now, json!([malformed]), json!(4)).foundry.is_none(),
            "{name}"
        );
    }
    assert!(ready(now, json!([row, row]), json!(1)).foundry.is_none());
    assert!(ready(now, json!([row]), json!("7")).foundry.is_none());
    let mut passive = provider(true, 0);
    passive["auth_methods"] = json!([]);
    let mut closed = ready(now, json!([passive]), json!(1));
    for op in [Operation::SetKey, Operation::Clear] {
        closed.review_foundry(op, now);
        assert!(closed.confirm_foundry(now).is_none());
    }
}

#[test]
fn destination_save_is_separate_from_credentials_and_refreshes_only_on_exact_receipt() {
    let now = Instant::now();
    let mut panel = review(now);
    let cmd = panel.confirm_foundry(now).unwrap();
    assert!(panel.confirm_foundry(now).is_none());
    assert_eq!(
        cmd,
        json!({"type":"cloud:foundry:save","provider":ID,"request_id":cmd["request_id"],
        "expected_revision":0,"approved":true,"base_url":BASE,"model":MODEL})
    );
    let mut foreign = saved(&cmd);
    foreign["provider"] = "custom-test".into();
    assert!(parse(foreign, now).is_none());
    let mut stale = saved(&cmd);
    stale["request_id"] = nonce().into();
    assert!(panel.receive(parse(stale, now).unwrap(), now).is_none());
    assert!(matches!(panel.stage, Stage::SavingFoundry { .. }));
    let refresh = panel
        .receive(parse(saved(&cmd), now).unwrap(), now)
        .unwrap();
    assert_eq!(refresh["type"], "config:get");
    assert_ne!(refresh["request_id"], cmd["request_id"]);
    assert!(panel.take_model_refresh());
    assert!(
        panel
            .receive(parse(saved(&cmd), now).unwrap(), now)
            .is_none()
    );
    assert!(!panel.take_model_refresh());
}

#[test]
fn stale_conflicting_lost_and_declined_changes_do_not_replay() {
    let now = Instant::now();
    for (field, value) in [
        ("revision", json!(11)),
        ("base_url", json!("https://other.invalid")),
        ("model", json!("Wrong")),
    ] {
        let mut panel = review(now);
        let mut reply = saved(&panel.confirm_foundry(now).unwrap());
        reply[field] = value;
        assert!(panel.receive(parse(reply, now).unwrap(), now).is_none());
        assert!(!panel.take_model_refresh());
        assert!(matches!(panel.stage, Stage::Uncertain));
    }
    let mut panel = review(now);
    let cmd = panel.confirm_foundry(now).unwrap();
    let rejected = json!({"type":"cloud:foundry:saved","provider":ID,"request_id":cmd["request_id"],"ok":false,"error":"untrusted"});
    let refresh = panel.receive(parse(rejected, now).unwrap(), now).unwrap();
    assert_eq!(refresh["type"], "config:get");
    assert!(!panel.notice.unwrap().contains("untrusted"));
    assert!(!panel.take_model_refresh());
    for failed in [true, false] {
        let mut panel = review(now);
        let command = panel.confirm_foundry(now).unwrap();
        if failed {
            assert!(panel.failed(&command));
        } else {
            assert!(panel.tick(now + Duration::from_secs(30)).is_none());
        }
        assert!(matches!(panel.stage, Stage::Uncertain));
        assert!(
            panel
                .receive(parse(saved(&command), now).unwrap(), now)
                .is_none()
        );
        assert_eq!(panel.reload(now).unwrap()["type"], "config:get");
    }
}

fn enter(panel: &mut Accounts, input: &str) {
    let Stage::ReviewFoundry(review) = &mut panel.stage else {
        panic!()
    };
    review.key.clear();
    review.key.push_str(input);
}

#[test]
fn key_changes_require_live_destination_bound_consent_without_any_parallel_save() {
    let now = Instant::now();
    for operation in [Operation::SetKey, Operation::Clear] {
        let mut panel = ready(now, json!([provider(true, 2)]), json!(11));
        panel.edit_foundry();
        let Stage::EditFoundry(draft) = &mut panel.stage else {
            panic!()
        };
        draft.base = "https://new.invalid".into();
        panel.review_foundry(Operation::Save, now);
        assert!(panel.confirm_foundry(now).is_none());
        panel.cancel(now);
        panel.review_foundry(operation, now);
        if operation == Operation::SetKey {
            for malformed in [
                "",
                " blank",
                "contains comma,",
                "comma,",
                "newline\n",
                "東京",
                &"x".repeat(KEY_LIMIT + 1),
            ] {
                enter(&mut panel, malformed);
                assert!(panel.confirm_foundry(now).is_none());
            }
            enter(&mut panel, "discard-me");
        }
        panel.cancel(now);
        assert!(panel.confirm_foundry(now).is_none());
        panel.review_foundry(operation, now);
        if operation == Operation::SetKey {
            assert!(panel.confirm_foundry(now).is_none());
            enter(&mut panel, "synthetic-key");
        }
        let cmd = panel.confirm_foundry(now).unwrap();
        let id = &cmd["request_id"];
        assert!(panel.confirm_foundry(now).is_none());
        assert!(panel.reload(now).is_none());
        let op = if operation == Operation::SetKey {
            assert!(
                cmd == json!({"type":"cloud:credential:set","key":"synthetic-key","base_url":BASE,"expected_revision":11,"provider":ID,"request_id":id})
            );
            "set"
        } else {
            assert_eq!(
                cmd,
                json!({"type":"cloud:credential:clear","expected_revision":11,"provider":ID,"request_id":id})
            );
            "clear"
        };
        let accepted = json!({"type":"cloud:credential:accepted","request_id":id,"provider":ID,"operation":op,"revision":12});
        let mut foreign = accepted.clone();
        foreign["operation"] = if op == "set" { "clear" } else { "set" }.into();
        assert!(panel.receive(parse(foreign, now).unwrap(), now).is_none());
        assert!(matches!(panel.stage, Stage::SavingFoundry { .. }));
        let refresh = panel.receive(parse(accepted, now).unwrap(), now).unwrap();
        assert_eq!(refresh["type"], "config:get");
        assert!(panel.take_model_refresh());
    }
}

#[test]
fn destination_changes_and_expiry_discard_key_reviews() {
    let now = Instant::now();
    for mode in 0..3 {
        let mut panel = ready(now, json!([provider(true, 0)]), json!(1));
        panel.review_foundry(Operation::SetKey, now);
        enter(&mut panel, "unused-fixture");
        let expired = now + Duration::from_secs(120);
        let refresh = match mode {
            0 => panel.tick(expired),
            1 => panel.confirm_foundry(expired),
            _ => {
                panel.foundry.as_mut().unwrap().target.base = "https://other.invalid".into();
                panel.confirm_foundry(now)
            }
        }
        .unwrap();
        assert_eq!(refresh["type"], "config:get");
        assert!(refresh.get("key").is_none());
        assert!(panel.confirm_foundry(now).is_none());
    }
}
