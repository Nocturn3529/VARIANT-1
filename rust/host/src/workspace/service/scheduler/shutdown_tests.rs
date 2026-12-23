use super::{execute, Guard, Handler, JobOutcome, WorkService, LEASE};
use crate::workspace::AutomationService;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tempfile::{tempdir, TempDir};
use tokio::{
    sync::{mpsc, oneshot},
    time::timeout,
};

const WAIT: Duration = Duration::from_secs(5);
const KIND: &str = "fixture.quit";

fn fixture() -> (TempDir, WorkService) {
    for name in [
        "VARIANT1_WORK_DB",
        "VARIANT1_CONFIG",
        "VARIANT1_AUTOMATIONS",
    ] {
        assert!(std::env::var_os(name).is_none());
    }
    let root = tempdir().unwrap();
    let work = WorkService::open(root.path(), "quit", 1).unwrap();
    (root, work)
}

fn request(id: &str) -> Value {
    json!({"kind":KIND,"job_id":id,"owner_id":"chat:test","scope":{"chat_id":"chat:test"},"input_manifest":{"value":id}})
}

fn counts(work: &WorkService) -> (i64, i64, i64) {
    work.access(|db| Ok(db.query_row(
        "SELECT (SELECT count(*) FROM work_job), (SELECT count(*) FROM work_event), (SELECT count(*) FROM work_outbox)",
        [], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?))
    )?)).unwrap()
}

#[tokio::test]
async fn shutdown_during_eligibility_rolls_back_lease_attempt_and_events() {
    let (root, work) = fixture();
    work.enqueue(&request("queued")).unwrap();
    let queued = work.get("queued").unwrap();
    let before = counts(&work);
    let owner = work.clone();
    let guard: Guard = Arc::new(move |_| {
        owner.begin_shutdown();
        true
    });
    let eligible = BTreeMap::from([(KIND.to_owned(), Some(guard))]);
    assert!(work.admit(&eligible).is_err());
    assert_eq!(work.get("queued").unwrap(), queued);
    assert_eq!(counts(&work), before);
    assert_eq!(work.active_jobs(), 0);
    assert!(work.claim(&[KIND], LEASE).is_err());
    assert!(work.enqueue(&request("late")).is_err());
    assert!(work.start().await.is_err());
    work.shutdown().await.unwrap();
    let reopened = WorkService::open(root.path(), "second", 1).unwrap();
    assert_eq!(reopened.get("queued").unwrap(), queued);
    let lease = reopened.claim(&[KIND], LEASE).unwrap().unwrap();
    assert_eq!(reopened.start_job(&lease, true).unwrap()["attempt"], 1);
    reopened.settle(&lease, "succeeded", &Value::Null).unwrap();
    reopened.shutdown().await.unwrap();
}

#[tokio::test]
async fn an_existing_lease_cannot_start_after_quit() {
    let (_root, work) = fixture();
    work.enqueue(&request("leased")).unwrap();
    let lease = work.claim(&[KIND], LEASE).unwrap().unwrap();
    let before = work.get("leased").unwrap();
    work.begin_shutdown();
    assert!(work.start_job(&lease, true).is_err());
    assert_eq!(work.get("leased").unwrap(), before);
    work.settle(&lease, "cancelled", &Value::Null).unwrap();
    work.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_committed_start_cannot_invoke_a_handler_after_quit() {
    let (_root, work) = fixture();
    work.enqueue(&request("running")).unwrap();
    let (lease, job) = work
        .admit(&BTreeMap::from([(KIND.to_owned(), None)]))
        .unwrap()
        .unwrap();
    let invoked = Arc::new(AtomicBool::new(false));
    let mark = invoked.clone();
    let handler: Handler = Arc::new(move |_| {
        mark.store(true, Ordering::Release);
        Box::pin(async { JobOutcome::Succeeded(json!({})) })
    });
    let stop = work.0.dispatch.stop.subscribe();
    work.begin_shutdown();
    assert!(!*stop.borrow());
    timeout(WAIT, execute(work.clone(), lease, job, handler, stop))
        .await
        .unwrap();
    assert!(!invoked.load(Ordering::Acquire));
    assert_eq!(work.get("running").unwrap()["status"], "cancelled");
    assert_eq!(work.active_jobs(), 0);
    work.shutdown().await.unwrap();
}

#[tokio::test]
async fn passive_reads_leave_dispatch_open_and_quit_retains_inflight_receipts() {
    for commit in [false, true] {
        let (_root, work) = fixture();
        let (tx, mut rx) = mpsc::unbounded_channel();
        work.register_job_handler(KIND, 1, move |_| {
            let (release, wait) = oneshot::channel::<()>();
            tx.send(release).unwrap();
            async move {
                wait.await.unwrap();
                if commit {
                    JobOutcome::Commit(Box::new(|_, _, _| {
                        Ok(json!({"status":"succeeded","result_ref":"receipt"}))
                    }))
                } else {
                    JobOutcome::Confirmed(json!({"result_ref":"receipt"}))
                }
            }
        })
        .unwrap();
        work.start().await.unwrap();
        assert_eq!(work.active_jobs(), 0);
        assert_eq!(work.state()["started"], true);
        work.enqueue(&request("started")).unwrap();
        let release = timeout(WAIT, rx.recv()).await.unwrap().unwrap();
        assert_eq!(work.active_jobs(), 1);
        work.enqueue(&request("waiting")).unwrap();
        let waiting = work.get("waiting").unwrap();
        work.begin_shutdown();
        work.begin_shutdown();
        assert_eq!(work.state()["started"], false);
        assert_eq!(work.active_jobs(), 1);
        let mut changed = work.0.changed.subscribe();
        release.send(()).unwrap();
        timeout(WAIT, async {
            while work.active_jobs() != 0 {
                changed.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        let row = work.get("started").unwrap();
        assert_eq!(row["status"], "succeeded");
        assert_eq!(row["result_ref"], "receipt");
        assert_eq!(work.get("waiting").unwrap(), waiting);
        timeout(WAIT, work.shutdown()).await.unwrap().unwrap();
        assert!(rx.try_recv().is_err());
    }
}

#[tokio::test]
async fn quit_inside_route_review_preserves_automation_file_and_queue() {
    for source in ["schedule", "webhook", "manual"] {
        let (root, work) = fixture();
        let automations = AutomationService::open(&work).unwrap();
        let owner = Arc::downgrade(&work.0);
        let closing = Arc::new(AtomicBool::new(false));
        let arm = closing.clone();
        automations
            .set_route_validator(move |_| {
                if arm.swap(false, Ordering::AcqRel) {
                    WorkService(owner.upgrade().unwrap()).begin_shutdown();
                }
                true
            })
            .unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let invoked = calls.clone();
        automations
            .register_executor(1, move |_| {
                invoked.fetch_add(1, Ordering::AcqRel);
                async { JobOutcome::Succeeded(json!({})) }
            })
            .unwrap();
        work.start().await.unwrap();
        let trigger = if source == "webhook" {
            json!({"type":"webhook"})
        } else {
            json!({"type":"interval","seconds":60})
        };
        let added = automations
            .handle(
                &json!({
                    "type":"automation:add","name":"fixture","prompt":"fixture",
                    "trigger":trigger,"request_id":"fixture","create_request_id":"add"
                }),
                Some(&json!({"mode":"cloud","provider":"fixture","model":"model-a"})),
            )
            .await
            .unwrap();
        assert_eq!(added[0]["type"], "automation:accepted", "{added:?}");
        let file = root.path().join("config/automations.json");
        let original = fs::read(&file).unwrap();
        let task = &serde_json::from_slice::<Value>(&original).unwrap()["tasks"][0];
        let before = counts(&work);
        closing.store(true, Ordering::Release);
        match source {
            "schedule" => {
                let at = task["schedule_started_at"].as_f64().unwrap() + 61.0;
                assert!(AutomationService::is_due(task, at));
                assert!(automations.poll_due(at).is_err());
            }
            "manual" => {
                let reply = automations
                    .handle(
                        &json!({"type":"automation:run","id":task["id"],"request_id":"run"}),
                        None,
                    )
                    .await
                    .unwrap();
                assert_eq!(reply[0]["type"], "automation:error");
            }
            _ => {
                let token = task["trigger"]["token"].as_str().unwrap().to_owned();
                assert!(automations
                    .webhook(token, "request".into(), "fixture".into())
                    .await
                    .is_err());
            }
        }
        assert!(!closing.load(Ordering::Acquire), "{source}");
        automations.begin_shutdown();
        automations.begin_shutdown();
        assert_eq!(counts(&work), before);
        assert_eq!(fs::read(&file).unwrap(), original);
        assert_eq!(calls.load(Ordering::Acquire), 0);
        automations.shutdown().await.unwrap();
        work.shutdown().await.unwrap();
    }
}
