use super::*;

pub(crate) fn snapshot(read: &Value) -> Value {
    json!({
        "type":"messaging:gateway","client_request_id":read["client_request_id"],"config_error":"",
        "enabled":false,"pairing_deny_supported":true,"pairing_guard_required":true,"pairing_guard":"a".repeat(64),
        "adapters":[{"id":"telegram","connected":false,"config":{"allow_all":false,"allowed_users":[7],"allowed_conversations":["room"]},
                     "last_error":"private details","values":{"token":"private token"}}],
        "pairing":{"pending":[{"platform":"telegram","user_id":"0042","user_name":"Fixture 東京","conversation_id":"room","request_id":"fixture-1"}],
                    "approved":[{"platform":"telegram","user_id":"7","user_name":"Approved","conversation_id":"room"}]}
    })
}

fn uuid(value: &Value) -> &str {
    let id = value["client_request_id"].as_str().unwrap();
    let parsed = Uuid::parse_str(id).unwrap();
    assert_eq!(parsed.get_version_num(), 4);
    assert_eq!(parsed.to_string(), id);
    id
}

pub(crate) fn fixture(now: Instant) -> Box<Panel> {
    let (mut p, read) = Panel::open(1, now).unwrap();
    assert_eq!(
        read,
        json!({"type":"messaging:get","client_request_id":uuid(&read)})
    );
    p.receive(1, &snapshot(&read), now);
    assert!(p.editable() && !p.waiting());
    p
}

fn start(p: &mut Panel, decision: Decision, now: Instant) {
    if decision == Decision::Revoke {
        assert!(p.act(1, Action::Tab(Tab::Paired), now).is_none());
    }
    assert!(p.act(1, Action::Review(decision, 0), now).is_none());
    assert!(p.review.is_some());
}

#[test]
fn each_pairing_decision_requires_exact_ids_one_guard_and_a_separate_confirmation() {
    let now = Instant::now();
    for decision in [Decision::Approve, Decision::Deny, Decision::Revoke] {
        let mut p = fixture(now);
        assert!(p.act(1, Action::Confirm, now).is_none());
        start(&mut p, decision, now);
        assert!(p.act(1, Action::Cancel, now).is_none());
        assert!(p.act(1, Action::Confirm, now).is_none());
        start(&mut p, decision, now);
        let dispatch = p.act(1, Action::Confirm, now).unwrap();
        let mut expected = json!({"type":decision.command(),"platform":"telegram","user_id":"0042","confirmed":true,
          "client_request_id":uuid(&dispatch),"expected_pairing_guard":"a".repeat(64)});
        if decision == Decision::Revoke {
            expected["user_id"] = "7".into();
        } else {
            expected["request_id"] = "fixture-1".into();
        }
        assert_eq!(dispatch, expected);
        assert!(p.saving() && !p.editable() && p.data.is_none());
        assert!(p.act(1, Action::Confirm, now).is_none());
        assert!(p.act(1, Action::Refresh, now).is_none());
        let mut ack = snapshot(&dispatch);
        ack.as_object_mut().unwrap().remove("pairing_guard");
        if decision == Decision::Revoke {
            ack["pairing"]["approved"] = json!([]);
        } else {
            let mut row = ack["pairing"]["pending"].as_array_mut().unwrap().remove(0);
            if decision == Decision::Approve {
                row.as_object_mut().unwrap().remove("request_id");
                ack["pairing"]["approved"].as_array_mut().unwrap().push(row);
            }
        }
        p.receive(1, &ack, now);
        assert_eq!(p.notice, decision.success());
        assert!(p.data.is_some() && !p.editable() && !p.waiting());
        assert!(p.act(1, Action::Review(decision, 0), now).is_none() && p.review.is_none());
        let next = p.act(1, Action::Refresh, now).unwrap();
        assert_ne!(uuid(&next), uuid(&dispatch));
        p.receive(1, &ack, now);
        assert!(p.waiting() && !p.editable());
    }
}

#[test]
fn broadcasts_read_failures_expiry_and_disconnect_invalidate_pending_reviews() {
    let now = Instant::now();
    assert!(Panel::open(0, now).is_none());
    for case in [
        "broadcast",
        "error",
        "refresh",
        "expiry",
        "reconnect",
        "config_error",
    ] {
        let mut p = fixture(now);
        start(&mut p, Decision::Deny, now);
        let mut update = snapshot(&json!({}));
        update.as_object_mut().unwrap().remove("client_request_id");
        update.as_object_mut().unwrap().remove("pairing_guard");
        match case {
            "broadcast" => p.receive(1, &update, now),
            "error" => p.receive(
                1,
                &json!({"type":"messaging:error","error":"private details"}),
                now,
            ),
            "refresh" => {
                assert_eq!(
                    p.act(1, Action::Refresh, now).unwrap()["type"],
                    "messaging:get"
                );
            }
            "expiry" => {
                p.tick(1, now + VALID);
                assert_eq!(p.notice, EXPIRED);
            }
            "reconnect" => p.tick(2, now),
            _ => {
                update["config_error"] = "private error".into();
                p.receive(1, &update, now);
                assert_eq!(p.notice, CONFIG);
            }
        }
        assert!(!p.notice.contains("private"));
        assert!(p.review.is_none() && !p.editable());
        assert!(p.act(1, Action::Confirm, now).is_none());
    }
}

#[test]
fn errors_stale_or_inconsistent_receipts_never_prove_approval() {
    let now = Instant::now();
    for case in [
        "no-change",
        "send-failed",
        "late",
        "mismatch",
        "broadcast",
        "rejected",
        "other-grant",
    ] {
        let mut p = fixture(now);
        start(&mut p, Decision::Approve, now);
        let cmd = p.act(1, Action::Confirm, now).unwrap();
        let mut msg = snapshot(&cmd);
        match case {
            "send-failed" => assert!(p.failed(&cmd)),
            "late" => p.tick(1, now + Duration::from_secs(15)),
            "mismatch" => {
                msg["client_request_id"] = Uuid::new_v4().to_string().into();
                p.receive(1, &msg, now);
                assert!(p.saving());
                p.tick(1, now + VALID);
            }
            "broadcast" => {
                msg.as_object_mut().unwrap().remove("client_request_id");
            }
            "rejected" => {
                msg["type"] = "messaging:error".into();
                msg["error"] = "private token".into();
            }
            "other-grant" => msg["pairing"]["pending"] = json!([]),
            _ => (),
        }
        p.receive(1, &msg, now);
        assert!(!p.waiting() && p.data.is_none() && p.review.is_none());
        assert_eq!(p.notice, UNKNOWN);
        assert!(p.act(1, Action::Confirm, now).is_none());
    }
}

#[test]
fn missing_capabilities_or_proof_leave_only_a_read_only_listing() {
    let now = Instant::now();
    for field in [
        "pairing_guard_required",
        "pairing_deny_supported",
        "pairing_guard",
        "old",
    ] {
        let (mut p, read) = Panel::open(1, now).unwrap();
        let mut msg = snapshot(&read);
        if field == "old" {
            for k in [
                "pairing_guard_required",
                "client_request_id",
                "pairing_guard",
            ] {
                msg.as_object_mut().unwrap().remove(k);
            }
        } else {
            msg[field] = "A".repeat(64).into();
        }
        p.receive(1, &msg, now);
        assert!(p.data.is_some() && !p.editable());
        assert!(
            p.act(1, Action::Review(Decision::Approve, 0), now)
                .is_none()
                && p.review.is_none()
        );
    }
}

#[test]
fn unsafe_or_ambiguous_identities_cannot_be_reviewed() {
    for (key, bad) in [
        ("/pairing/pending/0/platform", json!("Telegram")),
        ("/pairing/pending/0/user_id", json!(42)),
        ("/pairing/pending/0/user_id", json!("7")),
        ("/pairing/pending/0/user_id", json!("x\u{202e}")),
        ("/pairing/pending/0/request_id", json!(" 1")),
        ("/adapters/0/config/allow_all", json!("true")),
        ("/pairing/approved/0/conversation_id", json!("bad\nroom")),
    ] {
        let mut msg = snapshot(&json!({}));
        *msg.pointer_mut(key).unwrap() = bad;
        assert!(Snapshot::read(&msg).is_none());
    }
    let mut msg = snapshot(&json!({}));
    let mut row = msg["pairing"]["pending"][0].clone();
    row["user_id"] = "different".into();
    msg["pairing"]["pending"].as_array_mut().unwrap().push(row);
    assert!(Snapshot::read(&msg).is_none());
}

#[test]
fn independent_room_and_allow_rules_survive_pairing_changes() {
    let mut msg = snapshot(&json!({}));
    let text = |msg: &Value, id: &str| Snapshot::read(msg).unwrap().policies["telegram"].access(id);
    assert!(text(&msg, "7").contains("allowlist"));
    assert!(text(&msg, "0042").contains("no separate"));
    msg["adapters"][0]["config"]["allowed_users"] = json!([]);
    assert!(text(&msg, "0042").contains("listed conversations"));
    msg["adapters"][0]["config"]["allow_all"] = true.into();
    assert!(text(&msg, "0042").contains("All users"));
}
