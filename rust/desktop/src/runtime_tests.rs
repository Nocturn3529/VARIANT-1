use super::*;

fn runtime(owner: &str, revision: u64, enabled: bool) -> Value {
    json!({
        "type":"chat:runtime","id":owner,"session_id":owner,
        "runtime":{"chat_id":owner,"action_surface":"trusted-local.v1",
            "busy":false,"active_run_id":"","mutation_toggle_available":true,
            "mutation_toggle_locked":false,"mutation_enabled":enabled,
            "mutation_effective_enabled":enabled, "mutation_authority_revision":revision}
    })
}

fn available() -> Deck {
    let (mut deck, _) = ready();
    deck.ingest(runtime("a", 4, false));
    assert!(deck.can_toggle_mutation());
    deck
}

fn refresh(requests: &[Value]) -> &Value {
    let reads: Vec<_> = requests
        .iter()
        .filter(|v| v["type"] == "chat:runtime:get")
        .collect();
    assert_eq!(reads.len(), 1);
    assert_eq!(reads[0]["id"], "a");
    &reads[0]["request_id"]
}

fn answer(id: &Value, revision: u64, enabled: bool) -> Value {
    let mut reply = runtime("a", revision, enabled);
    reply["request_id"] = id.clone();
    reply
}

fn saved(cmd: &Value) -> Value {
    json!({"type":"chat:runtime:mutation:set:done", "request_id":cmd["request_id"],
        "id":"a","enabled":true,"effective_enabled":true,"authority_revision":5})
}

#[test]
fn only_a_qualified_idle_chat_can_request_a_change() {
    for patch in [
        json!({"action_surface":"untrusted"}),
        json!({"busy":true}),
        json!({"active_run_id":"other"}),
        json!({"kernel":{"state":"busy"}}),
        json!({"kernel":{"state":"starting"}}),
        json!({"mutation_toggle_locked":true}),
        json!({"mutation_toggle_available":false}),
        json!({"mutation_toggle_locked":null}),
        json!({"mutation_authority_revision":null}),
        json!({"chat_id":"b"}),
    ] {
        let (mut deck, _) = ready();
        let mut snapshot = runtime("a", 4, false);
        snapshot["runtime"]
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        deck.ingest(snapshot);
        assert!(deck.toggle_mutation().is_none(), "{patch}");
    }
    let mut deck = available();
    let mut inactive = runtime("a", 5, true);
    inactive["runtime"]["mutation_effective_enabled"] = false.into();
    deck.ingest(inactive);
    assert!(deck.chats["a"].mutation.label().contains("Inactive"));
    assert_eq!(deck.toggle_mutation().unwrap()["enabled"], false);
}

#[test]
fn a_pending_change_is_bound_to_chat_request_and_authority_revision() {
    let mut deck = available();
    let cmd = deck.toggle_mutation().unwrap();
    assert_eq!(cmd["id"], "a");
    assert_eq!(cmd["expected_revision"], 4);
    assert_eq!(cmd["enabled"], true);
    assert!(!deck.chats["a"].mutation.enabled());
    assert!(deck.toggle_mutation().is_none());
    assert!(deck.submit().is_none());
    assert!(deck.refresh_runtime().is_empty());
    navigate(&mut deck, "b");
    deck.ingest(runtime("b", 0, false));
    for (k, value) in [
        ("request_id", "wrong"),
        ("session_id", "b"),
        ("chat_id", "b"),
        ("id", "b"),
    ] {
        let mut reply = saved(&cmd);
        reply[k] = value.into();
        deck.ingest(reply);
        assert!(deck.chats["a"].mutation.writing());
    }
    deck.ingest(runtime("a", 4, true));
    assert!(!deck.chats["a"].mutation.enabled());
    deck.ingest(saved(&cmd));
    deck.ingest(runtime("a", 4, false));
    assert!(deck.chats["a"].mutation.enabled());
    assert!(!deck.chats["a"].mutation.writing());
    assert!(!deck.chats["b"].mutation.enabled());
    assert_eq!(deck.toggle_mutation().unwrap()["expected_revision"], 0);
}

#[test]
fn settlement_checks_the_new_runtime_and_respects_a_queued_successor() {
    let mut deck = available();
    let cmd = send(&mut deck, "message");
    assert!(deck.toggle_mutation().is_none());
    start(&mut deck, &cmd);
    deck.ingest(json!({"type":"done","session_id":"a","run_id":"r","text":"Answer"}));
    assert!(!deck.can_toggle_mutation());
    let settled = json!({"type":"run:settled","session_id":"a","run_id":"r"});
    let requests = deck.ingest(settled.clone());
    let key = refresh(&requests);
    assert!(deck.ingest(settled.clone()).is_empty());
    deck.ingest(answer(&json!("stale"), 4, false));
    assert!(!deck.can_toggle_mutation());
    let mut busy = answer(key, 4, false);
    busy["runtime"]["active_run_id"] = json!("successor");
    deck.ingest(busy);
    assert!(!deck.can_toggle_mutation());
    let next = deck.ingest(json!({"type":"run:settled","session_id":"a","run_id":"successor"}));
    assert_ne!(refresh(&next), key);
    deck.ingest(answer(key, 4, false));
    assert!(!deck.can_toggle_mutation());
    deck.ingest(answer(refresh(&next), 4, false));
    for id in ["r", "successor"] {
        let mut late = runtime("a", 4, false);
        late["runtime"]["active_run_id"] = id.into();
        let mut stale = session("a");
        stale["session"]["runtime"] = late["runtime"].clone();
        deck.ingest(late);
        deck.ingest(stale);
    }
    assert!(deck.ingest(settled).is_empty());
    assert!(deck.can_toggle_mutation());
    assert_eq!(deck.chats["a"].lines[1].text, "Answer");
}

#[test]
fn early_settlement_retains_the_in_flight_reply_and_checks_ownership() {
    let mut deck = available();
    let cmd = send(&mut deck, "question");
    start(&mut deck, &cmd);
    deck.ingest(json!({"type":"token","run_id":"r","session_id":"a","token":"partial"}));
    for key in ["ticket_id", "admission_id"] {
        let mut wrong = json!({"type":"run:settled","session_id":"a","run_id":"r"});
        wrong[key] = "wrong".into();
        assert!(deck.ingest(wrong).is_empty());
    }
    let checks = deck.ingest(json!({"type":"run:settled","session_id":"a","run_id":"r"}));
    deck.ingest(answer(refresh(&checks), 4, false));
    assert!(!deck.can_toggle_mutation());
    assert_eq!(deck.chats["a"].pending.as_ref().unwrap().reply, "partial");
    deck.ingest(json!({"type":"done","session_id":"a","run_id":"r","text":"complete"}));
    assert_eq!(deck.chats["a"].lines[1].text, "complete");
    assert!(deck.can_toggle_mutation());
}

#[test]
fn a_missing_settlement_gets_a_new_check_even_if_an_old_read_finishes() {
    let mut deck = available();
    let cmd = send(&mut deck, "message");
    start(&mut deck, &cmd);
    let old = deck.refresh_runtime();
    deck.ingest(json!({"type":"done","session_id":"a","run_id":"r","text":"ok"}));
    deck.ingest(answer(refresh(&old), 4, false));
    assert!(!deck.can_toggle_mutation());
    let mutation = &mut deck.chats.get_mut("a").unwrap().mutation;
    let check = mutation
        .expire("a", Instant::now() + Duration::from_secs(2))
        .unwrap();
    assert_eq!(check["type"], "chat:runtime:get");
    assert_ne!(&check["request_id"], refresh(&old));
    deck.ingest(answer(&check["request_id"], 4, false));
    assert!(deck.can_toggle_mutation());
}

#[test]
fn lost_or_rejected_writes_trigger_only_one_read_and_never_replay() {
    for cause in ["lost", "rejected", "malformed"] {
        let mut deck = available();
        let cmd = deck.toggle_mutation().unwrap();
        let now = Instant::now();
        let check = if cause == "lost" {
            deck.chats
                .get_mut("a")
                .unwrap()
                .mutation
                .expire("a", now + Duration::from_secs(9))
                .unwrap()
        } else {
            let mut receipt = saved(&cmd);
            if cause == "rejected" {
                receipt["type"] = "chat:runtime:mutation:set:rejected".into();
            } else {
                receipt["authority_revision"] = 4.into();
            }
            deck.ingest(receipt).pop().unwrap()
        };
        assert_eq!(check["type"], "chat:runtime:get");
        assert_ne!(check["request_id"], cmd["request_id"]);
        assert!(deck.ingest(saved(&cmd)).is_empty());
        assert!(!deck.can_toggle_mutation());
        let state = &mut deck.chats.get_mut("a").unwrap().mutation;
        assert!(state.expire("a", now + Duration::from_secs(16)).is_none());
        assert!(!state.can_toggle());
        assert!(!state.notice.is_empty());
        let retry = deck.refresh_runtime();
        deck.ingest(answer(&check["request_id"], 4, false));
        assert!(!deck.can_toggle_mutation());
        deck.ingest(answer(refresh(&retry), 5, true));
        assert!(deck.chats["a"].mutation.enabled());
        assert!(deck.can_toggle_mutation());
    }
}

#[test]
fn failed_delivery_or_reconnection_never_resends_an_unconfirmed_write() {
    for disconnect in [false, true] {
        let mut deck = available();
        let cmd = deck.toggle_mutation().unwrap();
        if disconnect {
            deck.offline();
            deck.ingest(saved(&cmd));
            assert!(!deck.can_toggle_mutation());
            assert_eq!(deck.online(2)["type"], "chat:sessions");
            let mut reply = session("a");
            reply["session"]["runtime"] = runtime("a", 4, false)["runtime"].clone();
            let requests = deck.ingest(reply);
            assert!(
                requests
                    .iter()
                    .all(|c| c["type"] != "chat:runtime:mutation:set")
            );
            assert!(deck.can_toggle_mutation());
        } else {
            deck.failed_send(&cmd);
            assert!(!deck.can_toggle_mutation());
        }
        deck.ingest(saved(&cmd));
        assert!(!deck.chats["a"].mutation.enabled());
    }
}

fn context(tokens: u64, time: f64) -> Value {
    json!({"type":"chat:context","session_id":"a","provider":"test","model":"small",
           "used_tokens":tokens,"captured_at":time,"measurement":"reported",
           "cached_input_tokens":12, "cached_input_tokens_reported":true,
           "context_limit_tokens":1048576})
}

#[test]
fn a_late_broadcast_cannot_consume_an_explicit_context_refresh() {
    let (mut deck, requests) = ready();
    deck.ingest(context(62_368, 10.5));
    deck.ingest(context(2, 10.1));
    let mut response = context(4_354, 11.);
    response["request_id"] = requests[1]["request_id"].clone();
    for key in [
        "chat_id",
        "id",
        "model",
        "provider",
        "request_id",
        "session_id",
    ] {
        let mut other = response.clone();
        other[key] = "other".into();
        deck.ingest(other);
    }
    let first = deck.chats["a"].usage.latest.as_ref().unwrap();
    assert_eq!(first.tokens, 62_368);
    assert_eq!(first.cached, Some(12));
    assert_eq!(format!("{:.1}", first.fraction().unwrap() * 100.), "5.9");
    deck.ingest(response.clone());
    response["used_tokens"] = 100.into();
    deck.ingest(response);
    let second = deck.chats["a"].usage.latest.as_ref().unwrap();
    assert_eq!(second.tokens, 4_354);
    assert_eq!(second.remaining(), Some(1_044_222));
    assert_eq!(format!("{:.1}", second.fraction().unwrap() * 100.), "0.4");
}

#[test]
fn projected_next_input_and_empty_snapshots_leave_the_last_request_intact() {
    let (mut deck, _) = ready();
    deck.ingest(context(62_368, 10.));
    for (measurement, expected) in [("estimated_projection", Some(4_000)), ("pending", None)] {
        let checks = deck.refresh_runtime();
        deck.ingest(json!({"type":"chat:context","session_id":"a","request_id":checks[0]["request_id"],
            "measurement":measurement,"used_tokens":expected.unwrap_or_default(),"captured_at":null}));
        let usage = &deck.chats["a"].usage;
        assert_eq!(usage.projection, expected);
        assert!(usage.previous);
        assert_eq!(usage.latest.as_ref().unwrap().tokens, 62_368);
    }
    deck.ingest(context(4_354, 11.));
    assert!(!deck.chats["a"].usage.previous);
    deck.offline();
    assert!(deck.chats["a"].usage.previous);
    deck.ingest(context(1, 12.));
    assert_eq!(deck.chats["a"].usage.latest.as_ref().unwrap().tokens, 4_354);
}

#[test]
fn projections_without_a_measurement_do_not_invent_a_meter() {
    let (mut deck, req) = ready();
    deck.ingest(
        json!({"type":"chat:context","session_id":"a","request_id":req[1]["request_id"],
        "measurement":"estimated_projection","used_tokens":1_234,"context_limit_tokens":4096}),
    );
    assert_eq!(deck.chats["a"].usage.latest, None);
    assert_eq!(deck.chats["a"].usage.projection, Some(1_234));
    let mut observed = context(0, 1.);
    observed["context_limit_tokens"] = 0.into();
    deck.ingest(observed);
    let zero = deck.chats["a"].usage.latest.as_ref().unwrap();
    assert_eq!(zero.tokens, 0);
    assert_eq!(
        (zero.fraction(), zero.remaining(), zero.cached),
        (None, None, None)
    );
    assert!(deck.chats["a"].usage.projection.is_none());
    let mut estimated = context(2_000_000, 2.);
    estimated["measurement"] = "estimated".into();
    estimated["cached_input_tokens_reported"] = false.into();
    deck.ingest(estimated);
    let large = deck.chats["a"].usage.latest.as_ref().unwrap();
    assert!(large.estimated);
    assert_eq!(
        (large.fraction(), large.remaining(), large.cached),
        (Some(1.), Some(0), None)
    );
}

#[test]
fn route_changes_invalidate_old_receipts_but_effort_changes_preserve_usage() {
    let (mut deck, req) = ready();
    deck.ingest(context(100, 1.));
    let chat = deck.chats.get_mut("a").unwrap();
    let mut route = chat.route.clone();
    route["reasoning_effort"] = "high".into();
    assert!(!chat.set_route(&route));
    assert_eq!(chat.usage.latest.as_ref().unwrap().tokens, 100);
    route["model"] = "large".into();
    assert!(chat.set_route(&route));
    deck.ingest(context(200, 2.));
    deck.ingest(
        json!({"type":"chat:context","session_id":"a","request_id":req[1]["request_id"],
        "used_tokens":200,"context_limit_tokens":4096}),
    );
    assert!(deck.chats["a"].usage.latest.is_none());
}
