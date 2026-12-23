use super::keys::{self, KEY_LIMIT, Operation};
use super::*;

const ID: &str = "openai";
const BASE: &str = "https://api.openai.com/v1";

fn fixture(ids: &[&str]) -> Value {
    let rows: Vec<_> = ids.iter().map(|id| json!({"id":id,"enabled":true,"status":"ready","label":"untrusted","priority":0,"base_url":BASE})).collect();
    json!({"type":"config","credential_revision_by_provider":{(ID):6},
        "providers":[{"name":ID,"origin":"builtin","custom":false,"base_url_editable":false,
        "display_name":"not the displayed name","auth_style":"api_key","auth_methods":["api_key"],"base_url":BASE,
        "api_key_review":{"guard":"7a".repeat(32),"count":ids.len(),"revision":6,"base_url":BASE},"credential_count":ids.len()}],
        "credentials_by_provider":{(ID):rows}})
}

fn panel(now: Instant, ids: &[&str]) -> Accounts {
    let (mut panel, read) = Accounts::open(now);
    let mut config = fixture(ids);
    config["request_id"] = read["request_id"].clone();
    assert!(panel.receive(parse(config, now).unwrap(), now).is_none());
    assert_eq!(panel.keys.len(), 1);
    assert_eq!(panel.keys[0].name, "OpenAI");
    panel.stage = Stage::ManageKeys(ID);
    panel
}

#[test]
fn no_unverified_destinations_mixed_authority_or_confused_counts() {
    for (path, value) in [
        ("/providers/0/custom", json!(true)),
        ("/providers/0/origin", json!("custom")),
        ("/providers/0/auth_style", json!("oauth")),
        ("/providers/0/auth_methods", json!([])),
        ("/providers/0/base_url_editable", json!(true)),
        ("/providers/0/credential_count", json!(0)),
        ("/providers/0/api_key_review/count", json!(2)),
        ("/providers/0/api_key_review/guard", json!("A".repeat(64))),
        ("/providers/0/api_key_review/revision", json!(5)),
        ("/credential_revision_by_provider/openai", json!(7)),
        ("/credentials_by_provider/openai/0/enabled", json!("yes")),
        ("/credentials_by_provider/openai/0/priority", json!(false)),
        (
            "/credentials_by_provider/openai/0/status",
            json!("untrusted"),
        ),
        ("/providers/0/base_url", json!("https://example.invalid")),
        (
            "/credentials_by_provider/openai/0/base_url",
            json!("https://example.invalid"),
        ),
        (
            "/providers/0/api_key_review/base_url",
            json!("https://example.invalid"),
        ),
        ("/providers/0/api_key_review", Value::Null),
    ] {
        let mut config = fixture(&["legacy-primary"]);
        *config.pointer_mut(path).unwrap() = value;
        assert!(keys::profiles(&config).is_empty(), "{path}");
    }
    for ids in [
        vec!["1", "1"],
        vec![""],
        vec!["bad/id"],
        vec!["x\n"],
        vec!["\u{2068}bad"],
    ] {
        assert!(keys::profiles(&fixture(&ids)).is_empty());
    }
    let mut config = fixture(&[]);
    let row = config["providers"][0].clone();
    config["providers"].as_array_mut().unwrap().push(row);
    assert!(keys::profiles(&config).is_empty());
    let mut config = fixture(&[]);
    for path in [
        "/providers/0/base_url",
        "/providers/0/api_key_review/base_url",
    ] {
        *config.pointer_mut(path).unwrap() = "https://unlisted.example.invalid".into();
    }
    assert!(keys::profiles(&config).is_empty());
}

#[test]
fn dual_auth_requires_no_active_subscription() {
    let mut config = fixture(&[]);
    let row = &mut config["providers"][0];
    row["name"] = "xai".into();
    row["auth_methods"] = json!(["api_key", "oauth"]);
    row["base_url"] = "https://api.x.ai/v1".into();
    row["api_key_review"]["base_url"] = row["base_url"].clone();
    config["credentials_by_provider"]["xai"] = json!([]);
    config["credential_revision_by_provider"]["xai"] = 6.into();
    assert!(keys::profiles(&config).is_empty());
    config["oauth_by_provider"]["xai"] =
        json!({"stored":false,"connected":false,"policy":"try_both"});
    assert_eq!(keys::profiles(&config).len(), 1);
    for field in ["stored", "connected", "policy"] {
        let mut changed = config.clone();
        changed["oauth_by_provider"]["xai"][field] = if field == "policy" {
            json!("subscription_only")
        } else {
            json!(true)
        };
        assert!(keys::profiles(&changed).is_empty());
    }
}

#[test]
fn operations_are_limited_to_the_reviewed_pool_and_one_submission() {
    let now = Instant::now();
    for (ids, operation, selected, expected) in [
        (vec![], Operation::Set, None, "set"),
        (vec!["one"], Operation::Set, None, "set"),
        (vec!["one"], Operation::Clear, None, "clear"),
        (vec!["one"], Operation::Add, None, "add"),
        (vec!["one", "two"], Operation::Remove, Some("two"), "remove"),
        (vec!["one", "two"], Operation::Add, None, "add"),
        (vec!["one", "two"], Operation::Clear, None, ""),
        (vec!["one", "two"], Operation::Set, None, ""),
        (vec!["one", "two"], Operation::Remove, Some("three"), ""),
        (vec!["one"], Operation::Remove, Some("one"), ""),
        (vec![], Operation::Add, None, ""),
        (vec![], Operation::Clear, None, ""),
        (vec![], Operation::Set, Some("unrelated"), ""),
    ] {
        let mut panel = panel(now, &ids);
        panel.review_key(operation, selected.map(str::to_string), now);
        if expected.is_empty() {
            assert!(panel.confirm_key(now).is_none());
            assert!(matches!(panel.stage, Stage::ManageKeys(_)));
            continue;
        }
        let Stage::ReviewKey(review) = &mut panel.stage else {
            panic!()
        };
        if operation.needs_key() {
            for value in [
                "",
                "a b",
                "a,b",
                "\n",
                "非",
                "x\t",
                &"A".repeat(KEY_LIMIT + 1),
            ] {
                *review.key = value.to_string();
                assert!(!review.ready());
            }
            *review.key = "X".repeat(KEY_LIMIT);
            assert!(review.ready());
            *review.key = "fake-marker".into();
        }
        let cmd = panel.confirm_key(now).unwrap();
        let mut wanted = json!({"type":"cloud:credential:apply","request_id":cmd["request_id"],"expected_guard":"7a".repeat(32),"expected_revision":6,
            "provider":ID,"approved":true,"base_url":BASE,"operation":expected});
        if operation.needs_key() {
            wanted["key"] = "fake-marker".into();
        }
        if let Some(id) = selected {
            wanted["credential_id"] = id.into();
        }
        assert!(cmd == wanted);
        assert!(panel.confirm_key(now).is_none());
    }
}

#[test]
fn cancellation_expiry_stale_review_and_loss_never_submit_again() {
    let now = Instant::now();
    for case in 0..5 {
        let mut panel = panel(now, &["legacy-primary"]);
        panel.review_key(Operation::Clear, None, now);
        match case {
            0 => {
                assert!(panel.cancel(now).is_none());
            }
            1 => assert_eq!(
                panel.tick(now + Duration::from_secs(120)).unwrap()["type"],
                "config:get"
            ),
            2 => {
                panel.keys.clear();
                assert_eq!(panel.confirm_key(now).unwrap()["type"], "config:get");
            }
            _ => {
                let cmd = panel.confirm_key(now).unwrap();
                if case == 3 {
                    assert!(panel.failed(&cmd));
                } else {
                    assert!(panel.tick(now + Duration::from_secs(30)).is_none());
                }
                assert!(matches!(panel.stage, Stage::Uncertain));
                assert!(panel.keys.is_empty());
                assert_eq!(panel.reload(now).unwrap()["type"], "config:get");
            }
        }
        assert!(panel.confirm_key(now).is_none());
    }
}

#[test]
fn only_matching_receipt_changes_the_display_and_reloads_once() {
    let now = Instant::now();
    for revision in [Some(7), Some(6), Some(8), None] {
        let mut panel = panel(now, &["test"]);
        panel.review_key(Operation::Clear, None, now);
        let cmd = panel.confirm_key(now).unwrap();
        let mut receipt = json!({"type":"cloud:credential:accepted","request_id":cmd["request_id"],"provider":ID,"operation":"clear"});
        if let Some(n) = revision {
            receipt["revision"] = n.into();
        } else {
            receipt["type"] = "cloud:credential:rejected".into();
            receipt["error"] = "untrusted".into();
        }
        for (key, value) in [
            ("provider", "anthropic"),
            ("request_id", &nonce()),
            ("operation", "set"),
        ] {
            let mut wrong = receipt.clone();
            wrong[key] = value.into();
            assert!(panel.receive(parse(wrong, now).unwrap(), now).is_none());
            assert!(matches!(panel.stage, Stage::SavingKey { .. }));
        }
        let result = panel.receive(parse(receipt.clone(), now).unwrap(), now);
        if revision.is_none() || revision == Some(7) {
            assert_eq!(result.unwrap()["type"], "config:get");
            assert!(!panel.notice.unwrap().contains("untrusted"));
        } else {
            assert!(result.is_none() && matches!(panel.stage, Stage::Uncertain));
        }
        assert_eq!(panel.take_model_refresh(), revision == Some(7));
        assert!(panel.receive(parse(receipt, now).unwrap(), now).is_none());
    }
}
