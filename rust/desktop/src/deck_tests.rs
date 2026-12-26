use super::*;

#[path = "runtime_tests.rs"]
mod runtime;
#[path = "summary_tests.rs"]
mod summaries;
#[path = "turn_tests.rs"]
mod turn_cases;

fn session(id: &str) -> Value {
    json!({"type":"chat:session","session":{
        "id":id, "messages":[], "model_route":{"provider":"test","model":"small"},
        "runtime":{"active_run_id":""}
    }})
}

fn ready() -> (Deck, Vec<Value>) {
    let mut deck = Deck::default();
    assert_eq!(deck.online(1)["type"], "chat:sessions");
    let commands = deck.ingest(json!({"type":"chat:sessions", "active_id":"a",
        "items":[{"id":"a","title":"First"},{"id":"b","title":"Second"}]}));
    assert_eq!(commands, [json!({"type":"chat:session:get","id":"a"})]);
    let requests = deck.ingest(session("a"));
    assert!(deck.ready());
    (deck, requests)
}

fn send(deck: &mut Deck, text: &str) -> Value {
    deck.chats.get_mut(&deck.active).unwrap().draft = text.into();
    let cmd = deck.submit().unwrap();
    assert_eq!(cmd["session_id"], deck.active);
    assert!(!cmd["ticket_id"].as_str().unwrap().is_empty());
    assert!(deck.submit().is_none());
    cmd
}

fn start(deck: &mut Deck, cmd: &Value) {
    deck.ingest(json!({"type":"start","session_id":cmd["session_id"],
        "run_id":"r","admission_id":"m","ticket_id":cmd["ticket_id"]}));
}

#[test]
fn partial_persistence_notice_survives_durable_status_without_resubmission() {
    for durable in [true, false] {
        let (mut deck, _) = ready();
        let cmd = send(&mut deck, "Run once");
        start(&mut deck, &cmd);
        let warning = "Checkpoint missing. Check history.";
        let mut msg = json!({"type":"done","session_id":"a","admission_id":"m",
            "ticket_id":cmd["ticket_id"],"run_id":"other","text":"Saved result",
            "status":"ok","durable":durable,"persistence_warning":warning});
        assert!(deck.ingest(msg.clone()).is_empty());
        assert!(!deck.chats["a"].notice.contains(warning));
        msg["run_id"] = "r".into();
        assert!(deck.ingest(msg.clone()).is_empty());
        assert!(deck.ingest(msg).is_empty());
        let chat = &deck.chats["a"];
        assert_eq!(chat.notice.matches(warning).count(), 1);
        assert_eq!(chat.notice.contains("could not be confirmed"), !durable);
        assert!(chat.pending.is_none() && chat.draft.is_empty());
        assert_eq!(chat.lines.last().unwrap().text, "Saved result");
    }
}

fn navigate(deck: &mut Deck, id: &str) {
    let cmd = deck.navigate(Some(id)).unwrap();
    let mut msg = session(id);
    msg["navigation"] = json!({"request_id":cmd["request_id"],"effective_id":id});
    deck.ingest(msg);
    assert_eq!(deck.active, id);
}

#[test]
fn direct_commands_submit_once_without_a_model_or_catalog() {
    for (input, shown) in [
        ("/system-status", "/system-status"),
        ("/remember sample", "/remember"),
        (
            " /SYSTEM-status\nsample",
            "/system-status [arguments omitted]",
        ),
    ] {
        let mut deck = Deck::default();
        deck.online(1);
        deck.ingest(json!({"type":"chat:sessions","active_id":"a","items":[{"id":"a"}]}));
        deck.ingest(json!({"type":"chat:session","session":{"id":"a","messages":[],"runtime":{"active_run_id":""}}}));
        assert!(deck.ready() && deck.catalog.is_empty());
        assert_eq!(deck.current().unwrap().model_label(), "Choose model");
        let cmd = send(&mut deck, input);
        assert_eq!(cmd["type"], "chat");
        assert_eq!(cmd["text"], input);
        assert!(cmd.get("model").is_none() && cmd.get("provider").is_none());
        start(&mut deck, &cmd);
        assert_eq!(
            deck.chats["a"].pending.as_ref().unwrap().display_text(),
            shown
        );
        let mut frame = json!({"type":"done","session_id":"a","admission_id":"m","ticket_id":cmd["ticket_id"],"run_id":"r","text":"Local result","durable":true,"status":"ok","receipt":{"status":"ok","settled":true}});
        deck.ingest(frame.clone());
        frame["type"] = "run:settled".into();
        frame["settled"] = true.into();
        let reads = deck.ingest(frame);
        assert!(reads.iter().any(|v| v["type"] == "chat:session:get"));
        assert!(reads.iter().all(|v| v["type"] != "chat"));
        assert_eq!(deck.chats["a"].lines[0].text, shown);
        assert_eq!(deck.chats["a"].lines[1].text, "Local result");
        assert!(deck.current().unwrap().pending.is_none());
        assert_eq!(deck.current().unwrap().model_label(), "Choose model");
    }
}

#[test]
fn unconfirmed_turn_matches_owner_before_or_after_done_and_never_resubmits() {
    for done in [false, true] {
        let (mut deck, _) = ready();
        let cmd = send(&mut deck, "check");
        start(&mut deck, &cmd);
        let frame = json!({"type":"activity","event":"run:settlement_unknown","status":"unknown","durable":false,"text":"private","session_id":"a","admission_id":"m","ticket_id":cmd["ticket_id"],"run_id":"r"});
        if done {
            deck.ingest(json!({"type":"done","session_id":"a","run_id":"r","admission_id":"m","ticket_id":cmd["ticket_id"],"text":"local reply"}));
        }
        deck.chats.get_mut("a").unwrap().draft = "new draft".into();
        for (key, value) in [
            ("session_id", json!("b")),
            ("chat_id", json!("b")),
            ("admission_id", json!("old")),
            ("run_id", json!("old")),
            ("ticket_id", json!("old")),
            ("durable", json!(true)),
            ("settled", json!(true)),
            ("status", json!("ok")),
        ] {
            let mut wrong = frame.clone();
            wrong[key] = value;
            assert!(deck.ingest(wrong).is_empty());
            assert_eq!(deck.chats["a"].pending.is_none(), done);
            assert!(deck.chats["a"].notice.is_empty());
        }
        navigate(&mut deck, "b");
        let next = send(&mut deck, "second");
        start(&mut deck, &next);
        assert!(deck.ingest(frame.clone()).is_empty());
        let chat = &deck.chats["a"];
        assert!(chat.pending.is_none());
        assert_eq!(chat.draft, "new draft");
        assert!(chat.notice.contains("could not be confirmed"));
        assert!(!chat.notice.contains("private"));
        assert!(deck.chats["b"].active_turn("r", "m"));
        assert_eq!(deck.active, "b");
        assert!(
            deck.ingest(json!({"type":"run:settled","session_id":"a","run_id":"r"}))
                .is_empty()
        );
        navigate(&mut deck, "a");
        send(&mut deck, "new turn");
        assert!(deck.ingest(frame).is_empty());
        assert_eq!(deck.chats["a"].pending.as_ref().unwrap().text, "new turn");
        assert!(deck.chats["a"].notice.is_empty());
    }
}

#[test]
fn non_durable_done_is_visible_even_if_the_following_frame_is_lost() {
    let (mut deck, _) = ready();
    let cmd = send(&mut deck, "check");
    start(&mut deck, &cmd);
    let mut frame = json!({"type":"done","session_id":"a","run_id":"r","admission_id":"wrong","ticket_id":cmd["ticket_id"],"durable":false,"text":"visible result"});
    deck.ingest(frame.clone());
    assert!(deck.chats["a"].pending.is_some());
    frame["admission_id"] = "m".into();
    assert!(deck.ingest(frame).is_empty());
    let chat = &deck.chats["a"];
    assert!(chat.pending.is_none());
    assert!(chat.notice.contains("could not be confirmed"));
    assert_eq!(chat.lines[1].text, "visible result");
    let mut stale = session("a");
    stale["session"]["runtime"]["active_run_id"] = "r".into();
    deck.ingest(stale);
    assert!(deck.chats["a"].pending.is_none());
    deck.offline();
    deck.online(2);
    let reads = deck.ingest(session("a"));
    assert!(reads.iter().all(|v| v["type"] != "chat"));
    assert!(deck.chats["a"].draft.is_empty());
    assert!(deck.chats["a"].notice.contains("could not be confirmed"));
}

#[test]
fn a_cached_replacement_waits_for_its_own_chat_and_model_reads() {
    let (mut d, _) = ready();
    d.chats.get_mut("a").unwrap().draft = "keep this draft".into();
    navigate(&mut d, "b");
    let request = d.refresh_models();
    d.ingest(json!({"type":"model:options","session_id":"b","request_id":request["request_id"],
        "current":{"model":"second"},"providers":[{"id":"test","mode":"cloud","models":[{"id":"second"}]}]}));
    assert!(d.ready() && d.catalog_loaded && !d.catalog.is_empty());
    let next = d.ingest(json!({"type":"chat:sessions","items":[{"id":"a"}],"active_id":"a"}));
    assert_eq!(next, [json!({"type":"chat:session:get","id":"a"})]);
    assert!(!d.ready() && d.submit().is_none());
    assert!(!d.catalog_loaded && d.catalog.is_empty());
    assert_eq!(d.current().unwrap().draft, "keep this draft");
    d.ingest(session("b"));
    assert!(!d.ready());
    assert!(
        d.ingest(json!({"type":"chat:session","session":{"id":"a"}}))
            .is_empty()
    );
    assert!(!d.ready() && d.reload_history().is_some());
    d.ingest(session("a"));
    assert!(d.ready() && !d.catalog_loaded);
    assert_eq!(d.current().unwrap().draft, "keep this draft");
    assert!(d.select(0, Pick::Session).is_none());
}

#[test]
fn only_an_outstanding_model_read_can_update_the_saved_selection() {
    let (mut deck, initial) = ready();
    let reply = |req: &Value, model: &str| {
        json!({"type":"model:options","request_id":req["request_id"],"session_id":"a",
            "providers":[], "current":{"provider":"test","model":model}})
    };
    let latest = deck.refresh_models();
    deck.failed_send(&initial[0]);
    assert!(deck.models_loading());
    deck.ingest(reply(&latest, "fresh"));
    deck.ingest(reply(&latest, "stale"));
    assert!(!deck.models_loading() && deck.catalog_loaded);
    assert_eq!(deck.current().unwrap().route["model"], "fresh");
    let timeout = deck.refresh_models();
    deck.catalog_request.as_mut().unwrap().1 -= Duration::from_secs(16);
    assert!(deck.expire().is_none());
    deck.ingest(reply(&timeout, "late"));
    assert!(!deck.models_loading() && !deck.catalog_loaded);
    let failed = deck.refresh_models();
    deck.failed_send(&failed);
    deck.ingest(reply(&failed, "unsent"));
    assert!(!deck.models_loading() && !deck.catalog_loaded);
    let invalid = deck.refresh_models();
    let mut bad = reply(&invalid, "malformed");
    bad["providers"] = json!({});
    deck.ingest(bad);
    assert!(!deck.models_loading() && !deck.catalog_loaded);
    let interrupted = deck.refresh_models();
    deck.offline();
    deck.online(2);
    deck.ingest(reply(&interrupted, "disconnected"));
    assert!(!deck.models_loading() && !deck.catalog_loaded);
    assert_eq!(deck.current().unwrap().route["model"], "fresh");
}

#[test]
fn stale_navigation_and_global_session_changes_leave_the_view_alone() {
    let (mut d, _) = ready();
    d.chats.get_mut("a").unwrap().draft = "first draft".to_owned();
    let list = json!({"type":"chat:sessions","items":[{"id":"b"},{"id":"a"}],"active_id":"b"});
    assert!(d.ingest(list).is_empty());
    assert_eq!(d.active, "a");
    assert!(d.navigate(Some("a")).is_none());
    let request = d.navigate(Some("b")).unwrap();
    assert!(d.navigate(None).is_none());
    let mut reply = session("b");
    reply["navigation"] = json!({"request_id":"old","effective_id":"b"});
    d.ingest(reply.clone());
    assert!(!d.ready());
    assert_eq!(d.active, "a");
    reply["navigation"]["request_id"] = request["request_id"].clone();
    d.ingest(reply);
    assert_eq!(d.active, "b");
    assert!(d.current().unwrap().draft.is_empty());
    navigate(&mut d, "a");
    assert_eq!(d.current().unwrap().draft, "first draft");
}

#[test]
fn background_turn_keeps_its_owner_and_does_not_request_a_view_switch() {
    let (mut d, _) = ready();
    let request = send(&mut d, "hello");
    start(&mut d, &request);
    navigate(&mut d, "b");
    send(&mut d, "second");
    for extra in [
        json!({"run_id":"other"}),
        json!({"ticket_id":"wrong"}),
        json!({"admission_id":"wrong"}),
    ] {
        let mut frame = json!({"type":"token","session_id":"a","run_id":"r","token":"bad"});
        frame
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        d.ingest(frame);
    }
    d.ingest(json!({"type":"token","session_id":"a","run_id":"r","token":"नमस्ते"}));
    assert_eq!(d.chats["a"].pending.as_ref().unwrap().reply, "नमस्ते");
    d.ingest(json!({"type":"done","session_id":"a","run_id":"r"}));
    assert_eq!(d.chats["a"].lines.len(), 2);
    assert_eq!(d.chats["a"].lines[1].text, "नमस्ते");
    assert_eq!(
        d.ingest(json!({"type":"run:settled","session_id":"a","run_id":"r"})),
        [json!({"type":"chat:sessions"})]
    );
    assert_eq!(d.chats["b"].pending.as_ref().unwrap().text, "second");
    assert!(d.chats["b"].lines.is_empty());
}

#[test]
fn unmatched_settlement_and_rejection_do_not_consume_a_new_input() {
    let (mut d, _) = ready();
    let request = send(&mut d, "first");
    assert!(
        d.ingest(json!({"type":"run:settled","session_id":"a","run_id":"old"}))
            .is_empty()
    );
    d.ingest(json!({"type":"chat:rejected","session_id":"a","ticket_id":"old"}));
    d.chats.get_mut("a").unwrap().draft = "second".into();
    d.ingest(json!({"type":"chat:rejected","session_id":"a","ticket_id":request["ticket_id"],"text":"Unavailable."}));
    assert_eq!(d.chats["a"].draft, "first\n\nsecond");
    assert!(d.chats["a"].pending.is_none());
    assert!(d.chats["a"].notice.starts_with("Unavailable."));
}

#[test]
fn cancellation_needs_a_current_run_and_admission_and_cannot_be_duplicated() {
    let (mut d, _) = ready();
    let request = send(&mut d, "go");
    assert!(d.cancel().is_none());
    start(&mut d, &request);
    let stop = d.cancel().unwrap();
    assert_eq!(
        stop,
        json!({"type":"cancel","session_id":"a","run_id":"r","admission_id":"m"})
    );
    assert!(d.cancel().is_none());
    d.ingest(json!({"type":"cancelling","session_id":"a","run_id":"r","accepted":false}));
    assert!(d.cancel().is_some());
    d.offline();
    assert!(d.cancel().is_none());
}

#[test]
fn reconnect_only_restores_unconfirmed_text_and_never_replays_commands() {
    for delivered in [true, false] {
        let (mut d, _) = ready();
        let cmd = send(&mut d, "one copy");
        d.offline();
        assert!(!d.ready());
        assert_eq!(d.online(2), json!({"type":"chat:sessions"}));
        let mut reply = session("a");
        if delivered {
            reply["session"]["messages"] =
                json!([{"role":"user","ticket_id":cmd["ticket_id"],"text":"one copy"}]);
        }
        let requests = d.ingest(reply);
        assert!(requests.iter().all(|v| matches!(
            v["type"].as_str(),
            Some("model:options" | "chat:context" | "clarification:list")
        )));
        assert_eq!(d.chats["a"].draft.is_empty(), delivered);
        assert!(d.chats["a"].pending.is_none());
        assert_eq!(d.chats["a"].lines.len(), usize::from(delivered));
    }
}

#[test]
fn reconnect_to_running_turn_preserves_reply_without_duplicating_input() {
    let (mut d, _) = ready();
    let request = send(&mut d, "first");
    start(&mut d, &request);
    d.ingest(json!({"type":"token","session_id":"a","run_id":"r","token":"working"}));
    d.offline();
    d.online(2);
    let mut snapshot = session("a");
    snapshot["session"]["messages"] =
        json!([{"role":"user","ticket_id":request["ticket_id"],"text":"first"}]);
    snapshot["session"]["runtime"] = json!({"active_run_id":"r","active_admission_id":"m"});
    d.ingest(snapshot);
    let turn = d.chats["a"].pending.as_ref().unwrap();
    assert!(turn.text.is_empty());
    assert_eq!(turn.reply, "working");
    d.ingest(json!({"type":"done","session_id":"a","run_id":"r","text":"done"}));
    assert_eq!(d.chats["a"].lines.len(), 2);
    assert_eq!(d.chats["a"].lines[1].text, "done");
}

#[test]
fn model_and_context_state_match_the_request_and_session() {
    let (mut d, req) = ready();
    let mut options = json!({"type":"model:options","session_id":"a","request_id":req[0]["request_id"],
    "current":{"provider":"test","model":"small"},"providers":[{
        "id":"test","name":"Test provider","mode":"cloud","configured":true,
        "models":[{"id":"large","reasoning_efforts":["low","high"]},{"id":"retired","selectable":false}]
    }]});
    d.ingest(options.clone());
    let prefs = crate::models::Preferences::default();
    let all = crate::models::Filter::All;
    assert_eq!(
        prefs.results(&d.catalog, "large  test", &all, &Value::Null),
        [0]
    );
    assert!(
        prefs
            .results(&d.catalog, "large retired", &all, &Value::Null)
            .is_empty()
    );
    assert!(d.select(1, Pick::Session).is_none());
    assert!(d.select(0, Pick::Effort("unsupported".into())).is_none());
    let choice = d.select(0, Pick::Effort("high".into())).unwrap();
    assert_eq!(choice["scope"], "session");
    assert_eq!(choice["reasoning_effort"], "high");
    let mut ack = json!({"type":"session:settings:ack","operation":"mode:set","status":"applied",
        "request_id":choice["request_id"],"session_id":"b","route":{"mode":"cloud","provider":"test","model":"large","reasoning_effort":"high"}});
    d.ingest(ack.clone());
    assert!(!d.ready());
    ack["session_id"] = json!("a");
    let refresh = d.ingest(ack);
    assert_eq!(d.chats["a"].model_label(), "large · high");
    options["current"]["model"] = json!("stale");
    d.ingest(options);
    assert_eq!(d.chats["a"].route["model"], "large");
    let mut context = json!({"type":"chat:context","session_id":"a","request_id":req[1]["request_id"],
        "used_tokens":39,"context_limit_tokens":4096});
    d.ingest(context.clone());
    assert_eq!(d.chats["a"].usage.latest, None);
    context["request_id"] = refresh[1]["request_id"].clone();
    d.ingest(context);
    let usage = d.chats["a"].usage.latest.as_ref().unwrap();
    assert_eq!((usage.tokens, usage.limit), (39, Some(4096)));
}

#[test]
fn failed_enqueue_and_expiry_release_only_the_pending_operation() {
    let (mut d, _) = ready();
    let cmd = send(&mut d, "unsent");
    d.failed_send(&cmd);
    assert_eq!(d.current().unwrap().draft, "unsent");
    let next = send(&mut d, "next");
    d.failed_send(&cmd);
    assert_eq!(
        d.current().unwrap().pending.as_ref().unwrap().ticket,
        next["ticket_id"]
    );
    d.failed_send(&next);
    d.navigate(None);
    d.switching.as_mut().unwrap().1 = Instant::now() - Duration::from_secs(20);
    assert_eq!(d.expire().unwrap()["type"], "chat:sessions");
    assert!(d.ready());
}

#[test]
fn tool_activity_is_scoped_and_merged_by_execution_across_repeated_frames() {
    let (mut d, _) = ready();
    let cmd = send(&mut d, "calculate");
    start(&mut d, &cmd);
    let mut event = json!({"type":"activity","event":"tool:start","tool":"ipython","call_id":"e",
        "run_id":"wrong","session_id":"a","status":"running"});
    d.ingest(event.clone());
    assert!(d.chats["a"].pending.as_ref().unwrap().steps.is_empty());
    event["run_id"] = json!("r");
    d.ingest(event.clone());
    let mut result = event.clone();
    result["event"] = json!("tool:result");
    result["status"] = json!("ok");
    d.ingest(result.clone());
    d.ingest(result);
    d.ingest(event);
    d.ingest(json!({"type":"done","session_id":"a","run_id":"r","text":"response"}));
    let steps = &d.chats["a"].lines[1].steps;
    assert_eq!(steps.len(), 1);
    assert_eq!(steps[0].expect_tool().outcome, Outcome::Completed);
    assert_eq!(steps[0].expect_tool().name, "Python");
    let mut stored = session("a");
    stored["session"]["messages"] = json!([
    {"role":"user","text":"calculate"},{"role":"assistant","text":"response","steps":[
        {"kind":"tool","tool":"ipython","callId":"e","status":"ok"},
        {"kind":"tool","tool":"ipython","execution_id":"e","status":"ok"},
        {"kind":"tool","tool":"ipython","callId":"other","status":"error"}
    ]}]);
    d.ingest(stored);
    let steps = &d.chats["a"].lines[1].steps;
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0].expect_tool().outcome, Outcome::Completed);
    assert_eq!(steps[1].expect_tool().outcome, Outcome::Failed);
}

#[test]
fn inventory_reports_the_current_request_only_and_clears_at_disconnect() {
    let (mut d, _) = ready();
    let old = d.inventory().unwrap();
    let current = d.inventory().unwrap();
    let frame = |key: &Value| {
        json!({"type":"kernel:inventory:result","request_id":key["request_id"],
        "items":[
            {"chat_id":"b","resources":{"process":{"pid":234}},"generation":3},
            {"chat_id":"a","resources":{"process":{"pid":123}},"generation":1},
            {"chat_id":"no-process","generation":1}
        ]})
    };
    d.ingest(frame(&old));
    assert!(d.workers.is_empty());
    d.ingest(frame(&current));
    assert_eq!(d.workers.len(), 2);
    assert_eq!(d.workers[&d.active], (123, 1));
    d.offline();
    d.ingest(frame(&current));
    assert!(d.workers.is_empty());
    assert!(d.inventory().is_none());
}

#[test]
fn unsupported_list_checks_are_optional_but_user_errors_still_surface() {
    let (mut deck, requests) = ready();
    let listing = requests
        .iter()
        .find(|r| r["type"] == "clarification:list")
        .unwrap();
    let mut error =
        json!({"type":"error","error":"unsupported_operation","request_id":listing["request_id"]});
    deck.ingest(error.clone());
    assert!(deck.notice.is_empty() && !deck.questions.waiting());
    error["request_id"] = json!("user-request");
    deck.ingest(error);
    assert_eq!(deck.notice, "unsupported_operation");
}

#[test]
fn unreadable_history_keeps_the_draft_and_waits_for_the_same_chat_to_reload() {
    let (mut deck, _) = ready();
    deck.chats.get_mut("a").unwrap().draft = "local notes".into();
    let error = json!({"type":"chat:session:error","session_id":"a","error":"session_unavailable"});
    assert!(deck.ingest(error).is_empty());
    assert!(deck.history_error().unwrap().contains("Reload"));
    assert!(!deck.ready() && deck.submit().is_none() && !deck.can_attach());
    assert!(
        deck.ingest(json!({"type":"chat:sessions","active_id":"a","items":[{"id":"a"}]}))
            .is_empty()
    );
    assert_eq!(
        deck.reload_history(),
        Some(json!({"type":"chat:session:get","id":"a"}))
    );
    deck.ingest(session("b"));
    deck.ingest(json!({"type":"chat:session","session":{"id":"a"}}));
    assert!(!deck.ready() && deck.submit().is_none());
    assert!(
        deck.ingest(session("a"))
            .iter()
            .all(|cmd| cmd["type"] != "chat")
    );
    assert!(deck.ready() && deck.history_error().is_none() && deck.reload_history().is_none());
    assert_eq!(deck.current().unwrap().draft, "local notes");
}

#[test]
fn failed_switch_or_other_history_error_keeps_the_previous_healthy_chat() {
    let (mut deck, _) = ready();
    deck.chats.get_mut("a").unwrap().draft = "first".into();
    let change = deck.navigate(Some("b")).unwrap();
    let mut rejection = json!({"type":"chat:switch:result","status":"rejected","request_id":"old","requested_id":"b","effective_id":"a","error":"session_unavailable"});
    deck.ingest(rejection.clone());
    assert!(deck.switching.is_some());
    rejection["request_id"] = change["request_id"].clone();
    deck.ingest(rejection);
    assert!(deck.notice.contains("still open"));
    deck.ingest(
        json!({"type":"chat:session:error","session_id":"b","error":"session_unavailable"}),
    );
    assert_eq!(deck.active, "a");
    assert!(deck.ready() && deck.history_error().is_none());
    assert_eq!(deck.current().unwrap().draft, "first");
}

#[test]
fn rejected_append_freezes_only_the_matching_draft_without_replay() {
    let (mut deck, _) = ready();
    let cmd = send(&mut deck, "unsent");
    let mut rejection = json!({"type":"chat:rejected","session_id":"a","ticket_id":"wrong","error":"history_unavailable"});
    deck.ingest(rejection.clone());
    assert!(deck.current().unwrap().pending.is_some() && deck.history_error().is_none());
    rejection["ticket_id"] = cmd["ticket_id"].clone();
    assert!(deck.ingest(rejection).is_empty());
    assert!(deck.history_error().is_some() && deck.submit().is_none());
    assert_eq!(deck.current().unwrap().draft, "unsent");
    deck.ingest(session("a"));
    assert!(deck.ready() && deck.current().unwrap().pending.is_none());
    assert_eq!(deck.current().unwrap().draft, "unsent");
}

#[test]
fn first_load_failure_offers_a_read_without_creating_a_turn() {
    let mut deck = Deck::default();
    deck.online(1);
    deck.ingest(json!({"type":"chat:sessions","active_id":"a","items":[{"id":"a"}]}));
    deck.ingest(
        json!({"type":"chat:session:error","session_id":"a","error":"session_unavailable"}),
    );
    assert!(!deck.ready());
    assert_eq!(deck.reload_history().unwrap()["id"], "a");
    deck.ingest(session("a"));
    assert!(deck.ready() && deck.history_error().is_none());
}

#[test]
fn only_an_exact_saved_append_receipt_completes_the_new_response() {
    use transcript::Save;
    let (mut deck, _) = ready();
    let cmd = send(&mut deck, "question");
    start(&mut deck, &cmd);
    let done = json!({"type":"done","session_id":"a","ticket_id":cmd["ticket_id"],
        "run_id":"r","admission_id":"m","status":"ok","durable":true,"text":"Answer"});
    assert!(deck.ingest(done).is_empty());
    let user = json!({"role":"user","text":"question","ticket_id":cmd["ticket_id"],
        "node_id":"q1","ts":1700000222.125,"origin":{"kind":"goal","event":"submission"}});
    let assistant = json!({"role":"assistant","text":"Answer","run_id":"r",
        "node_id":"a1","ts":1700000223.75});
    let saved = json!({"type":"chat:appended","session_id":"a","meta":{"id":"a"},
        "run_id":"r","admission_id":"m","ticket_id":cmd["ticket_id"],"user":user,
        "assistant":assistant,"messages":[user,assistant]});
    for bad in 0..8 {
        let mut conflict = saved.clone();
        match bad {
            0 => conflict["ticket_id"] = "foreign".into(),
            1 => conflict["session_id"] = "b".into(),
            2 => conflict["meta"]["id"] = "b".into(),
            3 => conflict["admission_id"] = "foreign".into(),
            4 => conflict["messages"][1]["node_id"] = "different".into(),
            5 => conflict["assistant"]["text"] = "other".into(),
            6 => conflict["assistant"]["run_id"] = "other".into(),
            _ => conflict["assistant"]["node_id"] = "q1".into(),
        }
        if bad >= 5 {
            conflict["messages"][1] = conflict["assistant"].clone();
        }
        assert!(deck.ingest(conflict).is_empty());
        let row = &deck.chats["a"].lines[1];
        assert_eq!(row.meta.seconds, None);
        #[cfg(target_os = "macos")]
        assert!(row.speech_node.is_none());
    }
    assert!(deck.ingest(saved).is_empty());
    let rows = &deck.chats["a"].lines;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].meta.origin, Some("Goal"));
    assert_eq!(rows[1].meta.seconds, Some(1700000223));
    assert_eq!(rows[1].meta.save, Save::Saved);
    #[cfg(target_os = "macos")]
    assert_eq!(rows[1].speech_node.as_deref(), Some("a1"));
}

#[test]
fn unknown_save_and_delivery_are_not_guessed_on_history_rows() {
    use transcript::Save;
    let (mut deck, _) = ready();
    let cmd = send(&mut deck, "Question");
    start(&mut deck, &cmd);
    deck.ingest(
        json!({"type":"chat:queue_progress","session_id":"a","state":"delivered",
        "admission_id":"m","run_id":"r","delivery":"steer","id":"steering",
        "input":{"chat_id":"a","ticket_id":"steering","delivery":"steer"}}),
    );
    deck.ingest(
        json!({"type":"done","session_id":"a","ticket_id":cmd["ticket_id"],
        "run_id":"r","admission_id":"m","status":"ok","durable":false,"text":"Answer"}),
    );
    assert_eq!(
        deck.chats["a"].lines.last().unwrap().meta.save,
        Save::Unconfirmed
    );
    let mut reopen = session("a");
    reopen["session"]["messages"] = json!([
        {"role":"user","text":"Earlier","delivery":"unknown","ts":-2},
        {"role":"user","ticket_id":"steering","text":"Change"},
        {"role":"assistant","node_id":"a1","text":"Answer","run_id":"r"}
    ]);
    deck.ingest(reopen);
    let rows = &deck.chats["a"].lines;
    assert!(rows[0].meta.seconds.is_none() && rows[0].meta.delivery.is_none());
    assert_eq!(rows[1].meta.delivery, Some("Steered"));
    assert_eq!(rows[2].meta.save, Save::Unconfirmed);
}
