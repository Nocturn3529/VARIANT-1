use super::*;

fn run() -> (Automations, Deck, Value) {
    let mut tasks = Automations::default();
    tasks.open();
    let read = tasks.tick(true).unwrap();
    tasks.receive(&json!({"type":"automations","request_id":read["request_id"],"items":[
        {"id":"x","definition_revision":"a".repeat(64),"name":"Example","prompt":"Example only","enabled":false,
         "trigger":{"type":"daily","time":"08:00"},"model_route":{"provider":"example","model":"test"}}]}));
    let mut d = Deck::default();
    d.online(1);
    d.recovery.native = true;
    d.automation_revision = true;
    tasks.confirm = Some((Action::Run, tasks.tasks[0].clone()));
    let cmd = tasks.submit(&d).unwrap();
    assert_eq!(
        cmd,
        json!({"type":"automation:checked:run","id":"x","request_id":cmd["request_id"],"expected_definition":"a".repeat(64)})
    );
    (tasks, d, cmd)
}

fn uncertain() -> (Automations, Deck, Value) {
    let (mut t, d, cmd) = run();
    t.pending.as_mut().unwrap().sent -= Duration::from_secs(13);
    assert!(t.tick(true).is_none());
    assert!(t.confirm.is_none() && t.has_receipt("x") && t.receipts[0].unresolved());
    (t, d, cmd)
}

fn reply(cmd: &Value, status: &str) -> Value {
    json!({"type":"automation:accepted","action":"run","id":"x","request_id":cmd["request_id"],"job_id":format!("job_{}","a".repeat(32)),"status":status})
}

#[test]
fn check_uses_the_original_pair_without_dispatch_or_automatic_reads() {
    let (mut t, d, cmd) = uncertain();
    assert!(t.tick(true).is_none());
    assert!(t.check_run("other", &d).is_none());
    t.confirm = Some((Action::Run, t.tasks[0].clone()));
    assert!(t.submit(&d).is_none());
    t.cancel();
    let check = t.check_run("x", &d).unwrap();
    assert_eq!(
        check,
        json!({"type":"automation:run:get","id":"x","request_id":cmd["request_id"]})
    );
    assert!(t.check_run("x", &d).is_none() && t.tick(true).is_none());
    t.receive(&reply(&cmd, "succeeded"));
    assert!(!t.busy() && !t.receipts[0].unresolved());
    assert!(t.check_run("x", &d).is_none() && t.tick(true).is_none());
    assert_eq!(t.receipts[0].message, "Run succeeded.");
}

#[test]
fn unknown_refused_or_expired_lookup_keeps_indeterminate_status() {
    for (action, reason) in [
        ("run", "automation_run_unknown"),
        ("run", "invalid_request_id"),
        ("run:get", "trial_profile"),
    ] {
        let (mut t, d, cmd) = uncertain();
        let check = t.check_run("x", &d).unwrap();
        t.receive(&json!({"type":"automation:error","request_id":cmd["request_id"],"action":action,"error":reason}));
        assert!(!t.busy() && t.receipts[0].unresolved());
        assert!(t.receipts[0].message.contains("unconfirmed") && t.tick(true).is_none());
        assert_eq!(t.check_run("x", &d).unwrap(), check);
        t.pending.as_mut().unwrap().sent -= Duration::from_secs(13);
        assert!(t.tick(true).is_none());
        assert!(!t.busy() && t.receipts[0].unresolved());
    }
}

#[test]
fn stale_malformed_or_incomplete_receipt_never_establishes_success() {
    for (field, bad) in [
        ("id", "other"),
        ("job_id", "job"),
        ("job_id", "job_0000000000000000000000000000000Z"),
        ("request_id", "stale"),
        ("action", "run:get"),
        ("status", "ok"),
        ("type", "other"),
    ] {
        let (mut t, d, cmd) = uncertain();
        t.check_run("x", &d).unwrap();
        let mut result = reply(&cmd, "succeeded");
        result[field] = json!(bad);
        t.receive(&result);
        assert!(t.receipts[0].unresolved(), "{field}");
        assert!(!t.receipts[0].message.contains("succeeded"));
        assert!(t.tick(true).is_none());
    }
}

#[test]
fn valid_late_reply_does_not_consume_a_different_pending_request() {
    let (mut t, _d, cmd) = uncertain();
    t.history = true;
    t.refresh();
    let history = t.tick(true).unwrap();
    assert_eq!(history["type"], "automations:history");
    let mut accepted = reply(&cmd, "running");
    t.receive(&accepted);
    assert!(t.receipts[0].unresolved());
    accepted["checked_definition"] = cmd["expected_definition"].clone();
    t.receive(&accepted);
    assert!(t.receipts[0].message.contains("in progress"));
    assert_eq!(history["request_id"], t.pending.as_ref().unwrap().key);
    t.receive(&reply(&cmd, "succeeded"));
    assert!(t.receipts[0].message.contains("in progress"));
    assert!(t.tick(true).is_none());
}

#[test]
fn only_same_native_connection_can_check_previous_receipt() {
    let (mut t, mut d, cmd) = uncertain();
    t.close();
    t.open();
    let refresh = t.tick(true).unwrap();
    t.receive(&json!({"type":"automations","request_id":refresh["request_id"],"items":[]}));
    assert!(t.has_receipt("x"));
    d.recovery.native = false;
    assert!(t.check_run("x", &d).is_none());
    d.recovery.native = true;
    d.online(2);
    assert!(t.check_run("x", &d).is_none());
    t.offline();
    t.receive(&reply(&cmd, "succeeded"));
    assert!(t.receipts.is_empty() && t.notice.is_empty());
}

#[test]
fn initial_error_and_send_failure_support_lookup_only_on_manual_action() {
    let (mut t, d, cmd) = run();
    t.receive(&json!({"type":"automation:error","action":"run","id":"x","request_id":cmd["request_id"],"error":"automation_run_unknown"}));
    assert!(t.has_receipt("x") && t.tick(true).is_none());
    let check = t.check_run("x", &d).unwrap();
    assert!(t.failed(&check));
    assert!(t.has_receipt("x") && t.tick(true).is_none());
    let (mut t, _, cmd) = run();
    assert!(t.failed(&cmd));
    assert!(t.has_receipt("x") && t.tick(true).is_none());
    let (mut t, _, cmd) = run();
    let mut incomplete = reply(&cmd, "");
    incomplete["checked_definition"] = cmd["expected_definition"].clone();
    t.receive(&incomplete);
    assert!(t.has_receipt("x") && t.tick(true).is_none());
}

#[test]
fn accepted_status_is_not_an_assumption_of_completion() {
    for state in [
        "queued",
        "leased",
        "running",
        "waiting",
        "paused",
        "failed",
        "cancelled",
        "unknown_effect",
        "succeeded",
    ] {
        let (mut t, d, cmd) = uncertain();
        t.check_run("x", &d).unwrap();
        t.receive(&reply(&cmd, state));
        let row = &t.receipts[0];
        assert!(!row.unresolved());
        assert_eq!(row.message.contains("succeeded"), state == "succeeded");
        assert_eq!(
            row.message.contains("Outcome unknown"),
            state == "unknown_effect"
        );
        assert!(t.tick(true).is_none());
    }
}
