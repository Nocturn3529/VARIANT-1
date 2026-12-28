use super::*;

fn flagged(c: &mut Console, d: &mut Deck, t: Instant) -> Value {
    let mut msg = inventory(c, d, t);
    msg["guarded_resize"] = true.into();
    let row = &mut msg["terminals"][0];
    row["dimensions"] = json!({"cols":100,"rows":28});
    row["capabilities"]["resize"] = true.into();
    msg
}

fn setup(edit: impl FnOnce(&mut Value)) -> (Console, Deck, Instant) {
    let (mut c, mut d, t) = (
        Console {
            open: true,
            ..Default::default()
        },
        deck(),
        Instant::now(),
    );
    let mut frame = flagged(&mut c, &mut d, t);
    edit(&mut frame);
    assert!(c.receive(&d, &frame, t));
    (c, d, t)
}

fn propose(c: &mut Console, t: Instant, cols: u16, rows: u16) {
    c.review_resize(t);
    let (before, draft, _) = c.resize_draft().unwrap();
    assert_eq!(
        before,
        Dimensions {
            cols: 100,
            rows: 28
        }
    );
    *draft = Dimensions { cols, rows };
}

fn receipt(cmd: &Value) -> Value {
    let mut result = record(Kind::Terminal, "alpha", "A");
    result["chat_id"] = "alpha".into();
    result["revision"] = 5.into();
    result["capabilities"]["resize"] = true.into();
    result["dimensions"] = json!({"cols":cmd["cols"],"rows":cmd["rows"]});
    json!({"type":"terminal:accepted","schema":"variant1.execution-command.v1","request_id":cmd["request_id"],
        "chat_id":"alpha","operation":"resize","result":result})
}

#[test]
fn exact_resize_does_not_send_the_draft_or_replay() {
    for (cols, rows) in [(2, 1), (1000, 500), (80, 28), (100, 29)] {
        let (mut c, mut d, t) = setup(|_| {});
        *c.line = "unsent text".into();
        propose(&mut c, t, cols, rows);
        assert!(
            c.submit(&d, t).is_none() && c.interrupt(&d, t).is_none() && c.start(&d, t).is_none()
        );
        c.review_stop(t);
        assert!(c.reviewing_size());
        let cmd = c.resize(&d, t, None).unwrap();
        assert_eq!(
            cmd,
            json!({"type":"terminal:resize","request_id":cmd["request_id"],"chat_id":"alpha",
            "terminal_id":"A","expected_revision":3,"expected_pid":23,"approved":true,"cols":cols,"rows":rows})
        );
        assert!(Uuid::parse_str(cmd["request_id"].as_str().unwrap()).is_ok());
        assert!(c.writing() && c.resize(&d, t, None).is_none());
        let msg = receipt(&cmd);
        assert!(c.receive(&d, &msg, t));
        assert!(c.ready() && !c.confirming());
        assert_eq!(c.dimensions(), Some(Dimensions { cols, rows }));
        assert_eq!(c.selected().unwrap().revision, 5);
        assert_eq!(c.line.as_str(), "unsent text");
        assert!(!c.receive(&d, &msg, t));
        assert_eq!(c.update(&mut d, true, t).unwrap()["type"], "terminal:read");
    }
}

#[test]
fn resizing_requires_both_guards_and_a_running_chat_pty() {
    for flag in [json!(true), json!(1), json!("false"), Value::Null] {
        let (mut c, _, t) = setup(|msg| msg["terminals"][0]["dimensions_unconfirmed"] = flag);
        c.review_resize(t);
        assert!(c.ready() && !c.confirming() && c.dimensions().is_none());
    }
    let (mut legacy, _, t) = connected();
    legacy.review_resize(t);
    assert!(!legacy.confirming());
    for (key, value) in [
        ("/guarded_resize", json!(1)),
        ("/guarded_controls", json!("true")),
        ("/terminals/0/capabilities/resize", json!(false)),
        ("/terminals/0/capabilities/resize", json!("true")),
        ("/terminals/0/dimensions/cols", json!(1)),
        ("/terminals/0/dimensions/rows", json!(1.5)),
        ("/terminals/0/dimensions/cols", json!("100")),
        ("/terminals/0/dimensions/rows", json!(65537)),
        ("/terminals/0/owner/kind", json!("agent")),
        ("/terminals/0/pid", json!(0)),
        ("/terminals/0/state", json!("exited")),
        ("/terminals/0/revision", json!(0)),
    ] {
        let (mut c, d, t) = setup(|msg| *msg.pointer_mut(key).unwrap() = value);
        assert!(c.ready());
        c.review_resize(t);
        assert!(c.dimensions().is_none() && !c.confirming() && c.resize(&d, t, None).is_none());
    }
    let (mut c, _, t) = setup(|msg| {
        msg["terminals"][0]["transport"] = "pipe".into();
        msg["terminals"][0]["capabilities"]["true_pty"] = false.into();
    });
    c.review_resize(t);
    assert!(!c.confirming());
    c.select(&Key {
        kind: Kind::Process,
        id: "P".into(),
    });
    c.review_resize(t);
    assert!(!c.confirming());
    let (c, _, _) = setup(|msg| msg["terminals"][0]["transport"] = "conpty".into());
    assert!(c.dimensions().is_some());
}

#[test]
fn cancel_invalid_or_unchanged_size_never_dispatches() {
    let (mut c, d, t) = setup(|_| {});
    for (cols, rows) in [(1, 28), (1001, 28), (100, 0), (100, 501), (100, 28)] {
        propose(&mut c, t, cols, rows);
        assert!(c.resize(&d, t, None).is_none() && !c.writing());
    }
    propose(&mut c, t, 120, 40);
    c.cancel();
    assert!(!c.confirming() && c.resize(&d, t, None).is_none());
    propose(&mut c, t, 120, 40);
    assert!(c.stop(&d, t).is_none());
    c.review_stop(t);
    assert!(c.resize(&d, t, None).is_none());
    assert!(!c.writing());
}

#[test]
fn changes_to_reviewed_session_invalidate_the_action() {
    for i in 0..11 {
        let (mut c, mut d, t) = setup(|_| {});
        propose(&mut c, t, 80, 24);
        let now = t + IDLE;
        match i {
            0 => d.active = "beta".into(),
            1 => d.epoch += 1,
            2 => c.refresh(),
            3 => c.select(&Key {
                kind: Kind::Process,
                id: "P".into(),
            }),
            4 => {
                assert!(c.resize(&d, t + Duration::from_secs(30), None).is_none());
            }
            _ => {
                let mut snapshot = flagged(&mut c, &mut d, now);
                match i {
                    5 => snapshot["guarded_resize"] = false.into(),
                    6 => snapshot["terminals"][0]["capabilities"]["resize"] = false.into(),
                    7 => snapshot["terminals"][0]["dimensions"]["rows"] = 21.into(),
                    8 => snapshot["terminals"][0]["revision"] = 4.into(),
                    9 => snapshot["terminals"][0]["pid"] = 24.into(),
                    _ => snapshot["terminals"][0]["state"] = "terminated".into(),
                }
                assert!(c.receive(&d, &snapshot, now));
                assert!(!c.confirming());
            }
        }
        assert!(c.resize(&d, now, None).is_none() && !c.writing());
    }
}

#[test]
fn unrelated_or_malformed_receipts_cannot_confirm_resize() {
    for (field, value) in [
        ("/chat_id", json!("beta")),
        ("/result/chat_id", json!("beta")),
        ("/result/id", json!("B")),
        ("/result/pid", json!(24)),
        ("/result/revision", json!(3)),
        ("/result/state", json!("terminated")),
        ("/result/capabilities/resize", json!(false)),
        ("/result/dimensions/cols", json!(101)),
        ("/result/dimensions/rows", json!(26)),
        ("/result/owner/id", json!("beta")),
        ("/operation", json!("write")),
        ("/schema", json!("old")),
    ] {
        let (mut c, mut d, t) = setup(|_| {});
        propose(&mut c, t, 80, 24);
        let cmd = c.resize(&d, t, None).unwrap();
        let mut msg = receipt(&cmd);
        msg["request_id"] = "different".into();
        assert!(!c.receive(&d, &msg, t) && c.writing());
        msg["request_id"] = cmd["request_id"].clone();
        *msg.pointer_mut(field).unwrap() = value;
        assert!(c.receive(&d, &msg, t));
        assert!(!c.ready() && c.note == UNKNOWN);
        assert!(c.update(&mut d, true, t + IDLE).is_none());
        assert!(!c.receive(&d, &receipt(&cmd), t + IDLE));
    }
}

#[test]
fn an_unconfirmed_resize_code_takes_precedence_over_a_missing_or_false_flag() {
    for flag in [None, Some(false)] {
        let (mut c, mut d, t) = setup(|_| {});
        propose(&mut c, t, 80, 24);
        let cmd = c.resize(&d, t, None).unwrap();
        let mut msg = json!({
            "type":"terminal:rejected", "schema":"variant1.execution-command.v1",
            "request_id":cmd["request_id"], "chat_id":"alpha", "operation":"resize",
            "reason_code":"ExecutionOutcomeUnconfirmed", "error":"private detail"
        });
        if let Some(value) = flag {
            msg["outcome_unconfirmed"] = value.into();
        }
        assert!(c.receive(&d, &msg, t));
        assert_eq!(c.note, UNKNOWN);
        assert!(!c.ready());
        assert!(c.update(&mut d, true, t + IDLE).is_none());
    }
}

#[test]
fn uncertainty_and_refusal_require_manual_refresh() {
    for i in 0..6 {
        let (mut c, mut d, t) = setup(|_| {});
        propose(&mut c, t, 80, 24);
        let cmd = c.resize(&d, t, None).unwrap();
        let mut msg = json!({"type":"terminal:rejected","schema":"variant1.execution-command.v1","request_id":cmd["request_id"],
            "chat_id":"alpha","operation":"resize","error":"sensitive message","reason_code":"ExecutionConflict"});
        match i {
            0 => {}
            1 => msg["outcome_unconfirmed"] = false.into(),
            2 => msg["outcome_unconfirmed"] = true.into(),
            3 => msg["outcome_unconfirmed"] = "false".into(),
            4 => msg["error"] = Value::Null,
            _ => {
                assert!(
                    c.update(&mut d, true, t + Duration::from_secs(12))
                        .is_none()
                );
            }
        }
        assert_eq!(c.receive(&d, &msg, t), i != 5);
        assert!(!c.ready() && !c.note.contains("sensitive"));
        assert_eq!(c.note == UNKNOWN, i >= 2);
        assert!(c.update(&mut d, true, t + IDLE).is_none());
        c.refresh();
        assert_eq!(
            c.update(&mut d, true, t + IDLE).unwrap()["type"],
            "execution:get"
        );
    }
}

#[test]
fn fit_is_a_proposal_bound_to_the_measured_pane_and_selected_terminal() {
    let proposed = Dimensions { cols: 72, rows: 19 };
    let narrower = Dimensions { cols: 54, rows: 19 };
    for case in 0..6 {
        let (mut c, mut d, t) = setup(|_| {});
        c.review_resize(t);
        let (_, draft, fitting) = c.resize_draft().unwrap();
        *draft = proposed;
        *fitting = true;
        assert!(c.request.is_none());
        let fit = match case {
            0 => None,
            1 => Some(narrower),
            2 => {
                d.active = "beta".into();
                Some(proposed)
            }
            3 => {
                c.rows[0].revision += 1;
                Some(proposed)
            }
            4 => {
                c.guarded_resize = false;
                Some(proposed)
            }
            _ => Some(proposed),
        };
        let result = c.resize(&d, t, fit);
        if case == 5 {
            let command = result.unwrap();
            assert_eq!(command["type"], "terminal:resize");
            assert_eq!(command["cols"], proposed.cols);
            assert_eq!(command["rows"], proposed.rows);
            assert_eq!(command["terminal_id"], "A");
            assert_eq!(command["expected_pid"], 23);
            assert_eq!(command["expected_revision"], 3);
            assert_eq!(command["approved"], true);
        } else {
            assert!(result.is_none() && !c.writing());
        }
    }
}
