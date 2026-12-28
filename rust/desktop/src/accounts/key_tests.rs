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

fn xai(ids: &[&str], dormant: bool) -> Value {
    let mut config = fixture(ids);
    let row = &mut config["providers"][0];
    row["name"] = json!("xai");
    row["base_url"] = json!("https://api.x.ai/v1");
    row["api_key_review"]["base_url"] = row["base_url"].clone();
    row["api_key_configured"] = json!(!dormant && !ids.is_empty());
    row["configured"] = row["api_key_configured"].clone();
    if dormant {
        row["api_key_review"]["xai_key_only"] = json!(true);
    }
    let mut items = config["credentials_by_provider"][ID].take();
    for item in items.as_array_mut().unwrap() {
        item["base_url"] = json!("https://api.x.ai/v1");
    }
    config["credentials_by_provider"]["xai"] = items;
    config["credential_revision_by_provider"]["xai"] = 6.into();
    config["oauth_by_provider"]["xai"] = json!({"stored":false,"connected":false,"key_after_disconnect":false,"policy":if dormant {"subscription_only"} else {"api_key_only"}});
    config
}

#[test]
fn dual_auth_requires_no_active_subscription_or_implicit_chargeable_fallback() {
    for dormant in [false, true] {
        let config = xai(&[], dormant);
        let profiles = keys::profiles(&config);
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].xai_key_only, dormant);
        for (path, value) in [
            ("/oauth_by_provider/xai/stored", json!(true)),
            ("/oauth_by_provider/xai/connected", json!(true)),
            ("/oauth_by_provider/xai/key_after_disconnect", json!(true)),
            ("/oauth_by_provider/xai/policy", json!("try_both")),
            ("/oauth_by_provider/xai/policy", json!("subscription_first")),
            (
                "/oauth_by_provider/xai/policy",
                json!(if dormant {
                    "api_key_only"
                } else {
                    "subscription_only"
                }),
            ),
            ("/providers/0/auth_methods", json!(["api_key", "oauth"])),
        ] {
            let mut changed = config.clone();
            *changed.pointer_mut(path).unwrap() = value;
            assert!(keys::profiles(&changed).is_empty(), "{path}");
        }
    }
    let mut dormant = xai(&[], true);
    dormant["providers"][0]["configured"] = true.into();
    assert!(keys::profiles(&dormant).is_empty());
    let mut other = fixture(&[]);
    other["providers"][0]["api_key_review"]["xai_key_only"] = true.into();
    assert!(keys::profiles(&other).is_empty());
}

#[test]
fn dormant_xai_cannot_enable_or_append_and_only_fresh_set_can_switch_billing() {
    let now = Instant::now();
    for (ids, operation, selected, allowed) in [
        (vec![], Operation::Set, None, true),
        (vec!["one"], Operation::Set, None, true),
        (vec!["one", "two"], Operation::Set, None, false),
        (vec!["one"], Operation::Clear, None, true),
        (vec!["one", "two"], Operation::Remove, Some("two"), true),
        (vec!["one"], Operation::Add, None, false),
        (vec!["one"], Operation::Enable, Some("one"), false),
        (vec!["one"], Operation::Priority, Some("one"), false),
        (vec!["one", "two"], Operation::Strategy, None, false),
    ] {
        let mut a = Accounts::open(now).0;
        let mut frame = xai(&ids, true);
        frame["providers"][0]["api_key_review"]["pool_controls"] = true.into();
        frame["providers"][0]["credential_strategy"] = "priority".into();
        a.keys = keys::profiles(&frame);
        assert!(a.keys[0].strategy.is_none());
        a.stage = Stage::ManageKeys("xai");
        a.review_key(operation, selected.map(str::to_owned), now);
        assert_eq!(matches!(a.stage, Stage::ReviewKey(_)), allowed);
        if let Stage::ReviewKey(r) = &mut a.stage {
            if operation == Operation::Set {
                assert!(!r.ready());
                *r.key = "synthetic".into();
            }
            let cmd = a.confirm_key(now).unwrap();
            assert_eq!(cmd["expected_revision"], 6);
            assert_eq!(cmd["expected_guard"], "7a".repeat(32));
            assert_eq!(
                cmd.get("key_mode_confirmed").is_some(),
                operation == Operation::Set
            );
            if operation == Operation::Set {
                assert_eq!(cmd["key_mode_confirmed"], true);
            }
            assert!(a.confirm_key(now).is_none());
        }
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

fn managed_pool(now: Instant) -> Accounts {
    let (mut panel, read) = Accounts::open(now);
    let mut config = fixture(&["two", "one"]);
    config["request_id"] = read["request_id"].clone();
    config["providers"][0]["api_key_review"]["pool_controls"] = true.into();
    config["credential_strategy_by_provider"] = json!({(ID):"priority"});
    config["credentials_by_provider"][ID][0]["local_label"] = "NOT_A_PRESET".into();
    config["credentials_by_provider"][ID][1]["local_label"] = "Research".into();
    panel.receive(parse(config, now).unwrap(), now);
    assert_eq!(panel.keys[0].items[0].label, Some("Research"));
    assert_eq!(panel.keys[0].items[1].label, None);
    panel.stage = Stage::ManageKeys(ID);
    panel
}

#[test]
fn guarded_pool_requires_offer_exact_scope_and_an_actual_change() {
    let now = Instant::now();
    for (op, selected, key, change) in [
        (Operation::Priority, Some("two"), "priority", json!(-10)),
        (Operation::Enable, Some("one"), "enabled", json!(false)),
        (Operation::Strategy, None, "strategy", json!("round_robin")),
    ] {
        let mut old = panel(now, &["one", "two"]);
        old.review_key(op, selected.map(str::to_owned), now);
        assert!(matches!(old.stage, Stage::ManageKeys(_)));
        let mut managed = managed_pool(now);
        managed.review_key(op, Some("missing".into()), now);
        assert!(matches!(managed.stage, Stage::ManageKeys(_)));
        managed.review_key(op, selected.map(str::to_owned), now);
        let Stage::ReviewKey(review) = &mut managed.stage else {
            panic!()
        };
        if op == Operation::Priority {
            assert!(!review.ready());
            review.priority = -10001;
            assert!(!review.ready());
            review.priority = -10;
        }
        let command = managed.confirm_key(now).unwrap();
        assert_eq!(command[key], change);
        assert_eq!(command["expected_guard"], "7a".repeat(32));
        assert_eq!(command["expected_revision"], 6);
        assert_eq!(command["approved"], true);
        assert_eq!(command["credential_id"].as_str(), selected);
        assert!(command.get("key").is_none());
        assert!(managed.confirm_key(now).is_none());
        let mut ack = json!({"type":"cloud:credential:accepted","provider":ID,"request_id":command["request_id"],
            "operation":command["operation"],"revision":7});
        ack[key] = change;
        if let Some(id) = selected {
            ack["credential_id"] = id.into();
        }
        assert_eq!(
            managed.receive(parse(ack, now).unwrap(), now).unwrap()["type"],
            "config:get"
        );
    }
}

#[test]
fn reject_mismatched_key_receipt_and_untrusted_labels() {
    let now = Instant::now();
    let mut managed = managed_pool(now);
    managed.review_key(Operation::Enable, Some("one".into()), now);
    let cmd = managed.confirm_key(now).unwrap();
    let wrong = json!({"type":"cloud:credential:accepted","provider":ID,"request_id":cmd["request_id"],
        "operation":"enable","revision":7,"credential_id":"two","enabled":false});
    assert!(managed.receive(parse(wrong, now).unwrap(), now).is_none());
    assert!(matches!(managed.stage, Stage::Uncertain));
    let mut managed = managed_pool(now);
    managed.review_key(Operation::Add, None, now);
    let Stage::ReviewKey(review) = &mut managed.stage else {
        panic!()
    };
    review.key.push_str("SYNTHETIC_KEY");
    review.label = Some("custom");
    assert!(!review.ready());
    review.label = Some("Testing");
    let command = managed.confirm_key(now).unwrap();
    assert_eq!(command["local_label"], "Testing");
    assert!(command.get("label").is_none());
}

#[test]
fn explicit_nicknames_require_host_support_and_exclude_keys() {
    let now = Instant::now();
    let mut a = managed_pool(now);
    a.keys[0].custom_nickname = true;
    a.review_key(Operation::Add, None, now);
    let Stage::ReviewKey(r) = &mut a.stage else {
        panic!()
    };
    r.key.push_str("API_SECRET");
    for bad in [
        "private API_SECRET",
        "sk-forbidden",
        "invisible\u{202e}",
        "a\nb",
    ] {
        r.nickname = bad.into();
        assert!(!r.ready());
    }
    r.nickname = "Studio experiments".into();
    let cmd = a.confirm_key(now).unwrap();
    assert_eq!(cmd["nickname"], "Studio experiments");
    assert!(cmd.get("label").is_none() && cmd.get("local_label").is_none());
}
const GO_BASE: &str = "https://opencode.ai/inference/go";

fn go_keys(now: Instant, edit: impl FnOnce(&mut Value)) -> Accounts {
    let (mut a, get) = Accounts::open(now);
    let mut f = fixture::config(get["request_id"].as_str().unwrap(), false, false);
    fixture::key(&mut f, keys::GO, GO_BASE);
    edit(&mut f);
    assert!(a.receive(parse(f, now).unwrap(), now).is_none());
    a.stage = Stage::ManageKeys(keys::GO);
    a
}

#[test]
fn saving_a_go_key_offers_a_separate_listing_only_after_a_matching_ready_readback() {
    let now = Instant::now();
    for (accepted, revision, ready, expected) in [
        (true, 24, true, true),
        (true, 25, true, false),
        (true, 24, false, false),
        (false, 23, true, false),
    ] {
        let mut panel = go_keys(now, |_| {});
        panel.review_key(Operation::Set, None, now);
        let Stage::ReviewKey(edit) = &mut panel.stage else {
            panic!("key review")
        };
        edit.key.push_str("synthetic-go-key");
        let save = panel.confirm_key(now).unwrap();
        let mut receipt = json!({"type":"cloud:credential:rejected","request_id":save["request_id"],
            "provider":keys::GO,"operation":"set"});
        if accepted {
            receipt["type"] = "cloud:credential:accepted".into();
            receipt["revision"] = 24.into();
        }
        let read = panel.receive(parse(receipt, now).unwrap(), now).unwrap();
        assert_eq!(read["type"], "config:get");
        assert_eq!(panel.take_model_refresh(), accepted);
        assert!(panel.list_go(now).is_none());
        let mut frame = fixture::config(read["request_id"].as_str().unwrap(), false, false);
        fixture::key(&mut frame, keys::GO, GO_BASE);
        frame["providers"][1]["api_key_review"]["revision"] = revision.into();
        frame["credential_revision_by_provider"][keys::GO] = revision.into();
        frame["credentials_by_provider"][keys::GO][0]["enabled"] = ready.into();
        assert!(panel.receive(parse(frame, now).unwrap(), now).is_none());
        assert_eq!(matches!(panel.stage, Stage::ReviewGo { .. }), expected);
        if expected {
            assert!(panel.notice.unwrap().contains("Go key saved"));
            assert!(panel.cancel(now).is_none());
        }
        assert!(matches!(panel.stage, Stage::ManageKeys(keys::GO)));
        assert!(panel.list_go(now).is_none());
    }
}

#[test]
fn go_listing_requires_an_exact_reviewed_destination_and_ready_key() {
    let now = Instant::now();
    for (path, v) in [
        ("/providers/1/api_key_configured", json!(false)),
        ("/providers/1/configured", json!(false)),
        (
            "/providers/1/base_url",
            json!("https://opencode.ai/zen/go/v1"),
        ),
        (
            "/providers/1/api_key_review/base_url",
            json!("https://opencode.ai/inference/go/v1"),
        ),
        (
            "/credentials_by_provider/opencode-go/0/enabled",
            json!(false),
        ),
        (
            "/credentials_by_provider/opencode-go/0/status",
            json!("cooldown"),
        ),
    ] {
        let mut a = go_keys(now, |f| *f.pointer_mut(path).unwrap() = v);
        a.review_go(now);
        assert!(a.list_go(now).is_none(), "{path}");
    }
    let mut a = go_keys(now, |_| {});
    assert!(a.list_go(now).is_none());
    a.review_go(now);
    assert!(a.cancel(now).is_none());
    assert!(a.list_go(now).is_none());
    a.review_go(now);
    assert_eq!(
        a.list_go(now + Duration::from_secs(121)).unwrap()["type"],
        "config:get"
    );
    let mut a = go_keys(now, |_| {});
    a.review_go(now);
    a.keys.clear();
    assert_eq!(a.list_go(now).unwrap()["type"], "config:get");
}

#[test]
fn go_model_listing_is_one_use_and_only_confirms_that_a_list_was_returned() {
    let now = Instant::now();
    for (state, at, expected) in [
        ("ready", 1, true),
        ("ready", 0, false),
        ("unchecked", 1, false),
        ("unavailable", 1, false),
    ] {
        let mut a = go_keys(now, |_| {});
        a.review_go(now);
        let cmd = a.list_go(now).unwrap();
        assert_eq!(
            cmd,
            json!({"type":"cloud:provider:check","provider":"opencode-go","expected_revision":23,"expected_guard":"ab".repeat(32),"request_id":cmd["request_id"]})
        );
        assert!(a.list_go(now).is_none());
        let mut reply = json!({"type":"cloud:provider:checked","provider":"chatgpt","request_id":cmd["request_id"],
            "connection":{"state":state,"checked_at":at,"detail":"private"}});
        assert!(a.receive(parse(reply.clone(), now).unwrap(), now).is_none());
        assert!(matches!(a.stage, Stage::ListingGo { .. }));
        reply["provider"] = keys::GO.into();
        assert!(a.receive(parse(reply.clone(), now).unwrap(), now).is_none());
        assert_eq!(a.take_model_refresh(), expected);
        assert!(matches!(a.stage, Stage::ManageKeys(keys::GO)));
        let msg = a.notice.unwrap();
        assert!(!msg.contains("private"));
        assert_eq!(msg.contains("doesn’t verify"), expected);
        assert!(a.receive(parse(reply, now).unwrap(), now).is_none());
        assert!(!a.take_model_refresh());
    }
}

#[test]
fn removal_of_retired_xai_login_does_not_change_an_existing_paid_key_policy() {
    let now = Instant::now();
    let (mut panel, get) = Accounts::open(now);
    let mut f = fixture::config(get["request_id"].as_str().unwrap(), false, false);
    fixture::legacy(&mut f, Provider::Xai);
    f["oauth_by_provider"]["xai"]["policy"] = "api_key_only".into();
    f["providers"][1]["api_key_configured"] = true.into();
    f["providers"][1]["configured"] = true.into();
    panel.receive(parse(f, now).unwrap(), now);
    assert!(panel.keys.is_empty());
    panel.review(Provider::Xai, Action::Disconnect, now);
    let cmd = panel.confirm(now).unwrap();
    assert_eq!(
        cmd,
        json!({"type":"cloud:oauth:disconnect","provider":"xai","request_id":cmd["request_id"],"expected_revision":37})
    );
}
