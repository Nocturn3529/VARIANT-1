use super::*;

fn item() -> Value {
    json!({"chat_id":"a","state":"ready","busy":false,"current_cell":null,"queued_cells":0,"generation":7,
        "pid":42,"resources":{"process":{"pid":42}}})
}

fn setup() -> (Deck, Continuity, Instant) {
    let mut d = Deck::default();
    d.online(5);
    d.active = "a".into();
    d.kernel_release_review = true;
    let c = d.chats.entry("a".into()).or_default();
    c.loaded = true;
    c.controls.synced = true;
    c.goals.synced = true;
    let inv = d.inventory().unwrap();
    d.ingest(
        json!({"type":"kernel:inventory:result","request_id":inv["request_id"],"items":[item()]}),
    );
    let state = Continuity {
        owner: d.active.clone(),
        epoch: d.epoch,
        generation: Some(7),
        ..Default::default()
    };
    assert_eq!(state.reviewable_worker(&d), Some((42, 7)));
    (d, state, Instant::now())
}

fn reply(id: &Value) -> Value {
    json!({"type":"kernel:release:reviewed","request_id":id,"ok":true,"chat_id":"a",
        "review":{"schema":"variant1.kernel-release.v1","review_id":"a".repeat(48),"chat_id":"a",
        "generation":7,"pid":42,"history_sequence":4,"expires_in_ms":30000}})
}

fn opened() -> (Deck, Continuity, Instant, Value) {
    let (mut d, mut state, now) = setup();
    let cmd = state.review_release(&d, now).unwrap();
    assert_eq!(
        cmd,
        json!({"type":"kernel:release:review","chat_id":"a","generation":7,"pid":42,"request_id":cmd["request_id"]})
    );
    assert!(state.review_release(&d, now).is_none());
    assert!(state.decide_release(&d, true, now).is_none());
    state.receive_release(&mut d, &reply(&json!("stale")), now);
    assert!(state.release_waiting());
    state.receive_release(&mut d, &reply(&cmd["request_id"]), now);
    assert_eq!(state.release_preview().unwrap().sequence, 4);
    assert!(!state.waiting());
    (d, state, now, cmd)
}

fn receipt(id: &Value, status: &str) -> Value {
    json!({"type":"kernel:release:confirmed","request_id":id,"chat_id":"a","ok":true,
        "result":{"review_id":"a".repeat(48),"pid":42,"generation":7,"status":status}})
}

#[test]
fn exact_inventory_requires_one_idle_worker_in_this_chat() {
    let (mut d, _, _) = setup();
    for (key, value) in [
        ("chat_id", json!("b")),
        ("state", json!("pending")),
        ("busy", json!(true)),
        ("busy", Value::Null),
        ("queued_cells", json!(1)),
        ("current_cell", json!("running")),
        ("generation", json!(0)),
        ("pid", json!(5)),
        ("resources", json!({"process":{"pid":"42"}})),
    ] {
        let mut row = item();
        row[key] = value;
        assert!(
            release_candidate(&d, &json!({"items":[row]})).is_none(),
            "{key}"
        );
    }
    assert!(release_candidate(&d, &json!({"items":[item(),item()]})).is_none());
    let mut bad = item();
    bad.as_object_mut().unwrap().remove("current_cell");
    assert!(release_candidate(&d, &json!({"items":[bad]})).is_none());
    let newer = d.inventory().unwrap();
    d.ingest(json!({"type":"kernel:inventory:result","request_id":"other","items":[]}));
    assert!(d.release_worker.is_some());
    d.ingest(json!({"type":"kernel:inventory:result","request_id":newer["request_id"],"items":[]}));
    assert!(d.release_worker.is_none());
    d.kernel_release_review = false;
    assert!(release_candidate(&d, &json!({"items":[item()]})).is_none());
}

#[test]
fn each_choice_has_one_fresh_exact_request_and_matched_outcome() {
    for approved in [false, true] {
        let (mut d, mut state, now, review) = opened();
        assert!(state.update(&mut d, true, now).is_empty());
        let cmd = state.decide_release(&d, approved, now).unwrap();
        assert_ne!(cmd["request_id"], review["request_id"]);
        assert_eq!(
            cmd,
            json!({"type":"kernel:release:confirm","chat_id":"a","generation":7,"pid":42,
            "request_id":cmd["request_id"],"review_id":"a".repeat(48),"approved":approved})
        );
        assert!(state.release_preview().is_none());
        assert!(state.decide_release(&d, true, now).is_none());
        assert_eq!(state.writing(), approved);
        state.receive_release(&mut d, &receipt(&review["request_id"], "closed"), now);
        assert!(state.waiting());
        state.receive_release(
            &mut d,
            &receipt(
                &cmd["request_id"],
                if approved { "closed" } else { "declined" },
            ),
            now,
        );
        assert_eq!(state.note, if approved { CLOSED } else { DECLINED });
        assert_eq!(d.workers.contains_key("a"), !approved);
        assert!(state.update(&mut d, true, now).is_empty());
        assert!(state.decide_release(&d, true, now).is_none());
    }
}

#[test]
fn malformed_or_other_review_never_authorizes() {
    for (path, value) in [
        ("/type", json!("kernel:release:confirmed")),
        ("/ok", json!(false)),
        ("/chat_id", json!("b")),
        ("/review/schema", json!("unknown")),
        ("/review/chat_id", json!("b")),
        ("/review/generation", json!(8)),
        ("/review/pid", json!(43)),
        ("/review/history_sequence", json!(-1)),
        ("/review/review_id", json!("A".repeat(48))),
        ("/review/expires_in_ms", json!(30001)),
    ] {
        let (mut d, mut state, now) = setup();
        let request = state.review_release(&d, now).unwrap();
        let mut result = reply(&request["request_id"]);
        *result.pointer_mut(path).unwrap() = value;
        state.receive_release(&mut d, &result, now);
        assert_eq!(state.note, STALE, "{path}");
        assert!(state.decide_release(&d, true, now).is_none());
    }
}

#[test]
fn watch_worker_owner_and_expiry_before_deciding() {
    for reason in 0..8 {
        let (mut d, mut state, mut now, _) = opened();
        match reason {
            0 => d.kernel_release_review = false,
            1 => d.active = "b".into(),
            2 => d.epoch += 1,
            3 => d.release_worker = None,
            4 => d.chats.get_mut("a").unwrap().goals.synced = false,
            5 => {
                d.workers.insert("a".into(), (43, 7));
            }
            6 => now += Duration::from_secs(30),
            _ => {
                assert!(state.update(&mut d, false, now).is_empty());
            }
        }
        assert!(state.decide_release(&d, true, now).is_none());
        assert!(state.release_preview().is_none());
    }
}

#[test]
fn no_success_on_lost_refused_or_misbound_confirmation() {
    for reason in 0..8 {
        let (mut d, mut state, now, _) = opened();
        let cmd = state.decide_release(&d, true, now).unwrap();
        let reply = receipt(&cmd["request_id"], "closed");
        let mut outcome = reply.clone();
        match reason {
            0 => outcome["result"]["status"] = json!("declined"),
            1 => outcome["chat_id"] = json!("b"),
            2 => outcome["result"]["review_id"] = json!("c".repeat(48)),
            3 => outcome["result"]["pid"] = json!(77),
            4 => outcome["ok"] = json!(false),
            5 => {
                assert!(state.failed(&cmd));
            }
            6 => {
                assert!(state.update(&mut d, true, now + TIMEOUT).is_empty());
            }
            _ => {
                state.receive(
                    &d,
                    &json!({"type":"chat:runtime","id":"a","runtime":{"busy":true}}),
                    now,
                );
            }
        }
        state.receive_release(&mut d, &outcome, now);
        state.receive_release(&mut d, &reply, now);
        assert_eq!(state.note, UNCERTAIN);
        assert_eq!(d.workers.get("a"), Some(&(42, 7)));
        assert!(state.decide_release(&d, true, now).is_none());
        assert!(state.review_release(&d, now).is_none());
    }
}

#[test]
fn navigation_during_close_marks_prior_chat_without_reissuing() {
    let (mut d, mut state, now, _) = opened();
    state.decide_release(&d, true, now).unwrap();
    assert!(state.update(&mut d, false, now).is_empty());
    assert_eq!(d.chats["a"].notice, UNCERTAIN);
    assert!(state.decide_release(&d, true, now).is_none());
}
