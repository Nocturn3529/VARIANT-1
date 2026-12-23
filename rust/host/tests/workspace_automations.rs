use rusqlite::Connection;
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tempfile::{tempdir, TempDir};
use tokio::{
    sync::mpsc,
    time::{sleep, timeout},
};
use variant1_host::workspace::{AutomationService, JobOutcome, WorkService};

const WAIT: Duration = Duration::from_secs(5);

fn route() -> Value {
    json!({"mode":"cloud","provider":"fixture","model":"model-a","reasoning_effort":"medium"})
}

fn create() -> Value {
    json!({
        "type":"automation:add","name":"Thé ☕ 🫖","prompt":"नमस्ते\n世界",
        "request_id":"request","create_request_id":"create",
        "trigger":{"type":"interval","seconds":60},"misfire_policy":"skip",
    })
}

fn open(root: &Path) -> (WorkService, AutomationService) {
    for name in [
        "VARIANT1_WORK_DB",
        "VARIANT1_CONFIG",
        "VARIANT1_AUTOMATIONS",
    ] {
        assert!(std::env::var_os(name).is_none());
    }
    let work = WorkService::open(root, "test-worker", 4).unwrap();
    let service = AutomationService::open(&work).unwrap();
    (work, service)
}

fn fixture() -> (TempDir, WorkService, AutomationService) {
    let root = tempdir().unwrap();
    let (work, service) = open(root.path());
    (root, work, service)
}

fn file(root: &Path) -> PathBuf {
    root.join("config/automations.json")
}

fn tasks(root: &Path) -> Value {
    serde_json::from_slice(&fs::read(file(root)).unwrap()).unwrap()
}

fn save(root: &Path, value: &Value) {
    fs::create_dir_all(root.join("config")).unwrap();
    fs::write(file(root), serde_json::to_vec_pretty(value).unwrap()).unwrap();
}

fn database(root: &Path) -> Connection {
    Connection::open(root.join("data/work/work.sqlite3")).unwrap()
}

async fn message(service: &AutomationService, frame: &Value) -> Value {
    service.handle(frame, None).await.unwrap().remove(0)
}

async fn add(service: &AutomationService) -> String {
    let frames = service.handle(&create(), Some(&route())).await.unwrap();
    assert_eq!(frames[0]["type"], "automation:accepted", "{frames:?}");
    assert_eq!(frames[1]["items"][0]["id"], frames[0]["id"]);
    frames[0]["id"].as_str().unwrap().to_owned()
}

async fn wait(work: &WorkService, job: &str, status: &str) -> Value {
    timeout(WAIT, async {
        loop {
            let value = work.get(job).unwrap();
            if value["status"] == status {
                return value;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("expected {status}: {:?}", work.get(job)))
}

#[tokio::test]
async fn disabled_executor_allows_controls_but_never_consumes_a_due_occurrence() {
    let (root, work, service) = fixture();
    work.start().await.unwrap();
    service.start().await.unwrap();
    let list = json!({"type":"automation:list","request_id":"list"});
    assert_eq!(
        message(&service, &list).await,
        json!({"type":"automations","request_id":"list","items":[]})
    );
    assert_eq!(
        message(&service, &json!({"type":"automations:history"})).await,
        json!({"type":"automations:history","items":[],"count":0})
    );
    assert_eq!(
        message(&service, &create()).await["error"],
        "automation_model_route_unavailable"
    );
    assert!(!file(root.path()).exists());
    let id = add(&service).await;
    let before = fs::read(file(root.path())).unwrap();
    let retry = service.handle(&create(), Some(&route())).await.unwrap();
    assert_eq!(retry[0]["id"], id);
    let mut conflict = create();
    conflict["prompt"] = "different".into();
    assert_eq!(
        message(&service, &conflict).await["error"],
        "automation_create_conflict"
    );
    let run = json!({"type":"automation:run","id":id,"request_id":"manual"});
    assert_eq!(
        message(&service, &run).await["error"],
        "automation_executor_unavailable"
    );
    let started = tasks(root.path())["tasks"][0]["schedule_started_at"]
        .as_f64()
        .unwrap();
    service.poll_due(started + 60.0).unwrap();
    assert_eq!(fs::read(file(root.path())).unwrap(), before);
    assert_eq!(
        database(root.path())
            .query_row("SELECT count(*) FROM work_job", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    let mut update = json!({"type":"automation:update","request_id":"toggle","id":id,"trigger":{"type":"weekly","time":"24:01"}});
    assert_eq!(
        message(&service, &update).await["error"],
        "Schedule time must use HH:MM between 00:00 and 23:59."
    );
    update["trigger"] = json!({"type":"weekly","time":"09:30","day":"Fri"});
    update["enabled"] = false.into();
    let frames = service.handle(&update, None).await.unwrap();
    assert_eq!(
        frames[0],
        json!({"type":"automation:accepted","request_id":"toggle","action":"update"})
    );
    assert_eq!(frames[1]["items"][0]["schedule"], "Fri at 09:30");
    assert_eq!(tasks(root.path())["tasks"][0]["cancellation_epoch"], 1);
    let remove = json!({"type":"automation:remove","id":id,"request_id":"remove"});
    let frames = service.handle(&remove, None).await.unwrap();
    assert_eq!(
        frames[0],
        json!({"type":"automation:accepted","request_id":"remove","action":"remove"})
    );
    assert_eq!(frames[1]["items"], json!([]));
    assert_eq!(
        message(&service, &remove).await["error"],
        "automation_not_found"
    );
    service.shutdown().await.unwrap();
    work.shutdown().await.unwrap();
}

#[tokio::test]
async fn manual_once_survives_disabled_definition_and_removal_and_records_history() {
    let (root, work, service) = fixture();
    let seen = Arc::new(AtomicUsize::new(0));
    let calls = seen.clone();
    service
        .register_executor(2, move |ctx| {
            calls.fetch_add(1, Ordering::SeqCst);
            async move {
                let manifest = &ctx.job()["input_manifest"];
                assert_eq!(manifest["trigger_source"], "manual");
                assert_eq!(manifest["task"]["model_route"], route());
                assert_eq!(manifest["checkpoint_scope"], "job");
                JobOutcome::Succeeded(
                    json!({"status":"completed","reply":"  sample\n  local  answer "}),
                )
            }
        })
        .unwrap();
    work.start().await.unwrap();
    let id = add(&service).await;
    message(
        &service,
        &json!({"type":"automation:update","id":id,"enabled":false}),
    )
    .await;
    let run = json!({"type":"automation:run","id":id,"request_id":"m-1"});
    let (a, b, c) = tokio::join!(
        message(&service, &run),
        message(&service, &run),
        message(&service, &run)
    );
    assert_eq!(a["type"], "automation:accepted", "{a}");
    assert_eq!(a["job_id"], b["job_id"]);
    assert_eq!(a["job_id"], c["job_id"]);
    let result = wait(&work, a["job_id"].as_str().unwrap(), "succeeded").await;
    assert_eq!(result["attempt"], 1);
    let history = json!({"type":"automations:history","id":id});
    let report = message(&service, &history).await;
    assert_eq!(
        report["items"][0]["summary"], "sample local answer",
        "{report}"
    );
    assert_eq!(report["items"][0]["status"], "ok");
    assert_eq!(message(&service, &history).await["count"], 1);
    assert_eq!(seen.load(Ordering::SeqCst), 1);
    message(&service, &json!({"type":"automation:remove","id":id})).await;
    service.shutdown().await.unwrap();
    work.shutdown().await.unwrap();
    let (work, service) = open(root.path());
    work.start().await.unwrap();
    let mut lookup = run.clone();
    lookup["type"] = "automation:run:get".into();
    let repeated = message(&service, &run).await;
    assert_eq!(repeated["status"], "succeeded");
    assert_eq!(repeated["job_id"], a["job_id"]);
    assert_eq!(message(&service, &lookup).await, repeated);
    lookup["request_id"] = "m-2".into();
    assert_eq!(
        message(&service, &lookup).await["error"],
        "automation_run_unknown"
    );
    assert_eq!(message(&service, &history).await, report);
    service.shutdown().await.unwrap();
    work.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancel_by_definition_serializes_a_lane_and_preserves_foreign_owners() {
    let (_root, work, service) = fixture();
    let (tx, mut rx) = mpsc::unbounded_channel();
    service
        .register_executor(4, move |ctx| {
            tx.send(ctx.job()["job_id"].clone()).unwrap();
            async move {
                ctx.cancelled().await;
                JobOutcome::Cancelled
            }
        })
        .unwrap();
    work.start().await.unwrap();
    let id = add(&service).await;
    let run = json!({"type":"automation:run","id":id,"request_id":"first"});
    let a = message(&service, &run).await;
    assert_eq!(
        timeout(WAIT, rx.recv()).await.unwrap().unwrap(),
        a["job_id"]
    );
    let b = message(
        &service,
        &json!({"type":"automation:run","id":id,"request_id":"second"}),
    )
    .await;
    wait(&work, b["job_id"].as_str().unwrap(), "running").await;
    let outside = work
        .enqueue(
            &json!({"kind":"automation.execute.v1","owner_kind":"automation","owner_id":id,
        "scope":{"workspace_id":"another"},"available_at":4_500_000_000u64}),
        )
        .unwrap();
    let disabled =
        json!({"type":"automation:update","id":id,"request_id":"toggle","enabled":false});
    assert_eq!(message(&service, &disabled).await["action"], "update");
    for run in [a, b] {
        assert_eq!(
            wait(&work, run["job_id"].as_str().unwrap(), "cancelled").await["cancel_reason"],
            "automation_disabled"
        );
    }
    assert!(rx.try_recv().is_err());
    assert_eq!(
        work.get(outside["job_id"].as_str().unwrap()).unwrap()["status"],
        "queued"
    );
    service.shutdown().await.unwrap();
    work.shutdown().await.unwrap();
}

#[tokio::test]
async fn scheduled_unknown_receipt_retires_a_durable_claim_once_after_restart() {
    let (root, work, service) = fixture();
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let (tx, mut rx) = mpsc::unbounded_channel();
    service
        .register_executor(1, move |ctx| {
            count.fetch_add(1, Ordering::SeqCst);
            tx.send(ctx.job().clone()).unwrap();
            async { JobOutcome::Succeeded(json!({"status":"truncated"})) }
        })
        .unwrap();
    work.start().await.unwrap();
    let id = add(&service).await;
    let started = tasks(root.path())["tasks"][0]["schedule_started_at"]
        .as_f64()
        .unwrap();
    let at = started + 61.0;
    service.poll_due(at).unwrap();
    let job = timeout(WAIT, rx.recv()).await.unwrap().unwrap();
    let manifest = &job["input_manifest"];
    assert_eq!(manifest["trigger_source"], "schedule");
    assert_eq!(manifest["claim_kind"], "scheduled");
    assert_eq!(manifest["task"]["id"], id);
    let saved = tasks(root.path());
    assert_eq!(
        saved["tasks"][0]["scheduled_claim"]["claim_id"],
        manifest["claim_id"]
    );
    assert_eq!(saved["tasks"][0]["last_run"].as_f64(), Some(at));
    wait(&work, job["job_id"].as_str().unwrap(), "unknown_effect").await;
    service.shutdown().await.unwrap();
    work.shutdown().await.unwrap();
    let (work, service) = open(root.path());
    let count = calls.clone();
    service
        .register_executor(1, move |_| {
            count.fetch_add(1, Ordering::SeqCst);
            async { JobOutcome::Cancelled }
        })
        .unwrap();
    work.start().await.unwrap();
    service.poll_due(at + 1.0).unwrap();
    service.poll_due(at + 1.0).unwrap();
    let recovered = tasks(root.path());
    assert!(recovered["tasks"][0]["scheduled_claim"].is_null());
    assert_eq!(
        recovered["tasks"][0]["last_schedule_status"],
        "unknown_effect"
    );
    assert_eq!(
        database(root.path())
            .query_row("SELECT count(*) FROM work_job", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    service.shutdown().await.unwrap();
    work.shutdown().await.unwrap();
}

#[tokio::test]
async fn refusals_preserve_unreadable_future_redirected_and_invalid_documents() {
    let (root, work, service) = fixture();
    work.start().await.unwrap();
    let input = serde_json::to_string(&json!({"tasks":[],"version":2})).unwrap();
    fs::create_dir_all(root.path().join("config")).unwrap();
    for raw in [
        "{",
        "[1]",
        r#"{"tasks":[{"id":"dup"},{"id":"dup"}]}"#,
        &input,
    ] {
        fs::write(file(root.path()), raw).unwrap();
        let reply = service.handle(&create(), Some(&route())).await.unwrap();
        assert_eq!(reply[0]["error"], "automation_persistence_failed");
        assert_eq!(fs::read_to_string(file(root.path())).unwrap(), raw);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let external = tempdir().unwrap();
        let target = file(external.path());
        save(external.path(), &json!({"tasks":[]}));
        fs::remove_file(file(root.path())).unwrap();
        symlink(&target, file(root.path())).unwrap();
        let reply = service.handle(&create(), Some(&route())).await.unwrap();
        assert_eq!(reply[0]["error"], "automation_persistence_failed");
        assert_eq!(tasks(external.path()), json!({"tasks":[]}));
    }
    work.shutdown().await.unwrap();
}

const PYTHON: &str = r#"
import asyncio, json, os, sys, time
from datetime import datetime
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock, patch
from automation.store import AutomationStore, is_due, HAS_CRONITER
from automation.history import AutomationHistoryStore
from host_workflow_service import WorkflowService
from work_fabric.service import WorkService
from ws_automations import register

root = Path(os.environ['VARIANT1_DATA_DIR'])
tasks = AutomationStore(str(root/'config'/'automations.json'))
history = AutomationHistoryStore(str(root/'data'/'automation_history'/'runs.json'))
work = WorkService.open(data_dir=str(root/'data'), worker_id='fixture-python')
runtime = SimpleNamespace(session_runtimes=SimpleNamespace(snapshot=lambda _: {}), kernel=None)
host = SimpleNamespace(automations=tasks, automation_history=history, require_runtime=lambda:runtime)
workflows = WorkflowService(host)
runtime.workflows = workflows
# Use the actual enqueue path while intentionally omitting the scheduler and real agent.
workflows._work = SimpleNamespace(started=True, jobs=work.jobs)
endpoints = {}
def on(*topics):
    def add(callback):
        endpoints.update({key:callback for key in topics})
        return callback
    return add
register(on)
def request(topic, **fields):
    ws=SimpleNamespace(send_json=AsyncMock())
    asyncio.run(endpoints[topic](host,ws,None,{"type":topic,**fields}))
    return ws.send_json.await_args.args[0]
route={"mode":"cloud","provider":"fixture","model":"model-a","reasoning_effort":"medium"}
common = ("Thé ☕ 🫖","नमस्ते\n世界",{"type":"interval","seconds":60})
if sys.argv[1] == 'interrupted':
    at = time.time()
    task = tasks.add(*common,model_route=route)
    with patch('time.time',return_value=at-1000):
        for suffix,when in [('expired',at-900),('current',at)]:
            request('automation:run',id=task['id'],request_id=suffix)
            row = work.repository.lease_next_job('previous-worker',now=when)
            args = dict(lease_owner='previous-worker',lease_epoch=row.lease_epoch)
            work.repository.start_job(row.job_id,now=when,**args)
            work.repository.heartbeat_job(row.job_id,progress={'notification_started':True},now=when,**args)
elif sys.argv[1] == 'seed':
    task=tasks.add(*common,misfire_policy='skip',create_request_id='create',model_route=route)
    uid=task['id']
    at=task['schedule_started_at'] + 61
    scheduled=tasks.claim_due_tasks(at)
    assert len(scheduled)==1
    tasks.admit_trigger(uid,payload='webhook-body',source='webhook',claim_id='trigger:pending')
    tasks.update(uid,{'prompt':'new prompt','model_route':dict(route, model='model-b')})
    manual=request('automation:run', id=uid,request_id='from-python')
    assert manual['status']=='queued', manual
    listing=request('automation:list',request_id='list')
    samples=[]
    triggers=[
        {'type':'daily','time':'09:00'}, {'type':'weekdays'}, {'type':'weekly','day':'Mon'},
        {'type':'interval','seconds':60}, {'type':'interval','seconds':3600},
        {'type':'interval','seconds':'15'}, {'type':'interval','seconds':7.2},
        {'type':'weekly','day':'invalid'}, {'type':'daily','time':'0:10'}, {'type':'webhook'},
    ]
    assert HAS_CRONITER
    triggers += [dict(type='cron',expr=expr) for expr in (
        '0 9 * * *','*/5 * * * *','0 9 * * mon-fri','0 9 13 * fri','0 9 * * * 30',
        '0 9 * * * 30 *', '@daily', '0 9 L * *',
    )]
    for trigger in triggers:
        for day in [11,12,13,14,15]:
            base=datetime(2026,12,day,9).timestamp()
            for policy in ('latest','skip'):
                for delta in (-1,0,30,60,61,91,3600,90000):
                    spec=dict(trigger=trigger,enabled=True,misfire_policy=policy,
                              schedule_started_at=base-7*86400,last_run=base-86400)
                    samples.append([spec,base+delta,is_due(spec,base+delta)])
    (root/'reference.json').write_text(json.dumps(dict(items=listing, at=at, run=manual, samples=samples)),encoding='utf-8')
else:
    current = tasks.get(tasks.list()[0]['id'])
    assert 'scheduled_claim' not in current and 'trigger_claims' not in current
    assert current['last_schedule_status']=='ok' and current['last_trigger_status']=='ok'
    assert len(work.repository.list_jobs())==4
    assert history.count()==4,history.list()
    assert set(row['status'] for row in history.list())=={'ok'}
    assert tasks.add(*common,misfire_policy='skip',create_request_id='create',model_route=route)['id']==current['id']
    assert tasks.add(*common,misfire_policy='skip',create_request_id='from-rust',model_route=route)['id']==tasks.list()[1]['id']
    saved=request('automation:run:get',id=current['id'],request_id='manual-rust')
    assert saved['status']=='succeeded',saved
    repeated=request('automation:run',id=current['id'],request_id='manual-rust')
    assert repeated == saved
    assert len(work.repository.list_jobs())==4
"#;

fn python(root: &Path, mode: &str) {
    let backend = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../backend")
        .canonicalize()
        .unwrap();
    let binary = std::env::var_os("VARIANT1_TEST_PYTHON")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            backend.join(if cfg!(windows) {
                ".venv/Scripts/python.exe"
            } else {
                ".venv/bin/python"
            })
        });
    let mut child = std::process::Command::new(binary);
    child.current_dir(root).env_clear();
    for key in [
        "PATH",
        "SYSTEMROOT",
        "WINDIR",
        "TMPDIR",
        "TMP",
        "TEMP",
        "TZ",
    ] {
        if let Some(value) = std::env::var_os(key) {
            child.env(key, value);
        }
    }
    let output = child
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("VARIANT1_DATA_DIR", root)
        .env("VARIANT1_CONFIG", root.join("config"))
        .env("VARIANT1_SECRETSTORE_KEY", root.join("secretstore.key"))
        .env("PYTHONPATH", backend)
        .args(["-B", "-X", "utf8", "-c", PYTHON, mode])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
#[ignore = "requires backend Python and croniter"]
async fn python_parity_round_trip_keeps_claim_snapshots_and_receipts() {
    let root = tempdir().unwrap();
    python(root.path(), "seed");
    let reference: Value =
        serde_json::from_slice(&fs::read(root.path().join("reference.json")).unwrap()).unwrap();
    let mut mismatches = Vec::new();
    for sample in reference["samples"].as_array().unwrap() {
        let due = AutomationService::is_due(&sample[0], sample[1].as_f64().unwrap());
        if sample[2] != due {
            mismatches.push(sample);
        }
    }
    assert!(
        mismatches.is_empty(),
        "{} mismatches, first: {}",
        mismatches.len(),
        mismatches[0]
    );
    let (work, service) = open(root.path());
    let list = message(
        &service,
        &json!({"type":"automation:list","request_id":"list"}),
    )
    .await;
    assert_eq!(list, reference["items"]);
    let id = add(&service).await;
    let lookup = json!({"type":"automation:run:get","id":id,"request_id":"from-python"});
    assert_eq!(message(&service, &lookup).await, reference["run"]);
    let (tx, mut rx) = mpsc::unbounded_channel();
    service
        .register_executor(3, move |ctx| {
            tx.send(ctx.job().clone()).unwrap();
            async { JobOutcome::Succeeded(json!({"status":"ok","summary":"completed once"})) }
        })
        .unwrap();
    work.start().await.unwrap();
    let at = reference["at"].as_f64().unwrap();
    service.poll_due(at).unwrap();
    let run = message(
        &service,
        &json!({"type":"automation:run","id":id,"request_id":"manual-rust"}),
    )
    .await;
    assert_eq!(run["type"], "automation:accepted", "{run}");
    let mut sources = Vec::new();
    for _ in 0..4 {
        let job = timeout(WAIT, rx.recv()).await.unwrap().unwrap();
        let manifest = &job["input_manifest"];
        let source = manifest["trigger_source"].as_str().unwrap();
        sources.push(source.to_owned());
        if source == "manual" {
            assert_eq!(manifest["task"]["model_route"]["model"], "model-b");
            assert_eq!(manifest["task"]["prompt"], "new prompt");
        } else {
            assert_eq!(manifest["task"]["model_route"], route());
            assert_eq!(manifest["task"]["prompt"], create()["prompt"]);
            if source == "webhook" {
                assert_eq!(manifest["payload"], "webhook-body");
            }
        }
        wait(&work, job["job_id"].as_str().unwrap(), "succeeded").await;
    }
    sources.sort();
    assert_eq!(sources, ["manual", "manual", "schedule", "webhook"]);
    service.poll_due(at).unwrap();
    assert!(rx.try_recv().is_err());
    let mut create = create();
    create["create_request_id"] = "from-rust".into();
    let frames = service.handle(&create, Some(&route())).await.unwrap();
    assert_eq!(frames[0]["action"], "add");
    service.shutdown().await.unwrap();
    work.shutdown().await.unwrap();
    python(root.path(), "verify");
}

#[tokio::test]
#[ignore = "requires backend Python"]
async fn expired_python_execution_is_fenced_as_unknown_and_an_unexpired_lease_is_untouched() {
    let root = tempdir().unwrap();
    python(root.path(), "interrupted");
    let id = tasks(root.path())["tasks"][0]["id"].clone();
    let (work, service) = open(root.path());
    let seen = Arc::new(AtomicUsize::new(0));
    let calls = seen.clone();
    service
        .register_executor(2, move |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { JobOutcome::Failed("unexpected execution".into()) }
        })
        .unwrap();
    work.start().await.unwrap();
    for (key, status) in [("expired", "unknown_effect"), ("current", "running")] {
        let lookup = json!({"type":"automation:run:get","id":id,"request_id":key});
        let reply = message(&service, &lookup).await;
        assert_eq!(reply["status"], status, "{reply}");
        let record = work.get(reply["job_id"].as_str().unwrap()).unwrap();
        assert_eq!(record["attempt"], 1);
        assert_eq!(record["progress"]["notification_started"], true);
        if key == "current" {
            assert_eq!(record["lease"]["owner"], "previous-worker");
        }
    }
    assert_eq!(work.state()["last_recovery"]["unknown_effect_jobs"], 1);
    assert_eq!(seen.load(Ordering::SeqCst), 0);
    service.shutdown().await.unwrap();
    work.shutdown().await.unwrap();
}

#[tokio::test]
async fn unavailable_route_preserves_due_time_and_does_not_block_other_queued_jobs() {
    use std::sync::atomic::AtomicBool;
    let (root, work, service) = fixture();
    let allowed = Arc::new(AtomicBool::new(true));
    let policy = allowed.clone();
    service
        .set_route_validator(move |r| r["model"] == "model-a" && policy.load(Ordering::Acquire))
        .unwrap();
    let id = add(&service).await;
    let task = tasks(root.path())["tasks"][0].clone();
    let at = task["schedule_started_at"].as_f64().unwrap() + 60.1;
    allowed.store(false, Ordering::Release);
    let job = work
        .enqueue(
            &json!({"kind":"automation.execute.v1","owner_kind":"automation",
        "priority":10,"owner_id":id,"idempotency_key":format!("automation:{id}:manual:first"),
        "input_manifest":{"trigger_source":"manual","task":task,"cancellation_epoch":0}}),
        )
        .unwrap();
    let bad = work
        .enqueue(
            &json!({"kind":"automation.execute.v1","owner_kind":"automation",
        "priority":11,"owner_id":id,"idempotency_key":format!("automation:{id}:manual:broken"),
        "input_manifest":{"trigger_source":"manual","task":{"id":id,"model_route":{}}}}),
        )
        .unwrap();
    let ready = work.enqueue(&json!({"kind":"ready"})).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    service
        .register_executor(1, move |_| {
            seen.fetch_add(1, Ordering::SeqCst);
            async { JobOutcome::Succeeded(json!({"status":"ok"})) }
        })
        .unwrap();
    work.register_job_handler("ready", 1, |_| async { JobOutcome::Succeeded(json!({})) })
        .unwrap();
    work.start().await.unwrap();
    wait(&work, ready["job_id"].as_str().unwrap(), "succeeded").await;
    assert_eq!(
        work.get(job["job_id"].as_str().unwrap()).unwrap()["attempt"],
        0
    );
    assert_eq!(
        message(
            &service,
            &json!({"type":"automation:run","id":id,"request_id":"r"})
        )
        .await["error"],
        "automation_model_route_unavailable"
    );
    let before = fs::read(file(root.path())).unwrap();
    service.poll_due(at).unwrap();
    assert_eq!(fs::read(file(root.path())).unwrap(), before);
    allowed.store(true, Ordering::Release);
    wait(&work, job["job_id"].as_str().unwrap(), "succeeded").await;
    assert_eq!(
        work.get(bad["job_id"].as_str().unwrap()).unwrap()["attempt"],
        0
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    service.shutdown().await.unwrap();
    work.shutdown().await.unwrap();
}

#[tokio::test]
async fn persisted_claim_reuses_frozen_input_after_database_commit_interruption() {
    let (root, work, service) = fixture();
    service
        .register_executor(1, |_| async {
            panic!("uncommitted admission reached the handler")
        })
        .unwrap();
    work.start().await.unwrap();
    let id = add(&service).await;
    let at = tasks(root.path())["tasks"][0]["schedule_started_at"]
        .as_f64()
        .unwrap()
        + 60.0;
    let db = database(root.path());
    db.execute_batch("
        CREATE TABLE admission_fault(sequence INTEGER REFERENCES work_event(sequence) DEFERRABLE INITIALLY DEFERRED);
        CREATE TRIGGER fail_commit AFTER INSERT ON work_job BEGIN INSERT INTO admission_fault VALUES(-1); END;
    ").unwrap();
    assert!(service.poll_due(at).is_err());
    let claim = tasks(root.path())["tasks"][0]["scheduled_claim"]["claim_id"].clone();
    assert!(claim.is_string());
    assert_eq!(
        db.query_row("SELECT count(*) FROM work_job", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    db.execute_batch("DROP TRIGGER fail_commit; DROP TABLE admission_fault;")
        .unwrap();
    drop(db);
    service.shutdown().await.unwrap();
    work.shutdown().await.unwrap();
    let (work, service) = open(root.path());
    let (tx, mut rx) = mpsc::unbounded_channel();
    service
        .register_executor(1, move |ctx| {
            tx.send(ctx.job().clone()).unwrap();
            async { JobOutcome::Succeeded(json!({"status":"ok"})) }
        })
        .unwrap();
    let update = json!({"type":"automation:update","id":id,"prompt":"later definition"});
    assert_eq!(
        message(&service, &update).await["type"],
        "automation:accepted"
    );
    work.start().await.unwrap();
    service.start().await.unwrap();
    service.start().await.unwrap();
    let job = timeout(WAIT, rx.recv()).await.unwrap().unwrap();
    assert_eq!(job["input_manifest"]["claim_id"], claim);
    assert_eq!(job["input_manifest"]["task"]["prompt"], create()["prompt"]);
    wait(&work, job["job_id"].as_str().unwrap(), "succeeded").await;
    service.poll_due(at).unwrap();
    service.poll_due(at).unwrap();
    assert_eq!(tasks(root.path())["tasks"][0]["last_schedule_status"], "ok");
    assert_eq!(
        database(root.path())
            .query_row("SELECT count(*) FROM work_job", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert!(rx.try_recv().is_err());
    service.shutdown().await.unwrap();
    work.shutdown().await.unwrap();
}

#[tokio::test]
async fn ambiguous_claims_and_missing_legacy_routes_are_left_for_user_repair() {
    let (root, work, service) = fixture();
    let snapshot = json!({"id":"uncertain","prompt":"first","model_route":route(),"enabled":true});
    let mut task = snapshot.clone();
    task["scheduled_claim"] =
        json!({"claim_id":"schedule:uncertain", "status":"running", "task_snapshot":snapshot});
    task["trigger_claims"] = json!([{"claim_id":"missing-frozen-input","status":"claimed"}]);
    let legacy = json!({"id":"legacy","enabled":true,"trigger":{"type":"interval","seconds":60}});
    save(root.path(), &json!({"tasks":[task,legacy]}));
    let before = fs::read(file(root.path())).unwrap();
    service
        .register_executor(1, |_| async { panic!("ambiguous delivery was replayed") })
        .unwrap();
    work.start().await.unwrap();
    service.poll_due(4_000.0).unwrap();
    let manual = json!({"type":"automation:run","request_id":"start","id":"legacy"});
    assert_eq!(
        message(&service, &manual).await["error"],
        "automation_model_route_unavailable"
    );
    assert_eq!(fs::read(file(root.path())).unwrap(), before);
    assert_eq!(
        database(root.path())
            .query_row("SELECT count(*) FROM work_job", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    service.shutdown().await.unwrap();
    work.shutdown().await.unwrap();
}
