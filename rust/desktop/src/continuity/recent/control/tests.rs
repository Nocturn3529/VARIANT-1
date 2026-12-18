use super::*;

fn deck(interrupt: bool) -> Deck {
    let mut d = Deck::default();
    d.online(1);
    d.kernel_recent = true;
    d.kernel_cell_review = true;
    d.active = "home".into();
    let c = d.chats.entry("home".into()).or_default();
    c.loaded = true;
    c.controls.synced = true;
    c.goals.synced = true;
    if interrupt {
        let p = c.pending.get_or_insert_with(Default::default);
        p.ticket = "ticket".into();
        p.run = "run".into();
        p.admission = "admission".into();
    }
    d
}

fn target(interrupt: bool) -> Value {
    json!({"action": if interrupt {"interrupt"} else {"restart"},
        "generation":2,"pid":238,
        "execution_id":if interrupt {"a".repeat(48)} else {String::new()}})
}

fn history(d: &Deck, item: Value, now: Instant) -> Recent {
    let (mut p, cmd) = Recent::open(d, now).unwrap();
    p.receive(d,&json!({"type":"kernel:recent","request_id":cmd["request_id"],"chat_id":"home","ok":true,
        "report":{"schema":super::super::SCHEMA,"control":item,"history_sequence":7,
        "items":[{"sequence":7,"generation":1,"execution_count":1,"status":"ok","completed_at":1.5,"duration_ms":0.125}]}}),now);
    p
}

fn reviewing(d: &Deck, now: Instant) -> (Recent, Value) {
    let item = target(d.current().unwrap().pending.is_some());
    let mut p = history(d, item.clone(), now);
    assert!(p.decide(d, true, now).is_none());
    let cmd = p.review(d, now).unwrap();
    let mut expected = item.clone();
    expected["request_id"] = cmd["request_id"].clone();
    expected["type"] = "kernel:cell:review".into();
    expected["chat_id"] = "home".into();
    expected["history_sequence"] = 7.into();
    assert_eq!(cmd, expected);
    assert!(p.review(d, now).is_none() && p.decide(d, true, now).is_none());
    let mut review = item;
    review["schema"] = "variant1.kernel-cell-review.v1".into();
    review["chat_id"] = "home".into();
    review["review_id"] = "b".repeat(48).into();
    review["expires_in_ms"] = 30000.into();
    review["history_sequence"] = 7.into();
    (
        p,
        json!({"type":"kernel:cell:reviewed","request_id":cmd["request_id"],"chat_id":"home","ok":true,"review":review}),
    )
}

fn decision(d: &Deck, approved: bool, now: Instant) -> (Recent, Value) {
    let (mut p, preview) = reviewing(d, now);
    let mut foreign = preview.clone();
    foreign["request_id"] = "other".into();
    p.receive(d, &foreign, now);
    assert!(p.decide(d, true, now).is_none());
    p.receive(d, &preview, now);
    let cmd = p.decide(d, approved, now).unwrap();
    let mut expected = preview["review"].clone();
    let fields = expected.as_object_mut().unwrap();
    fields.remove("schema");
    fields.remove("expires_in_ms");
    expected["type"] = "kernel:cell:confirm".into();
    expected["request_id"] = cmd["request_id"].clone();
    expected["approved"] = approved.into();
    assert_eq!(cmd, expected);
    assert_ne!(cmd["request_id"], preview["request_id"]);
    p.receive(d, &preview, now);
    assert!(p.decide(d, true, now).is_none());
    let mut result = target(cmd["action"] == "interrupt");
    result["history_sequence"] = 7.into();
    result["review_id"] = cmd["review_id"].clone();
    result["status"] = if !approved {
        "declined"
    } else if cmd["action"] == "interrupt" {
        "requested"
    } else {
        "closed"
    }
    .into();
    (
        p,
        json!({"type":"kernel:cell:confirmed","request_id":cmd["request_id"],"chat_id":"home","ok":true,"result":result}),
    )
}

#[test]
fn fresh_review_and_one_exact_decision_bound_to_each_action() {
    let now = Instant::now();
    for (interrupt, approved, notice) in [
        (true, true, REQUESTED),
        (false, true, CLOSED),
        (true, false, DECLINED),
        (false, false, DECLINED),
    ] {
        let mut d = deck(interrupt);
        let (mut p, receipt) = decision(&d, approved, now);
        d.chats.get_mut("home").unwrap().pending = None;
        assert!(p.tick_control(&d, now));
        p.receive(&d, &receipt, now);
        assert!(matches!(p.state,State::Notice(s) if s==notice));
        assert!(p.review(&d, now).is_none() && p.decide(&d, false, now).is_none());
    }
}

#[test]
fn unusable_controls_never_hide_or_modify_the_history() {
    let now = Instant::now();
    let mut d = deck(false);
    for (field, value) in [
        ("pid", json!(1)),
        ("pid", json!(1u64 << 32)),
        ("generation", json!(0)),
        ("action", json!("resume")),
        ("action", json!("interrupt")),
        ("execution_id", json!("a")),
        ("raw", json!("hidden")),
    ] {
        let mut item = target(false);
        item[field] = value;
        let mut p = history(&d, item, now);
        assert!(p.review(&d, now).is_none());
        assert!(matches!(p.state,State::Ready(ref r) if r.cells.len()==1 && r.target.is_none()));
    }
    assert!(history(&d, target(true), now).review(&d, now).is_none());
    d.kernel_cell_review = false;
    assert!(history(&d, target(false), now).review(&d, now).is_none());
    let d = deck(true);
    assert!(history(&d, target(false), now).review(&d, now).is_none());
    let mut item = target(true);
    item["execution_id"] = "A".repeat(48).into();
    assert!(history(&d, item, now).review(&d, now).is_none());
}

#[test]
fn mismatched_or_expired_reviews_do_not_offer_a_decision() {
    let now = Instant::now();
    let d = deck(true);
    for (field, value) in [
        ("chat_id", json!("elsewhere")),
        ("review_id", json!("C".repeat(48))),
        ("expires_in_ms", json!(31000)),
        ("pid", json!(234)),
        ("generation", json!(1)),
        ("history_sequence", json!(6)),
        ("schema", json!("unknown")),
        ("execution_id", json!("d".repeat(48))),
        ("action", json!("restart")),
        ("code", json!("private")),
    ] {
        let (mut p, mut msg) = reviewing(&d, now);
        msg["review"][field] = value;
        p.receive(&d, &msg, now);
        assert!(matches!(p.state, State::Notice(STALE)));
        assert!(p.decide(&d, true, now).is_none());
    }
    let (mut p, msg) = reviewing(&d, now);
    p.receive(&d, &msg, now + Duration::from_secs(5));
    assert!(p.decide(&d, true, now + TTL).is_none());
    assert!(matches!(p.state, State::Notice(STALE)));
}

#[test]
fn new_owner_turn_admission_or_shutdown_invalidates_the_choice() {
    let now = Instant::now();
    for i in 0..8 {
        let mut d = deck(true);
        let (mut p, msg) = reviewing(&d, now);
        p.receive(&d, &msg, now);
        let c = d.chats.get_mut("home").unwrap();
        let t = c.pending.as_mut().unwrap();
        match i {
            0 => d.active = "other".into(),
            1 => d.epoch += 1,
            2 => t.run = "next".into(),
            3 => t.admission = "other".into(),
            4 => c.pending = None,
            5 => t.stopping = true,
            6 => d.kernel_cell_review = false,
            _ => d.offline(),
        }
        assert!(p.decide(&d, true, now).is_none());
    }
    let mut d = deck(false);
    let mut p = history(&d, target(false), now);
    d.chats.get_mut("home").unwrap().pending = Some(Default::default());
    p.tick_control(&d, now);
    d.chats.get_mut("home").unwrap().pending = None;
    assert!(p.review(&d, now).is_none());
}

#[test]
fn navigation_only_flags_a_submitted_action_in_its_original_chat() {
    let now = Instant::now();
    for approved in [true, false] {
        let mut d = deck(false);
        let (p, _) = decision(&d, approved, now);
        d.active = "other".into();
        d.chats.entry("other".into()).or_default();
        p.abandon(&mut d);
        assert_eq!(
            d.chats["home"].notice,
            if approved { UNCERTAIN } else { "" }
        );
        assert_eq!(d.chats["other"].notice, "");
    }
}

#[test]
fn dispatch_failure_timeout_and_mismatched_receipts_stay_unconfirmed() {
    let now = Instant::now();
    let d = deck(false);
    for i in 0..10 {
        let (mut p, receipt) = decision(&d, true, now);
        let mut msg = receipt.clone();
        match i {
            0 => assert!(p.failed(&receipt)),
            1 => assert!(!p.tick_control(&d, now + TIMEOUT)),
            2 => msg["result"]["status"] = "requested".into(),
            3 => msg["result"]["review_id"] = "c".repeat(48).into(),
            4 => msg["result"]["pid"] = 2.into(),
            5 => msg["result"]["history_sequence"] = 6.into(),
            6 => msg["chat_id"] = "elsewhere".into(),
            7 => msg["type"] = "kernel:release:confirmed".into(),
            8 => msg["ok"] = false.into(),
            _ => msg["raw"] = "private".into(),
        }
        p.receive(&d, &msg, now);
        p.receive(&d, &receipt, now);
        assert!(matches!(p.state, State::Notice(UNCERTAIN)));
    }
}
