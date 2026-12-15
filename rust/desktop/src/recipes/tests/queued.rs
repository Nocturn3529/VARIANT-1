use super::*;

const OWNER: Option<(u64, &str)> = Some((19, "chat-a"));

fn pending() -> Value {
    let (_, mut page) = fixtures(false);
    page["launch_job_id"] = json!("job-1");
    page["launching_recipe_id"] = json!("recipe-1");
    page["process"]["launch_job_id"] = json!("job-1");
    page["process"]["launching_recipe_id"] = json!("recipe-1");
    let recipe = &mut page["items"][0];
    recipe["node_id"] = json!("node");
    recipe["status"] = json!("starting");
    recipe["autostart"] = true.into();
    page["queued_python_launch"] = json!({
        "proof":"a".repeat(64),"category":"remote","job_id":"job-1",
        "recipe_id":"recipe-1","status":"queued","name":"Studio","runtime_id":"llamacpp"
    });
    page
}

fn read(mut page: Value, now: Instant, owner: Option<(u64, &str)>) -> Panel {
    let mut panel = Panel::default();
    panel.bind(owner);
    let inventory = panel.refresh(now).unwrap();
    let list = panel
        .receive(
            &json!({"type":"local-models:result","operation":"get",
        "request_id":inventory["request_id"],"result":fixtures(false).0,"ok":true}),
            now,
        )
        .unwrap();
    assert_eq!(list["type"], "inference:recipes");
    page["type"] = json!("inference:recipes");
    page["request_id"] = list["request_id"].clone();
    assert!(panel.receive(&page, now).is_none());
    assert!(!panel.polling() && !panel.waiting());
    panel
}

pub(crate) fn sample(now: Instant) -> Panel {
    read(pending(), now, OWNER)
}

fn cancel(now: Instant) -> (Panel, Value) {
    let mut panel = read(pending(), now, OWNER);
    panel.choose(Action::CancelQueued, now);
    let command = panel.confirm(now).unwrap();
    assert!(panel.confirm(now).is_none());
    (panel, command)
}

fn accepted(cmd: &Value) -> Value {
    json!({"type":"inference:recipe:cancelled","request_id":cmd["request_id"],
        "id":"recipe-1","job_id":"job-1","checked_proof":"a".repeat(64),"cancelled":true})
}

#[test]
fn only_the_reviewed_queued_job_can_be_cancelled() {
    let now = Instant::now();
    for kind in 0..3 {
        let mut page = pending();
        if kind != 0 {
            page["items"][0].as_object_mut().unwrap().remove("node_id");
            if kind == 1 {
                page["items"][0]["remote_recipe_id"] = json!("remote");
            } else {
                page["items"][0]["runtime_id"] = json!("legacy");
                page["queued_python_launch"]["runtime_id"] = json!("legacy");
                page["queued_python_launch"]["category"] = json!("unsupported_runtime");
            }
        }
        let mut panel = read(page, now, OWNER);
        let job = panel.queued().unwrap();
        assert_eq!(
            job.category,
            if kind == 2 {
                "Unsupported runtime"
            } else {
                "Remote recipe"
            }
        );
        panel.edit(None);
        assert!(panel.draft.is_none());
        for a in [
            Action::Cancel,
            Action::Launch(0),
            Action::Remove(0),
            Action::Stop(0),
            Action::Restart(0),
        ] {
            panel.choose(a, now);
            assert!(panel.review().is_none() && panel.confirm(now).is_none());
        }
        panel.choose(Action::CancelQueued, now);
        assert_eq!(panel.review(), Some(Action::CancelQueued));
        panel.back();
        assert!(panel.confirm(now).is_none());
        panel.choose(Action::CancelQueued, now);
        let command = panel.confirm(now).unwrap();
        assert_eq!(
            command,
            json!({"type":"inference:recipe:cancel-queued","request_id":command["request_id"],
            "job_id":"job-1","id":"recipe-1","expected_proof":"a".repeat(64)})
        );
        assert_eq!(
            Uuid::parse_str(command["request_id"].as_str().unwrap())
                .unwrap()
                .get_version_num(),
            4
        );
        assert!(panel.permits_queued(OWNER, &command, now));
        assert!(!panel.permits_queued(None, &command, now));
        assert!(!panel.permits_queued(Some((20, "chat-a")), &command, now));
        let mut tampered = command.clone();
        tampered["approved"] = true.into();
        assert!(!panel.permits_queued(OWNER, &tampered, now));
        assert!(panel.receive(&accepted(&command), now).is_none());
        assert!(panel.book.is_none() && panel.queued().is_none());
        assert!(panel.notice.unwrap().contains("launch cancelled"));
        assert!(!panel.permits_queued(OWNER, &command, now));
        assert!(panel.tick(now + Duration::from_secs(301)).is_none());
        assert!(panel.refresh(now).is_some());
    }
}

#[test]
fn inconsistent_proof_or_inventory_never_uses_plain_cancel_or_rechecks() {
    let now = Instant::now();
    let mut changes: Vec<(&str, Value)> = vec![
        ("/launch_job_id", json!("job-2")),
        ("/launching_recipe_id", json!("recipe-2")),
        ("/process/launch_job_id", json!("job-2")),
        ("/process/launching_recipe_id", json!("recipe-2")),
        ("/items/0/status", json!("running")),
        ("/items/0/node_id", json!("")),
        ("/items/0/name", json!("other")),
        ("/items/0/runtime_id", json!("other")),
        ("/queued_python_launch/status", json!("running")),
        ("/queued_python_launch/job_id", json!("other")),
        ("/queued_python_launch/recipe_id", json!("other")),
        (
            "/queued_python_launch/category",
            json!("unsupported_runtime"),
        ),
        ("/queued_python_launch/proof", json!("A".repeat(64))),
        ("/queued_python_launch/proof", json!("a".repeat(63))),
        ("/guarded_controls", json!(false)),
        ("/queued_python_launch", Value::Null),
        (
            "/items",
            json!([pending()["items"][0], pending()["items"][0]]),
        ),
    ];
    let mut extra = pending()["queued_python_launch"].clone();
    extra["other"] = true.into();
    changes.push(("/queued_python_launch", extra));
    for (pointer, value) in changes {
        let mut page = pending();
        *page.pointer_mut(pointer).unwrap() = value;
        let mut panel = read(page, now, OWNER);
        assert!(panel.queued().is_none(), "{pointer}");
        for action in [Action::CancelQueued, Action::Cancel, Action::Launch(0)] {
            panel.choose(action, now);
            assert!(panel.confirm(now).is_none(), "{pointer}");
        }
    }
    let mut page = pending();
    page.as_object_mut().unwrap().remove("queued_python_launch");
    assert!(read(page, now, OWNER).queued().is_none());
    assert!(read(pending(), now, None).queued().is_none());
}

#[test]
fn expired_replaced_and_cross_owner_reviews_do_not_send() {
    let now = Instant::now();
    for owner in [None, Some((20, "chat-a")), Some((19, "chat-b"))] {
        let mut panel = read(pending(), now, OWNER);
        panel.choose(Action::CancelQueued, now);
        panel.bind(owner);
        panel.bind(OWNER);
        assert!(panel.queued().is_none() && panel.confirm(now).is_none());
    }
    let mut panel = read(pending(), now, OWNER);
    panel.choose(Action::CancelQueued, now + Duration::from_secs(290));
    assert!(panel.review().is_some());
    assert!(panel.confirm(now + Duration::from_secs(300)).is_none());
    let mut panel = read(pending(), now, OWNER);
    panel.choose(Action::CancelQueued, now);
    panel.book.as_mut().unwrap().job = "replacement".into();
    assert!(panel.confirm(now).is_none());
    let mut panel = read(pending(), now, OWNER);
    panel.refresh(now).unwrap();
    assert!(panel.queued().is_none());
}

#[test]
fn a_different_running_recipe_withholds_the_queued_cancellation() {
    let (data, mut live) = fixtures(true);
    let inventory = Inventory::parse(&data).unwrap();
    let mut page = pending();
    live["items"][0]["id"] = json!("active");
    page["items"]
        .as_array_mut()
        .unwrap()
        .push(live["items"][0].clone());
    page["active_recipe_id"] = json!("active");
    page["process"] = live["process"].take();
    page["process"]["recipe_id"] = json!("active");
    page["process"]["launching_recipe_id"] = page["launching_recipe_id"].clone();
    page["process"]["launch_job_id"] = page["launch_job_id"].clone();
    let book = Book::parse(&page, &inventory, Some(Instant::now())).unwrap();
    assert_eq!(book.active, Some(1));
    assert_eq!(book.starting, Some(0));
    assert!(book.queued.is_none() && !book.guarded);
}

#[test]
fn receipt_requires_all_identities_and_a_positive_cancellation() {
    let now = Instant::now();
    for (key, value) in [
        ("id", json!("other")),
        ("job_id", json!("other")),
        ("checked_proof", json!("b".repeat(64))),
        ("cancelled", json!(false)),
        ("extra", json!(true)),
    ] {
        let (mut panel, cmd) = cancel(now);
        let mut reply = accepted(&cmd);
        reply[key] = value;
        assert!(panel.receive(&reply, now).is_none());
        assert!(panel.notice.unwrap().contains("unconfirmed"));
        assert!(panel.queued().is_none() && panel.confirm(now).is_none());
        assert!(panel.receive(&accepted(&cmd), now).is_none());
        assert!(panel.notice.unwrap().contains("unconfirmed"));
    }
    let (mut panel, cmd) = cancel(now);
    let mut other = accepted(&cmd);
    other["request_id"] = json!("other");
    assert!(panel.receive(&other, now).is_none());
    assert!(panel.waiting());
    assert!(panel.failed(
        &json!({"type":"error","request_id":cmd["request_id"],"error":"queued_recipe_unavailable"})
    ));
    assert!(panel.notice.unwrap().contains("could not be cancelled"));
    assert!(panel.queued().is_none() && panel.tick(now).is_none());
    let (mut panel, cmd) = cancel(now);
    assert!(
        panel
            .receive(&accepted(&cmd), now + Duration::from_secs(21))
            .is_none()
    );
    assert!(panel.notice.unwrap().contains("unconfirmed"));
    assert!(panel.queued().is_none() && panel.tick(now).is_none());
}
