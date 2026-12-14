use super::*;

fn deck() -> Deck {
    let mut d = Deck::default();
    d.online(1);
    d.active = "a".into();
    let chat = d.chats.entry("a".into()).or_default();
    chat.loaded = true;
    chat.route = json!({"mode":"cloud","provider":"test","model":"amber"});
    d
}

fn task() -> Value {
    json!({"id":"x","prompt":"Draft a summary","name":"Weekly review","enabled":false,
        "trigger":{"type":"weekly","day":"fri","time":"08:45"},
        "model_route":{"provider":"test","model":"indigo"},"misfire_policy":"skip"})
}

fn setup() -> Automations {
    let mut jobs = Automations::default();
    jobs.open();
    let read = jobs.tick(true).unwrap();
    assert_eq!(read["type"], "automation:list");
    jobs.receive(&json!({"type":"automations","items":[task()],"request_id":read["request_id"]}));
    assert_eq!(jobs.tasks.len(), 1);
    assert!(jobs.loaded && !jobs.busy());
    jobs
}

#[test]
fn supported_schedules_and_invalid_clock_or_interval() {
    let mut f = Fields::read(&task());
    assert_eq!(f.trigger().unwrap(), task()["trigger"]);
    f.day = "not-a-day".into();
    assert!(f.trigger().is_err());
    for k in ["daily", "weekdays"] {
        f.frequency = k.into();
        for t in ["0:00", "10:60", "24:00", "1x:10", "😃", "+1:00"] {
            f.time = t.into();
            assert!(f.trigger().is_err());
        }
        f.time = "23:59".into();
        assert_eq!(f.trigger().unwrap(), json!({"type":k,"time":"23:59"}));
    }
    f.frequency = "interval".into();
    for seconds in ["", "0", "59", "60.5", "-1"] {
        f.seconds = seconds.into();
        assert!(f.trigger().is_err());
    }
    f.seconds = "86400".into();
    assert_eq!(f.trigger().unwrap()["seconds"], 86400);
    f.frequency = "cron".into();
    assert!(f.trigger().is_err());
    f.cron = "0 9 * * 1-5".into();
    assert_eq!(f.trigger().unwrap(), json!({"type":"cron","expr":f.cron}));
}

#[test]
fn new_schedule_needs_the_same_chat_and_reasoning_selection() {
    let mut jobs = setup();
    let mut d = deck();
    d.chats.get_mut("a").unwrap().route["reasoning_effort"] = json!("low");
    jobs.edit(None, &d);
    let edit = jobs.editor.as_mut().unwrap();
    assert!(edit.model.ends_with(" · low"));
    edit.fields.name = "Morning report".into();
    edit.fields.prompt = "Collect headlines".into();
    edit.enable = true;
    d.chats.get_mut("a").unwrap().route["reasoning_effort"] = json!("high");
    assert!(jobs.submit(&d).is_none());
    d.chats.get_mut("a").unwrap().route["reasoning_effort"] = json!("low");
    let cmd = jobs.submit(&d).unwrap();
    assert_eq!(cmd["enabled"], true);
    assert_eq!(cmd["misfire_policy"], "latest");
    jobs.receive(&json!({"type":"automation:accepted","action":"add","request_id":cmd["request_id"],"id":"y","create_request_id":cmd["create_request_id"]}));
    assert!(jobs.editor.is_none());
    assert_eq!(jobs.tick(true).unwrap()["type"], "automation:list");
}

#[test]
fn scoped_create_is_paused_and_reconciled_by_create_id_after_lost_ack() {
    let mut d = deck();
    let mut jobs = setup();
    jobs.edit(None, &d);
    assert!(jobs.submit(&d).is_none());
    let editor = jobs.editor.as_mut().unwrap();
    editor.fields.name = "Summary".into();
    editor.fields.prompt = "A private draft".into();
    d.active = "b".into();
    assert!(jobs.submit(&d).is_none());
    d.active = "a".into();
    let cmd = jobs.submit(&d).unwrap();
    assert_eq!(cmd["type"], "automation:add");
    assert_eq!(cmd["enabled"], false);
    assert!(cmd.get("model_route").is_none());
    assert!(jobs.submit(&d).is_none());
    jobs.receive(&json!({"type":"automation:accepted","action":"add","request_id":cmd["request_id"],"id":"x","create_request_id":"wrong"}));
    assert!(jobs.busy());
    jobs.offline();
    assert!(jobs.tick(false).is_none());
    let read = jobs.tick(true).unwrap();
    assert_eq!(read["type"], "automation:list");
    jobs.receive(&json!({"type":"automations","items":[],"request_id":"older"}));
    jobs.receive(&json!({"type":"automations","items":[]}));
    assert!(jobs.busy() && jobs.editor.is_some());
    jobs.receive(&json!({"type":"automations","items":[{"id":"created","create_request_id":cmd["create_request_id"]}],"request_id":read["request_id"]}));
    assert!(jobs.editor.is_none() && !jobs.busy());
    assert!(jobs.tick(true).is_none());
}

#[test]
fn changing_a_name_preserves_the_saved_route_schedule_and_pause_state() {
    let d = deck();
    let mut jobs = setup();
    jobs.edit(Some(jobs.tasks[0].clone()), &d);
    let e = jobs.editor.as_mut().unwrap();
    assert!(e.model.contains("indigo"));
    e.fields.name = "Changed".into();
    let mut cmd = jobs.submit(&d).unwrap();
    let key = cmd.as_object_mut().unwrap().remove("request_id").unwrap();
    assert_eq!(
        cmd,
        json!({"type":"automation:update","id":"x","name":"Changed"})
    );
    jobs.receive(&json!({"type":"automation:error","action":"update","request_id":key,"error":"sensitive backend detail"}));
    assert!(!jobs.error.contains("sensitive"));
    assert!(jobs.editor.is_some());
    let cmd = jobs.submit(&d).unwrap();
    jobs.receive(&json!({"type":"automation:accepted","action":"update","request_id":key}));
    assert!(jobs.busy());
    jobs.receive(
        &json!({"type":"automation:accepted","action":"update","request_id":cmd["request_id"]}),
    );
    assert!(jobs.editor.is_none());
    assert_eq!(jobs.tick(true).unwrap()["type"], "automation:list");
}

#[test]
fn destructive_actions_require_a_current_definition_and_do_not_repeat() {
    let d = deck();
    let mut jobs = setup();
    jobs.confirm = Some((Action::Remove, jobs.tasks[0].clone()));
    let mut changed = task();
    changed["enabled"] = true.into();
    jobs.receive(&json!({"type":"automations","items":[changed]}));
    assert!(jobs.submit(&d).is_none());
    for action in [Action::Pause, Action::Resume, Action::Remove] {
        let mut jobs = setup();
        jobs.tasks[0].enabled = action == Action::Pause;
        jobs.confirm = Some((action, jobs.tasks[0].clone()));
        let cmd = jobs.submit(&d).unwrap();
        assert_eq!(cmd["id"], "x");
        if action == Action::Remove {
            assert_eq!(cmd["type"], "automation:remove");
        } else {
            assert_eq!(cmd["enabled"], action == Action::Resume);
        }
        assert!(jobs.submit(&d).is_none());
        assert!(jobs.failed(&cmd));
        assert_eq!(jobs.tick(true).unwrap()["type"], "automation:list");
    }
}

#[test]
fn manual_run_needs_a_job_receipt_and_history_is_independent() {
    let mut jobs = setup();
    jobs.confirm = Some((Action::Run, jobs.tasks[0].clone()));
    let cmd = jobs.submit(&deck()).unwrap();
    let mut ack = json!({"type":"automation:accepted","action":"run","request_id":cmd["request_id"],"id":"other","job_id":"job"});
    jobs.receive(&ack);
    assert!(jobs.busy());
    ack["id"] = "x".into();
    jobs.receive(&ack);
    assert!(!jobs.busy() && jobs.notice.contains("accepted"));
    assert!(jobs.runs.is_empty());
    jobs.history = true;
    let request = jobs.tick(true).unwrap();
    assert_eq!(request["type"], "automations:history");
    jobs.receive(&json!({"type":"automations:history","items":[{"automation_id":"x","summary":"Success","status":"ok"}]}));
    assert_eq!(jobs.runs[0].summary, "Success");
    assert!(!jobs.busy());
}

#[test]
fn webhook_credentials_stay_out_of_the_ui_and_run_timeouts_never_retry() {
    let mut jobs = setup();
    let token = "secret-mark";
    let webhook = json!({"id":"a","webhook_token":token,"trigger":{"type":"webhook","token":token},"schedule":token});
    jobs.receive(&json!({"type":"automations","items":[webhook]}));
    assert_eq!(jobs.tasks[0].schedule, "Webhook");
    assert!(!jobs.tasks[0].fields.supported());
    jobs.confirm = Some((Action::Run, jobs.tasks[0].clone()));
    assert!(jobs.submit(&deck()).is_none());
    let mut jobs = setup();
    jobs.confirm = Some((Action::Run, jobs.tasks[0].clone()));
    jobs.submit(&deck()).unwrap();
    jobs.pending.as_mut().unwrap().sent -= Duration::from_secs(15);
    assert_eq!(jobs.tick(true).unwrap()["type"], "automation:list");
    assert!(jobs.error.contains("unconfirmed"));
    assert!(jobs.confirm.is_none());
}

const WORKER: &str = "0af01853c1de";

fn changed_task() -> Value {
    let mut row = task();
    row["id"] = WORKER.into();
    row["trigger_claims"] = 0.into();
    row["runtime"] = json!({"runtime_id":format!("worker:automation:{WORKER}"),
        "worker_review_available":true,"busy":false,"kernel":{"state":"absent"}});
    row
}

fn review_request() -> (Automations, Value) {
    let mut jobs = setup();
    jobs.receive(&json!({"type":"automations","items":[changed_task()]}));
    assert!(jobs.review_worker(WORKER, 0).is_none());
    let request = jobs.review_worker(WORKER, 1).unwrap();
    assert_eq!(
        request,
        json!({"type":"automation:worker:review","request_id":request["request_id"],"id":WORKER})
    );
    assert!(jobs.submit(&deck()).is_none());
    let reply = json!({"type":"automation:worker:reviewed","request_id":request["request_id"],
        "id":WORKER,"review_id":"f".repeat(48),"expires_in_ms":30000,
        "review":{"schema":"variant1.worker-review.v1","runtime_id":format!("worker:automation:{WORKER}"),
         "source":"native","previous_category_id":"","previous_mount_revision":0,
         "legacy_category_id":"build","legacy_mount_revision":1,
         "selected_category_id":"operate","mount_revision":13}});
    (jobs, reply)
}

#[test]
fn only_the_exact_disabled_and_eligible_worker_can_request_a_review() {
    for (key, value) in [
        ("/id", json!("0AF01853c1de")),
        ("/id", json!(" 0af01853c1de")),
        ("/enabled", json!(true)),
        ("/enabled", Value::Null),
        ("/runtime/worker_review_available", json!("true")),
        ("/runtime/runtime_id", json!("worker:automation:other")),
        ("/runtime/busy", json!(true)),
        ("/runtime/kernel/state", json!("ready")),
        ("/trigger_claims", json!(1)),
    ] {
        let mut row = changed_task();
        *row.pointer_mut(key).unwrap() = value;
        assert!(!Task::parse(&row).unwrap().can_review(), "{key}");
    }
    let mut claimed = changed_task();
    claimed["scheduled_claim"] = json!({"status":"pending"});
    assert!(!Task::parse(&claimed).unwrap().can_review());
    let mut jobs = setup();
    jobs.receive(&json!({"type":"automations","items":[changed_task(),changed_task()]}));
    assert!(jobs.review_worker(WORKER, 1).is_none());
    jobs.receive(&json!({"type":"automations","items":[changed_task()]}));
    for op in [Action::Resume, Action::Run] {
        jobs.confirm = Some((op, jobs.tasks[0].clone()));
        assert!(jobs.submit(&deck()).is_none());
    }
}

#[test]
fn a_worker_confirmation_is_bound_to_one_definition_connection_and_review() {
    let (mut jobs, reply) = review_request();
    for key in ["request_id", "id"] {
        let mut wrong = reply.clone();
        wrong[key] = "different".into();
        jobs.receive(&wrong);
        assert!(jobs.busy() && jobs.review.as_ref().unwrap().preview.is_none());
    }
    jobs.receive(&reply);
    let preview = jobs.review.as_ref().unwrap().preview.as_ref().unwrap();
    assert!(preview.native && preview.remaining() <= Duration::from_secs(30));
    assert_eq!(preview.rows[2].1, "Operate");
    assert_eq!(preview.rows[2].2, 13);
    let cmd = jobs.submit(&deck()).unwrap();
    assert_ne!(cmd["request_id"], reply["request_id"]);
    assert_eq!(
        cmd,
        json!({"type":"automation:worker:confirm","request_id":cmd["request_id"],
        "id":WORKER,"confirmed":true,"review_id":reply["review_id"]})
    );
    assert!(jobs.submit(&deck()).is_none());
    let mut done = json!({"type":"automation:worker:confirmed","request_id":cmd["request_id"],
        "id":WORKER,"review_id":"b".repeat(48)});
    jobs.receive(&done);
    assert!(jobs.busy());
    done["review_id"] = reply["review_id"].clone();
    jobs.receive(&done);
    assert!(jobs.review.is_none() && !jobs.tasks[0].enabled && !jobs.busy());
    assert_eq!(jobs.tick(true).unwrap()["type"], "automation:list");
    assert!(jobs.tick(true).is_none());
}

#[test]
fn malformed_or_expired_review_cannot_be_accepted() {
    for (path, bad) in [
        ("/review_id", json!("A".repeat(48))),
        ("/review_id", json!("0".repeat(47))),
        ("/expires_in_ms", json!(31000)),
        ("/review/schema", json!("unknown")),
        (
            "/review/runtime_id",
            json!("worker:automation:ffffffffffff"),
        ),
        ("/review/previous_mount_revision", json!(-1)),
        ("/review/legacy_category_id", json!("system")),
        ("/review/mount_revision", Value::Null),
        ("/review/selected_category_id", json!("Build")),
        ("/review/source", json!("legacy")),
        ("/review/source", json!("other")),
    ] {
        let (mut jobs, mut reply) = review_request();
        *reply.pointer_mut(path).unwrap() = bad;
        jobs.receive(&reply);
        assert!(
            jobs.review.is_none() && jobs.submit(&deck()).is_none(),
            "{path}"
        );
    }
    let (mut jobs, reply) = review_request();
    jobs.pending.as_mut().unwrap().sent -= Duration::from_secs(31);
    jobs.receive(&reply);
    assert!(jobs.review.is_none() && jobs.error.contains("expired"));
}

#[test]
fn refresh_or_lost_approval_never_replays_a_worker_change() {
    for received in [true, false] {
        let (mut jobs, reply) = review_request();
        if received {
            jobs.receive(&reply);
        }
        let mut row = changed_task();
        row["model_route"]["reasoning_enabled"] = false.into();
        jobs.receive(&json!({"type":"automations","items":[row]}));
        jobs.receive(&reply);
        assert!(jobs.review.is_none() && jobs.submit(&deck()).is_none());
    }
    let (mut jobs, reply) = review_request();
    jobs.receive(&reply);
    let mut other = deck();
    other.epoch = 2;
    assert!(jobs.submit(&other).is_none() && jobs.review.is_none());
    for mode in ["cancel", "disconnect", "error", "lost", "timeout"] {
        let (mut jobs, reply) = review_request();
        jobs.receive(&reply);
        match mode {
            "cancel" => jobs.cancel(),
            "disconnect" => jobs.offline(),
            _ => {
                let cmd = jobs.submit(&deck()).unwrap();
                match mode {
                    "error" => jobs.receive(&json!({"type":"automation:error","id":WORKER,
                        "request_id":cmd["request_id"],"error":"worker_review_unavailable"})),
                    "timeout" => jobs.pending.as_mut().unwrap().sent -= Duration::from_secs(13),
                    _ => assert!(jobs.failed(&cmd)),
                }
            }
        }
        if mode == "cancel" {
            assert!(jobs.tick(true).is_none());
        } else {
            assert_eq!(jobs.tick(true).unwrap()["type"], "automation:list");
        }
        jobs.receive(&reply);
        assert!(jobs.review.is_none() && jobs.submit(&deck()).is_none());
        assert!(jobs.tick(true).is_none());
    }
}
