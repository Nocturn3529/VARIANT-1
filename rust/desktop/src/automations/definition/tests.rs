use super::*;
use crate::automations::Action;

fn row() -> Value {
    json!({"id":"x","name":"Morning","prompt":"Read notes","enabled":false,
        "trigger":{"type":"interval","seconds":600},"definition_revision":"a".repeat(64),
        "model_route":{"mode":"cloud","provider":"example","model":"test"}})
}

fn setup(items: Value) -> (Automations, Deck) {
    let mut d = Deck::default();
    d.online(1);
    d.recovery.native = true;
    d.automation_revision = true;
    let mut t = Automations::default();
    t.open();
    let read = t.tick(true).unwrap();
    t.receive(&json!({"type":"automations","request_id":read["request_id"],"items":items}));
    (t, d)
}

fn action(which: Action) -> (Automations, Deck, Value) {
    let mut item = row();
    item["enabled"] = json!(which == Action::Pause);
    let (mut tasks, d) = setup(json!([item]));
    tasks.confirm = Some((which, tasks.tasks[0].clone()));
    let cmd = tasks.submit(&d).unwrap();
    (tasks, d, cmd)
}

fn accepted(cmd: &Value) -> Value {
    let mut receipt = json!({"type":"automation:accepted","id":cmd["id"],"request_id":cmd["request_id"],
        "action":cmd["type"].as_str().unwrap().strip_prefix("automation:checked:").unwrap(),
        "checked_definition":cmd["expected_definition"]});
    if receipt["action"] == "run" {
        receipt["job_id"] = json!(format!("job_{}", "b".repeat(32)));
        receipt["status"] = json!("queued");
    }
    receipt
}

#[test]
fn all_existing_native_controls_pin_exact_definition_and_correlate_receipts() {
    for (op, kind) in [
        (Action::Run, "run"),
        (Action::Pause, "update"),
        (Action::Resume, "update"),
        (Action::Remove, "remove"),
    ] {
        let (mut t, d, cmd) = action(op);
        let mut expected = json!({"type":format!("automation:checked:{kind}"),"id":"x",
            "request_id":cmd["request_id"], "expected_definition":"a".repeat(64)});
        if kind == "update" {
            expected["enabled"] = json!(op == Action::Resume);
        }
        assert_eq!(cmd, expected);
        assert!(uuid::Uuid::parse_str(cmd["request_id"].as_str().unwrap()).is_ok());
        assert!(t.submit(&d).is_none());
        let mut wrong = accepted(&cmd);
        wrong["request_id"] = json!("unrelated");
        t.receive(&wrong);
        assert!(t.busy() && t.notice.is_empty());
        t.receive(&accepted(&cmd));
        assert!(!t.busy() && !t.notice.is_empty() && t.confirm.is_none());
        assert_eq!(t.tick(true).unwrap()["type"], "automation:list");
    }
}

#[test]
fn editing_only_includes_the_changed_fields_and_bound_revision() {
    let (mut t, d) = setup(json!([row()]));
    t.edit(Some(t.tasks[0].clone()), &d);
    let draft = &mut t.editor.as_mut().unwrap().fields;
    draft.name = "  Renamed ".into();
    draft.prompt = "Read new notes".into();
    draft.skip = true;
    draft.seconds = "90".into();
    let cmd = t.submit(&d).unwrap();
    assert_eq!(
        cmd,
        json!({"type":"automation:checked:update","id":"x","request_id":cmd["request_id"],
        "expected_definition":"a".repeat(64),"name":"Renamed","prompt":"Read new notes","misfire_policy":"skip",
        "trigger":{"type":"interval","seconds":90}})
    );
    t.receive(&accepted(&cmd));
    assert!(t.editor.is_none() && t.notice.contains("saved"));
}

#[test]
fn missing_malformed_or_duplicate_definitions_never_fall_back_on_native() {
    let mut invalid = vec![json!([row(), row()])];
    for bad in [
        Value::Null,
        json!(false),
        json!("A".repeat(64)),
        json!("1".repeat(63)),
        json!("gg".repeat(32)),
    ] {
        let mut item = row();
        item["definition_revision"] = bad;
        invalid.push(json!([item]));
    }
    for id in [" x", "x\nx"] {
        let mut item = row();
        item["id"] = json!(id);
        invalid.push(json!([item]));
    }
    for entries in invalid {
        let (mut t, d) = setup(entries);
        for item in t.tasks.clone() {
            assert!(!item.editable(&d));
            t.confirm = Some((Action::Run, item));
            assert!(t.submit(&d).is_none() && !t.busy());
        }
    }
    let (mut t, mut d) = setup(json!([row()]));
    d.automation_revision = false;
    t.confirm = Some((Action::Remove, t.tasks[0].clone()));
    assert!(t.submit(&d).is_none());
    d.recovery.native = false;
    let cmd = t.submit(&d).unwrap();
    assert_eq!(
        cmd,
        json!({"type":"automation:remove","id":"x","request_id":cmd["request_id"]})
    );
}

#[test]
fn a_new_revision_or_missing_row_retires_both_review_and_editor() {
    let mut changed = row();
    changed["definition_revision"] = json!("1".repeat(64));
    for rows in [json!([changed]), json!([]), json!([row(), row()])] {
        for edit in [false, true] {
            let (mut t, d) = setup(json!([row()]));
            if edit {
                t.edit(Some(t.tasks[0].clone()), &d);
                t.editor.as_mut().unwrap().fields.prompt = "My draft".into();
            } else {
                t.confirm = Some((Action::Run, t.tasks[0].clone()));
            }
            t.receive(&json!({"type":"automations","items":rows}));
            assert!(t.confirm.is_none() && t.error.contains("changed"));
            t.receive(&json!({"type":"automations","items":[row()]}));
            assert!(t.submit(&d).is_none());
            if edit {
                assert_eq!(t.editor.unwrap().fields.prompt, "My draft");
            }
        }
    }
}

#[test]
fn checked_stale_error_retires_review_without_automatic_refresh_or_submit() {
    for error in [
        "automation_definition_changed",
        "automation_confirmation_invalid",
    ] {
        for op in [Action::Run, Action::Resume, Action::Remove] {
            let (mut t, d, cmd) = action(op);
            t.receive(&json!({"type":"automation:error","action":accepted(&cmd)["action"],"request_id":cmd["request_id"],
                "id":"x","error":error}));
            assert!(t.confirm.is_none() && t.receipts.is_empty() && !t.busy());
            assert!(t.error.contains("Refresh") && !t.tasks[0].editable(&d));
            assert!(t.submit(&d).is_none() && t.tick(true).is_none());
            t.refresh();
            assert_eq!(t.tick(true).unwrap()["type"], "automation:list");
        }
    }
}

#[test]
fn wrong_checked_receipts_never_acknowledge_the_action_or_repeat_it() {
    for op in [Action::Run, Action::Resume, Action::Remove] {
        for key in ["checked_definition", "id", "action"] {
            let (mut t, d, cmd) = action(op);
            let mut reply = accepted(&cmd);
            reply[key] = json!("c".repeat(64));
            t.receive(&reply);
            assert!(t.notice.is_empty() && !t.busy());
            assert!(t.submit(&d).is_none() && t.tick(true).is_none());
            if op == Action::Run {
                let lookup = t.check_run("x", &d).unwrap();
                assert_eq!(
                    lookup,
                    json!({"type":"automation:run:get","id":"x","request_id":cmd["request_id"]})
                );
                t.receive(&reply);
                assert!(t.receipts[0].unresolved());
                let mut ok = accepted(&cmd);
                ok.as_object_mut().unwrap().remove("checked_definition");
                t.receive(&ok);
                assert!(!t.receipts[0].unresolved());
            } else {
                assert!(t.error.contains("unconfirmed"));
            }
        }
    }
}

#[test]
fn a_new_paused_task_does_not_need_an_existing_revision() {
    let (mut t, mut d) = setup(json!([]));
    d.automation_revision = false;
    d.active = "a".into();
    let chat = d.chats.entry("a".into()).or_default();
    chat.loaded = true;
    chat.route = json!({"mode":"cloud","provider":"example","model":"test"});
    t.edit(None, &d);
    let fields = &mut t.editor.as_mut().unwrap().fields;
    fields.prompt = "Read notes".into();
    fields.name = "New".into();
    let cmd = t.submit(&d).unwrap();
    assert_eq!(cmd["type"], "automation:add");
    assert_eq!(cmd["enabled"], false);
    assert!(cmd.get("expected_definition").is_none());
}

#[test]
fn unconfirmed_changes_keep_the_draft_without_another_submission() {
    let (mut t, d) = setup(json!([row()]));
    t.edit(Some(t.tasks[0].clone()), &d);
    t.editor.as_mut().unwrap().fields.name = "My new name".into();
    let cmd = t.submit(&d).unwrap();
    assert!(t.failed(&cmd) && !t.busy());
    assert!(t.error.contains("unconfirmed"));
    assert!(!t.can_confirm(&d));
    assert_eq!(t.editor.as_ref().unwrap().fields.name, "My new name");
    assert!(t.submit(&d).is_none() && t.tick(true).is_none());
}

#[test]
fn disconnect_retires_a_draft_revision_and_scope() {
    let (mut t, mut d) = setup(json!([row()]));
    t.edit(Some(t.tasks[0].clone()), &d);
    t.editor.as_mut().unwrap().fields.prompt = "Changed".into();
    t.offline();
    d.offline();
    assert!(!d.automation_revision);
    d.online(2);
    d.automation_revision = true;
    let list = t.tick(true).unwrap();
    t.receive(&json!({"type":"automations","request_id":list["request_id"],"items":[row()]}));
    assert!(!t.can_confirm(&d));
    assert!(t.submit(&d).is_none());
}

fn webhook() -> Value {
    let mut task = row();
    task["trigger"] =
        json!({"type":"webhook","token":"private-event-token","metadata":{"mode":"preserve"}});
    task["webhook_text_editable"] = true.into();
    task
}

#[test]
fn webhook_editor_sends_only_reviewed_text_and_a_bound_revision() {
    let (mut tasks, deck) = setup(json!([webhook()]));
    let original = tasks.tasks[0].clone();
    assert!(original.can_edit_webhook(&deck));
    tasks.edit(Some(original), &deck);
    assert!(tasks.tick(true).is_none());
    assert!(tasks.submit(&deck).is_none());
    let fields = &mut tasks.editor.as_mut().unwrap().fields;
    fields.name = "  Incoming requests  ".into();
    fields.prompt = "Read the attached report".into();
    let cmd = tasks.submit(&deck).unwrap();
    assert_eq!(
        cmd,
        json!({"type":"automation:checked:update","id":"x","request_id":cmd["request_id"],
            "expected_definition":"a".repeat(64),"name":"Incoming requests",
            "prompt":"Read the attached report"})
    );
    assert!(tasks.submit(&deck).is_none());
    tasks.receive(&accepted(&cmd));
    assert!(tasks.editor.is_none());
    assert_eq!(tasks.tick(true).unwrap()["type"], "automation:list");
}

#[test]
fn webhook_edits_refuse_unknown_or_unverified_triggers_and_schedule_changes() {
    for (key, value) in [
        ("definition_revision", Value::Null),
        ("webhook_text_editable", false.into()),
        ("trigger", json!({"type":"other"})),
        ("runtime", json!({"busy":true})),
        ("schedule_error", json!("invalid")),
    ] {
        let mut task = webhook();
        task[key] = value;
        let (mut t, deck) = setup(json!([task]));
        assert!(!t.tasks[0].can_edit_webhook(&deck));
        t.edit(Some(t.tasks[0].clone()), &deck);
        t.editor.as_mut().unwrap().fields.prompt = "Updated".into();
        assert!(t.submit(&deck).is_none());
    }
    let (mut t, mut deck) = setup(json!([webhook()]));
    for action in [Action::Run, Action::Pause, Action::Resume, Action::Remove] {
        t.confirm = Some((action, t.tasks[0].clone()));
        assert!(t.submit(&deck).is_none());
    }
    t.edit(Some(t.tasks[0].clone()), &deck);
    t.editor.as_mut().unwrap().fields.prompt = "Updated".into();
    t.editor.as_mut().unwrap().fields.frequency = "daily".into();
    assert!(t.submit(&deck).is_none());
    t.editor.as_mut().unwrap().fields.frequency = "webhook".into();
    t.editor.as_mut().unwrap().fields.skip = true;
    assert!(t.submit(&deck).is_none());
    t.editor.as_mut().unwrap().fields.skip = false;
    deck.recovery.native = false;
    assert!(t.submit(&deck).is_none());
    deck.recovery.native = true;
    let mut changed = webhook();
    changed["definition_revision"] = json!("b".repeat(64));
    t.receive(&json!({"type":"automations","items":[changed]}));
    assert!(t.submit(&deck).is_none());
    assert_eq!(t.editor.unwrap().fields.prompt, "Updated");
}

#[test]
fn moving_the_utility_window_preserves_draft_and_pending_decision_once() {
    let (mut t, d) = setup(json!([webhook()]));
    t.edit(Some(t.tasks[0].clone()), &d);
    t.editor.as_mut().unwrap().fields.prompt = "Draft".into();
    t.detach();
    assert!(t.visible() && !t.open);
    t.open();
    assert!(t.window.as_ref().unwrap().focus);
    assert!(t.tick(true).is_none() && !t.busy());
    assert_eq!(t.editor.as_ref().unwrap().fields.prompt, "Draft");
    let cmd = t.submit(&d).unwrap();
    t.dock();
    assert!(t.open && t.window.is_none() && t.busy());
    assert!(t.submit(&d).is_none());
    t.detach();
    t.receive(&accepted(&cmd));
    let list = t.tick(true).unwrap();
    assert_eq!(list["type"], "automation:list");
    assert_eq!(list["include_latest"], true);
    t.receive(&json!({"type":"automations","request_id":list["request_id"],"items":[]}));
    assert!(t.tasks.is_empty() && t.tick(true).is_none());
    t.close();
    assert!(!t.visible());
}
