use crate::messaging::{tests::snapshot, *};

fn reading(read: &Value) -> Value {
    let mut v = snapshot(read);
    let item = &mut v["adapters"][0];
    for k in ["configured", "credential_required", "credential_configured"] {
        item[k] = true.into();
    }
    item["running"] = false.into();
    item["config"]["prefix"] = "!ask".into();
    v["policy_review"] = json!({"schema":"variant1.messaging-policy.v1","activation":"separate","remaining_ms":90_000,"changes":[
      {"adapter":"","field":"enabled","previous":false,"value":true,"guard":"1".repeat(64)},
      {"adapter":"telegram","field":"enabled","previous":false,"value":true,"guard":"2".repeat(64)},
      {"adapter":"telegram","field":"allow_all","previous":false,"value":true,"guard":"3".repeat(64)}
    ]});
    v
}

fn ready(now: Instant) -> Box<Panel> {
    let (mut panel, read) = Panel::open(1, now).unwrap();
    panel.receive(1, &reading(&read), now);
    assert_eq!(panel.changes().count(), 3);
    assert!(panel.act(1, Action::Tab(Tab::Policy), now).is_none());
    panel
}

fn request(p: &mut Panel, i: usize, now: Instant) -> Value {
    assert!(p.act(1, Action::Confirm, now).is_none());
    assert!(p.act(1, Action::ReviewPolicy(i), now).is_none());
    assert!(p.policy_review().is_some());
    assert!(p.act(1, Action::Cancel, now).is_none() && p.policy_review().is_none());
    assert!(p.act(1, Action::ReviewPolicy(i), now).is_none());
    let msg = p.act(1, Action::Confirm, now).unwrap();
    assert!(p.saving() && !p.editable() && p.changes().next().is_none());
    assert!(p.act(1, Action::Confirm, now).is_none());
    assert!(
        p.act(1, Action::Review(Decision::Approve, 0), now)
            .is_none()
    );
    msg
}

fn reply(cmd: &Value) -> Value {
    let mut ack = snapshot(cmd);
    ack.as_object_mut().unwrap().remove("pairing_guard");
    let adapter = cmd["adapter"].as_str().unwrap();
    let field = cmd["field"].as_str().unwrap();
    ack["policy_saved"] =
        json!({"adapter":adapter,"field":field,"previous":cmd["previous"],"value":cmd["value"]});
    if adapter.is_empty() {
        ack["enabled"] = cmd["value"].clone()
    } else {
        ack["adapters"][0]["config"][field] = cmd["value"].clone()
    }
    ack
}

#[test]
fn only_explicit_one_use_profile_changes_accept_exact_receipts() {
    let now = Instant::now();
    for (i, (adapter, field)) in [
        ("", "enabled"),
        ("telegram", "enabled"),
        ("telegram", "allow_all"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut p = ready(now);
        let cmd = request(&mut p, i, now);
        let id = cmd["client_request_id"].as_str().unwrap();
        assert_eq!(Uuid::parse_str(id).unwrap().to_string(), id);
        assert_eq!(
            cmd,
            json!({"type":"messaging:policy:set","client_request_id":id,"expected_policy_guard":(i+1).to_string().repeat(64),"adapter":adapter,"field":field,"previous":false,"value":true,"confirmed":true})
        );
        p.receive(1, &reply(&cmd), now);
        assert!(p.notice.starts_with("Policy saved") && p.data.is_some() && !p.editable());
        assert!(p.act(1, Action::ReviewPolicy(i), now).is_none() && p.policy_review().is_none());
        let next = p.act(1, Action::Refresh, now).unwrap();
        assert_ne!(next["client_request_id"], id);
    }
}

#[test]
fn policy_invalidates_on_refresh_pairing_expiry_navigation_or_update() {
    let now = Instant::now();
    for case in [
        "refresh",
        "pair",
        "expiry",
        "disconnect",
        "broadcast",
        "config",
    ] {
        let mut p = ready(now);
        if case == "pair" {
            p.act(1, Action::Tab(Tab::Paired), now);
            p.act(1, Action::Review(Decision::Revoke, 0), now);
            assert!(p.act(1, Action::Confirm, now).is_some());
        } else {
            p.act(1, Action::ReviewPolicy(0), now);
            match case {
                "refresh" => {
                    assert!(p.act(1, Action::Refresh, now).is_some());
                }
                "expiry" => p.tick(1, now + Duration::from_secs(90)),
                "disconnect" => p.tick(0, now),
                "broadcast" => p.receive(
                    1,
                    &json!({"type":"messaging:gateway","config_error":""}),
                    now,
                ),
                _ => p.receive(
                    1,
                    &json!({"type":"messaging:gateway","config_error":"invalid"}),
                    now,
                ),
            }
        }
        assert!(p.policy_review().is_none() && !p.editable() && p.changes().count() == 0);
        assert!(p.act(1, Action::Confirm, now).is_none());
    }
}

#[test]
fn mismatches_untrusted_activations_and_ambiguous_guards_do_not_authorize_policy() {
    let now = Instant::now();
    for (ptr, bad) in [
        ("/policy_review/schema", json!("other")),
        ("/policy_review/remaining_ms", json!(0)),
        ("/policy_review/remaining_ms", json!(120001)),
        ("/policy_review/activation", json!("now")),
        ("/policy_review/changes/0/adapter", json!("other")),
        ("/policy_review/changes/0/field", json!("allow_all")),
        ("/policy_review/changes/1/previous", json!(true)),
        ("/policy_review/changes/1/value", json!(false)),
        ("/policy_review/changes/1/guard", json!("1".repeat(64))),
        ("/policy_review/changes/2/guard", json!("F".repeat(64))),
        ("/adapters/0/running", json!(true)),
        ("/adapters/0/configured", json!(false)),
        ("/adapters/0/connected", json!(true)),
        ("/adapters/0/credential_required", json!(false)),
        ("/adapters/0/credential_configured", json!(false)),
        ("/adapters/0/config/prefix", json!("a\nb")),
    ] {
        let (mut p, read) = Panel::open(1, now).unwrap();
        let mut msg = reading(&read);
        *msg.pointer_mut(ptr).unwrap() = bad;
        p.receive(1, &msg, now);
        assert!(p.changes().next().is_none(), "{ptr}");
    }
}

#[test]
fn enabled_adapters_cannot_expand_to_all_and_unconfigured_adapters_can_be_disabled() {
    let now = Instant::now();
    for (field, value, expected) in [("allow_all", true, 0), ("enabled", false, 1)] {
        let (mut p, read) = Panel::open(1, now).unwrap();
        let mut msg = reading(&read);
        msg["adapters"][0]["config"]["enabled"] = true.into();
        msg["adapters"][0]["configured"] = value.into();
        msg["policy_review"]["changes"] = json!([{"adapter":"telegram","field":field,"previous":!value,"value":value,"guard":"4".repeat(64)}]);
        p.receive(1, &msg, now);
        assert_eq!(p.changes().count(), expected);
    }
}

#[test]
fn uncertain_policy_never_changes_the_local_snapshot_or_retries() {
    let now = Instant::now();
    for case in [
        "identity",
        "save",
        "ack",
        "refusal",
        "timeout",
        "send_failed",
        "proof",
    ] {
        let mut p = ready(now);
        let cmd = request(&mut p, 0, now);
        let mut ack = reply(&cmd);
        match case {
            "identity" => ack["policy_saved"]["adapter"] = "telegram".into(),
            "save" => ack["enabled"] = false.into(),
            "ack" => ack["client_request_id"] = "stale".into(),
            "refusal" => ack["type"] = "messaging:error".into(),
            "timeout" => p.tick(1, now + Duration::from_secs(15)),
            "send_failed" => assert!(p.failed(&cmd)),
            _ => ack["pairing_guard"] = "f".repeat(64).into(),
        }
        p.receive(1, &ack, now);
        p.tick(1, now + VALID);
        assert!(
            p.data.is_none() && !p.editable() && p.notice == UNKNOWN,
            "{case}"
        );
        assert!(p.act(1, Action::Confirm, now).is_none());
    }
}
