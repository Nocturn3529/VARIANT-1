use super::*;
use serde_json::json;

fn snapshot() -> Value {
    json!({"chat_id":"a","busy":false,"active_run_id":null,"active_admission_id":null,
        "budget_blocker":null,"continuation_state":"ready",
        "budget_limits":{"tokens":12.5},"budget_used":{"tokens":2}})
}

fn session(runtime: Value) -> Value {
    json!({"type":"chat:session","session":{"id":"a","messages":[],"runtime":runtime}})
}

fn loaded() -> Deck {
    let mut deck = Deck::default();
    deck.recovery.native = true;
    deck.online(1);
    deck.active = "a".into();
    deck.ingest(session(snapshot()));
    assert!(matches!(
        deck.chats["a"].budget,
        Budget::Recorded(Status::Clear, _)
    ));
    deck
}

fn refresh(deck: &mut Deck) -> Value {
    let requests = deck.refresh_details();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["type"], "chat:context");
    let key = &requests[1]["request_id"];
    assert_eq!(
        requests[1],
        json!({"type":"chat:runtime:get","id":"a","request_id":key})
    );
    json!({"type":"chat:runtime","session_id":"a","id":"a","request_id":key,"runtime":snapshot()})
}

#[test]
fn reached_limits_pending_children_and_persistent_holds_are_distinct() {
    let mut r = snapshot();
    r["budget_blocker"] = PAUSED.into();
    r["budget_used"]["tokens"] = 12.5.into();
    assert!(matches!(
        Budget::parse("a", &r),
        Budget::Recorded(Status::Reached, _)
    ));
    r["budget_limits"] = json!({"tokens":966.0});
    r["budget_used"] = json!({"tokens":644.0,"provider_calls":2,"cost_usd":0,"wall_time_s":0.153});
    assert!(matches!(
        Budget::parse("a", &r),
        Budget::Recorded(Status::Child, _)
    ));
    r["continuation_state"] = PAUSED.into();
    assert!(matches!(
        Budget::parse("a", &r),
        Budget::Recorded(Status::Held, _)
    ));
    r["budget_limits"]["tokens"] = 1288.into();
    r["budget_used"]["tokens"] = 1288.into();
    r["budget_used"]["provider_calls"] = 4.into();
    let Budget::Recorded(Status::Reached, counters) = Budget::parse("a", &r) else {
        panic!("a charged child is already in the parent totals");
    };
    assert_eq!(counters.len(), 4);
    assert_eq!(counters[0].used, Some(1288.));
    assert_eq!(counters[1].used, Some(4.));
    r["budget_used"] = json!({});
    r["budget_limits"] = json!({});
    assert_eq!(
        Budget::parse("a", &r),
        Budget::Recorded(Status::Held, vec![])
    );
    r["continuation_state"] = "ready".into();
    assert_eq!(Budget::parse("a", &r), Budget::Unavailable);
    r["budget_blocker"] = Value::Null;
    assert_eq!(
        Budget::parse("a", &r),
        Budget::Recorded(Status::Clear, vec![])
    );
}

#[test]
fn only_valid_complete_native_snapshots_can_report_no_hold() {
    let invalid = json!({"chat_id":"a","budget_blocker":"invalid_session_budget",
        "continuation_state":null,"budget_limits":null,"budget_used":null});
    assert_eq!(Budget::parse("a", &invalid), Budget::Invalid);
    assert_eq!(Budget::parse("b", &invalid), Budget::Unavailable);
    for name in snapshot().as_object().unwrap().keys() {
        let mut r = snapshot();
        r.as_object_mut().unwrap().remove(name);
        assert_eq!(Budget::parse("a", &r), Budget::Unavailable, "{name}");
    }
    for fields in [
        json!({"chat_id":"b"}),
        json!({"busy":true}),
        json!({"active_run_id":"r"}),
        json!({"active_admission_id":"i"}),
        json!({"budget_blocker":"runtime_unavailable"}),
        json!({"budget_blocker":false}),
        json!({"continuation_state":PAUSED}),
        json!({"continuation_state":"future"}),
        json!({"budget_used":{"tokens":12.5}}),
        json!({"budget_used":[]}),
        json!({"budget_limits":null}),
        json!({"budget_limits":{"unsupported":1}}),
        json!({"budget_limits":{"tokens":true}}),
        json!({"budget_used":{"tokens":"2"}}),
        json!({"budget_used":{"tokens":-1}}),
    ] {
        let mut r = snapshot();
        r.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        assert_eq!(Budget::parse("a", &r), Budget::Unavailable, "{fields}");
    }
    let mut deck = Deck::default();
    deck.online(1);
    deck.active = "a".into();
    deck.ingest(session(snapshot()));
    let answer = refresh(&mut deck);
    deck.ingest(answer);
    assert_eq!(deck.chats["a"].budget, Budget::Initial);
}

#[test]
fn every_supported_limit_uses_only_its_measured_value() {
    for key in FIELDS {
        let mut runtime = snapshot();
        runtime["budget_limits"] = json!({(key):0.125,"unused":0});
        runtime["budget_used"] = json!({"extra":1});
        let Budget::Recorded(Status::Clear, rows) = Budget::parse("a", &runtime) else {
            panic!("sparse counters");
        };
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].limit, Some(0.125));
        assert_eq!(rows[0].used, None);
        runtime["budget_used"][key] = 0.25.into();
        runtime["budget_blocker"] = PAUSED.into();
        assert!(matches!(
            Budget::parse("a", &runtime),
            Budget::Recorded(Status::Reached, _)
        ));
    }
}

#[test]
fn admission_or_settlement_invalidates_reads_and_session_reloads_never_replay() {
    let mut deck = loaded();
    let before = refresh(&mut deck);
    deck.chats.get_mut("a").unwrap().draft = "Unsent".into();
    let cmd = deck.submit().unwrap();
    let ticket = &cmd["ticket_id"];
    assert!(
        deck.ingest(
            json!({"type":"chat:rejected","session_id":"a","ticket_id":ticket,
        "request_id":ticket,"error":PAUSED,"text":"private"})
        )
        .is_empty()
    );
    let chat = &deck.chats["a"];
    assert_eq!(chat.draft, "Unsent");
    assert!(!chat.notice.contains("private"));
    assert!(chat.notice.contains("session budget"));
    deck.ingest(before);
    deck.ingest(session(snapshot()));
    assert_eq!(deck.chats["a"].budget, Budget::Stale);
    let now = refresh(&mut deck);
    deck.ingest(now);
    assert!(matches!(
        deck.chats["a"].budget,
        Budget::Recorded(Status::Clear, _)
    ));
    let cmd = deck.submit().unwrap();
    deck.ingest(json!({"type":"start","session_id":"a","ticket_id":cmd["ticket_id"],"run_id":"r","admission_id":"m"}));
    let during = refresh(&mut deck);
    deck.ingest(during);
    assert_eq!(deck.chats["a"].budget, Budget::Stale);
    deck.ingest(json!({"type":"done","session_id":"a","run_id":"r","text":"done"}));
    let late = refresh(&mut deck);
    let settled =
        deck.ingest(json!({"type":"run:settled","session_id":"a","run_id":"r","admission_id":"m"}));
    assert!(settled.iter().any(|q| q["type"] == "chat:session:get"));
    deck.ingest(session(snapshot()));
    deck.ingest(late);
    assert_eq!(deck.chats["a"].budget, Budget::Stale);
}

#[test]
fn explicit_refresh_matches_chat_epoch_and_request_and_does_not_poll() {
    let mut deck = loaded();
    let mut stale = refresh(&mut deck);
    let mut next = refresh(&mut deck);
    assert_ne!(stale["request_id"], next["request_id"]);
    deck.ingest(stale.clone());
    stale["request_id"] = deck.refresh_runtime()[1]["request_id"].clone();
    deck.ingest(stale);
    for k in ["id", "chat_id", "session_id", "request_id"] {
        let mut wrong = next.clone();
        wrong[k] = "other".into();
        deck.ingest(wrong);
        assert!(matches!(deck.chats["a"].budget, Budget::Checking(..)));
    }
    next["runtime"]["budget_blocker"] = PAUSED.into();
    deck.ingest(next);
    assert!(matches!(
        deck.chats["a"].budget,
        Budget::Recorded(Status::Child, _)
    ));
    let late = refresh(&mut deck);
    deck.chats
        .get_mut("a")
        .unwrap()
        .budget
        .expire(Instant::now() + Duration::from_secs(6));
    assert!(deck.ingest(late).is_empty());
    assert_eq!(deck.chats["a"].budget, Budget::Unavailable);
    let old = refresh(&mut deck);
    deck.offline();
    deck.online(2);
    deck.ingest(old);
    assert_eq!(deck.chats["a"].budget, Budget::Initial);
    deck.ingest(session(snapshot()));
    let before_switch = refresh(&mut deck);
    deck.navigate(Some("b")).unwrap();
    deck.ingest(before_switch);
    assert_eq!(deck.chats["a"].budget, Budget::Stale);
}

#[test]
fn failed_or_incomplete_refresh_cannot_reuse_the_previous_clear_state() {
    let mut deck = loaded();
    let calls = deck.refresh_details();
    deck.failed_send(&calls[1]);
    assert_eq!(deck.chats["a"].budget, Budget::Unavailable);
    let mut partial = refresh(&mut deck);
    partial["runtime"]
        .as_object_mut()
        .unwrap()
        .remove("budget_blocker");
    deck.ingest(partial);
    assert_eq!(deck.chats["a"].budget, Budget::Unavailable);
}

#[test]
fn refresh_is_retired_by_a_matched_failure_or_intervening_hold() {
    let mut deck = loaded();
    let first = refresh(&mut deck);
    deck.ingest(json!({"type":"error","request_id":"other","session_id":"a"}));
    assert!(matches!(deck.chats["a"].budget, Budget::Checking(..)));
    deck.ingest(json!({"type":"error","request_id":first["request_id"],"session_id":"a"}));
    deck.ingest(first);
    assert_eq!(deck.chats["a"].budget, Budget::Unavailable);

    let second = refresh(&mut deck);
    let mut interrupted = snapshot();
    interrupted["budget_blocker"] = PAUSED.into();
    deck.ingest(session(interrupted));
    deck.ingest(second);
    assert_eq!(deck.chats["a"].budget, Budget::Stale);
    let fresh = refresh(&mut deck);
    deck.ingest(fresh);
    assert!(matches!(
        deck.chats["a"].budget,
        Budget::Recorded(Status::Clear, _)
    ));
}
