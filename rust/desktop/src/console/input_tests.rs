use super::*;

fn attach() -> (Console, Deck, Instant) {
    let (mut c, mut d, t) = connected();
    let mut scan = inventory(&mut c, &mut d, t + IDLE);
    scan["guarded_input"] = true.into();
    scan["terminals"][0]["dimensions"] = json!({"cols":80,"rows":25});
    assert!(c.receive(&d, &scan, t + IDLE));
    assert!(c.can_type());
    c.direct.focused = true;
    (c, d, t + IDLE)
}

fn response(request: &Value) -> Value {
    let mut row = record(Kind::Terminal, "alpha", "A");
    row["chat_id"] = "alpha".into();
    row["dimensions"] = json!({"cols":80,"rows":25});
    row["revision"] = (request["expected_revision"].as_u64().unwrap() + 1).into();
    json!({"type":"terminal:accepted","schema":"variant1.execution-command.v1","operation":"write","chat_id":"alpha","result":row,"request_id":request["request_id"]})
}

#[test]
fn direct_input_binds_to_owner_and_waits_for_each_revision_before_the_next_key() {
    let (mut c, d, t) = attach();
    c.type_key(&d, t, "echo ", true);
    c.type_key(&d, t, "東", true);
    c.type_key(&d, t, "\x1b[D", false);
    let first = c.flush_keys(&d, t).unwrap();
    assert_eq!(first["data"], "echo 東");
    assert_eq!(first["expected_pid"], 23);
    assert_eq!(first["expected_revision"], 3);
    assert_eq!(first["input_mode"], "keys");
    assert_eq!(first.as_object().unwrap().len(), 8);
    c.type_key(&d, t, "\r", false);
    assert!(c.flush_keys(&d, t).is_none());
    assert!(c.receive(&d, &response(&first), t));
    let second = c.flush_keys(&d, t).unwrap();
    assert_eq!(second["expected_revision"], 4);
    assert_eq!(second["data"], "\x1b[D");
    assert!(!c.receive(&d, &response(&first), t));
    assert!(c.receive(&d, &response(&second), t));
    let third = c.flush_keys(&d, t).unwrap();
    assert_eq!(third["expected_revision"], 5);
    assert_eq!(third["data"], "\r");
    assert!(c.receive(&d, &response(&third), t));
    assert!(!c.writing() && !c.direct.pending());
}

#[test]
fn live_keys_cannot_cross_hide_disconnect_session_pending_failure_or_timeout() {
    for case in 0..11 {
        let (mut c, mut d, t) = attach();
        c.type_key(&d, t, "pending", true);
        c.type_key(&d, t, "\r", false);
        match case {
            0 => {
                c.update(&mut d, false, t);
            }
            1 => d.epoch += 1,
            2 => d.active = "beta".into(),
            3 => {
                c.select(&c.rows[1].key.clone());
            }
            4 => {
                let cmd = c.flush_keys(&d, t).unwrap();
                c.failed(&cmd);
            }
            5 => c.refresh(),
            6 => c.guarded_input = false,
            7 => c.direct.focused = false,
            8 => c.rows[0].chat_owned = false,
            9 => c.rows[0].mode = Mode::Pipes,
            _ => {
                assert!(c.flush_keys(&d, t + Duration::from_secs(4)).is_none());
            }
        }
        assert!(c.flush_keys(&d, t).is_none(), "{case}");
        assert!(!c.direct.pending() && !c.direct.focused);
    }
}

#[test]
fn no_queued_key_can_follow_an_uncertain_receipt() {
    for case in 0..5 {
        let (mut c, d, t) = attach();
        c.type_key(&d, t, "text", true);
        c.type_key(&d, t, "\r", false);
        let mut reply = response(&c.flush_keys(&d, t).unwrap());
        match case {
            0 => reply["result"]["revision"] = 5.into(),
            1 => reply["result"]["pid"] = 27.into(),
            2 => reply["outcome_unconfirmed"] = true.into(),
            3 => reply["result"]["dimensions"]["cols"] = 100.into(),
            _ => reply["result"]["owner"]["kind"] = "catalog".into(),
        }
        assert!(c.receive(&d, &reply, t));
        assert_eq!(c.note, UNKNOWN);
        assert!(c.flush_keys(&d, t).is_none() && !c.direct.pending());
    }
}

#[test]
fn uncertain_key_failure_drops_pending_input_and_never_automatically_retries() {
    let (mut c, mut d, t) = attach();
    c.type_key(&d, t, "text", true);
    c.type_key(&d, t, "\r", false);
    let mut reply = response(&c.flush_keys(&d, t).unwrap());
    reply["type"] = "terminal:rejected".into();
    reply["reason_code"] = "ExecutionOutcomeUnconfirmed".into();
    reply["outcome_unconfirmed"] = true.into();
    assert!(c.receive(&d, &reply, t));
    assert_eq!(c.note, UNKNOWN);
    assert!(!c.direct.pending() && !c.direct.focused && !c.ready());
    assert!(
        c.update(&mut d, true, t + Duration::from_secs(30))
            .is_none()
    );
    c.refresh();
    assert_eq!(c.update(&mut d, true, t).unwrap()["type"], "execution:get");
}

#[test]
fn multiline_paste_requires_a_fresh_exact_review_and_never_appends_enter() {
    for bracketed in [false, true] {
        let (mut c, d, t) = attach();
        c.output.screen.as_mut().unwrap().bracketed = bracketed;
        c.review_paste(&d, t, "one\r\ntwo\nend\tΔ");
        assert_eq!(c.paste(), Some(("one\rtwo\rend\tΔ", bracketed)));
        assert!(c.confirming() && !c.writing());
        let msg = c.confirm_paste(&d, t).unwrap();
        assert_eq!(msg.as_object().unwrap().len(), 9);
        assert_eq!(msg["approved"], true);
        assert_eq!(
            msg["input_mode"],
            if bracketed {
                "bracketed_paste"
            } else {
                "paste"
            }
        );
        assert_eq!(
            msg["data"],
            if bracketed {
                "\x1b[200~one\rtwo\rend\tΔ\x1b[201~"
            } else {
                "one\rtwo\rend\tΔ"
            }
        );
        assert!(c.confirm_paste(&d, t).is_none());
    }
    for case in 0..8 {
        let (mut c, mut d, t) = attach();
        c.review_paste(&d, t, "one\ntwo\n");
        let mut now = t;
        match case {
            0 => c.output.screen.as_mut().unwrap().bracketed = true,
            1 => d.active = "beta".into(),
            2 => c.rows[0].revision += 1,
            3 => c.rows[0].pid = Some(90),
            4 => now += Duration::from_secs(31),
            5 => c.cancel(),
            6 => assert!(c.stop(&d, t).is_none()),
            _ => c.guarded_input = false,
        }
        assert!(c.confirm_paste(&d, now).is_none(), "{case}");
    }
}

#[test]
fn paste_and_typing_refuse_oversize_or_control_payloads_and_old_hosts() {
    let (mut c, d, t) = attach();
    for bad in [
        "\x1b[201~",
        "\u{202e}abc",
        "\u{9b}7",
        "a\0b",
        "a\u{2028}b",
        &"é".repeat(8193),
    ] {
        c.review_paste(&d, t, bad);
        assert!(!c.confirming());
    }
    c.type_key(&d, t, "guard", true);
    c.type_key(&d, t, &"x".repeat(16384), true);
    assert!(!c.direct.pending());
    let (mut c, d, t) = connected();
    c.direct.focused = true;
    c.type_key(&d, t, "x", true);
    assert!(!c.direct.pending());
    assert!(c.start(&d, t).unwrap().get("environment").is_none());
}
