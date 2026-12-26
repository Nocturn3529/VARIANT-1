use super::*;
use crate::accounts::parse;

const BASE: &str = "https://example.invalid/v1";
const ID: &str = "custom-tea";
const MODEL: &str = "Tenant/Mod.1:v2@exact+tag";

fn row() -> Value {
    json!({"id":ID,"name":"Tea","base_url":BASE,"model":MODEL,"models":["legacy"],
       "context_length":0,"discover_models":true,"is_current":false,"credential_count":0,
       "has_api_key":false,"in_use":false,"protocol":PROTOCOL,"editable":true,"can_remove":true,
       "can_replace_key":true})
}

fn list(request: &Value) -> Value {
    json!({"type":"cloud:custom-endpoint:reviewed","request_id":request["request_id"],
        "operation":"review","revision":"a".repeat(64),"guarded_controls":true,"can_store_key":true,"items":[row()]})
}

fn begin(now: Instant) -> (Accounts, Value) {
    let (mut a, get) = Accounts::open(now);
    let cfg = json!({"type":"config","request_id":get["request_id"],"providers":[]});
    assert!(a.receive(parse(cfg, now).unwrap(), now).is_none());
    let read = a.open_endpoints(now).unwrap();
    assert_eq!(
        read,
        json!({"type":"cloud:custom-endpoint:review","request_id":read["request_id"]})
    );
    assert!(a.open_endpoints(now).is_none());
    (a, read)
}

fn panel(a: &mut Accounts) -> &mut Panel {
    let Stage::Endpoints(p) = &mut a.stage else {
        panic!()
    };
    p
}

fn loaded(now: Instant) -> Accounts {
    let (mut a, get) = begin(now);
    assert!(a.receive(parse(list(&get), now).unwrap(), now).is_none());
    assert!(matches!(panel(&mut a).page, Page::List));
    a
}

#[test]
fn canonical_destinations_and_precise_model_identifiers() {
    let mut draft = Draft {
        name: "Example 東京".into(),
        model: MODEL.into(),
        ..Draft::default()
    };
    for base in [
        BASE,
        "https://a.abc",
        "https://[2001:db8::1]/v2",
        "http://[::1]:8080",
        "http://127.0.1.9:555/v1",
        "https://1.2.3.4:1234/Foo.a/~b_c",
    ] {
        draft.base = base.into();
        assert!(draft.problem().is_none(), "{base}");
    }
    for base in [
        "https://localhost",
        "http://a.b",
        "http://127.1",
        "http://localhost/v1",
        "http://[::2]",
        "https://Host.invalid",
        "https://bad-.host",
        "https://x.123",
        "https://user@a.b",
        "https://a.b:0",
        "https://a.b:443",
        "https://a.b/../v1",
        "https://a.b//x",
        "https://a.b/%41",
        "https://a.b/?k=1",
        "https://a.b#frag",
        "https://a.b/",
        "https://a.b/\\path",
    ] {
        draft.base = base.into();
        assert!(draft.problem().is_some(), "{base}");
    }
    draft.base = BASE.into();
    for bad in ["123", "2147483648", "+1024", "99.0", " 1024"] {
        draft.context = bad.into();
        assert!(draft.problem().is_some());
    }
    draft.context = "2147483647".into();
    assert!(draft.problem().is_none());
    for bad in ["", " name", "name ", "Bad\u{202e}name", "a\nb"] {
        draft.name = bad.into();
        assert!(draft.problem().is_some());
    }
    draft.name = "Tea".into();
    for bad in ["", "model name", "model#", "name%20", "model?", "name!"] {
        draft.model = bad.into();
        assert!(draft.problem().is_some());
    }
}

#[test]
fn missing_review_or_duplicate_ids_fail_closed_and_rows_stay_scoped() {
    let now = Instant::now();
    for (field, value) in [
        ("revision", json!("A".repeat(64))),
        ("items", json!([row(), row()])),
        ("guarded_controls", json!(false)),
        ("can_store_key", Value::Null),
    ] {
        let (mut a, get) = begin(now);
        let mut frame = list(&get);
        frame[field] = value;
        a.receive(parse(frame, now).unwrap(), now);
        let p = panel(&mut a);
        assert!(matches!(p.page, Page::Unavailable));
        assert!(!p.inventory.can_create());
        assert!(p.confirm(now).is_none());
    }
    for (field, value) in [
        ("protocol", json!("other")),
        ("has_api_key", json!(true)),
        ("base_url", json!("http://example.org")),
        ("credential_count", json!(2)),
        ("id", json!("bad")),
    ] {
        let mut item = row();
        item[field] = value;
        let entry = Endpoint::deserialize(item).unwrap();
        for action in [
            Action::Edit,
            Action::SetKey,
            Action::ClearKey,
            Action::Remove,
        ] {
            assert!(!entry.allows(action, true));
        }
    }
    let mut item = row();
    item["in_use"] = true.into();
    let entry = Endpoint::deserialize(item).unwrap();
    assert!(!entry.allows(Action::Edit, true));
    assert!(!entry.allows(Action::Remove, true));
    assert!(!entry.allows(Action::SetKey, false));
    assert!(entry.allows(Action::SetKey, true));
}

#[test]
fn edits_keep_the_base_and_submit_metadata_once_only() {
    let now = Instant::now();
    let mut a = loaded(now);
    let p = panel(&mut a);
    p.choose(Action::Edit, Some(0), now);
    p.review_form(now);
    let Page::Form { draft, .. } = &mut p.page else {
        panic!()
    };
    draft.base = "https://changed.invalid".into();
    draft.name = "New name".into();
    p.review_form(now);
    let Page::Form { draft, .. } = &mut p.page else {
        panic!()
    };
    draft.base = BASE.into();
    p.review_form(now);
    let cmd = p.confirm(now).unwrap();
    assert_eq!(
        cmd,
        json!({"type":"cloud:custom-endpoint:apply","action":"edit","expected_revision":"a".repeat(64),
        "request_id":cmd["request_id"],"endpoint":{"name":"New name","id":ID,"base_url":BASE,"model":MODEL,"context_length":0},"approved":true})
    );
    assert!(p.confirm(now).is_none());
    let mut reply = json!({"type":"cloud:custom-endpoint:applied","request_id":nonce(),"operation":"apply","action":"edit","id":ID,"base_url":BASE});
    assert!(a.receive(parse(reply.clone(), now).unwrap(), now).is_none());
    reply["request_id"] = cmd["request_id"].clone();
    let refresh = a.receive(parse(reply.clone(), now).unwrap(), now).unwrap();
    assert!(a.take_model_refresh());
    assert_ne!(refresh["request_id"], cmd["request_id"]);
    assert_eq!(refresh["type"], "cloud:custom-endpoint:review");
    assert!(a.receive(parse(reply, now).unwrap(), now).is_none());
    assert!(!a.take_model_refresh());
}

#[test]
fn keys_require_separate_fresh_review_and_a_single_use_request() {
    let now = Instant::now();
    let mut a = loaded(now);
    let p = panel(&mut a);
    p.choose(Action::SetKey, Some(0), now);
    for bad in [
        "", " ", "key one", "one,two", "tea", "example", "API\n", "\u{200b}",
    ] {
        let Page::Review(r) = &mut p.page else {
            panic!()
        };
        *r.key = bad.into();
        assert!(p.confirm(now).is_none());
    }
    let Page::Review(r) = &mut p.page else {
        panic!()
    };
    *r.key = "mock-key-only".into();
    let later = now + Duration::from_secs(120);
    assert!(p.confirm(later).is_none());
    let reload = a.tick(later).unwrap();
    assert_eq!(reload["type"], "cloud:custom-endpoint:review");
    assert!(!reload.to_string().contains("mock-key-only"));
    a.receive(parse(list(&reload), later).unwrap(), later);
    let p = panel(&mut a);
    assert!(matches!(p.page, Page::List));
    p.choose(Action::SetKey, Some(0), later);
    let Page::Review(r) = &mut p.page else {
        panic!()
    };
    assert!(r.key.is_empty());
    *r.key = "mock-key-only".into();
    let cmd = p.confirm(later).unwrap();
    assert!(
        cmd == json!({"type":"cloud:custom-endpoint:apply","action":"set_key","request_id":cmd["request_id"],
        "id":ID,"base_url":BASE,"approved":true,"expected_revision":"a".repeat(64),"key":"mock-key-only"})
    );
    assert!(p.confirm(later).is_none());
    assert!(a.failed(&cmd));
    assert!(matches!(a.stage, Stage::Uncertain));
    assert!(a.tick(later + CHECK).is_none());
    assert_eq!(a.reload(later).unwrap()["type"], "config:get");
}

#[test]
fn stale_mismatched_lost_or_rejected_receipts_reread_without_replay() {
    let now = Instant::now();
    for outcome in [
        "lost",
        "wrong_id",
        "wrong_base",
        "wrong_action",
        "contradictory",
        "declined",
    ] {
        let mut a = loaded(now);
        let p = panel(&mut a);
        p.choose(Action::Remove, Some(0), now);
        let cmd = p.confirm(now).unwrap();
        let mut reply = json!({"type":"cloud:custom-endpoint:applied","operation":"apply","request_id":cmd["request_id"],"id":ID,"action":"remove","base_url":BASE});
        let read = if outcome == "lost" {
            a.tick(now + CHECK).unwrap()
        } else {
            match outcome {
                "wrong_id" => reply["id"] = "custom-another".into(),
                "wrong_base" => reply["base_url"] = "https://another.test".into(),
                "wrong_action" => reply["action"] = "edit".into(),
                "contradictory" => reply["error"] = "RAW_ERROR".into(),
                _ => {
                    reply = json!({"type":"cloud:custom-endpoint:error","request_id":cmd["request_id"],"operation":"apply","error":"RAW_ERROR"})
                }
            }
            a.receive(parse(reply, now).unwrap(), now).unwrap()
        };
        assert!(!a.take_model_refresh());
        assert_eq!(read["type"], "cloud:custom-endpoint:review");
        assert_ne!(read["request_id"], cmd["request_id"]);
        assert!(!panel(&mut a).notice.unwrap().contains("RAW_ERROR"));
        assert!(a.tick(now + CHECK + CHECK).is_none());
        assert!(matches!(panel(&mut a).page, Page::Unavailable));
    }
}

fn discovery_fixture(now: Instant, keyed: bool) -> Accounts {
    let (mut a, read) = begin(now);
    let mut frame = list(&read);
    let item = &mut frame["items"][0];
    item["guarded_discovery"] = true.into();
    item["discover_models"] = false.into();
    if keyed {
        item["credential_count"] = 1.into();
        item["has_api_key"] = true.into();
    } else {
        item["base_url"] = "http://127.0.0.1:8080/v1".into();
    }
    a.receive(parse(frame, now).unwrap(), now);
    let p = panel(&mut a);
    p.review_discovery(0, now);
    assert!(matches!(p.page, Page::Discovery(_)) && p.request_id().is_none());
    a
}

fn confirm_discovery(p: &mut Panel, now: Instant) -> Option<Value> {
    let Page::Discovery(probe) = &mut p.page else {
        panic!()
    };
    probe.confirm(&p.inventory, now)
}

fn discovered(request: &Value) -> Value {
    json!({"type":"cloud:custom-endpoint:validated","operation":"validate","request_id":request["request_id"],
        "ok":true,"reachable":true,"base_url":request["endpoint"]["base_url"],"latency_ms":42,"models":["test-model","β"],
        "message":"untrusted server text"})
}

#[test]
fn discovery_requires_approved_exact_destination_without_saving_or_sending_a_key() {
    use discovery::State;
    let now = Instant::now();
    for keyed in [true, false] {
        let mut a = discovery_fixture(now, keyed);
        let p = panel(&mut a);
        let cmd = confirm_discovery(p, now).unwrap();
        assert_eq!(
            cmd,
            json!({"type":"cloud:custom-endpoint:validate","approved":true,
            "request_id":cmd["request_id"],"expected_revision":"a".repeat(64),
            "endpoint":{"id":ID,"name":"Tea","model":MODEL,"discover_models":true,
                "base_url":if keyed {BASE} else {"http://127.0.0.1:8080/v1"}}})
        );
        assert!(confirm_discovery(p, now).is_none());
        let mut old = discovered(&cmd);
        old["request_id"] = nonce().into();
        assert!(a.receive(parse(old, now).unwrap(), now).is_none());
        assert!(panel(&mut a).request_id().is_some());
        assert!(
            a.receive(parse(discovered(&cmd), now).unwrap(), now)
                .is_none()
        );
        assert!(!a.take_model_refresh());
        let p = panel(&mut a);
        let Page::Discovery(probe) = &p.page else {
            panic!()
        };
        assert!(
            matches!(&probe.state, State::Complete(reply) if reply.models == ["test-model","β"] && reply.status.is_none() && reply.latency_ms == 42)
        );
        assert!(!p.inventory.items[0].discover_models);
        assert_eq!(p.inventory.items[0].models, ["legacy"]);
        assert!(confirm_discovery(p, now).is_none());
    }
}

#[test]
fn discovery_needs_host_guard_and_live_unchanged_review() {
    let now = Instant::now();
    let mut old = loaded(now);
    let p = panel(&mut old);
    p.inventory.items[0].base_url = "http://127.0.0.1:8080/v1".into();
    p.review_discovery(0, now);
    assert!(matches!(p.page, Page::List));
    for case in 0..4 {
        let mut a = discovery_fixture(now, true);
        let p = panel(&mut a);
        let mut current = now;
        match case {
            0 => current += Duration::from_secs(60),
            1 => p.inventory.revision = "b".repeat(64),
            2 => p.inventory.items[0].base_url = "https://changed.invalid".into(),
            _ => p.inventory.items[0].credential_count = 2,
        }
        assert!(confirm_discovery(p, current).is_none());
        assert!(p.request_id().is_none());
    }
}

#[test]
fn discovery_rejects_crossed_late_and_untrusted_results_without_retry() {
    let now = Instant::now();
    for case in 0..6 {
        let mut a = discovery_fixture(now, true);
        let cmd = confirm_discovery(panel(&mut a), now).unwrap();
        let mut result = discovered(&cmd);
        let mut current = now;
        match case {
            0 => result["base_url"] = "https://other.invalid".into(),
            1 => result["api_key"] = "private".into(),
            2 => result["models"] = json!(["model\u{202e}other"]),
            3 => result["models"] = json!(["model", "model"]),
            4 => result["discovery_skipped"] = true.into(),
            _ => current += Duration::from_secs(30),
        }
        assert!(
            a.receive(parse(result, current).unwrap(), current)
                .is_none()
        );
        let p = panel(&mut a);
        let Page::Discovery(probe) = &p.page else {
            panic!()
        };
        assert!(matches!(probe.state, discovery::State::Unavailable));
        assert!(p.request_id().is_none());
        assert!(confirm_discovery(p, current).is_none());
    }
}

#[test]
fn reviewed_draft_probe_does_not_send_model_key_or_id_and_only_saves_after_confirmation() {
    let now = Instant::now();
    let mut a = loaded(now);
    let p = panel(&mut a);
    p.inventory.endpoint_options = true;
    p.choose(Action::Create, None, now);
    let Page::Form { draft, .. } = &mut p.page else {
        panic!()
    };
    *draft = Draft {
        name: "Rack".into(),
        base: BASE.into(),
        provider_id: "custom-rack".into(),
        discover: true,
        ..Draft::default()
    };
    p.test_draft(now);
    let Page::Discovery(probe) = &mut p.page else {
        panic!()
    };
    let cmd = probe.confirm(&p.inventory, now).unwrap();
    assert_eq!(
        cmd["endpoint"],
        json!({"base_url":BASE,"name":"Rack","discover_models":true})
    );
    assert_eq!(cmd["draft"], true);
    assert_eq!(cmd["approved"], true);
    assert!(probe.confirm(&p.inventory, now).is_none());
    let mut draft = probe.draft.clone();
    draft.model = MODEL.into();
    p.page = Page::Form {
        selected: None,
        draft,
    };
    assert!(p.confirm(now).is_none());
    p.review_form(now);
    let save = p.confirm(now).unwrap();
    assert_eq!(
        save["options"],
        json!({"provider_id":"custom-rack","discover_models":true})
    );
    assert!(save["endpoint"].get("id").is_none());
}

#[test]
fn stale_and_duplicate_manual_ids_and_unoffered_activation_are_refused() {
    let now = Instant::now();
    let (mut a, read) = begin(now);
    let mut view = list(&read);
    view["endpoint_options"] = true.into();
    view["items"][0]["can_activate"] = true.into();
    a.receive(parse(view, now).unwrap(), now);
    let p = panel(&mut a);
    p.choose(Action::Activate, Some(0), now);
    assert!(p.confirm(now + Duration::from_secs(121)).is_none());
    let cmd = p.confirm(now).unwrap();
    assert_eq!(cmd["action"], "activate");
    assert_eq!(cmd["id"], ID);
    assert_eq!(cmd["base_url"], BASE);
    let mut a = loaded(now);
    let p = panel(&mut a);
    p.choose(Action::Activate, Some(0), now);
    assert!(matches!(p.page, Page::List));
    p.inventory.endpoint_options = true;
    assert!(
        p.inventory
            .form_problem(&p.inventory.items[0].draft(), None)
            .unwrap()
            .contains("already in use")
    );
    p.page = Page::Form {
        selected: None,
        draft: p.inventory.items[0].draft(),
    };
    p.review_form(now);
    assert!(matches!(p.page, Page::Form { .. }));
}

#[test]
fn default_only_edit_reviews_the_saved_endpoint_without_rewriting_it() {
    let now = Instant::now();
    for offered in [false, true] {
        let (mut a, read) = begin(now);
        let mut view = list(&read);
        view["endpoint_options"] = true.into();
        view["items"][0]["can_activate"] = offered.into();
        a.receive(parse(view, now).unwrap(), now);
        let p = panel(&mut a);
        p.choose(Action::Edit, Some(0), now);
        let Page::Form { draft, .. } = &mut p.page else {
            panic!()
        };
        draft.make_default = true;
        p.review_form(now);
        if offered {
            assert!(matches!(&p.page, Page::Review(review) if review.action == Action::Activate));
            let command = p.confirm(now).unwrap();
            assert_eq!(command["action"], "activate");
            assert_eq!(command["id"], ID);
            assert!(command.get("endpoint").is_none());
        } else {
            assert!(matches!(p.page, Page::Form { .. }));
            assert!(p.confirm(now).is_none());
        }
    }
}
