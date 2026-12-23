use rusqlite::Connection;
use serde_json::{json, Value};
use std::sync::{Arc, Barrier};
use tempfile::{tempdir, TempDir};
use variant1_host::workspace::WorkService;

fn fixture() -> (TempDir, WorkService, Connection) {
    assert!(std::env::var_os("VARIANT1_WORK_DB").is_none());
    let dir = tempdir().unwrap();
    let service = WorkService::open(dir.path(), "first", 1).unwrap();
    let db = Connection::open(dir.path().join("data/work/work.sqlite3")).unwrap();
    (dir, service, db)
}

fn questions() -> Value {
    let options = json!([{"label":"  A ","description":" first  choice "},{"label":"  B ","description":"second choice"}]);
    json!([
        {"question":"  Pick\n one?","header":"Top \t choice","options":options},
        {"question":" Other  options?","header":"複数","multiSelect":true,"options":options}
    ])
}

fn open(work: &WorkService, chat: &str, key: &str) -> Value {
    work.open_clarification(
        chat,
        "run-7",
        key,
        &json!({"chat_id":chat,"workspace_revision":3}),
        &questions(),
    )
    .unwrap()
}

fn counts(db: &Connection) -> (i64, i64, i64) {
    db.query_row("SELECT (SELECT count(*) FROM work_interaction),(SELECT count(*) FROM work_event),(SELECT count(*) FROM work_outbox)",[],
        |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap()
}

#[test]
fn normalization_is_bounded_scoped_and_idempotent() {
    let (_dir, work, db) = fixture();
    let first = open(&work, "a", "k1");
    assert_eq!(first["questions"][0]["id"], "q1");
    assert_eq!(first["questions"][0]["header"], "Top choice");
    assert_eq!(first["questions"][0]["question"], "Pick one?");
    assert_eq!(first["questions"][0]["multiSelect"], false);
    assert_eq!(first["questions"][1]["multiSelect"], true);
    assert_eq!(first, open(&work, "a", "k1"));
    assert!(work
        .open_clarification("b", "run-7", "k1", &json!({"chat_id":"b"}), &questions())
        .is_err());
    assert!(work
        .open_clarification("b", "run-7", "k2", &json!({"chat_id":"a"}), &questions())
        .is_err());
    let mut changed = questions();
    changed[0]["header"] = "changed".into();
    assert!(work
        .open_clarification(
            "a",
            "run-7",
            "k1",
            &json!({"chat_id":"a","workspace_revision":3}),
            &changed
        )
        .is_err());
    let mut invalid = vec![Value::Null, json!([]), json!([{}, {}, {}, {}]), json!([42])];
    for (path, field) in [
        ("/0/header", json!("🚲".repeat(41))),
        ("/0/header", json!("  \t\n")),
        ("/0/question", json!("x".repeat(301))),
        ("/0/options", json!([{}])),
        ("/0/options/0/label", json!("Other")),
        ("/0/options/0/label", json!("b")),
        ("/0/options/0/description", json!("x".repeat(241))),
        ("/1/multiSelect", json!(1)),
    ] {
        let mut q = questions();
        *q.pointer_mut(path).unwrap() = field;
        invalid.push(q);
    }
    let mut q = questions();
    q[1]["unknown"] = 1.into();
    invalid.push(q);
    for q in invalid {
        assert!(
            work.open_clarification("a", "run-7", "invalid", &json!({"chat_id":"a"}), &q)
                .is_err(),
            "{q}"
        );
    }
    assert_eq!(counts(&db), (1, 1, 1));
    let id = first["id"].as_str().unwrap();
    assert!(work
        .resolve_clarification("b", id, "answered", &json!({}))
        .unwrap()
        .is_none());
    assert!(work
        .resolve_clarification("a", id, "answered", &json!({"q2":"wrong"}))
        .unwrap()
        .is_none());
    assert_eq!(
        work.pending_clarifications("a").unwrap(),
        vec![first.clone()]
    );
    assert!(work.pending_clarifications("b").unwrap().is_empty());
    let response=work.resolve_clarification("a",id,"answered",&json!({
        "q1":"🪴".repeat(510),"q2":["  Straße  ","STRASSE","",null," value    two  "],"q3":"irrelevant"
    })).unwrap().unwrap();
    assert_eq!(
        response,
        json!({"interaction_id":id,"status":"answered","answers":{"q1":"🪴".repeat(500),"q2":["Straße","value two"]}})
    );
    assert_eq!(open(&work, "a", "k1"), response);
    assert!(work
        .resolve_clarification("a", id, "skipped", &Value::Null)
        .unwrap()
        .is_none());
    assert!(work.pending_clarifications("a").unwrap().is_empty());
    assert_eq!(counts(&db), (1, 2, 2));
}

#[test]
fn concurrent_terminals_publish_once_and_event_failure_rolls_back() {
    let (_dir, work, db) = fixture();
    let req = open(&work, "a", "race");
    let identity = req["id"].as_str().unwrap();
    db.execute_batch("CREATE TRIGGER reject_terminal BEFORE INSERT ON work_event
        WHEN new.event_type='interaction.answered' BEGIN SELECT RAISE(ABORT,'simulated event failure'); END;").unwrap();
    assert!(work
        .resolve_clarification("a", identity, "answered", &json!({}))
        .is_err());
    assert_eq!(work.pending_clarifications("a").unwrap(), vec![req.clone()]);
    db.execute_batch("DROP TRIGGER reject_terminal").unwrap();
    let barrier = Arc::new(Barrier::new(4));
    let result = std::thread::scope(|scope| {
        let tasks = ["answered", "skipped", "cancelled", "timed_out"].map(|status| {
            let barrier = barrier.clone();
            let work = work.clone();
            scope.spawn(move || {
                barrier.wait();
                work.resolve_clarification("a", identity, status, &json!({"q1":"yes"}))
                    .unwrap()
            })
        });
        tasks
            .into_iter()
            .filter_map(|task| task.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(result.len(), 1);
    assert_eq!(open(&work, "a", "race"), result[0]);
    assert_eq!(counts(&db), (1, 2, 2));
}

#[test]
fn restart_cancels_only_run_owned_open_clarifications() {
    let (dir, work, db) = fixture();
    let one = open(&work, "a", "k1");
    let two = open(&work, "b", "k2");
    let deferred = open(&work, "b", "deferred");
    let goal = open(&work, "a", "goal");
    let done = open(&work, "a", "done");
    db.execute(
        "UPDATE work_interaction SET owner_kind='job' WHERE interaction_id=?",
        [deferred["id"].as_str().unwrap()],
    )
    .unwrap();
    db.execute(
        "UPDATE work_interaction SET kind='other' WHERE interaction_id=?",
        [goal["id"].as_str().unwrap()],
    )
    .unwrap();
    work.resolve_clarification("a", done["id"].as_str().unwrap(), "skipped", &Value::Null)
        .unwrap();
    drop(work);
    let work = WorkService::open(dir.path(), "second", 1).unwrap();
    assert_eq!(work.pending_clarifications("a").unwrap(), vec![one.clone()]);
    assert_eq!(
        work.pending_clarifications("b").unwrap(),
        vec![two, deferred.clone()]
    );
    assert_eq!(work.cancel_abandoned_clarifications().unwrap(), 2);
    assert_eq!(work.cancel_abandoned_clarifications().unwrap(), 0);
    assert!(work.pending_clarifications("a").unwrap().is_empty());
    assert_eq!(work.pending_clarifications("b").unwrap(), vec![deferred]);
    assert_eq!(
        open(&work, "a", "k1"),
        json!({"interaction_id":one["id"],"status":"cancelled","answers":{}})
    );
    assert_eq!(open(&work, "a", "done")["status"], "skipped");
    assert_eq!(counts(&db), (5, 8, 8));
}

#[test]
fn answers_and_terminal_events_survive_reopen_without_duplicate_prompts() {
    let (dir, work, db) = fixture();
    let root = dir.path();
    let first = open(&work, "a", "rust");
    let replies = json!({"q1":"A","q2":["x","X"," y "]});
    work.resolve_clarification("a", first["id"].as_str().unwrap(), "answered", &replies)
        .unwrap()
        .unwrap();
    for status in ["answered", "skipped", "cancelled", "timed_out"] {
        open(&work, "a", status);
    }
    let pending = work.pending_clarifications("a").unwrap();
    drop(work);
    let work = WorkService::open(root, "second", 1).unwrap();
    assert_eq!(work.pending_clarifications("a").unwrap(), pending);
    let value = open(&work, "a", "rust");
    assert_eq!(
        value,
        json!({"interaction_id":first["id"],"status":"answered","answers":{"q1":"A","q2":["x","y"]}})
    );
    for status in ["answered", "skipped", "cancelled", "timed_out"] {
        let req = open(&work, "a", status);
        assert!(pending.contains(&req));
        let result = work
            .resolve_clarification(
                "a",
                req["id"].as_str().unwrap(),
                status,
                &json!({"q1":"A","q2":["x","X"," y "]}),
            )
            .unwrap()
            .unwrap();
        assert_eq!(result, open(&work, "a", status));
        assert_eq!(result["status"], status);
    }
    drop(work);
    let before = counts(&db);
    let work = WorkService::open(root, "third", 1).unwrap();
    assert!(work.pending_clarifications("a").unwrap().is_empty());
    for status in ["answered", "skipped", "cancelled", "timed_out"] {
        assert_eq!(open(&work, "a", status)["status"], status);
    }
    assert_eq!(counts(&db), before);
}
