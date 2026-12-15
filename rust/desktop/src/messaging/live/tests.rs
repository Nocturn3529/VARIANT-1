use super::*;
use crate::messaging::{Action, tests::fixture};

fn read(now: Instant, adapter: Adapter) -> (Box<Panel>, Value) {
    let mut panel = fixture(now);
    assert!(
        panel
            .act(1, Action::Live(Choice::Read(adapter)), now)
            .is_none()
    );
    panel.enable_live("current");
    let message = panel
        .act(1, Action::Live(Choice::Read(adapter)), now)
        .unwrap();
    let id = message["client_request_id"].as_str().unwrap();
    assert_eq!(Uuid::parse_str(id).unwrap().get_version_num(), 4);
    assert_eq!(
        message,
        json!({"type":"messaging:live:review","adapter":adapter.wire(),"client_request_id":id,"bot_id":""})
    );
    assert!(!panel.editable() && panel.data.is_none());
    assert!(panel.live_request(&message));
    (panel, message)
}

fn start(read: &Value) -> Value {
    json!({"type":"messaging:live:result","operation":"review","status":"review","client_request_id":read["client_request_id"],
        "adapter":read["adapter"],"bot_id":"123","action":"start","phase":"offline","remaining_ms":120000,"review_id":"a".repeat(64),
        "connection_id":"b".repeat(64),"credential":"saved_bot_token","prior_identity":true,
        "queue":{"model_turns":1,"reconcile":2,"queued_replies":3,"unconfirmed_sends":4,"held":5},
        "access":{"allow_all":false,"mention_only":false,"prefix_required":true,"allowed_users":["8","9"],
            "allowed_conversations":["7"],"paired_users":["6"]}})
}

fn stop(read: &Value, phase: &str) -> Value {
    json!({"type":"messaging:live:result","operation":"review","status":"review","client_request_id":read["client_request_id"],
        "adapter":read["adapter"],"bot_id":"123","action":"stop","phase":phase,"remaining_ms":120000,"review_id":"a".repeat(64),
        "connection_id":"b".repeat(64)})
}

fn required(read: &Value) -> Value {
    json!({"type":"messaging:live:result","operation":"review","status":"bot_id_required","client_request_id":read["client_request_id"],
        "adapter":read["adapter"],"bot_id":"","action":"","review_id":"","connection_id":""})
}

#[test]
fn first_use_requires_an_explicit_public_id_and_matching_identity() {
    let now = Instant::now();
    for (adapter, max, overflow) in [
        (
            Adapter::Discord,
            "18446744073709551615",
            "18446744073709551616",
        ),
        (
            Adapter::Telegram,
            "9223372036854775807",
            "9223372036854775808",
        ),
    ] {
        for mismatch in 0..5 {
            let (mut panel, request) = read(now, adapter);
            panel.receive(1, &required(&request), now);
            for invalid in [
                "", "0", " 123", "+123", "00123", "1\n", "-123", "1e4", "sample", overflow,
            ] {
                let State::NeedId(_, id) = &mut panel.live else {
                    panic!()
                };
                *id = invalid.into();
                assert!(panel.act(1, Action::Live(Choice::UseId), now).is_none());
            }
            let State::NeedId(_, id) = &mut panel.live else {
                panic!()
            };
            *id = max.into();
            let second = panel.act(1, Action::Live(Choice::UseId), now).unwrap();
            assert_eq!(second["bot_id"], max);
            assert_ne!(request["client_request_id"], second["client_request_id"]);
            let mut result = start(&second);
            result["prior_identity"] = false.into();
            result["bot_id"] = max.into();
            match mismatch {
                1 => result["prior_identity"] = true.into(),
                2 => result["bot_id"] = "123".into(),
                3 => result = required(&second),
                4 => result = stop(&second, "ended"),
                _ => (),
            }
            panel.receive(1, &result, now);
            assert_eq!(matches!(panel.live, State::Review(_)), mismatch == 0);
            assert!(panel.act(1, Action::Live(Choice::Back), now).is_none());
            assert!(panel.live.idle() && !panel.editable());
        }
    }
}

#[test]
fn both_directions_bind_the_exact_instance_and_never_repeat() {
    let now = Instant::now();
    for phase in ["offline", "starting", "connected", "reconnecting", "ended"] {
        let (mut panel, request) = read(now, Adapter::Discord);
        let (result, status, notice) = if phase == "offline" {
            (start(&request), "starting", "Verification requested")
        } else {
            (stop(&request, phase), "stopped", "Connection stopped")
        };
        assert_eq!(project(result.clone()), Some(result.clone()));
        panel.receive(1, &result, now);
        let decision = panel.act(1, Action::Live(Choice::Confirm), now).unwrap();
        let id = &decision["client_request_id"];
        assert_ne!(*id, request["client_request_id"]);
        assert_eq!(
            decision,
            json!({"type":"messaging:live:decide","adapter":"discord","action":result["action"],
            "bot_id":"123","connection_id":"b".repeat(64),"review_id":"a".repeat(64),"approved":true,"client_request_id":id})
        );
        assert!(panel.live_request(&decision));
        assert!(panel.act(1, Action::Live(Choice::Confirm), now).is_none());
        let mut ack = decision;
        ack.as_object_mut().unwrap().remove("approved");
        ack["type"] = "messaging:live:result".into();
        ack["operation"] = "decide".into();
        ack["status"] = status.into();
        panel.receive(1, &ack, now);
        assert!(panel.notice.starts_with(notice));
        panel.receive(1, &result, now);
        assert!(panel.live.idle() && panel.act(1, Action::Live(Choice::Confirm), now).is_none());
    }
}

#[test]
fn invalid_fields_never_enter_a_review() {
    let now = Instant::now();
    for (pointer, bad) in [
        ("/phase", json!("connected")),
        ("/prior_identity", json!(false)),
        ("/bot_id", json!("-7")),
        ("/connection_id", json!("A".repeat(64))),
        ("/review_id", json!("a".repeat(63))),
        ("/credential", json!("other")),
        ("/remaining_ms", json!(120001)),
        ("/remaining_ms", json!(0)),
        ("/access/mention_only", json!(true)),
        ("/access/allowed_users", json!(["7", "7"])),
        ("/access/allowed_users", json!(["07"])),
        (
            "/access/allowed_users",
            json!((1..=129).map(|n| n.to_string()).collect::<Vec<_>>()),
        ),
        ("/access/allowed_conversations", json!(["0"])),
        ("/access/paired_users", json!(["-1"])),
        (
            "/access/paired_users",
            json!((1..=513).map(|n| n.to_string()).collect::<Vec<_>>()),
        ),
        ("/queue/held", json!(1000001)),
        ("/queue/reconcile", json!(null)),
        ("/queue/model_turns", json!(false)),
    ] {
        let (mut panel, request) = read(now, Adapter::Telegram);
        let mut result = start(&request);
        *result.pointer_mut(pointer).unwrap() = bad;
        panel.receive(1, &result, now);
        assert!(panel.live.idle(), "{pointer}");
        assert!(panel.act(1, Action::Live(Choice::Confirm), now).is_none());
    }
    let (mut panel, request) = read(now, Adapter::Telegram);
    let mut result = start(&request);
    result["access"]["allowed_conversations"] = json!(["-7"]);
    panel.receive(1, &result, now);
    assert!(matches!(panel.live, State::Review(_)));
}

#[test]
fn lost_or_changed_receipts_never_establish_connection_state() {
    let now = Instant::now();
    for (k, bad) in [
        ("connection_id", "new"),
        ("bot_id", "111"),
        ("review_id", "stale"),
        ("action", "start"),
        ("operation", "review"),
        ("adapter", "discord"),
        ("status", "unconfirmed"),
        ("status", "declined"),
        ("status", "starting"),
        ("status", "refused"),
        ("client_request_id", "stale"),
    ] {
        let (mut panel, request) = read(now, Adapter::Telegram);
        panel.receive(1, &stop(&request, "ended"), now);
        let mut ack = panel.act(1, Action::Live(Choice::Confirm), now).unwrap();
        ack.as_object_mut().unwrap().remove("approved");
        ack["type"] = "messaging:live:result".into();
        ack["operation"] = "decide".into();
        ack["status"] = "stopped".into();
        ack[k] = bad.into();
        panel.receive(1, &ack, now);
        panel.tick(1, now + WAIT);
        if bad == "refused" {
            assert!(panel.notice.starts_with("No change"));
        } else {
            assert_eq!(panel.notice, UNKNOWN, "{k}");
        }
        assert!(panel.live.idle());
        assert!(
            panel
                .act(1, Action::Live(Choice::Confirm), now + WAIT)
                .is_none()
        );
    }
}

#[test]
fn refreshed_changed_expired_or_closed_proofs_are_inert() {
    let now = Instant::now();
    for change in 0..7 {
        let (mut panel, request) = read(now, Adapter::Telegram);
        assert!(panel.live_current("current", 1));
        assert!(!panel.live_current("another", 1) && !panel.live_current("current", 2));
        let mut result = start(&request);
        result["remaining_ms"] = 1000.into();
        if change == 6 {
            panel.tick(1, now + WAIT);
        }
        panel.receive(1, &result, now + Duration::from_millis(500));
        match change {
            0 => {
                panel.act(1, Action::Refresh, now);
            }
            1 => panel.receive(
                1,
                &json!({"type":"messaging:gateway","config_error":""}),
                now,
            ),
            2 => panel.tick(0, now),
            3 => panel.tick(2, now),
            4 => panel.tick(1, now + Duration::from_secs(1)),
            5 => {
                panel.act(1, Action::Live(Choice::Back), now);
            }
            _ => (),
        }
        panel.receive(1, &result, now);
        assert!(panel.live.idle());
        assert!(panel.act(1, Action::Live(Choice::Confirm), now).is_none());
    }
}
