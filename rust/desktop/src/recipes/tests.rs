use super::*;

pub(crate) mod queued;

fn file() -> String {
    std::env::temp_dir()
        .join("Indigo.gguf")
        .to_string_lossy()
        .into_owned()
}

fn fixtures(active: bool) -> (Value, Value) {
    let mut inventory = json!({"guarded_controls":true,
        "installed":[{"id":format!("local_{}","1".repeat(24)),"name":"Indigo.gguf","size_bytes":8,"path":file(),"mmproj":"","active":active,"file_identity":"f".repeat(64)}],
        "runtime":{"ready":active,"switching":false,"managed":true,"model":file(),"pid":null}});
    let mut page = json!({"guarded_controls":true,"active_recipe_id":"","launching_recipe_id":"","launch_job_id":"",
        "process":{"ready":active,"recipe_id":"","launching_recipe_id":"","pid":null},
        "items":[{"id":"recipe-1","name":"Studio","runtime_id":"llamacpp","model_path":file(),"autostart":false,
            "arguments":["private"],"environment":{"option":"private"},"updated_at":1782139630.3421047}]});
    if active {
        for state in [&mut inventory["runtime"], &mut page["process"]] {
            state["pid"] = 41.into();
            state["instance_id"] = "a".repeat(64).into();
        }
        page["active_recipe_id"] = "recipe-1".into();
        page["process"]["recipe_id"] = "recipe-1".into();
        page["process"]["model"] = file().into();
        page["process"]["runtime_id"] = "llamacpp".into();
    }
    (inventory, page)
}

fn open((inventory, mut page): (Value, Value), now: Instant) -> Panel {
    let mut p = Panel::default();
    let request = p.refresh(now).unwrap();
    assert_eq!(request["type"], "local-models:get");
    let list=p.receive(&json!({"type":"local-models:result","request_id":request["request_id"],"operation":"get","ok":true,"result":inventory}),now).unwrap();
    assert_eq!(list["type"], "inference:recipes");
    assert_ne!(list["request_id"], request["request_id"]);
    page["type"] = "inference:recipes".into();
    page["request_id"] = list["request_id"].clone();
    if let Some(recheck) = p.receive(&page, now) {
        assert_eq!(recheck["type"], "local-models:get");
        let follow=p.receive(&json!({"type":"local-models:result","request_id":recheck["request_id"],"operation":"get","ok":true,"result":inventory}),now).unwrap();
        page["request_id"] = follow["request_id"].clone();
        assert!(p.receive(&page, now).is_none());
    }
    assert!(!p.waiting());
    p
}

#[test]
fn only_reviewed_local_fields_and_exact_version_are_saved() {
    let now = Instant::now();
    let mut panel = open(fixtures(false), now);
    panel.edit(Some(0));
    panel.draft.as_mut().unwrap().name = "Updated Δ".into();
    panel.choose(Action::Save(Some(0)), now);
    assert!(panel.refresh(now).is_none());
    panel.back();
    assert!(panel.confirm(now).is_none());
    panel.choose(Action::Save(Some(0)), now);
    let cmd = panel.confirm(now).unwrap();
    assert_eq!(
        cmd,
        json!({"type":"inference:recipe:save","request_id":cmd["request_id"],
        "expected_updated_at":1782139630.3421047,"recipe":{"id":"recipe-1","name":"Updated Δ","model_path":file(),"runtime_id":"llamacpp","mmproj_path":"","autostart":false}})
    );
    assert!(panel.confirm(now).is_none());
    let read=panel.receive(&json!({"type":"inference:recipe:saved","request_id":cmd["request_id"],"recipe":{"id":"recipe-1"}}),now).unwrap();
    assert_eq!(read["type"], "local-models:get");
    assert_ne!(read["request_id"], cmd["request_id"]);
    assert!(
        panel
            .receive(
                &json!({"type":"inference:recipes","request_id":cmd["request_id"]}),
                now
            )
            .is_none()
    );
    assert!(panel.waiting());
}

#[test]
fn repeated_failures_pause_only_launch_and_restart_until_a_fresh_read() {
    let now = Instant::now();
    for active in [false, true] {
        let (models, mut page) = fixtures(active);
        page["items"][0]["crash_loop"] = json!({"blocked":true,"failures":3,"window_s":300});
        page["items"][0]["status"] = "error".into();
        let start = if active {
            Action::Restart(0)
        } else {
            Action::Launch(0)
        };
        let mut p = open((models.clone(), page.clone()), now);
        p.choose(start, now);
        assert!(p.review().is_none() && p.confirm(now).is_none());
        assert!(p.tick(now + Duration::from_secs(301)).is_none());
        assert!(p.command(start).is_none());
        assert_eq!(p.command(Action::Stop(0)).is_some(), active);
        assert_eq!(p.command(Action::Remove(0)).is_some(), !active);
        p.edit(Some(0));
        assert_eq!(p.draft.is_some(), !active);
        page["items"][0]["crash_loop"]["blocked"] = false.into();
        let mut p = open((models, page), now);
        assert!(p.tick(now).is_none());
        p.choose(start, now);
        assert_eq!(p.review(), Some(start));
        p.book.as_mut().unwrap().rows[0].blocked = true;
        assert!(p.confirm(now).is_none());
    }
}

#[test]
fn launch_and_remove_are_versioned_while_running_controls_require_current_instance() {
    let now = Instant::now();
    for (running, action) in [
        (false, Action::Launch(0)),
        (false, Action::Remove(0)),
        (true, Action::Restart(0)),
        (true, Action::Stop(0)),
    ] {
        let mut p = open(fixtures(!running), now);
        p.choose(action, now);
        assert!(p.confirm(now).is_none());
        let mut p = open(fixtures(running), now);
        p.choose(action, now);
        let cmd = p.confirm(now).unwrap();
        assert_eq!(cmd["id"], "recipe-1");
        assert_eq!(cmd["type"], action.command());
        if action != Action::Stop(0) {
            assert_eq!(cmd["expected_updated_at"], 1782139630.3421047);
        }
        if running {
            assert_eq!(cmd["expected_instance"], "a".repeat(64));
        }
        assert!(p.failed(&cmd));
        assert!(p.confirm(now).is_none());
        assert!(p.book.is_none());
    }
    for field in ["instance_id", "recipe_id", "pid", "ready", "model"] {
        let (i, mut b) = fixtures(true);
        b["process"][field] = Value::Null;
        let mut p = open((i, b), now);
        p.choose(Action::Stop(0), now);
        assert!(p.confirm(now).is_none());
    }
}

#[test]
fn cancellation_only_uses_the_pending_job_and_passive_refresh_stops_during_review() {
    let now = Instant::now();
    let (mut i, mut b) = fixtures(false);
    b["launch_job_id"] = "job-123".into();
    b["launching_recipe_id"] = "recipe-1".into();
    b["process"]["launching_recipe_id"] = "recipe-1".into();
    i["runtime"]["switching"] = true.into();
    let mut p = open((i, b), now);
    p.choose(Action::Remove(0), now);
    assert!(p.review().is_none());
    p.choose(Action::Cancel, now);
    assert!(p.tick(now + Duration::from_secs(10)).is_none());
    let cmd = p.confirm(now + Duration::from_secs(15)).unwrap();
    assert_eq!(
        cmd,
        json!({"type":"inference:recipe:cancel","request_id":cmd["request_id"],"job_id":"job-123"})
    );
    assert!(p.tick(now + Duration::from_secs(36)).is_none());
    assert!(p.book.is_none());
    assert!(p.confirm(now).is_none());
}

#[test]
fn no_guesses_when_unavailable_remote_automatic_busy_or_repeated() {
    let now = Instant::now();
    for case in 0..8 {
        let (mut i, mut page) = fixtures(false);
        match case {
            0 => page["guarded_controls"] = false.into(),
            1 => page["items"][0]["node_id"] = "remote".into(),
            2 => page["items"][0]["autostart"] = true.into(),
            3 => page["items"][0]["updated_at"] = Value::Null,
            4 => page["process"]["busy"] = true.into(),
            5 => page["items"][0]["name"] = "bad\u{202e}".into(),
            6 => i["runtime"]["switching"] = true.into(),
            _ => {
                let copy = page["items"][0].clone();
                page["items"].as_array_mut().unwrap().push(copy);
            }
        }
        let mut p = open((i, page), now);
        p.edit(Some(0));
        assert!(p.draft.is_none());
        for a in [Action::Launch(0), Action::Remove(0), Action::Cancel] {
            p.choose(a, now);
            assert!(p.confirm(now).is_none());
        }
    }
}

#[test]
fn an_expired_or_changed_draft_cannot_be_confirmed() {
    let now = Instant::now();
    for changed in [true, false] {
        let mut p = open(fixtures(false), now);
        p.edit(None);
        let draft = p.draft.as_mut().unwrap();
        draft.name = "New".into();
        draft.model = Some(0);
        p.choose(Action::Save(None), now);
        assert!(p.review().is_some());
        let at = if changed {
            p.draft.as_mut().unwrap().name = "Changed".into();
            now
        } else {
            now + Duration::from_secs(120)
        };
        assert!(p.confirm(at).is_none());
        assert!(p.review().is_none());
    }
}

#[test]
fn a_new_engine_between_passive_reads_requires_consistent_identity_before_action() {
    let now = Instant::now();
    let (inventory, mut book) = fixtures(true);
    book["process"]["instance_id"] = "b".repeat(64).into();
    let mut p = open((inventory, book), now);
    assert!(!p.book.as_ref().unwrap().guarded);
    p.choose(Action::Stop(0), now);
    assert!(p.confirm(now).is_none());
    assert!(p.tick(now + Duration::from_secs(10)).is_none());
}

#[test]
fn a_launch_receipt_is_not_a_ready_engine_and_its_job_cannot_be_replayed() {
    let now = Instant::now();
    let mut p = open(fixtures(false), now);
    p.choose(Action::Launch(0), now);
    let launch = p.confirm(now).unwrap();
    let reply = json!({"type":"inference:runtime:process","request_id":launch["request_id"],"job_id":"initial","job_status":"queued"});
    let next = p.receive(&reply, now).unwrap();
    assert_eq!(next["type"], "local-models:get");
    assert!(p.book.is_none());
    assert!(p.receive(&reply, now).is_none());
    assert!(p.confirm(now).is_none());
}
