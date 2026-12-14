use super::*;

fn fixture() -> Deck {
    let mut deck = Deck::default();
    deck.online(1);
    deck.recovery.native = true;
    deck.active = "a".into();
    let chat = deck.chats.entry("a".into()).or_default();
    chat.loaded = true;
    chat.draft = "Unsent text".into();
    deck
}

fn task() -> Value {
    json!({"schema":"variant1.reply-recovery.v1","kind":"finish_reply","session_id":"a",
        "task_id":"turn","admission_id":"admission","ticket_id":"original",
        "updated_at":100.51,"checkpoint_id":"a".repeat(64),"status":"awaiting_transcript",
        "goal":"Finish saving the existing reply."})
}

fn offer(deck: &mut Deck) {
    let mut event = task();
    event["type"] = "orphaned_task".into();
    assert!(deck.ingest(event).is_empty());
    assert!(deck.recovery.status() == Some(Status::Offered));
}

fn read_response(read: &Value, task: Value) -> Value {
    json!({"type":"chat:recovery","session_id":"a","request_id":read["request_id"],"client_id":read["client_id"],"task":task})
}

fn review(deck: &mut Deck, now: Instant) {
    offer(deck);
    assert!(deck.finish_reply(now).is_none());
    let read = deck.review_reply(now).unwrap();
    assert_eq!(read["type"], "chat:recovery:get");
    assert!(deck.review_reply(now).is_none());
    let mut fresh = task();
    fresh["checkpoint_id"] = "b".repeat(64).into();
    assert!(
        deck.reply_event(&read_response(&read, fresh), now)
            .is_empty()
    );
    assert!(deck.recovery.status() == Some(Status::Review(Phase::Transcript)));
}

fn saved(write: &Value) -> Value {
    let mut receipt = json!({"type":"chat:recovered","settled":true});
    for field in [
        "session_id",
        "admission_id",
        "task_id",
        "ticket_id",
        "checkpoint_id",
        "client_id",
        "request_id",
    ] {
        receipt[field] = write[field].clone();
    }
    receipt
}

#[test]
fn only_the_refreshed_checkpoint_is_submitted_once_and_the_draft_is_preserved() {
    let mut deck = fixture();
    let now = Instant::now();
    review(&mut deck, now);
    assert!(deck.submit().is_none());
    let write = deck.finish_reply(now).unwrap();
    assert!(deck.finish_reply(now).is_none());
    assert_ne!(write["client_id"], deck.client);
    assert_ne!(write["client_id"], write["request_id"]);
    assert_eq!(
        write,
        json!({"type":"chat","text":"","resume":true,"confirmed":true,"session_id":"a",
        "task_id":"turn","admission_id":"admission","ticket_id":"original","checkpoint_id":"b".repeat(64),
        "request_id":write["request_id"],"client_id":write["client_id"]})
    );
    for field in [
        "session_id",
        "admission_id",
        "task_id",
        "ticket_id",
        "checkpoint_id",
        "client_id",
        "request_id",
    ] {
        let mut stale = saved(&write);
        stale[field] = "other".into();
        assert!(deck.ingest(stale).is_empty());
        assert!(deck.recovery.status() == Some(Status::Saving));
    }
    assert_eq!(
        deck.ingest(saved(&write)),
        vec![
            json!({"type":"chat:session:get","id":"a"}),
            json!({"type":"chat:sessions"})
        ]
    );
    assert!(deck.ingest(saved(&write)).is_empty());
    let chat = deck.current().unwrap();
    assert!(chat.pending.is_none() && chat.lines.is_empty());
    assert_eq!(chat.draft, "Unsent text");
    assert!(deck.recovery.status().is_none());
}

#[test]
fn no_side_effects_after_dismissal_switch_or_disconnection() {
    let now = Instant::now();
    for case in 0..6 {
        let mut deck = fixture();
        review(&mut deck, now);
        match case {
            0 => deck.recovery.cancel(),
            1 => {
                deck.navigate(Some("b")).unwrap();
            }
            2 => deck.offline(),
            3 => {
                deck.online(2);
            }
            4 => {
                assert!(deck.finish_reply(now + LIFETIME).is_none());
            }
            _ => {
                deck.ingest(json!({"type":"chat:session","session":{"id":"a","messages":[]}}));
            }
        }
        assert!(deck.finish_reply(now).is_none());
        assert_eq!(deck.chats["a"].draft, "Unsent text");
    }
}

#[test]
fn never_offers_untyped_or_stale_authority() {
    for (field, bad) in [
        ("schema", json!("v0")),
        ("kind", json!("run")),
        ("session_id", json!("b")),
        ("goal", json!("arbitrary")),
        ("updated_at", json!(0)),
        ("checkpoint_id", json!("A".repeat(64))),
        ("admission_id", json!("")),
        ("ticket_id", json!(" bad")),
        ("status", json!("running")),
        ("text", json!("private")),
    ] {
        let mut deck = fixture();
        let mut event = task();
        event["type"] = "orphaned_task".into();
        event[field] = bad;
        assert!(deck.ingest(event).is_empty());
        assert!(deck.recovery.status().is_none(), "{field}");
    }
    let mut deck = fixture();
    let now = Instant::now();
    offer(&mut deck);
    let read = deck.review_reply(now).unwrap();
    let mut changed = task();
    changed["task_id"] = "new".into();
    deck.ingest(read_response(&read, changed));
    assert!(deck.recovery.status() == Some(Status::Offered));
    assert!(deck.finish_reply(now).is_none());
}

#[test]
fn rejected_or_uncertain_writes_only_recheck_status() {
    for case in 0..4 {
        let mut deck = fixture();
        let now = Instant::now();
        review(&mut deck, now);
        let write = deck.finish_reply(now).unwrap();
        let read = match case {
            0 => deck.recovery.expire("a", now + TIMEOUT).unwrap(),
            1 => {
                deck.failed_send(&write);
                assert!(deck.recovery.status() == Some(Status::Unconfirmed));
                deck.review_reply(now).unwrap()
            }
            _ => {
                let mut receipt = saved(&write);
                receipt["settled"] = false.into();
                if case == 2 {
                    receipt["type"] = "chat:rejected".into();
                    receipt["error"] = "recovery_failed".into();
                }
                deck.ingest(receipt).pop().unwrap()
            }
        };
        assert_eq!(read["type"], "chat:recovery:get");
        assert_ne!(read["request_id"], write["request_id"]);
        assert!(deck.ingest(saved(&write)).is_empty());
        let mut wrong = read_response(&read, task());
        wrong["client_id"] = "different".into();
        assert!(deck.ingest(wrong).is_empty());
        assert!(deck.recovery.status() == Some(Status::Checking));
        let commands = deck.ingest(read_response(&read, Value::Null));
        assert_eq!(commands, vec![json!({"type":"chat:session:get","id":"a"})]);
        assert!(deck.finish_reply(now).is_none());
    }
}

#[test]
fn missing_native_session_binding_rejects_the_offer_and_late_confirmation() {
    let now = Instant::now();
    for case in 0..4 {
        let mut deck = fixture();
        match case {
            0 => deck.recovery.native = false,
            1 => deck.offline(),
            2 => {
                deck.navigate(Some("b")).unwrap();
            }
            _ => deck.chats.get_mut("a").unwrap().loaded = false,
        }
        let mut event = task();
        event["type"] = "orphaned_task".into();
        deck.ingest(event);
        assert!(deck.recovery.status().is_none());
    }
    let mut deck = fixture();
    review(&mut deck, now);
    let write = deck.finish_reply(now).unwrap();
    deck.navigate(Some("b")).unwrap();
    assert!(deck.ingest(saved(&write)).is_empty());
    assert!(deck.chats["a"].notice.is_empty());
}

#[test]
fn interrupted_save_requires_a_new_offer_even_if_a_late_ack_arrives() {
    let now = Instant::now();
    let mut deck = fixture();
    review(&mut deck, now);
    let write = deck.finish_reply(now).unwrap();
    let read = deck.reply_event(&saved(&write), now + TIMEOUT);
    assert_eq!(read.len(), 1);
    assert_eq!(read[0]["type"], "chat:recovery:get");
    let mut task = task();
    task["status"] = "awaiting_settlement".into();
    let refreshed = read_response(&read[0], task);
    deck.reply_event(&refreshed, now + TIMEOUT);
    assert!(deck.recovery.status() == Some(Status::Offered));
    assert!(deck.finish_reply(now + TIMEOUT).is_none());
}

#[test]
fn a_saved_reply_refreshes_only_the_matching_completion_record_once() {
    let mut d = fixture();
    let now = Instant::now();
    let mut record = task();
    record["status"] = "awaiting_confirmation".into();
    let mut offer = record.clone();
    offer["type"] = "orphaned_task".into();
    assert!(d.ingest(offer).is_empty());
    assert!(d.recovery.confirmation_only());
    for attempt in 1..=2 {
        let read = d.review_reply(now).unwrap();
        record["checkpoint_id"] = attempt.to_string().repeat(64).into();
        assert!(
            d.reply_event(&read_response(&read, record.clone()), now)
                .is_empty()
        );
        assert!(d.recovery.status() == Some(Status::Review(Phase::Confirmation)));
        assert!(d.recovery.confirmation_only());
        if attempt == 1 {
            d.recovery.cancel();
            assert!(d.finish_reply(now).is_none());
        }
    }
    let write = d.finish_reply(now).unwrap();
    assert!(d.recovery.confirmation_only());
    assert!(d.finish_reply(now).is_none());
    assert_eq!(write["checkpoint_id"], "2".repeat(64));
    assert_eq!(write["text"], "");
    assert_eq!(write["resume"], true);
    assert_eq!(write["confirmed"], true);
    let refreshed = d.reply_event(&saved(&write), now);
    assert_eq!(
        refreshed,
        vec![
            json!({"type":"chat:session:get","id":"a"}),
            json!({"type":"chat:sessions"})
        ]
    );
    assert!(d.recovery.status().is_none());
    assert_eq!(d.current().unwrap().notice, "Completion status refreshed.");
    assert_eq!(d.current().unwrap().draft, "Unsent text");
    assert!(d.current().unwrap().pending.is_none());
    assert!(d.reply_event(&saved(&write), now).is_empty());
}

#[test]
fn crossing_from_transcript_to_confirmation_requires_a_new_review() {
    let mut d = fixture();
    let now = Instant::now();
    offer(&mut d);
    let read = d.review_reply(now).unwrap();
    let mut changed = task();
    changed["status"] = "awaiting_confirmation".into();
    d.reply_event(&read_response(&read, changed), now);
    assert!(d.recovery.status() == Some(Status::Offered));
    assert!(d.recovery.confirmation_only());
    assert!(d.finish_reply(now).is_none());
}
