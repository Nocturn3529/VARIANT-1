use rusqlite::Connection;
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tempfile::{tempdir, TempDir};
use tokio::{
    sync::{mpsc, Semaphore},
    time::{sleep, timeout},
};
use variant1_host::workspace::{JobOutcome, WorkService};

const WAIT: Duration = Duration::from_secs(5);

#[tokio::test]
async fn disabling_dispatch_keeps_queued_work_inert_without_disabling_reads() {
    let (_root, work, _db) = fixture(1);
    queue(&work, "fixture.job", "original");
    let original = work.get("original").unwrap();
    work.register_job_handler("fixture.job", 1, |_| async { panic!("unexpected handler") })
        .unwrap();
    work.disable_dispatch().await.unwrap();
    assert!(work.claim(&["fixture.job"], WAIT).is_err());
    assert!(work.start().await.is_err());
    assert!(work.enqueue(&json!({
        "job_id":"blocked","kind":"fixture.job","scope":{"chat_id":"chat:a"},"owner_id":"chat:a",
        "input_manifest":{"value":"blocked"}
    })).unwrap_err().to_string().contains("work service stopping"));
    assert_eq!(work.get("original").unwrap(), original);
    assert!(work.get("blocked").is_err());
    work.shutdown().await.unwrap();
}

fn fixture(capacity: usize) -> (TempDir, WorkService, Connection) {
    assert!(std::env::var_os("VARIANT1_WORK_DB").is_none());
    let dir = tempdir().unwrap();
    let service = WorkService::open(dir.path(), "native", capacity).unwrap();
    let db = Connection::open(dir.path().join("data/work/work.sqlite3")).unwrap();
    (dir, service, db)
}

fn queue(work: &WorkService, kind: &str, id: &str) {
    work.enqueue(&json!({
        "job_id":id,"kind":kind,"scope":{"chat_id":"chat:a"},"owner_id":"chat:a",
        "input_manifest":{"value":id},"max_attempts":3,"retry_policy":{"on_lease_expiry":"retry"}
    }))
    .unwrap();
}

async fn job(work: &WorkService, id: &str, status: &str) -> Value {
    timeout(WAIT, async {
        loop {
            let row = work.get(id).unwrap();
            if row["status"] == status {
                return row;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{id} never became {status}: {:?}", work.get(id)))
}

async fn receive<T>(rx: &mut mpsc::UnboundedReceiver<T>) -> T {
    timeout(WAIT, rx.recv()).await.unwrap().unwrap()
}

#[tokio::test]
async fn admission_honors_kinds_capacity_and_due_time_without_drain_by_default() {
    let (_root, work, db) = fixture(2);
    let release = Arc::new(Semaphore::new(0));
    let (tx, mut rx) = mpsc::unbounded_channel();
    for kind in ["first", "second"] {
        let tx = tx.clone();
        let release = release.clone();
        work.register_job_handler(kind, 1, move |ctx| {
            let tx = tx.clone();
            let release = release.clone();
            async move {
                assert_eq!(ctx.job()["status"], "running");
                tx.send(ctx.job()["kind"].clone()).unwrap();
                release.acquire().await.unwrap().forget();
                JobOutcome::Succeeded(json!({"result_ref":ctx.job()["job_id"]}))
            }
        })
        .unwrap();
    }
    assert!(work
        .register_job_handler("first", 1, |_| async { JobOutcome::Cancelled })
        .is_err());
    queue(&work, "first", "a");
    queue(&work, "first", "b");
    queue(&work, "unknown", "never");
    queue(&work, "second", "c");
    work.enqueue(&json!({"job_id":"future","kind":"second","available_at":4_000_000_000.0}))
        .unwrap();
    work.start().await.unwrap();
    work.start().await.unwrap();
    assert!(work
        .register_job_handler("other", 1, |_| async { JobOutcome::Cancelled })
        .is_err());
    let left = receive(&mut rx).await;
    let right = receive(&mut rx).await;
    assert_ne!(left, right);
    assert_eq!(
        work.state()["scheduler"],
        json!({"running":true,"registered_kinds":["first","second"],"active_jobs":2})
    );
    assert_eq!(work.get("b").unwrap()["status"], "queued");
    release.add_permits(3);
    assert_eq!(receive(&mut rx).await, "first");
    for id in ["a", "b", "c"] {
        let row = job(&work, id, "succeeded").await;
        assert_eq!(row["result_ref"], id);
        assert_eq!(row["attempt"], 1);
    }
    for id in ["never", "future"] {
        assert_eq!(work.get(id).unwrap()["status"], "queued")
    }
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM work_outbox WHERE status!='pending'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    work.shutdown().await.unwrap();
    assert_eq!(work.state()["scheduler"]["running"], false);
}

#[tokio::test]
async fn publication_evidence_and_terminal_receipt_commit_together_or_roll_back() {
    let (_root, work, db) = fixture(1);
    db.execute_batch("CREATE TABLE evidence(job_id TEXT PRIMARY KEY);")
        .unwrap();
    work.register_job_handler("publish", 1, |ctx| async move {
        ctx.progress(&json!({"first":1})).await.unwrap();
        ctx.progress(&json!({"second":2})).await.unwrap();
        JobOutcome::Commit(Box::new(move |db, job, append| {
            assert_eq!(job["status"], "running");
            assert_eq!(job["progress"], json!({"first":1,"second":2}));
            let id = job["job_id"].as_str().unwrap();
            db.execute("INSERT INTO evidence VALUES(?)", [id])?;
            append(&json!({"aggregate_kind":"publication","aggregate_id":id,
                "event_type":"publication.saved","scope":job["scope"]}))?;
            if id == "bad" {
                anyhow::bail!("failed after append")
            }
            Ok(json!({"status":"succeeded","result_ref":"published"}))
        }))
    })
    .unwrap();
    for id in ["good", "bad"] {
        queue(&work, "publish", id)
    }
    work.start().await.unwrap();
    let good = job(&work, "good", "succeeded").await;
    assert_eq!(good["result_ref"], "published");
    assert_eq!(job(&work, "bad", "unknown_effect").await["attempt"], 1);
    assert_eq!(
        db.query_row("SELECT group_concat(job_id) FROM evidence", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "good"
    );
    assert_eq!(
        db.query_row(
            "SELECT group_concat(aggregate_id) FROM work_event WHERE aggregate_kind='publication'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "good"
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM work_event WHERE event_type='job.progressed'",
            [],
            |r| r.get::<_, usize>(0)
        )
        .unwrap(),
        4
    );
    let sequence = db
        .query_row(
            "SELECT sequence FROM work_event WHERE aggregate_kind='publication'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap();
    assert_eq!(sequence + 1, good["event_cursor"]);
    work.shutdown().await.unwrap();
}

#[tokio::test]
async fn late_cancellation_preserves_only_already_confirmed_evidence() {
    let (_root, work, _db) = fixture(1);
    let (tx, mut rx) = mpsc::unbounded_channel();
    work.register_job_handler("control", 1, move |ctx| {
        let tx = tx.clone();
        async move {
            tx.send(()).unwrap();
            ctx.cancelled().await;
            let data = json!({"result_ref":"checkpoint:42","progress":{"generation":3}});
            if ctx.job()["job_id"] == "recorded" {
                JobOutcome::Confirmed(data)
            } else {
                JobOutcome::Succeeded(data)
            }
        }
    })
    .unwrap();
    work.start().await.unwrap();
    for id in ["recorded", "ordinary"] {
        queue(&work, "control", id);
        receive(&mut rx).await;
        let msg = json!({"type":"work:job:cancel","job_id":id,"request_id":id});
        assert_eq!(
            work.handle(&msg, "chat:a").await.unwrap()["type"],
            "work:accepted"
        );
        let row = job(&work, id, "cancelled").await;
        assert_eq!(row["attempt"], 1);
        if id == "recorded" {
            assert_eq!(row["result_ref"], "checkpoint:42");
            assert_eq!(row["progress"]["generation"], 3);
        } else {
            assert_ne!(row["result_ref"], "checkpoint:42");
            assert!(row["progress"]["generation"].is_null());
        }
    }
    work.shutdown().await.unwrap();
}

#[tokio::test]
async fn websocket_cancellation_interrupts_one_owner_and_fences_publication() {
    let (_root, work, _db) = fixture(1);
    let calls = Arc::new(AtomicUsize::new(0));
    let (tx, mut rx) = mpsc::unbounded_channel();
    let count = calls.clone();
    work.register_job_handler("publish", 1, move |ctx| {
        let tx = tx.clone();
        let count = count.clone();
        async move {
            tx.send("ready").unwrap();
            ctx.cancelled().await;
            assert!(ctx.cancellation_requested());
            assert!(ctx.progress(&json!({"late":true})).await.is_err());
            tx.send("cancelled").unwrap();
            JobOutcome::Commit(Box::new(move |_, _, _| {
                count.fetch_add(1, Ordering::SeqCst);
                Ok(json!({"status":"succeeded"}))
            }))
        }
    })
    .unwrap();
    queue(&work, "publish", "cancel");
    work.start().await.unwrap();
    assert_eq!(receive(&mut rx).await, "ready");
    let msg = json!({"type":"work:job:cancel","job_id":"cancel","request_id":"cancel-req","expected_version":3});
    assert_eq!(
        work.handle(&msg, "chat:b").await.unwrap()["error"],
        "job_outside_active_chat"
    );
    let result = work.handle(&msg, "chat:a").await.unwrap();
    assert_eq!(result["type"], "work:accepted");
    assert_eq!(result["job"]["cancel_requested"], true);
    assert_eq!(receive(&mut rx).await, "cancelled");
    assert_eq!(job(&work, "cancel", "cancelled").await["attempt"], 1);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    work.shutdown().await.unwrap();
}

#[tokio::test]
async fn shutdown_drains_cooperation_and_prevents_replay_of_unconfirmed_handlers() {
    let (root, work, db) = fixture(2);
    let (tx, mut rx) = mpsc::unbounded_channel();
    work.register_job_handler("once", 2, move |ctx| {
        let tx = tx.clone();
        async move {
            tx.send(()).unwrap();
            if ctx.job()["job_id"] == "hang" {
                std::future::pending::<()>().await
            }
            ctx.cancelled().await;
            JobOutcome::Cancelled
        }
    })
    .unwrap();
    queue(&work, "once", "stop");
    queue(&work, "once", "hang");
    work.start().await.unwrap();
    receive(&mut rx).await;
    receive(&mut rx).await;
    timeout(WAIT, work.shutdown()).await.unwrap().unwrap();
    let reopened = WorkService::open(root.path(), "reopened", 2).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let started = calls.clone();
    reopened
        .register_job_handler("once", 2, move |_| {
            started.fetch_add(1, Ordering::SeqCst);
            async { JobOutcome::Cancelled }
        })
        .unwrap();
    reopened.start().await.unwrap();
    assert_eq!(reopened.get("stop").unwrap()["status"], "cancelled");
    assert_eq!(reopened.get("hang").unwrap()["status"], "unknown_effect");
    assert_eq!(
        db.query_row("SELECT sum(attempt) FROM work_job", [], |r| r
            .get::<_, usize>(0))
            .unwrap(),
        2
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    reopened.shutdown().await.unwrap();
}

#[tokio::test]
async fn expired_lease_cannot_commit_even_if_retry_was_requested() {
    let (_root, work, db) = fixture(1);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let count = Arc::new(AtomicUsize::new(0));
    let called = count.clone();
    work.register_job_handler("once", 1, move |ctx| {
        let tx = tx.clone();
        let called = called.clone();
        async move {
            tx.send(()).unwrap();
            ctx.cancelled().await;
            JobOutcome::Commit(Box::new(move |_, _, _| {
                called.fetch_add(1, Ordering::SeqCst);
                Ok(json!({"status":"succeeded"}))
            }))
        }
    })
    .unwrap();
    queue(&work, "once", "lost");
    work.start().await.unwrap();
    receive(&mut rx).await;
    db.execute(
        "UPDATE work_job SET lease_expires_at=0 WHERE job_id='lost'",
        [],
    )
    .unwrap();
    assert_eq!(work.reconcile().unwrap()["unknown_effect_jobs"], 1);
    assert_eq!(job(&work, "lost", "unknown_effect").await["attempt"], 1);
    work.shutdown().await.unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn automation_receipts_require_exact_manual_identity_and_do_not_start_agents() {
    let (_root, work, db) = fixture(1);
    let receipt = json!({"type":"automation:run:get","request_id":"r","id":"task"});
    let row=work.enqueue(&json!({
        "kind":"automation.execute.v1","owner_kind":"automation","owner_id":"task","idempotency_key":"automation:task:manual:r",
        "input_manifest":{"trigger_source":"manual","task":{"id":"task","prompt":"private"}}
    })).unwrap();
    work.start().await.unwrap();
    assert_eq!(
        work.handle(&receipt, "chat:a").await.unwrap(),
        json!({
            "type":"automation:accepted","id":"task","action":"run","request_id":"r","job_id":row["job_id"],"status":"queued"
        })
    );
    for (key, value, code) in [
        ("id", json!("another"), "automation_run_unknown"),
        ("request_id", json!("wrong"), "automation_run_unknown"),
        ("request_id", json!("r "), "automation_run_unknown"),
        ("request_id", json!(false), "invalid_request_id"),
        ("request_id", json!("k".repeat(257)), "invalid_request_id"),
    ] {
        let mut request = receipt.clone();
        request[key] = value;
        assert_eq!(
            work.handle(&request, "chat:a").await.unwrap()["error"],
            code
        );
    }
    assert_eq!(
        db.query_row("SELECT sum(attempt) FROM work_job", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    work.shutdown().await.unwrap();
}

#[tokio::test]
async fn outbox_redelivery_is_ordered_and_requires_positive_acknowledgement() {
    let (_root, work, db) = fixture(2);
    let first = work
        .append_event(
            &json!({"aggregate_kind":"task","aggregate_id":"one","event_type":"task.ready"}),
        )
        .unwrap();
    let later = work
        .append_event(
            &json!({"aggregate_kind":"task","aggregate_id":"two","event_type":"task.ready"}),
        )
        .unwrap();
    db.execute("UPDATE work_outbox SET lease_owner='former',status='leased',lease_expires_at=0,lease_epoch=5 WHERE event_sequence=1",[]).unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let attempts = Arc::new(AtomicUsize::new(0));
    work.register_event_sink(move |event| {
        let tx = tx.clone();
        let attempts = attempts.clone();
        async move {
            tx.send(event).unwrap();
            if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                anyhow::bail!("transient local consumer failure")
            }
            Ok(())
        }
    })
    .unwrap();
    assert!(work.register_event_sink(|_| async { Ok(()) }).is_err());
    work.start().await.unwrap();
    assert_eq!(receive(&mut rx).await, first);
    assert_eq!(receive(&mut rx).await, first);
    assert_eq!(receive(&mut rx).await, later);
    timeout(WAIT, async {
        while db
            .query_row(
                "SELECT count(*) FROM work_outbox WHERE status='delivered'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
            != 2
        {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        db.query_row(
            "SELECT attempts,lease_epoch FROM work_outbox WHERE event_sequence=1",
            [],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
        )
        .unwrap(),
        (2, 7)
    );
    assert_eq!(
        db.query_row(
            "SELECT attempts FROM work_outbox WHERE event_sequence=2",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    work.shutdown().await.unwrap();
}

#[tokio::test]
async fn outbox_shutdown_preserves_unconfirmed_delivery_and_rejects_replaced_lease() {
    let (_root, work, db) = fixture(1);
    work.append_event(
        &json!({"aggregate_kind":"test","aggregate_id":"e","event_type":"test.data"}),
    )
    .unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    work.register_event_sink(move |_| {
        let tx = tx.clone();
        async move {
            tx.send(()).unwrap();
            std::future::pending().await
        }
    })
    .unwrap();
    work.start().await.unwrap();
    receive(&mut rx).await;
    db.execute(
        "UPDATE work_outbox SET lease_epoch=lease_epoch+1,lease_owner='new' WHERE event_sequence=1",
        [],
    )
    .unwrap();
    timeout(WAIT, work.shutdown()).await.unwrap().unwrap();
    assert_eq!(
        db.query_row(
            "SELECT status,lease_owner FROM work_outbox WHERE event_sequence=1",
            [],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        )
        .unwrap(),
        ("leased".into(), "new".into())
    );
}

#[tokio::test]
#[ignore = "checks one real 20-second heartbeat interval"]
async fn running_job_extends_lease_without_revising_user_progress() {
    let (_root, work, _db) = fixture(1);
    let (tx, mut rx) = mpsc::unbounded_channel();
    work.register_job_handler("slow", 1, move |ctx| {
        let tx = tx.clone();
        async move {
            tx.send(ctx.job()["lease"]["expires_at"].as_f64().unwrap())
                .unwrap();
            ctx.cancelled().await;
            JobOutcome::Cancelled
        }
    })
    .unwrap();
    queue(&work, "slow", "slow");
    work.start().await.unwrap();
    let old = receive(&mut rx).await;
    timeout(Duration::from_secs(35), async {
        loop {
            let current = work.get("slow").unwrap();
            if current["lease"]["expires_at"].as_f64().unwrap() > old {
                assert_eq!(current["revision"], 3);
                break;
            }
            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .unwrap();
    work.shutdown().await.unwrap();
}

#[tokio::test]
async fn agent_jobs_pin_every_assigned_scope_field_and_hide_the_payload() {
    use variant1_host::workspace::job_metadata;
    let (_root, work, _db) = fixture(2);
    let scope = json!({
        "chat_id":"owner", "conversation_id":"conversation", "branch_id":"branch",
        "workspace_id":"workspace", "workspace_revision":4, "goal_id":"goal","goal_run_id":"goal-run",
        "step_id":"step","attempt":1,"worktree_id":"tree","catalog_release_id":"catalog","kernel_generation":2
    });
    let row=work.enqueue(&json!({
        "job_id":"protected","scope":scope,"kind":"fixture","input_manifest":{"private":"never shown"},
        "artifact_refs":["private-data"],"owner_kind":"chat","owner_id":"owner"
    })).unwrap();
    let queued = work.job_status(&scope, "protected").unwrap();
    assert_eq!(queued, job_metadata(&row).unwrap());
    assert_eq!(queued["terminal"], false);
    assert!(queued.get("input_manifest").is_none());
    assert!(queued.get("artifact_refs").is_none());
    assert_eq!(work.job_result(&scope, "protected").unwrap(), queued);
    assert_eq!(
        work.wait_job(&scope, "protected", Duration::ZERO)
            .await
            .unwrap(),
        queued
    );
    for (key, value) in scope.as_object().unwrap() {
        let mut other = scope.clone();
        other[key] = if value.is_string() {
            json!("other")
        } else {
            json!(999)
        };
        assert!(work.job_status(&other, "protected").is_err(), "{key}");
        assert!(work.job_result(&other, "protected").is_err(), "{key}");
        assert!(
            work.wait_job(&other, "protected", Duration::ZERO)
                .await
                .is_err(),
            "{key}"
        );
        assert!(
            work.cancel_scoped_job(&other, "protected", "note", None)
                .is_err(),
            "{key}"
        );
    }
    assert!(work
        .cancel_scoped_job(&scope, "protected", "stale", Some(2))
        .is_err());
    assert_eq!(work.get("protected").unwrap()["cancel_requested"], false);
    let worker = work.clone();
    let context = scope.clone();
    let waiting = tokio::spawn(async move { worker.wait_job(&context, "protected", WAIT).await });
    let lease = work
        .claim(&["fixture"], Duration::from_secs(60))
        .unwrap()
        .unwrap();
    work.start_job(&lease, false).unwrap();
    work.settle(
        &lease,
        "succeeded",
        &json!({
            "progress":{"phase":"saved","message":"ę".repeat(501),"total":20,"private":"sensitive"},
            "result_ref":"artifact:1","diagnostics_ref":"diagnostics:1"
        }),
    )
    .unwrap();
    let status = timeout(WAIT, waiting).await.unwrap().unwrap().unwrap();
    assert_eq!(status, work.job_status(&scope, "protected").unwrap());
    assert_eq!(
        status["progress"],
        json!({"phase":"saved","message":"ę".repeat(500),"total":20})
    );
    assert!(status["terminal"].as_bool().unwrap());
    assert!(status.get("result_ref").is_none());
    let result = work.job_result(&scope, "protected").unwrap();
    assert_eq!(result["result_ref"], "artifact:1");
    assert_eq!(result["diagnostics_ref"], "diagnostics:1");
    assert!(result.get("input_manifest").is_none());
    assert!(work
        .job_result(&json!({"chat_id":"owner"}), "protected")
        .is_err());
    work.shutdown().await.unwrap();
}

#[tokio::test]
async fn idle_kernel_wait_yields_and_unscoped_jobs_are_inaccessible_to_agent_routes() {
    let (_root, work, _db) = fixture(1);
    let scope = json!({"chat_id":"a","workspace_revision":7,"kernel_generation":3});
    work.enqueue(&json!({"job_id":"idle","kind":"kernel","scope":scope,"input_manifest":{"requires_idle_kernel":true}})).unwrap();
    let deferred = timeout(Duration::from_secs(1), work.wait_job(&scope, "idle", WAIT))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(deferred["status"], "deferred");
    let cancelled = work
        .cancel_scoped_job(&scope, "idle", "user request", Some(1))
        .unwrap();
    assert_eq!(cancelled["status"], "cancelled");
    assert_eq!(
        work.wait_job(&scope, "idle", WAIT).await.unwrap(),
        cancelled
    );
    work.enqueue(
        &json!({"job_id":"global","kind":"fixture","owner_kind":"automation","owner_id":"task"}),
    )
    .unwrap();
    assert!(work.job_status(&scope, "global").is_err());
    assert!(work.job_status(&Value::Null, "global").is_err());
    assert!(work
        .cancel_scoped_job(&scope, "global", "denied", None)
        .is_err());
    assert_eq!(work.get("global").unwrap()["status"], "queued");
    work.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancel_control_and_event_history_are_bound_to_the_calling_job_scope() {
    let (_root, work, _db) = fixture(2);
    let scope = json!({"chat_id":"caller","workspace_id":"root","workspace_revision":2});
    let id = "job";
    work.enqueue(&json!({"job_id":id,"kind":"fixture","scope":scope,"input_manifest":{"private":"internal"}})).unwrap();
    let request = json!({
        "method":"cancel","handle":{"service":"work","kind":"job","generation":1,"revision":1,"id":id},
        "arguments":{"reason":"cancel from a cell"}
    });
    assert!(work.job_cancel_control(&scope, &request));
    for (path, value) in [
        ("/method", json!("wait")),
        ("/handle/generation", json!(2)),
        ("/handle/revision", json!(2)),
        ("/handle/revision", json!(0)),
        ("/handle/kind", json!("invalid")),
        ("/handle/service", json!("execution")),
        ("/handle/id", json!("other")),
        ("/arguments", json!({"extra":1})),
        ("/arguments", json!({"reason":false})),
        ("/arguments", json!("not an object")),
    ] {
        let mut invalid = request.clone();
        *invalid.pointer_mut(path).unwrap() = value;
        assert!(!work.job_cancel_control(&scope, &invalid), "{invalid}");
    }
    let mut changed = scope.clone();
    changed["workspace_revision"] = 3.into();
    assert!(!work.job_cancel_control(&changed, &request));
    assert!(work.job_events(&changed, id, 0, 10).is_err());
    let lease = work
        .claim(&["fixture"], Duration::from_secs(15))
        .unwrap()
        .unwrap();
    work.start_job(&lease, false).unwrap();
    assert!(work.job_cancel_control(&scope, &request));
    let first = work.job_events(&scope, id, 0, 2).unwrap();
    assert_eq!(first.as_array().unwrap().len(), 2);
    assert_eq!(first[0]["type"], "job.created");
    assert_eq!(first[1]["type"], "job.leased");
    assert_eq!(first[1]["aggregate"]["kind"], "job");
    assert_eq!(first[1]["scope"]["workspace_id"], "root");
    let cursor = first[1]["sequence"].as_u64().unwrap();
    let accepted = work
        .cancel_scoped_job(&scope, id, "cancel from a cell", None)
        .unwrap();
    assert_eq!(accepted["status"], "running");
    work.settle(&lease, "cancelled", &Value::Null).unwrap();
    work.append_event(
        &json!({"aggregate_kind":"job","aggregate_id":id,"scope":changed,
        "event_type":"foreign.revision","payload":{"private":"hidden"}}),
    )
    .unwrap();
    work.append_event(
        &json!({"aggregate_kind":"job","aggregate_id":"different","scope":scope,
        "event_type":"foreign.other_job"}),
    )
    .unwrap();
    let later = work.job_events(&scope, id, cursor, 500).unwrap();
    let names: Vec<_> = later
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        vec!["job.started", "job.cancel_requested", "job.cancelled"]
    );
    assert_eq!(
        work.job_events(&scope, id, u64::MAX, 500).unwrap(),
        json!([])
    );
    work.shutdown().await.unwrap();
}
