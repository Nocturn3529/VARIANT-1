use super::*;

use crate::deck::{PendingTurn, Summary};

fn ready() -> Deck {
    let mut d = Deck::default();
    d.online(1);
    d.active = "a".into();
    d.sessions.push(Summary {
        id: "a".into(),
        ..Default::default()
    });
    d.chats.entry("a".into()).or_default().loaded = true;
    d
}
fn turn() -> Deck {
    let mut d = ready();
    d.chats.get_mut("a").unwrap().pending = Some(PendingTurn {
        admission: "admit".into(),
        run: "run".into(),
        ticket: "ticket".into(),
        ..Default::default()
    });
    d
}

fn prompt() -> Value {
    json!({"type":"browser:state","chat_id":"a","run_id":"run","admission_id":"admit",
        "pending_operation_id":"op","selection_source":"default","selection":{"mode":"cloud"},
        "state":"selection_required","revision":0,"actions":["select_profile","cancel"]})
}
fn saved(cmd: &Value) -> Value {
    json!({"type":"browser:selection:result","request_id":cmd["request_id"],
        "chat_id":"a","ok":true,"scope":"chat","revision":1,"selection":{"mode":"embedded"}})
}

fn updated(cmd: &Value) -> Value {
    let mut ready = prompt();
    ready["request_id"] = cmd["request_id"].clone();
    ready["selection_source"] = "chat".into();
    ready["selection"]["mode"] = "embedded".into();
    ready["revision"] = 1.into();
    ready["actions"] = json!(["retry", "cancel"]);
    ready
}
fn choose(now: Instant) -> (Preferences, Deck, Value) {
    let mut p = Preferences::default();
    let d = turn();
    assert!(p.receive(&d, &prompt(), now).is_none());
    assert_eq!(p.prompt(), Some(Action::Choose));
    assert!(p.decide(&d, Action::Retry, now).is_none());
    let cmd = p.decide(&d, Action::Choose, now).unwrap();
    assert_eq!(cmd["type"], "browser:selection:set");
    assert_eq!(cmd["chat_id"], "a");
    assert_eq!(cmd["scope"], "chat");
    assert_eq!(cmd["expected_revision"], 0);
    assert_eq!(cmd["selection"], json!({"mode":"embedded"}));
    assert!(p.decide(&d, Action::Choose, now).is_none());
    (p, d, cmd)
}

#[test]
fn save_requires_a_matching_state_and_explicit_retry_without_replay() {
    let now = Instant::now();
    let (mut p, d, cmd) = choose(now);
    let read = p.receive(&d, &saved(&cmd), now).unwrap();
    assert_eq!(read["type"], "browser:state:get");
    assert_eq!(read["chat_id"], "a");
    assert!(p.decide(&d, Action::Retry, now).is_none());
    assert!(p.receive(&d, &updated(&read), now).is_none());
    assert!(p.receive(&d, &prompt(), now).is_none());
    assert_eq!(p.prompt(), Some(Action::Retry));
    let retry = p.decide(&d, Action::Retry, now).unwrap();
    assert_eq!(retry["type"], "browser:resolve");
    assert_eq!(retry["operation_id"], "op");
    assert_eq!(retry["action"], "retry");
    assert_eq!(retry["chat_id"], "a");
    assert!(p.decide(&d, Action::Retry, now).is_none());
    p.sync(&d, now + Duration::from_secs(15));
    assert_eq!(p.notice, Some(LOST));
    p.receive(&d, &prompt(), now);
    assert!(p.prompt().is_none());
    assert!(p.decide(&d, Action::Retry, now).is_none());
}

#[test]
fn prompts_are_bound_to_an_active_local_turn_and_cancellation_never_changes_selection() {
    let now = Instant::now();
    let mut p = Preferences::default();
    let d = turn();
    for key in [
        "chat_id",
        "run_id",
        "admission_id",
        "selection_source",
        "state",
        "type",
        "actions",
        "revision",
        "request_id",
    ] {
        let mut incoming = prompt();
        incoming[key] = "unrelated".into();
        p.receive(&d, &incoming, now);
        assert!(p.prompt().is_none());
    }
    for key in ["run_id", "admission_id", "ticket"] {
        let mut d = turn();
        let turn = d.chats.get_mut("a").unwrap().pending.as_mut().unwrap();
        match key {
            "run_id" => turn.run.clear(),
            "admission_id" => turn.admission.clear(),
            _ => turn.ticket.clear(),
        }
        p.receive(&d, &prompt(), now);
        assert!(p.prompt().is_none());
    }
    p.receive(&d, &prompt(), now);
    assert!(p.select(&d, Scope::Default, now).is_none());
    assert!(p.select(&d, Scope::Chat, now).is_none());
    assert!(p.refresh(&d, now).is_none());
    let cmd = p.decide(&d, Action::Cancel, now).unwrap();
    assert_eq!(cmd["action"], "cancel");
    assert_eq!(cmd["operation_id"], "op");
    assert!(cmd.get("selection").is_none());
    let ok = json!({"type":"browser:resolve:result","operation_id":"op","request_id":cmd["request_id"],"ok":true,"chat_id":"a"});
    assert!(p.receive(&d, &ok, now).is_none());
    p.receive(&d, &prompt(), now);
    assert!(p.prompt().is_none() && !p.busy() && p.error.is_empty());
}

#[test]
fn stale_choice_or_wrong_run_cannot_enable_retry() {
    let now = Instant::now();
    for key in [
        "chat_id",
        "run_id",
        "admission_id",
        "pending_operation_id",
        "revision",
        "actions",
        "selection_source",
        "request_id",
    ] {
        let (mut p, d, cmd) = choose(now);
        let read = p.receive(&d, &saved(&cmd), now).unwrap();
        let mut changed = updated(&read);
        changed[key] = match key {
            "actions" => json!(["retry"]),
            "selection_source" => "default".into(),
            "revision" => 2.into(),
            _ => "other".into(),
        };
        p.receive(&d, &changed, now);
        assert!(p.decide(&d, Action::Retry, now).is_none());
        assert_ne!(p.prompt(), Some(Action::Retry));
    }
}

#[test]
fn lost_save_stale_revision_and_wrong_source_never_retry_a_command() {
    let now = Instant::now();
    for lost in [true, false] {
        let (mut p, d, cmd) = choose(now);
        if lost {
            p.sync(&d, now + Duration::from_secs(15));
        } else {
            let mut stale = saved(&cmd);
            stale["ok"] = false.into();
            stale["error"] = json!({"code":"revision_conflict","message":"sensitive"});
            p.receive(&d, &stale, now);
        }
        assert!(!p.error.contains("sensitive"));
        assert!(p.receive(&d, &saved(&cmd), now).is_none());
        assert_eq!(p.prompt(), Some(Action::Refresh));
        let check = p.decide(&d, Action::Refresh, now).unwrap();
        assert_eq!(check["type"], "browser:state:get");
        p.receive(&d, &updated(&check), now);
        assert!(p.decide(&d, Action::Retry, now).is_none());
        let cancel = p.decide(&d, Action::Cancel, now).unwrap();
        assert_eq!(cancel["action"], "cancel");
        assert!(p.failed(&cancel));
        assert_eq!(p.notice, Some(LOST));
        assert!(p.prompt().is_none());
    }
}

#[test]
fn navigation_or_interruption_expires_the_original_decision() {
    let now = Instant::now();
    for key in [
        "delete",
        "switch",
        "run",
        "admission",
        "stop",
        "offline",
        "timeout",
        "done",
    ] {
        let (mut p, mut d, cmd) = choose(now);
        let req = p.receive(&d, &saved(&cmd), now).unwrap();
        p.receive(&d, &updated(&req), now);
        assert_eq!(p.prompt(), Some(Action::Retry));
        let c = d.chats.get_mut("a").unwrap();
        match key {
            "delete" => d.sessions.clear(),
            "run" => c.pending.as_mut().unwrap().run = "later".into(),
            "admission" => c.pending.as_mut().unwrap().admission = "other".into(),
            "stop" => c.pending.as_mut().unwrap().stopping = true,
            "done" => c.pending = None,
            "offline" => d.offline(),
            "switch" => {
                d.navigate(Some("b"));
            }
            _ => p.sync(&d, now + Duration::from_secs(120)),
        }
        assert!(p.decide(&d, Action::Retry, now).is_none());
        assert!(p.prompt().is_none());
        assert!(p.decide(&d, Action::Cancel, now).is_none());
    }
}

fn settings(p: &mut Preferences, d: &Deck, now: Instant) {
    let req = p.refresh(d, now).unwrap();
    assert_eq!(req["type"], "browser:settings:get");
    assert!(req.get("chat_id").is_none());
    let msg = json!({"type":"browser:settings","request_id":req["request_id"],"default":{
        "revision":7,"selection":{"mode":"managed"}}});
    let read = p.receive(d, &msg, now).unwrap();
    assert_eq!(read["type"], "browser:state:get");
    assert_eq!(read["chat_id"], "a");
    let mut status = prompt();
    status["request_id"] = read["request_id"].clone();
    status["pending_operation_id"] = Value::Null;
    status["actions"] = json!(["select_profile"]);
    p.receive(d, &status, now);
    assert!(p.prompt().is_none() && !p.busy());
    assert!(p.current.as_ref().unwrap().inherited);
}
#[test]
fn settings_use_distinct_revisions_and_default_requires_confirmation() {
    let now = Instant::now();
    let mut p = Preferences::default();
    let d = ready();
    settings(&mut p, &d, now);
    assert!(p.select(&d, Scope::Default, now).is_none());
    let cmd = p.select(&d, Scope::Chat, now).unwrap();
    assert_eq!(cmd["expected_revision"], 0);
    assert_eq!(cmd["chat_id"], "a");
    assert!(p.select(&d, Scope::Chat, now).is_none());
    let mut other = saved(&cmd);
    other["chat_id"] = "b".into();
    assert!(p.receive(&d, &other, now).is_none());
    assert!(p.busy());
    let read = p.receive(&d, &saved(&cmd), now).unwrap();
    let idle = json!({"type":"browser:state","chat_id":"a","request_id":read["request_id"],
      "state":"idle","selection":{"mode":"embedded"},"selection_source":"chat","revision":1});
    p.receive(&d, &idle, now);
    assert!(p.prompt().is_none());
    assert!(p.select(&d, Scope::Chat, now).is_none());
    p.confirm_default = true;
    let cmd = p.select(&d, Scope::Default, now).unwrap();
    assert!(cmd.get("chat_id").is_none());
    assert_eq!(cmd["expected_revision"], 7);
    assert_eq!(cmd["scope"], "default");
    assert!(!p.confirm_default);
    let result = json!({"type":"browser:selection:result","request_id":cmd["request_id"],
        "scope":"default","ok":true,"chat_id":"","selection":{"mode":"embedded"},"revision":8});
    let refresh = p.receive(&d, &result, now).unwrap();
    assert_eq!(refresh["type"], "browser:settings:get");
}

#[test]
fn recordings_list_only_scoped_names_and_sizes_and_never_open_unverified_paths() {
    let now = Instant::now();
    let mut p = Preferences::default();
    let mut d = ready();
    let query = p.recordings(&d, now).unwrap();
    assert_eq!(query["chat_id"], "a");
    let mut msg = json!({"type":"browser:recordings","request_id":query["request_id"],"chat_id":"b",
        "items":[{"complete":true,"name":"東京.webm","bytes":3,"path":"private"},{"complete":false,"name":"pending.webm","bytes":2}]});
    p.receive(&d, &msg, now);
    assert!(p.recordings.is_none() && p.busy());
    msg["chat_id"] = "a".into();
    p.receive(&d, &msg, now);
    let rows = p.recordings.as_ref().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].name, "東京.webm");
    assert_eq!(rows[0].bytes, 3);
    assert!(rows[0].complete && !rows[0].playable());
    assert!(!rows[1].complete && !rows[1].playable());
    msg["items"][0]["name"] = "../unexpected.webm".into();
    assert!(recordings(&msg).is_none());
    d.active = "b".into();
    p.sync(&d, now);
    assert!(p.recordings.is_none());
}

fn catalog(cmd: &Value, enabled: bool) -> Value {
    let modes = if enabled {
        json!(["embedded", "managed"])
    } else {
        json!(["embedded"])
    };
    json!({"type":"browser:settings","request_id":cmd["request_id"],"catalog":{"modes":modes},
           "default":{"revision":5,"selection":{"mode":"managed"}}})
}

fn managed(mode: &str, cmd: &Value) -> Value {
    json!({"type":"browser:state", "state":mode, "selection_source":"chat","chat_id":"a",
           "request_id":cmd["request_id"],"revision":1,"selection":Target::Managed.selection()})
}

#[test]
fn checking_a_stall_reads_only_matching_chat_status_without_replaying() {
    let mut d = turn();
    let now = Instant::now();
    let mut p = Preferences::default();
    p.sync(&d, now);
    assert!(p.help(&d, false, now).is_none());
    let hint = p.help(&d, true, now).unwrap();
    p.dismiss_help(hint);
    assert!(p.help(&d, true, now).is_none());
    for state in ["connecting", "login_required", "connection_failed", "ready"] {
        let check = p.check_status(&d, now).unwrap();
        assert_eq!(
            check,
            json!({"type":"browser:state:get","chat_id":"a","request_id":check["request_id"]})
        );
        assert!(p.check_status(&d, now).is_none());
        assert!(p.receive(&d, &managed(state, &check), now).is_none());
        assert!(p.prompt().is_none() && !p.busy());
        if state != "ready" {
            assert!(p.help(&d, false, now).is_some());
        }
    }
    d.chats.get_mut("a").unwrap().pending = None;
    assert!(p.help(&d, false, now).is_none());
    d.active = "b".into();
    assert!(p.check_status(&d, now).is_none());
    assert!(p.help(&d, true, now).is_none());
}

#[test]
fn browser_hint_never_replaces_a_pending_decision_or_save() {
    let now = Instant::now();
    let (mut p, d, cmd) = choose(now);
    assert!(p.help(&d, true, now).is_none());
    assert!(p.check_status(&d, now).is_none());
    let read = p.receive(&d, &saved(&cmd), now).unwrap();
    p.receive(&d, &updated(&read), now);
    assert_eq!(p.prompt(), Some(Action::Retry));
    assert!(p.help(&d, true, now).is_none());
    assert!(p.check_status(&d, now).is_none());
    assert_eq!(p.prompt(), Some(Action::Retry));
    assert!(!p.busy());
}

#[test]
fn managed_is_per_chat_explicit_and_requires_host_support_on_every_launch() {
    let now = Instant::now();
    let mut d = ready();
    let mut p = Preferences::default();
    for supported in [false, true] {
        let req = p.refresh(&d, now).unwrap();
        let read = p.receive(&d, &catalog(&req, supported), now).unwrap();
        let mut current = managed("selection_required", &read);
        current["revision"] = 0.into();
        assert!(p.receive(&d, &current, now).is_none());
        assert_eq!(p.can_manage(&d), supported);
        assert!(p.allow_managed(&d, now).is_none());
        p.confirm_managed = true;
        let cmd = p.allow_managed(&d, now);
        if !supported {
            assert!(cmd.is_none());
            continue;
        }
        let cmd = cmd.unwrap();
        assert_eq!(cmd["scope"], "chat");
        assert_eq!(cmd["chat_id"], "a");
        assert_eq!(cmd["expected_revision"], 0);
        assert_eq!(cmd["confirmed"], true);
        assert_eq!(
            cmd["selection"],
            json!({"mode":"managed","headed":false,"record_sessions":false})
        );
        assert!(!p.confirm_managed);
        let mut result = saved(&cmd);
        result["selection"] = cmd["selection"].clone();
        let read = p.receive(&d, &result, now).unwrap();
        assert_eq!(read["type"], "browser:state:get");
        for status in [
            "idle",
            "connecting",
            "ready",
            "login_required",
            "connection_failed",
        ] {
            let row = Status::read(&managed(status, &read)).unwrap();
            assert!(row.selection.managed && !row.requires_choice);
        }
        assert!(p.receive(&d, &managed("idle", &read), now).is_none());
        assert!(!p.can_manage(&d));
        d.online(2);
        p.sync(&d, now);
        assert!(!p.managed_available && !p.confirm_managed && p.current.is_none());
        assert!(p.allow_managed(&d, now).is_none());
    }
}
#[test]
fn exact_approved_managed_choice_still_requires_separate_retry() {
    let now = Instant::now();
    let d = turn();
    for field in [
        "ok",
        "mode",
        "record_sessions",
        "headed",
        "missing",
        "revision",
        "wrong_receipt",
    ] {
        let mut p = Preferences::default();
        let mut wait = prompt();
        wait["selection"]["mode"] = "managed".into();
        let req = p.receive(&d, &wait, now).unwrap();
        assert_eq!(req["type"], "browser:settings:get");
        assert!(p.receive(&d, &catalog(&req, true), now).is_none());
        assert!(p.can_manage(&d));
        assert!(p.allow_managed(&d, now).is_none());
        p.confirm_managed = true;
        let cmd = p.allow_managed(&d, now).unwrap();
        assert!(!p.confirm_managed && p.allow_managed(&d, now).is_none());
        let mut result = saved(&cmd);
        if field == "wrong_receipt" {
            assert!(p.receive(&d, &result, now).is_none());
            assert!(p.decide(&d, Action::Retry, now).is_none());
            continue;
        }
        result["selection"] = cmd["selection"].clone();
        let read = p.receive(&d, &result, now).unwrap();
        assert_eq!(read["type"], "browser:state:get");
        let mut state = updated(&read);
        state["selection"] = cmd["selection"].clone();
        match field {
            "mode" => state["selection"] = json!({"mode":"embedded"}),
            "missing" => state["selection"] = json!({"mode":"managed"}),
            "revision" => state["revision"] = 2.into(),
            "ok" => (),
            _ => state["selection"][field] = true.into(),
        }
        assert!(p.receive(&d, &state, now).is_none());
        let retry = p.decide(&d, Action::Retry, now);
        if field == "ok" {
            let retry = retry.unwrap();
            assert_eq!(retry["operation_id"], "op");
            assert_eq!(retry["action"], "retry");
            assert!(p.decide(&d, Action::Retry, now).is_none());
        } else {
            assert!(retry.is_none());
            assert_eq!(
                p.decide(&d, Action::Cancel, now).unwrap()["action"],
                "cancel"
            );
        }
    }
}

#[test]
fn dismissed_or_stale_managed_review_never_grants_authority() {
    let now = Instant::now();
    for event in ["switch", "end", "timeout", "cancel", "different_turn"] {
        let mut d = turn();
        let mut p = Preferences::default();
        let mut wait = prompt();
        wait["selection"]["mode"] = "managed".into();
        let req = p.receive(&d, &wait, now).unwrap();
        p.receive(&d, &catalog(&req, true), now);
        p.confirm_managed = true;
        let mut when = now;
        match event {
            "switch" => d.active = "b".into(),
            "end" => d.chats.get_mut("a").unwrap().pending = None,
            "timeout" => when += Duration::from_secs(121),
            "cancel" => p.confirm_managed = false,
            _ => d.chats.get_mut("a").unwrap().pending.as_mut().unwrap().run = "other".into(),
        }
        assert!(p.allow_managed(&d, when).is_none());
        assert!(!p.confirm_managed);
    }
}

#[test]
fn trace_opt_in_needs_both_catalog_flags_and_a_new_separate_chat_consent() {
    let now = Instant::now();
    let d = ready();
    for (review, share, eligible) in [
        (json!(1), json!(true), true),
        (json!(2), json!(true), false),
        (json!("1"), json!(true), false),
        (json!(1), json!(false), false),
        (json!(1), json!("true"), false),
    ] {
        let mut p = Preferences::default();
        let req = p.refresh(&d, now).unwrap();
        let mut cap = catalog(&req, true);
        cap["catalog"]["managed_trace_review"] = review;
        cap["catalog"]["trace_requires_share"] = share;
        let read = p.receive(&d, &cap, now).unwrap();
        p.receive(&d, &managed("selection_required", &read), now);
        assert_eq!(p.can_arm(&d), eligible);
        assert!(!p.allow_next_trace);
        p.confirm_managed = true;
        p.allow_next_trace = true;
        p.cancel_managed();
        assert!(!p.allow_next_trace && !p.confirm_managed);
        p.confirm_managed = true;
        p.allow_next_trace = true;
        let consent = p.allow_managed(&d, now);
        assert_eq!(consent.is_some(), eligible);
        if !eligible {
            continue;
        }
        let consent = consent.unwrap();
        assert_eq!(
            consent,
            json!({"type":"browser:selection:set","scope":"chat","chat_id":"a","request_id":consent["request_id"],
            "allow_next_trace":true,"confirmed":true,"expected_revision":1,"selection":Target::Managed.selection()})
        );
        assert!(p.trace.is_none() && !p.confirm_managed && !p.allow_next_trace);
        let mut result = saved(&consent);
        result["revision"] = json!(2);
        result["selection"] = consent["selection"].clone();
        result["trace"] = json!({"chat_id":"a","requires_share":true,"state":"armed","bytes":0,"sha256":"",
            "trace_id":"1".repeat(48),"review_id":"2".repeat(48),"run_id":"","admission_id":"","remaining_ms":119999});
        let state = p.receive(&d, &result, now).unwrap();
        assert_eq!(state["type"], "browser:state:get");
        assert!(p.trace.is_some());
        assert!(!p.can_arm(&d));
        assert!(p.select(&d, Scope::Chat, now).is_none());
        p.sync(&d, now + Duration::from_secs(121));
        assert!(p.trace.is_none());
    }
}

#[test]
fn trace_reapproval_is_explicit_even_on_an_already_approved_managed_browser() {
    let now = Instant::now();
    let d = ready();
    let mut p = Preferences::default();
    let req = p.refresh(&d, now).unwrap();
    let mut cap = catalog(&req, true);
    cap["catalog"]["managed_trace_review"] = json!(1);
    cap["catalog"]["trace_requires_share"] = json!(true);
    let read = p.receive(&d, &cap, now).unwrap();
    p.receive(&d, &managed("ready", &read), now);
    assert!(p.can_arm(&d) && p.reselecting() && !p.can_manage(&d));
    p.confirm_managed = true;
    assert!(p.allow_managed(&d, now).is_none());
    p.allow_next_trace = true;
    let cmd = p.allow_managed(&d, now).unwrap();
    let mut untrusted = saved(&cmd);
    untrusted["revision"] = 2.into();
    untrusted["selection"] = Target::Managed.selection();
    assert!(p.receive(&d, &untrusted, now).is_none());
    assert!(p.trace.is_none() && !p.error.is_empty());
    let d = turn();
    let req = p.refresh(&d, now).unwrap();
    cap["request_id"] = req["request_id"].clone();
    let read = p.receive(&d, &cap, now).unwrap();
    p.receive(&d, &managed("selection_required", &read), now);
    assert!(!p.can_arm(&d));
    p.confirm_managed = true;
    p.allow_next_trace = true;
    assert!(p.allow_managed(&d, now).is_none());
}

#[path = "preferences/options_tests.rs"]
mod advanced;
