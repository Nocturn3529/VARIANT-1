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
