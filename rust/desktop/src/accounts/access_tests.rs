use super::access::Scopes;
use super::*;

fn status(key: &str) -> Value {
    json!({"key_state":key,"source":"profile","can_edit":true,
        "may_create":key=="absent","may_use_existing":key=="usable",
        "current":{"models":false,"services":false},"saved":{"models":false,"services":false},
        "restart_required":false,"review_required":key=="blocked","revision":"a".repeat(64)})
}

fn read(now: Instant) -> (Accounts, Value) {
    let (mut panel, cmd) = Accounts::open(now);
    assert_eq!(cmd["type"], "config:get");
    assert!(panel.open_access(now).is_none());
    let config = json!({"type":"config","request_id":cmd["request_id"]});
    assert!(panel.receive(parse(config, now).unwrap(), now).is_none());
    let read = panel.open_access(now).unwrap();
    assert_eq!(
        read,
        json!({"type":"credentials:access:get","request_id":read["request_id"]})
    );
    assert!(panel.open_access(now).is_none());
    (panel, read)
}

fn result(cmd: &Value, status: Value) -> Value {
    json!({"type":"credentials:access","request_id":cmd["request_id"],"access":status})
}

fn open(now: Instant, status: Value) -> Accounts {
    let (mut panel, cmd) = read(now);
    assert!(
        panel
            .receive(parse(result(&cmd, status), now).unwrap(), now)
            .is_none()
    );
    assert!(matches!(panel.stage, Stage::EditAccess(_)));
    panel
}

fn choose(panel: &mut Accounts, now: Instant, models: bool, services: bool) {
    let Stage::EditAccess(ref mut edit) = panel.stage else {
        panic!()
    };
    edit.next = Scopes { models, services };
    assert!(panel.confirm_access(now).is_none());
    panel.review_access(now);
}

#[test]
fn changes_need_fresh_review_and_recheck_the_saved_scopes_without_a_restart() {
    let now = Instant::now();
    for (key, models, services, mode) in [
        ("absent", true, false, "create"),
        ("absent", false, true, "create"),
        ("usable", true, true, "use_existing"),
        ("usable", false, true, "use_existing"),
        ("usable", false, false, "disable"),
        ("blocked", false, false, "disable"),
    ] {
        let mut row = status(key);
        if key == "usable" && mode == "disable" {
            row["current"]["models"] = true.into();
            row["saved"]["models"] = true.into();
        }
        let mut panel = open(now, row.clone());
        choose(&mut panel, now, models, services);
        panel.back_from_access();
        assert!(panel.confirm_access(now).is_none());
        panel.review_access(now);
        let save = panel.confirm_access(now).unwrap();
        assert_eq!(
            save,
            json!({"type":"credentials:access:set","request_id":save["request_id"],
            "expected_revision":row["revision"],"mode":mode,"models":models,"services":services,"approved":true})
        );
        assert!(panel.confirm_access(now).is_none());
        let receipt =
            json!({"type":"credentials:access:saved","ok":true,"request_id":save["request_id"]});
        let check = panel
            .receive(parse(receipt.clone(), now).unwrap(), now)
            .unwrap();
        assert_ne!(check["request_id"], save["request_id"]);
        assert_eq!(check["type"], "credentials:access:get");
        assert!(panel.receive(parse(receipt, now).unwrap(), now).is_none());
        let mut after = status("usable");
        after["revision"] = "1".repeat(64).into();
        after["current"] = row["current"].clone();
        after["saved"] = json!({"models":models,"services":services});
        after["restart_required"] = json!(after["current"] != after["saved"]);
        panel.receive(parse(result(&check, after), now).unwrap(), now);
        assert_eq!(panel.notice, Some("Credential access saved."));
        let Stage::EditAccess(edit) = &panel.stage else {
            panic!()
        };
        assert_eq!(
            edit.status.current.models,
            row["current"]["models"].as_bool().unwrap()
        );
        assert!(edit.mode().is_none());
    }
}

#[test]
fn resetting_a_copied_choice_never_grants_access_or_repeats_an_unavailable_reset() {
    let now = Instant::now();
    for available in [false, true] {
        let mut panel = open(now, status("blocked"));
        choose(&mut panel, now, false, false);
        let cmd = panel.confirm_access(now).unwrap();
        assert_eq!(cmd["mode"], "disable");
        assert_eq!(cmd["models"], false);
        assert_eq!(cmd["services"], false);
        let receipt =
            json!({"type":"credentials:access:saved","ok":true,"request_id":cmd["request_id"]});
        let read = panel.receive(parse(receipt, now).unwrap(), now).unwrap();
        let mut after = status(if available { "usable" } else { "blocked" });
        after["can_edit"] = available.into();
        after["revision"] = "b".repeat(64).into();
        assert!(
            panel
                .receive(parse(result(&read, after), now).unwrap(), now)
                .is_none()
        );
        let Stage::EditAccess(edit) = &panel.stage else {
            panic!()
        };
        assert!(edit.next == Scopes::default() && edit.mode().is_none());
        assert!(!edit.status.can_disable());
        assert_eq!(edit.status.can_grant(), available);
        if !available {
            assert!(
                panel
                    .notice
                    .is_some_and(|s| s.contains("still needs attention"))
            );
        }
        choose(&mut panel, now, true, false);
        let next = panel.confirm_access(now);
        if available {
            let cmd = next.unwrap();
            assert_eq!(cmd["mode"], "use_existing");
            assert_eq!(cmd["expected_revision"], "b".repeat(64));
            assert_eq!(cmd["models"], true);
            assert_eq!(cmd["services"], false);
        } else {
            assert!(next.is_none());
        }
    }
}

#[test]
fn environment_and_untrusted_access_cannot_authorize_a_key() {
    let now = Instant::now();
    let mut environment = status("usable");
    environment["source"] = "environment".into();
    environment["can_edit"] = false.into();
    environment["may_use_existing"] = false.into();
    environment["current"]["services"] = true.into();
    let mut absent = status("absent");
    absent["may_create"] = false.into();
    absent["review_required"] = true.into();
    let mut blocked = status("blocked");
    blocked["can_edit"] = false.into();
    for row in [environment, absent, blocked, status("blocked")] {
        let mut panel = open(now, row.clone());
        choose(&mut panel, now, true, true);
        assert!(panel.confirm_access(now).is_none());
        if row["can_edit"] == false {
            choose(&mut panel, now, false, false);
            assert!(panel.confirm_access(now).is_none());
        }
    }
}

#[test]
fn profile_receipts_drop_bad_revisions_untrusted_scopes_and_other_owners() {
    let now = Instant::now();
    let (mut panel, read) = read(now);
    let message = result(&read, status("absent"));
    for (field, value) in [
        ("source", json!("environment")),
        ("key_state", json!("usable")),
        ("may_use_existing", json!(true)),
        ("revision", json!("A".repeat(64))),
        ("revision", json!("a".repeat(63))),
        ("current", json!({"models":false})),
        ("saved", json!({"models":true,"services":false})),
        ("restart_required", json!(true)),
        ("key", json!("unexpected")),
    ] {
        let mut bad = message.clone();
        bad["access"][field] = value;
        assert!(parse(bad, now).is_none(), "{field}");
    }
    for field in ["provider", "chat_id", "project"] {
        let mut other = message.clone();
        other[field] = "other".into();
        assert!(parse(other, now).is_none());
    }
    let mut stale = message.clone();
    stale["request_id"] = nonce().into();
    assert!(panel.receive(parse(stale, now).unwrap(), now).is_none());
    assert!(matches!(panel.stage, Stage::ReadingAccess { .. }));
    assert!(panel.failed(&read));
    assert!(panel.receive(parse(message, now).unwrap(), now).is_none());
    assert!(matches!(panel.stage, Stage::AccessUnavailable));
}

#[test]
fn stale_or_unconfirmed_writes_never_repeat() {
    let now = Instant::now();
    for case in ["expired", "rejected", "timeout", "failed", "different"] {
        let mut panel = open(now, status("usable"));
        choose(&mut panel, now, false, true);
        if case == "expired" {
            let read = panel
                .confirm_access(now + Duration::from_secs(120))
                .unwrap();
            assert_eq!(read["type"], "credentials:access:get");
            assert!(panel.confirm_access(now).is_none());
            continue;
        }
        let cmd = panel.confirm_access(now).unwrap();
        let ack = json!({"type":"credentials:access:saved","request_id":cmd["request_id"],"ok":case!="rejected"});
        match case {
            "timeout" => assert!(panel.tick(now + CHECK).is_none()),
            "failed" => assert!(panel.failed(&cmd)),
            _ => {
                let check = panel
                    .receive(parse(ack.clone(), now).unwrap(), now)
                    .unwrap();
                assert_eq!(check["type"], "credentials:access:get");
                panel.receive(parse(result(&check, status("usable")), now).unwrap(), now);
                assert_ne!(panel.notice, Some("Credential access saved."));
            }
        }
        assert!(panel.receive(parse(ack, now).unwrap(), now).is_none());
        assert!(panel.confirm_access(now).is_none());
    }
}
