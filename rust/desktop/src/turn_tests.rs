use super::*;
use crate::{
    deck::turns::{Action, Pause},
    goals::{Action as GoalAction, Status},
};

fn item(id: &str, state: &str) -> Value {
    json!({"ticket_id":id,"text":"Tomorrow 東京","delivery":"follow_up",
        "state":state,"chat_id":"a"})
}

fn queue(revision: u64, items: Vec<Value>) -> Value {
    json!({"type":"chat:queue_snapshot","schema":"variant1.input-queue.v1",
        "session_id":"a","revision":revision,"items":items})
}

fn observed(query: &Value, status: &str, snapshot: Value) -> Value {
    json!({"type":"chat:execution","session_id":"a","request_id":query["request_id"],
        "observed_run_id":string(&query["run_id"]),"observed_admission_id":string(&query["admission_id"]),
        "ticket_id":query["ticket_id"],"submission":{"status":status,"ticket_id":query["ticket_id"]},
        "queue":snapshot})
}

fn goal(version: u64, status: &str) -> Value {
    json!({"session_id":"a","goal_id":"g","version":version,"objective":"Find 3 items.",
        "status":status,"tokens_used":10,"token_budget":200})
}

fn reply(q: &Value, row: Value) -> Value {
    let op = match q["type"].as_str().unwrap() {
        "goal:current:get" => "current",
        "goal:submit" => "submit",
        "goal:control" => "control",
        _ => unreachable!(),
    };
    let kind = if op == "current" {
        "goal:current"
    } else {
        "goal:accepted"
    };
    json!({"type":kind,"request_id":q["request_id"],"session_id":"a","operation":op,"result":{"goal":row}})
}

fn controls(row: Value) -> Deck {
    let (mut d, _) = ready();
    d.bind_origin("attach_demo");
    let requests = d.refresh_control_state();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["type"], "chat:execution:get");
    assert_eq!(requests[1]["type"], "goal:current:get");
    d.ingest(observed(&requests[0], "", queue(0, vec![])));
    d.ingest(reply(&requests[1], row));
    assert!(d.chats["a"].controls.ready() && d.chats["a"].goals.synced);
    d
}

fn active() -> Deck {
    let mut d = controls(Value::Null);
    let request = send(&mut d, "Initial");
    start(&mut d, &request);
    d
}

fn tick(d: &mut Deck) -> Value {
    let c = d.chats.get_mut("a").unwrap();
    c.controls
        .tick(
            "a",
            c.pending.as_ref(),
            Instant::now() + Duration::from_secs(9),
        )
        .unwrap()
}

fn instruct(d: &mut Deck) -> Value {
    d.chats.get_mut("a").unwrap().draft = "Keep this.".into();
    let cmd = d.turn_action(Action::Steer).unwrap();
    assert_eq!(cmd["type"], "chat");
    assert_eq!(cmd["delivery"], "steer");
    assert_eq!(cmd["admission_id"], "m");
    assert_eq!(cmd["ticket_id"], cmd["request_id"]);
    assert!(
        cmd["ticket_id"]
            .as_str()
            .unwrap()
            .starts_with("attach_demo.")
    );
    assert!(d.chats["a"].draft.is_empty());
    assert!(d.turn_action(Action::Pause).is_none());
    cmd
}

#[test]
fn missing_or_invalid_submission_origin_keeps_ordinary_chat_usable() {
    for origin in ["", "bad key", "a.b", &"a".repeat(60)] {
        let (mut d, _) = ready();
        d.bind_origin(origin);
        assert!(d.refresh_control_state().is_empty());
        let cmd = send(&mut d, "plain");
        assert!(!cmd["ticket_id"].as_str().unwrap().contains('.'));
        start(&mut d, &cmd);
        assert!(d.turn_action(Action::Pause).is_none());
        assert!(d.goal_action(GoalAction::Submit).is_none());
    }
}

#[test]
fn pause_is_scoped_to_the_run_and_newer_notifications_win() {
    let mut d = active();
    assert!(d.turn_action(Action::Resume).is_none());
    let cmd = d.turn_action(Action::Pause).unwrap();
    assert_eq!(cmd["type"], "chat:pause");
    let mut frame = json!({"type":"chat:pause_state","session_id":"a","run_id":"r",
        "admission_id":"m","request_id":cmd["request_id"],"state":"pausing","pause_revision":1,"accepted":true});
    for field in ["session_id", "run_id", "admission_id", "chat_id"] {
        let mut bad = frame.clone();
        bad[field] = "other".into();
        d.ingest(bad);
        assert_eq!(d.chats["a"].controls.pause, Pause::Running);
        assert!(d.chats["a"].controls.held());
    }
    d.ingest(frame.clone());
    assert_eq!(d.chats["a"].controls.pause, Pause::Pausing);
    let mut read = observed(&tick(&mut d), "admitted", queue(0, vec![]));
    read["pause"] = frame.clone();
    read["pause"]["pause_revision"] = 2.into();
    read["pause"]["state"] = "paused".into();
    d.ingest(read);
    d.ingest(frame.clone());
    assert_eq!(d.chats["a"].controls.pause, Pause::Paused);
    let resume = d.turn_action(Action::Resume).unwrap();
    assert_eq!(resume["type"], "chat:resume");
    frame["state"] = "running".into();
    frame["pause_revision"] = 3.into();
    frame["request_id"] = resume["request_id"].clone();
    d.ingest(frame.clone());
    assert_eq!(d.chats["a"].controls.pause, Pause::Running);
    d.ingest(json!({"type":"chat:runtime","id":"a",
        "runtime":{"active_run_id":"r","active_admission_id":"m","pause_state":"paused","pause_revision":4}}));
    assert_eq!(d.chats["a"].controls.pause, Pause::Paused);
    d.ingest(json!({"type":"done","session_id":"a","run_id":"r","text":"ok"}));
    assert_eq!(d.chats["a"].controls.pause, Pause::Running);
    assert!(d.turn_action(Action::Resume).is_none());
}

#[test]
fn rejected_or_unsent_input_restores_the_original_only_in_the_owner() {
    for unsent in [false, true] {
        let mut d = active();
        let cmd = instruct(&mut d);
        d.chats.get_mut("a").unwrap().draft = "Later.".into();
        let reply = json!({"type":"chat:queue_rejected","session_id":"a","ticket_id":cmd["ticket_id"],"request_id":cmd["request_id"]});
        for field in [
            "session_id",
            "request_id",
            "ticket_id",
            "run_id",
            "admission_id",
        ] {
            let mut bad = reply.clone();
            bad[field] = "other".into();
            d.ingest(bad);
            assert!(d.chats["a"].controls.held());
            assert_eq!(d.chats["a"].draft, "Later.");
        }
        navigate(&mut d, "b");
        if unsent {
            d.failed_send(&cmd)
        } else {
            d.ingest(reply.clone());
        }
        d.ingest(reply);
        assert_eq!(d.chats["a"].draft, "Keep this.\n\nLater.");
        assert!(d.chats["a"].controls.ready());
        assert!(d.chats["b"].draft.is_empty());
        assert_eq!(d.chats["a"].pending.as_ref().unwrap().run, "r");
    }
}

#[test]
fn queue_uses_monotonic_revisions_and_explicit_remove_or_continue() {
    let mut d = controls(Value::Null);
    let row = item("later", "parked");
    d.ingest(queue(4, vec![row.clone()]));
    let mut foreign = row.clone();
    foreign["chat_id"] = "b".into();
    for bad in [
        queue(2, vec![]),
        queue(4, vec![]),
        queue(5, vec![foreign]),
        queue(6, vec![row.clone(), row.clone()]),
    ] {
        d.ingest(bad);
        assert_eq!(d.chats["a"].controls.items.len(), 1);
    }
    let cmd = d.turn_action(Action::Remove("later".into())).unwrap();
    assert_eq!(cmd["expected_revision"], 4);
    assert_eq!(cmd["type"], "chat:queue:remove");
    assert!(d.turn_action(Action::Continue("later".into())).is_none());
    d.ingest(
        json!({"type":"chat:queue_result","operation":"remove","request_id":cmd["request_id"],
        "accepted":false,"session_id":"a","queue":queue(5,vec![row])}),
    );
    let cmd = d.turn_action(Action::Continue("later".into())).unwrap();
    assert_eq!(cmd["type"], "chat:queue:continue");
    assert_eq!(cmd["expected_revision"], 5);
    let reply = json!({"type":"chat:queue_result","operation":"continue","request_id":cmd["request_id"],
        "accepted":true,"session_id":"a","queue":queue(6,vec![])});
    let mut wrong = reply.clone();
    wrong["queue"]["session_id"] = "b".into();
    d.ingest(wrong);
    assert!(d.chats["a"].pending.is_none());
    d.ingest(reply.clone());
    start(&mut d, &cmd);
    d.ingest(reply);
    let turn = d.chats["a"].pending.as_ref().unwrap();
    assert_eq!((turn.ticket.as_str(), turn.run.as_str()), ("later", "r"));
    assert!(d.turn_action(Action::Continue("later".into())).is_none());
}

#[test]
fn interrupted_work_keeps_the_draft_and_checks_both_profiles_before_retrying() {
    for (code, input, instruction) in [
        (
            "legacy_transcript_commit_required",
            "Follow up",
            "“Review reply” then “Finish saving” if available",
        ),
        (
            "legacy_resume_requires_python",
            "continue",
            "can’t resume here",
        ),
    ] {
        let (mut deck, _) = ready();
        let sent = send(&mut deck, input);
        let mut reply = json!({
            "type":"chat:rejected", "session_id":"a", "ticket_id":"old",
            "error":code, "text":"Open this chat in the previous app."
        });
        assert!(deck.ingest(reply.clone()).is_empty());
        assert!(deck.current().unwrap().pending.is_some());
        assert!(deck.current().unwrap().notice.is_empty());
        deck.chats.get_mut("a").unwrap().draft = "Later draft".into();
        reply["ticket_id"] = sent["ticket_id"].clone();
        assert!(deck.ingest(reply.clone()).is_empty());
        assert!(deck.ingest(reply).is_empty());
        assert_eq!(deck.active, "a");
        let chat = deck.current().unwrap();
        assert!(chat.pending.is_none() && chat.lines.is_empty());
        assert_eq!(chat.draft, format!("{input}\n\nLater draft"));
        assert!(chat.notice.contains(instruction));
        assert!(!chat.notice.contains("Electron"));
        assert!(chat.notice.contains("trial changes"));
        assert!(chat.notice.contains("Keep both profiles"));
        assert!(chat.notice.contains("Compare history and check delivery"));
        assert!(!chat.notice.contains("Open this chat in the previous app"));
    }
}

#[test]
fn rejected_continuation_keeps_the_ticket_and_explains_the_next_step() {
    for (code, copy) in [
        (
            "paused_budget_exhausted",
            "waiting for usage from a child task",
        ),
        ("invalid_session_budget", "saved session budget is invalid"),
        ("catalog_update_required", "Update catalog"),
        ("catalog_repair_required", "Repair catalog"),
        ("transcript_commit_required", "previous reply"),
        ("legacy_transcript_commit_required", turns::LEGACY_SAVE),
        ("model_selection_required", "available model"),
        ("local_attachment_required", "Existing server"),
        ("ticket_not_available", "Check chat history"),
        ("private value", "queue changed"),
    ] {
        let mut d = controls(Value::Null);
        d.chats.get_mut("a").unwrap().draft = "Not queued".into();
        let snapshot = queue(4, vec![item("later", "parked")]);
        d.ingest(snapshot.clone());
        let cmd = d.turn_action(Action::Continue("later".into())).unwrap();
        let failure = json!({"type":"chat:queue_result","operation":"continue","request_id":cmd["request_id"],
          "accepted":false,"error":code,"session_id":"a","queue":null});
        for field in ["session_id", "request_id", "operation"] {
            let mut other = failure.clone();
            other[field] = "other".into();
            assert!(d.ingest(other).is_empty());
            assert!(d.chats["a"].controls.error.is_empty());
        }
        let reads = d.ingest(failure.clone());
        assert_eq!(reads.len(), 1);
        assert_eq!(reads[0]["type"], "chat:execution:get");
        assert!(d.ingest(observed(&reads[0], "", snapshot)).is_empty());
        assert!(d.ingest(failure).is_empty());
        let chat = &d.chats["a"];
        assert!(chat.controls.error.contains(copy), "{code}");
        assert_eq!(chat.draft, "Not queued");
        assert!(chat.pending.is_none());
        assert_eq!(chat.controls.items[0].ticket, "later");
        let remove = d.turn_action(Action::Remove("later".into())).unwrap();
        assert_eq!(remove["expected_revision"], 4);
        assert!(d.ingest(json!({"type":"chat:queue_result","operation":"remove","request_id":remove["request_id"],
             "accepted":false,"error":code,"session_id":"a","queue":queue(4,vec![item("later","parked")])})).is_empty());
        assert!(d.chats["a"].controls.error.contains("queue changed"));
    }
}

#[test]
fn a_budget_hold_keeps_the_parked_snapshot_without_another_request() {
    for code in ["paused_budget_exhausted", "invalid_session_budget"] {
        let mut d = controls(Value::Null);
        d.chats.get_mut("a").unwrap().draft = "Keep me".into();
        let snapshot = queue(7, vec![item("held", "parked")]);
        d.ingest(snapshot.clone());
        let cmd = d.turn_action(Action::Continue("held".into())).unwrap();
        d.chats.get_mut("a").unwrap().budget =
            budget::Budget::Checking("prior".into(), Instant::now() + Duration::from_secs(5));
        let refusal = json!({"type":"chat:queue_result","operation":"continue","session_id":"a",
            "request_id":cmd["request_id"],"accepted":false,"error":code,"queue":snapshot});
        assert!(d.ingest(refusal).is_empty());
        let chat = &d.chats["a"];
        assert!(chat.controls.error.contains("session budget"));
        assert_eq!(chat.budget, budget::Budget::Stale);
        assert_eq!(chat.draft, "Keep me");
        assert!(chat.pending.is_none());
        assert_eq!(chat.controls.items[0].ticket, "held");
        assert_eq!(chat.controls.items[0].state, "parked");
        let remove = d.turn_action(Action::Remove("held".into())).unwrap();
        assert_eq!(remove["expected_revision"], 7);
    }
}

#[test]
fn queued_input_is_delivered_once_and_session_hydration_keeps_the_active_run() {
    let mut d = active();
    let cmd = instruct(&mut d);
    let ticket = cmd["ticket_id"].as_str().unwrap();
    let mut queued = json!({"type":"chat:queued","ticket_id":ticket,"session_id":"a",
        "run_id":"r","admission_id":"m","request_id":"wrong","queue":queue(1,vec![item(ticket,"queued")])});
    d.ingest(queued.clone());
    assert!(d.chats["a"].controls.held());
    queued["request_id"] = ticket.into();
    d.ingest(queued);
    assert!(d.chats["a"].controls.ready());
    let mut progress = json!({"type":"chat:queue_progress","state":"delivered","id":ticket,"session_id":"a",
        "run_id":"r","admission_id":"m","queue":queue(2,vec![]),"input":item(ticket,"running")});
    progress["input"]["chat_id"] = "b".into();
    assert!(d.ingest(progress.clone()).is_empty());
    assert_eq!(d.chats["a"].controls.items.len(), 1);
    progress["input"]["chat_id"] = "a".into();
    assert_eq!(
        d.ingest(progress.clone()),
        [json!({"type":"chat:session:get","id":"a"})]
    );
    d.ingest(json!({"type":"token","session_id":"a","run_id":"r","token":"next"}));
    assert!(d.ingest(progress).is_empty());
    let mut snap = session("a");
    snap["session"]["runtime"] = json!({"active_run_id":"r","active_admission_id":"m"});
    snap["session"]["messages"] = json!([{"role":"assistant","run_id":"r","text":"earlier"},
        {"role":"user","ticket_id":ticket,"text":"Keep this."}]);
    d.ingest(snap);
    assert!(d.chats["a"].controls.items.is_empty());
    assert_eq!(d.chats["a"].pending.as_ref().unwrap().reply, "next");
}

#[test]
fn an_uncertain_instruction_is_reconciled_read_only_even_after_reconnect() {
    for outcome in ["absent", "queued", "admitted", "settled"] {
        let mut d = active();
        let cmd = instruct(&mut d);
        let timed_out = tick(&mut d);
        assert_eq!(timed_out["type"], "chat:execution:get");
        assert_eq!(timed_out["ticket_id"], cmd["ticket_id"]);
        assert!(d.turn_action(Action::FollowUp).is_none());
        d.offline();
        d.bind_origin("attach_next");
        d.online(2);
        let mut snap = session("a");
        snap["session"]["runtime"] = json!({"active_run_id":"r","active_admission_id":"m"});
        let queries = d.ingest(snap);
        assert!(!queries.iter().any(|q| q["type"] == "chat"));
        let query = queries
            .iter()
            .find(|q| q["type"] == "chat:execution:get")
            .unwrap();
        assert_eq!(query["ticket_id"], cmd["ticket_id"]);
        assert_ne!(query["request_id"], timed_out["request_id"]);
        d.ingest(observed(&timed_out, "absent", queue(2, vec![])));
        assert!(d.chats["a"].draft.is_empty());
        assert!(
            d.ingest(observed(query, "unknown", queue(1, vec![])))
                .is_empty()
        );
        assert!(d.chats["a"].controls.held());
        let query = tick(&mut d);
        let answer = observed(&query, outcome, queue(2, vec![]));
        assert!(d.ingest(answer).is_empty());
        assert!(d.chats["a"].controls.ready());
        assert_eq!(
            d.chats["a"].draft,
            if outcome == "absent" {
                "Keep this."
            } else {
                ""
            }
        );
    }
}

#[test]
fn a_stale_queue_read_cannot_restore_drafts_or_drop_follow_up_checks() {
    let mut d = active();
    let cmd = instruct(&mut d);
    let q = tick(&mut d);
    d.ingest(queue(4, vec![item("external", "queued")]));
    d.ingest(observed(&q, "absent", queue(3, vec![])));
    assert!(d.chats["a"].draft.is_empty());
    assert!(d.chats["a"].controls.held());
    let next = tick(&mut d);
    assert_eq!(next["ticket_id"], cmd["ticket_id"]);
    d.ingest(observed(&next, "queued", queue(5, vec![])));
    assert!(d.chats["a"].controls.ready());
    assert!(d.chats["a"].draft.is_empty());
}

#[test]
fn a_host_error_is_not_a_pre_send_failure() {
    let mut d = active();
    let cmd = instruct(&mut d);
    let queries = d.ingest(json!({"type":"error","session_id":"a","request_id":cmd["request_id"]}));
    assert_eq!(queries.len(), 1);
    assert_eq!(queries[0]["type"], "chat:execution:get");
    assert!(d.chats["a"].draft.is_empty());
    assert!(d.chats["a"].controls.held());
    d.ingest(observed(&queries[0], "queued", queue(1, vec![])));
    assert!(d.chats["a"].controls.ready());
    assert!(d.chats["a"].pending.is_some());
}

#[test]
fn starting_a_goal_requires_idle_chat_valid_budget_and_matching_receipts() {
    let mut d = controls(Value::Null);
    assert!(d.goal_action(GoalAction::Submit).is_none());
    d.chats.get_mut("a").unwrap().goals.objective = "Find 3 items.".into();
    for budget in ["3.5", "0", "-1", "9223372036854775808"] {
        d.chats.get_mut("a").unwrap().goals.budget = budget.into();
        assert!(d.goal_action(GoalAction::Submit).is_none());
    }
    d.chats.get_mut("a").unwrap().goals.budget = "200".into();
    d.ingest(queue(2, vec![item("other", "parked")]));
    assert!(d.goal_action(GoalAction::Submit).is_none());
    d.ingest(queue(3, vec![]));
    let submit = d.goal_action(GoalAction::Submit).unwrap();
    assert_eq!(submit["type"], "goal:submit");
    assert_eq!(submit["objective"], "Find 3 items.");
    assert_eq!(submit["token_budget"], 200);
    assert!(d.goal_action(GoalAction::Submit).is_none());
    let answer = reply(&submit, goal(1, "active"));
    let mut wrong = answer.clone();
    wrong["result"]["goal"]["session_id"] = "b".into();
    d.ingest(wrong);
    for field in ["session_id", "request_id", "operation"] {
        let mut bad = answer.clone();
        bad[field] = "wrong".into();
        d.ingest(bad);
    }
    assert!(d.chats["a"].goals.writing());
    assert!(d.chats["a"].goals.current.is_none());
    d.ingest(answer);
    let updated = &d.chats["a"].goals;
    assert!(updated.synced && !updated.waiting());
    assert_eq!(updated.current.as_ref().unwrap().status, Status::Active);
    assert!(updated.objective.is_empty());
}

#[test]
fn session_budget_refusals_preserve_goals_and_drafts_without_replay() {
    for (code, text) in [
        ("paused_budget_exhausted", "session budget is on hold"),
        ("invalid_session_budget", "saved session budget is invalid"),
    ] {
        for action in [
            GoalAction::Submit,
            GoalAction::Replace,
            GoalAction::Edit,
            GoalAction::Resume,
        ] {
            let new = action == GoalAction::Submit;
            let mut d = controls(if new { Value::Null } else { goal(3, "paused") });
            let chat = d.chats.get_mut("a").unwrap();
            chat.budget = budget::Budget::Recorded(budget::Status::Clear, vec![]);
            chat.draft = "Unsent text".into();
            if matches!(action, GoalAction::Replace | GoalAction::Edit) {
                chat.goals.begin(action);
            }
            chat.goals.objective = "Keep this objective".into();
            chat.goals.budget = "900".into();
            let request = d.goal_action(action).unwrap();
            let mut rejection = reply(&request, Value::Null);
            rejection["type"] = "goal:rejected".into();
            rejection["reason_code"] = code.into();
            rejection["error"] = "untrusted".into();
            for field in ["session_id", "request_id", "operation"] {
                let mut stale = rejection.clone();
                stale[field] = "other".into();
                assert!(d.ingest(stale).is_empty());
                assert!(d.chats["a"].goals.writing());
                assert!(matches!(d.chats["a"].budget, budget::Budget::Recorded(..)));
            }
            assert!(d.ingest(rejection.clone()).is_empty());
            assert!(d.ingest(rejection).is_empty());
            let chat = &d.chats["a"];
            assert_eq!(chat.draft, "Unsent text");
            assert_eq!(chat.budget, budget::Budget::Stale);
            assert_eq!(chat.goals.objective, "Keep this objective");
            assert_eq!(chat.goals.budget, "900");
            assert!(chat.goals.error.contains(text));
            assert!(!chat.goals.error.contains("untrusted"));
            assert!(!chat.goals.waiting() && chat.pending.is_none());
            let status = chat.goals.current.as_ref().map(|g| g.status);
            assert_eq!(status, (!new).then_some(Status::Paused));
        }
    }
}

#[test]
fn changes_use_exact_goal_and_version_and_expire_open_confirmations() {
    let mut d = controls(goal(1, "active"));
    let pause = d.goal_action(GoalAction::Pause).unwrap();
    assert_eq!(pause["expected_version"], 1);
    assert_eq!(pause["action"], "pause");
    assert_eq!(pause["goal_id"], "g");
    d.ingest(reply(&pause, goal(2, "paused")));
    let resume = d.goal_action(GoalAction::Resume).unwrap();
    assert_eq!(resume["expected_version"], 2);
    d.ingest(reply(&resume, goal(3, "active")));
    let update = |version, status| json!({"type":"goal:updated","session_id":"a","goal":goal(version,status)});
    d.ingest(update(2, "paused"));
    assert_eq!(
        d.chats["a"].goals.current.as_ref().unwrap().status,
        Status::Active
    );
    assert!(d.goal_action(GoalAction::Clear).is_none());
    d.chats.get_mut("a").unwrap().goals.begin(GoalAction::Clear);
    d.ingest(update(4, "budget_limited"));
    assert!(d.chats["a"].goals.editor.is_none());
    assert!(d.goal_action(GoalAction::Clear).is_none());
    assert!(d.goal_action(GoalAction::Resume).is_none());
    d.chats.get_mut("a").unwrap().goals.begin(GoalAction::Edit);
    d.chats.get_mut("a").unwrap().goals.objective = "New text".into();
    let edit = d.goal_action(GoalAction::Edit).unwrap();
    assert_eq!(edit["objective"], "New text");
    assert_eq!(edit["expected_version"], 4);
    let mut updated = goal(5, "paused");
    updated["objective"] = "New text".into();
    d.ingest(reply(&edit, updated));
    let goals = &mut d.chats.get_mut("a").unwrap().goals;
    goals.begin(GoalAction::Replace);
    goals.objective = "One more".into();
    let replace = d.goal_action(GoalAction::Replace).unwrap();
    assert_eq!(replace["replace"], true);
    assert_eq!(replace["expected_goal_id"], "g");
    let mut new = goal(1, "active");
    new["goal_id"] = "new".into();
    new["objective"] = "One more".into();
    d.ingest(reply(&replace, new));
    d.chats.get_mut("a").unwrap().goals.begin(GoalAction::Clear);
    let clear = d.goal_action(GoalAction::Clear).unwrap();
    assert_eq!(clear["goal_id"], "new");
    d.ingest(reply(&clear, Value::Null));
    assert!(d.chats["a"].goals.current.is_none());
}

#[test]
fn goal_timeout_only_reads_current_state_and_old_receipts_cannot_replace_it() {
    let mut d = controls(goal(3, "active"));
    let pause = d.goal_action(GoalAction::Pause).unwrap();
    let query = d
        .chats
        .get_mut("a")
        .unwrap()
        .goals
        .expire("a", Instant::now() + Duration::from_secs(11))
        .unwrap();
    assert_eq!(query["type"], "goal:current:get");
    d.ingest(reply(&pause, goal(4, "paused")));
    assert!(d.chats["a"].goals.waiting());
    d.ingest(reply(&query, goal(5, "complete")));
    assert_eq!(
        d.chats["a"].goals.current.as_ref().unwrap().status,
        Status::Complete
    );
    d.chats
        .get_mut("a")
        .unwrap()
        .goals
        .begin(GoalAction::Replace);
    d.offline();
    assert!(d.chats["a"].goals.editor.is_none());
    assert!(d.goal_action(GoalAction::Replace).is_none());
}

#[test]
fn active_goal_adopts_only_its_own_started_run_without_replaying_it() {
    let mut d = controls(goal(1, "active"));
    let start = json!({"type":"start","session_id":"a","ticket_id":"goal-demo",
        "run_id":"g-run","admission_id":"a-run"});
    for field in ["ticket_id", "admission_id", "run_id"] {
        let mut wrong = start.clone();
        wrong[field] = "".into();
        assert!(d.ingest(wrong).is_empty());
        assert!(d.chats["a"].pending.is_none());
    }
    assert_eq!(
        d.ingest(start.clone()),
        [json!({"type":"chat:session:get","id":"a"})]
    );
    assert!(d.goal_action(GoalAction::Clear).is_none());
    assert!(d.goal_action(GoalAction::Pause).is_some());
    d.ingest(json!({"type":"done","session_id":"a","run_id":"g-run","text":"ok"}));
    d.ingest(json!({"type":"run:settled","session_id":"a","run_id":"g-run"}));
    assert!(d.ingest(start).is_empty());
    assert!(d.chats["a"].pending.is_none());
}

#[test]
fn unresolved_input_can_be_explicitly_recovered_without_a_second_submission() {
    let mut d = active();
    instruct(&mut d);
    let read = tick(&mut d);
    let c = d.chats.get_mut("a").unwrap();
    c.controls.restore_uncertain(&mut c.draft);
    assert!(c.draft.is_empty());
    assert!(
        d.ingest(observed(&read, "unknown", queue(1, vec![])))
            .is_empty()
    );
    let c = d.chats.get_mut("a").unwrap();
    assert!(c.controls.uncertain());
    c.controls.restore_uncertain(&mut c.draft);
    assert!(c.controls.ready());
    assert_eq!(c.draft, "Keep this.");
    assert!(c.controls.error.contains("previous delivery"));
    assert!(d.submit().is_none());
}

#[test]
fn completed_goals_cannot_be_edited_or_restarted_by_late_events() {
    let mut d = controls(goal(9, "complete"));
    d.chats.get_mut("a").unwrap().goals.begin(GoalAction::Edit);
    assert!(d.chats["a"].goals.editor.is_none());
    assert!(d.goal_action(GoalAction::Edit).is_none());
    d.ingest(
        json!({"type":"start","session_id":"a","ticket_id":"goal-late",
        "run_id":"old","admission_id":"past"}),
    );
    assert!(d.chats["a"].pending.is_none());
}

#[test]
fn goal_shortcut_has_a_word_boundary_and_never_submits_an_ordinary_turn() {
    use crate::goals::shortcut;
    for line in ["/goals", "/goal.txt", "a /goal b", "/Goal x", "/goal/one"] {
        assert!(shortcut(line).is_none());
    }
    assert_eq!(shortcut(" /goal   "), Some(""));
    let mut d = controls(Value::Null);
    let raw = "  /goal\n Find 3 items.  ";
    d.chats.get_mut("a").unwrap().draft = raw.into();
    let q = d.submit().unwrap();
    assert_eq!(q["type"], "goal:submit");
    assert_eq!(q["session_id"], "a");
    assert_eq!(q["objective"], "Find 3 items.");
    assert!(q.get("token_budget").is_none() && q.get("replace").is_none());
    assert!(d.submit().is_none());
    let mut wrong = reply(&q, goal(1, "active"));
    wrong["result"]["goal"]["objective"] = "different".into();
    d.ingest(wrong);
    assert_eq!(d.chats["a"].draft, raw);
    assert!(d.chats["a"].goals.waiting() && d.chats["a"].pending.is_none());
    d.ingest(reply(&q, goal(1, "active")));
    assert!(d.chats["a"].draft.is_empty());
    assert!(d.chats["a"].goals.current.is_some());
}

#[test]
fn goal_shortcut_keeps_edited_or_unconfirmed_drafts_and_checks_replacement() {
    let mut d = controls(goal(1, "paused"));
    let raw = "/goal Objective";
    d.chats.get_mut("a").unwrap().draft = raw.into();
    assert!(d.submit().is_none());
    assert_eq!(d.chats["a"].goals.editor, Some(GoalAction::Replace));
    let q = d.goal_action(GoalAction::Replace).unwrap();
    assert_eq!(q["expected_goal_id"], "g");
    assert_eq!(q["replace"], true);
    d.failed_send(&q);
    assert_eq!(d.chats["a"].draft, raw);
    assert!(d.submit().is_none());

    let mut d = controls(Value::Null);
    let chat = d.chats.get_mut("a").unwrap();
    chat.draft = "/goal".into();
    assert!(d.submit().is_none());
    let chat = d.chats.get_mut("a").unwrap();
    assert!(chat.goals.objective.is_empty());
    chat.goals.objective = "Find 3 items.".into();
    let q = d.goal_action(GoalAction::Submit).unwrap();
    let chat = d.chats.get_mut("a").unwrap();
    chat.goals.draft_edited();
    chat.draft = "new draft".into();
    d.ingest(reply(&q, goal(1, "active")));
    assert_eq!(d.chats["a"].draft, "new draft");
}

#[test]
fn goal_shortcut_is_never_steering_and_rejects_busy_unsupported_or_oversize() {
    let mut d = active();
    d.chats.get_mut("a").unwrap().draft = "/goal hello".into();
    assert!(d.turn_action(Action::Steer).is_none());
    assert!(d.turn_action(Action::FollowUp).is_none());
    assert!(d.submit().is_none());
    assert_eq!(d.chats["a"].draft, "/goal hello");
    let (mut d, _) = ready();
    d.chats.get_mut("a").unwrap().draft = "/goal hello".into();
    assert!(d.submit().is_none());
    let mut d = controls(Value::Null);
    d.chats.get_mut("a").unwrap().draft = format!("/goal {}", "界".repeat(32_001));
    assert!(d.submit().is_none());
    assert!(d.chats["a"].notice.contains("32,000"));
    d.chats.get_mut("a").unwrap().draft = "/goal x".into();
    d.ingest(queue(1, vec![item("pending", "parked")]));
    assert!(d.submit().is_none());
    assert_eq!(d.chats["a"].draft, "/goal x");
}

#[test]
fn goal_shortcut_replacement_clears_only_on_the_reviewed_acknowledgement() {
    let mut d = controls(goal(1, "paused"));
    let raw = "/goal Find 3 items.";
    d.chats.get_mut("a").unwrap().draft = raw.into();
    assert!(d.submit().is_none());
    let q = d.goal_action(GoalAction::Replace).unwrap();
    let mut replacement = goal(1, "active");
    replacement["goal_id"] = "new".into();
    replacement["request_id"] = "different".into();
    d.ingest(reply(&q, replacement.clone()));
    assert_eq!(d.chats["a"].draft, raw);
    replacement["request_id"] = q["request_id"].clone();
    d.ingest(reply(&q, replacement));
    assert_eq!(d.chats["a"].draft, "");
    assert_eq!(
        d.chats["a"].goals.current.as_ref().unwrap().status,
        Status::Active
    );

    let mut d = controls(goal(1, "paused"));
    d.chats.get_mut("a").unwrap().draft = raw.into();
    assert!(d.submit().is_none());
    d.ingest(json!({"type":"goal:updated","session_id":"a","goal":goal(2,"paused")}));
    assert!(d.goal_action(GoalAction::Replace).is_none());
    assert_eq!(d.chats["a"].draft, raw);
}

#[test]
fn a_detached_write_must_match_the_live_intent_origin_owner_and_epoch() {
    for action in [
        Action::Steer,
        Action::FollowUp,
        Action::Pause,
        Action::Resume,
    ] {
        let mut d = active();
        if matches!(action, Action::Resume) {
            d.ingest(json!({"type":"chat:pause_state","session_id":"a","run_id":"r","admission_id":"m","state":"paused","pause_revision":1}));
        }
        d.chats.get_mut("a").unwrap().draft = "  Keep this  ".into();
        let cmd = d.turn_action(action).unwrap();
        assert!(d.permits_window_turn(&cmd));
        for field in [
            "session_id",
            "chat_id",
            "run_id",
            "admission_id",
            "request_id",
            "ticket_id",
            "type",
            "delivery",
            "text",
            "client_id",
            "attachments",
            "resume",
        ] {
            let mut changed = cmd.clone();
            changed[field] = if field == "type" {
                "cancel"
            } else {
                "different"
            }
            .into();
            assert!(!d.permits_window_turn(&changed), "{field}");
        }
        d.epoch += 1;
        assert!(!d.permits_window_turn(&cmd));
        d.epoch -= 1;
        d.bind_origin("next");
        assert!(!d.permits_window_turn(&cmd));
        d.bind_origin("");
        assert!(!d.permits_window_turn(&cmd));
        d.bind_origin("attach_demo");
        let cancel = d.cancel().unwrap();
        assert!(!d.permits_window_turn(&cmd));
        assert!(d.permits_window_turn(&cancel));
        let mut bad = cancel.clone();
        bad["admission_id"] = "old".into();
        assert!(!d.permits_window_turn(&bad));
        d.offline();
        assert!(!d.permits_window_turn(&cancel));
    }
}

#[test]
fn detached_queue_changes_require_the_same_ticket_and_snapshot() {
    for action in [
        Action::Remove("later".into()),
        Action::Continue("later".into()),
    ] {
        let mut d = controls(Value::Null);
        d.ingest(queue(3, vec![item("later", "parked")]));
        let cmd = d.turn_action(action).unwrap();
        assert!(d.permits_window_turn(&cmd));
        for field in [
            "expected_revision",
            "session_id",
            "request_id",
            "ticket_id",
            "type",
            "text",
        ] {
            let mut changed = cmd.clone();
            changed[field] = if field == "type" {
                "chat:resume"
            } else {
                "wrong"
            }
            .into();
            assert!(!d.permits_window_turn(&changed), "{field}");
        }
        d.ingest(queue(4, vec![item("later", "parked")]));
        assert!(!d.permits_window_turn(&cmd));
        let mut stale = cmd.clone();
        stale["expected_revision"] = 4.into();
        assert!(!d.permits_window_turn(&stale));
        let read = tick(&mut d);
        assert!(d.permits_window_turn(&read));
        let mut bad = read.clone();
        bad["ticket_id"] = "another".into();
        assert!(!d.permits_window_turn(&bad));
        d.ingest(observed(
            &read,
            "queued",
            queue(4, vec![item("later", "parked")]),
        ));
        assert!(!d.permits_window_turn(&read));
        assert!(d.chats["a"].controls.ready());
    }
}

#[test]
fn a_missing_continue_receipt_checks_the_parked_ticket_and_never_replays_it() {
    for held in [false, true] {
        let mut d = controls(Value::Null);
        d.ingest(queue(1, vec![item("later", "parked")]));
        d.chats.get_mut("a").unwrap().draft = "Separate draft".into();
        let cmd = d.turn_action(Action::Continue("later".into())).unwrap();
        let read = tick(&mut d);
        assert_eq!(read["type"], "chat:execution:get");
        assert_eq!(read["ticket_id"], "later");
        assert!(d.permits_window_turn(&read));
        assert!(!d.permits_window_turn(&cmd));
        assert!(d.turn_action(Action::Continue("later".into())).is_none());
        assert!(d.submit().is_none());
        let mut wrong = observed(&read, "settled", queue(4, vec![]));
        wrong["ticket_id"] = "other".into();
        assert!(d.ingest(wrong).is_empty());
        assert!(d.chats["a"].controls.resuming());
        let after = if held {
            observed(&read, "queued", queue(1, vec![item("later", "parked")]))
        } else {
            observed(&read, "settled", queue(5, vec![]))
        };
        let follow = d.ingest(after);
        if held {
            assert!(follow.is_empty());
            assert!(d.chats["a"].controls.error.contains("hold"));
        } else {
            assert_eq!(follow, [json!({"type":"chat:session:get","id":"a"})]);
        }
        assert!(d.chats["a"].controls.ready());
        assert_eq!(d.chats["a"].draft, "Separate draft");
        assert_eq!(d.chats["a"].controls.items.len(), usize::from(held));
    }
}
