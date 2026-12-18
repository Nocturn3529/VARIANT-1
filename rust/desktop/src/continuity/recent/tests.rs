use super::*;

fn setup() -> Deck {
    let mut d = Deck::default();
    d.online(3);
    d.active = "chat".into();
    d.kernel_recent = true;
    let c = d.chats.entry("chat".into()).or_default();
    c.loaded = true;
    c.controls.synced = true;
    c.goals.synced = true;
    d
}

fn row(sequence: u64) -> Value {
    json!({"sequence":sequence,"generation":1,"execution_count":0,
         "status":"unknown_effect","duration_ms":null,"completed_at":44.125})
}

fn history() -> Value {
    json!({"schema":SCHEMA,"history_sequence":5,"items":[row(1),row(5)]})
}

fn response(cmd: &Value) -> Value {
    json!({"type":"kernel:recent","ok":true,"chat_id":"chat","request_id":cmd["request_id"],"report":history()})
}

#[test]
fn current_read_is_correlated_once_and_owner_bound_even_during_a_turn() {
    let mut d = setup();
    d.chats.get_mut("chat").unwrap().pending = Some(Default::default());
    let now = Instant::now();
    let (mut state, cmd) = Recent::open(&d, now).unwrap();
    assert_eq!(
        cmd,
        json!({"type":"kernel:recent:get","chat_id":"chat","request_id":cmd["request_id"]})
    );
    Uuid::parse_str(cmd["request_id"].as_str().unwrap()).unwrap();
    let (_, another) = Recent::open(&d, now).unwrap();
    assert_ne!(cmd, another);
    state.receive(&d, &response(&another), now);
    assert!(state.tick(now));
    state.receive(&d, &response(&cmd), now);
    let State::Ready(report) = &state.state else {
        panic!()
    };
    assert_eq!(report.cells[0].sequence, 1);
    assert_eq!(report.cells[1].sequence, 5);
    assert_eq!(report.cells[1].duration_ms, None);
    assert_eq!(report.cells[1].status, "Outcome unconfirmed");
    let mut late = response(&cmd);
    late["ok"] = false.into();
    state.receive(&d, &late, now);
    assert!(matches!(state.state, State::Ready(_)));
    d.active = "other".into();
    assert!(!state.valid(&d));
    d.active = "chat".into();
    d.epoch += 1;
    assert!(!state.valid(&d));
    d.offline();
    assert!(!d.kernel_recent && Recent::open(&d, now).is_none());
}

#[test]
fn stale_wrong_chat_refused_failed_or_late_never_display_cells() {
    let mut d = setup();
    let now = Instant::now();
    for (key, value) in [
        ("ok", json!(false)),
        ("chat_id", json!("other")),
        ("type", json!("kernel:inventory:result")),
    ] {
        let (mut state, cmd) = Recent::open(&d, now).unwrap();
        let mut reply = response(&cmd);
        reply[key] = value;
        reply["error"] = "private exception".into();
        state.receive(&d, &reply, now);
        assert!(matches!(state.state, State::Notice(UNAVAILABLE)));
    }
    for fail in [true, false] {
        let (mut state, cmd) = Recent::open(&d, now).unwrap();
        if fail {
            assert!(state.failed(&cmd));
        } else {
            assert!(!state.tick(now + TIMEOUT));
        }
        state.receive(&d, &response(&cmd), now);
        assert!(matches!(state.state, State::Notice(UNAVAILABLE)));
    }
    d.chats.get_mut("chat").unwrap().history_unavailable = true;
    assert!(Recent::open(&d, now).is_none());
    d.kernel_recent = false;
    assert!(Recent::open(&d, now).is_none());
}

#[test]
fn only_bounded_history_with_safe_fields_and_verified_order_is_shown() {
    let valid = json!({"schema":SCHEMA,"history_sequence":0,"items":[]});
    assert!(Report::parse(&valid).unwrap().cells.is_empty());
    for (key, value) in [
        ("schema", json!("v2")),
        ("history_sequence", json!(1)),
        ("raw", json!("private")),
        ("items", json!([row(5), row(1)])),
        ("items", json!([row(5), row(5)])),
    ] {
        let mut data = history();
        data[key] = value;
        assert!(Report::parse(&data).is_none());
    }
    for (key, value) in [
        ("sequence", json!(0)),
        ("execution_count", json!(1u64 << 53)),
        ("generation", json!(0)),
        ("duration_ms", json!(-0.1)),
        ("completed_at", json!("0")),
        ("completed_at", json!(-3)),
        ("status", json!("raw details")),
        ("source", json!("private")),
    ] {
        let mut data = history();
        data["items"][0][key] = value;
        assert!(Report::parse(&data).is_none());
    }
    for status in [
        "ok",
        "error",
        "cancelled",
        "timed_out",
        "kernel_died",
        "interrupted",
        "unknown",
        "unknown_effect",
    ] {
        let mut sample = row(3);
        sample["status"] = status.into();
        sample["duration_ms"] = json!(31.5);
        assert_eq!(Cell::read(&sample).unwrap().duration_ms, Some(31.5));
    }
    for count in [20u64, 21] {
        let items: Vec<_> = (1..=count).map(row).collect();
        assert_eq!(
            Report::parse(&json!({"schema":SCHEMA,"history_sequence":count,"items":items}))
                .is_some(),
            count == 20
        );
    }
}
