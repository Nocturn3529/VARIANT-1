use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Barrier;
use std::time::Duration;
use tempfile::{tempdir, TempDir};
use variant1_host::workspace::{Lease, WorkReader, WorkService};

const TTL: Duration = Duration::from_secs(60);

fn path(root: &Path) -> PathBuf {
    root.join("data/work/work.sqlite3")
}

fn fixture(capacity: usize) -> (TempDir, WorkService, Connection) {
    assert!(
        std::env::var_os("VARIANT1_WORK_DB").is_none(),
        "unset VARIANT1_WORK_DB for disposable work tests"
    );
    let dir = tempdir().unwrap();
    let service = WorkService::open(dir.path(), "worker-one", capacity).unwrap();
    let db = Connection::open(path(dir.path())).unwrap();
    (dir, service, db)
}

fn queue(service: &WorkService, id: &str, attempts: i64) -> Value {
    service.enqueue(&json!({"kind":"fixture","job_id":id,"max_attempts":attempts,"scope":{"chat_id":"one"}})).unwrap()
}

fn claim(service: &WorkService) -> Lease {
    service.claim(&["fixture"], TTL).unwrap().unwrap()
}

fn count(db: &Connection, table: &str) -> usize {
    db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

#[tokio::test]
async fn exclusive_writer_admits_readers_and_rejects_incompatible_stores_before_mutation() {
    let (dir, work, db) = fixture(2);
    assert!(WorkService::open(dir.path(), "other", 2).is_err());
    work.start().await.unwrap();
    work.start().await.unwrap();
    assert_eq!(work.state()["periodic_recovery_running"], true);
    assert_eq!(work.state()["scheduler"]["running"], false);
    let job = queue(&work, "active", 1);
    let reply = WorkReader::from_profile(dir.path())
        .handle(&json!({"type":"work:jobs"}), "one", Some(&Value::Null))
        .await
        .unwrap();
    assert_eq!(reply["jobs"][0], job);
    work.shutdown().await.unwrap();
    work.shutdown().await.unwrap();
    assert!(work.enqueue(&json!({"kind":"forbidden"})).is_err());
    assert!(work.start().await.is_err());
    assert_eq!(work.state()["periodic_recovery_running"], false);
    let other = WorkService::open(dir.path(), "other", 1).unwrap();
    assert_eq!(other.get("active").unwrap(), job);
    drop(other);
    db.execute_batch(
        "INSERT INTO work_schema_migration VALUES(7,0,'future'); PRAGMA wal_checkpoint(TRUNCATE);",
    )
    .unwrap();
    drop(db);
    let before = std::fs::read(path(dir.path())).unwrap();
    assert!(WorkService::open(dir.path(), "new", 1).is_err());
    assert_eq!(before, std::fs::read(path(dir.path())).unwrap());
}

#[test]
fn events_are_versioned_idempotent_immutable_and_atomic_with_outbox() {
    let (_dir, work, db) = fixture(2);
    let mut request = json!({
        "aggregate_kind":"operation","aggregate_id":"op","event_type":"operation.planned",
        "expected_aggregate_version":0,"idempotency_key":"first","payload":{"n":3,"name":"📚","small":0.000001}
    });
    let first = work.append_event(&request).unwrap();
    assert_eq!(first["aggregate"]["version"], 1);
    assert_eq!(work.append_event(&request).unwrap(), first);
    request["payload"]["n"] = 4.into();
    assert!(work.append_event(&request).is_err());
    request["idempotency_key"] = "second".into();
    assert!(work.append_event(&request).is_err());
    request["expected_aggregate_version"] = 1.into();
    let next = work.append_event(&request).unwrap();
    assert_eq!(next["aggregate"]["version"], 2);
    assert_ne!(next["event_id"], first["event_id"]);
    assert!(db
        .execute("UPDATE work_event SET payload_json='{}'", [])
        .is_err());
    assert!(db.execute("DELETE FROM work_event", []).is_err());
    db.execute_batch(
        "CREATE TRIGGER force_failure BEFORE INSERT ON work_outbox
        BEGIN SELECT raise(ABORT,'simulated outbox failure'); END;",
    )
    .unwrap();
    assert!(work
        .enqueue(&json!({"kind":"fixture","job_id":"rolled-back"}))
        .is_err());
    assert_eq!(count(&db, "work_job"), 0);
    assert_eq!(count(&db, "work_event"), 2);
    assert_eq!(count(&db, "work_outbox"), 2);
    db.execute_batch("DROP TRIGGER force_failure;").unwrap();
    let job = queue(&work, "restarted", 1);
    assert_eq!(job["event_cursor"], 3);
}

#[test]
fn parallel_enqueues_and_claims_obey_fingerprints_capacity_priority_and_kind_filters() {
    let (_dir, work, db) = fixture(2);
    let request = json!({"kind":"fixture","idempotency_key":"shared","job_id":"once",
        "scope":{"chat_id":"owner"},"input_manifest":{"nested":{"n":123}},"priority":10});
    let start = Barrier::new(8);
    std::thread::scope(|scope| {
        let threads: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    start.wait();
                    work.enqueue(&request).unwrap()
                })
            })
            .collect();
        for thread in threads {
            assert_eq!(thread.join().unwrap()["job_id"], "once");
        }
    });
    assert_eq!(count(&db, "work_job"), 1);
    assert_eq!(count(&db, "work_event"), 1);
    assert_eq!(count(&db, "work_outbox"), 1);
    let mut conflict = request.clone();
    conflict["input_manifest"]["nested"]["n"] = 124.into();
    assert!(work.enqueue(&conflict).is_err());
    work.enqueue(&json!({"job_id":"other","kind":"external","priority":100}))
        .unwrap();
    work.enqueue(&json!({"job_id":"future","kind":"fixture","priority":200,"available_at":1e12}))
        .unwrap();
    for id in ["two", "three", "four"] {
        queue(&work, id, 1);
    }
    assert!(work.claim(&[], TTL).is_err());
    assert!(work.claim(&["unrelated"], TTL).unwrap().is_none());
    let leases = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    start.wait();
                    work.claim(&["fixture"], TTL).unwrap()
                })
            })
            .collect();
        threads
            .into_iter()
            .filter_map(|thread| thread.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(leases.len(), 2);
    assert!(leases.iter().any(|lease| lease.job_id() == "once"));
    assert_ne!(leases[0].job_id(), leases[1].job_id());
    assert_eq!(work.state()["scheduler"]["active_jobs"], 2);
    assert_eq!(work.get("other").unwrap()["status"], "queued");
    assert_eq!(work.get("future").unwrap()["status"], "queued");
    let first = &leases[0];
    work.start_job(first, false).unwrap();
    assert!(work.start_job(first, false).is_err());
    let done = work
        .settle(
            first,
            "succeeded",
            &json!({"result_ref":"artifact","progress":{"done":true}}),
        )
        .unwrap();
    assert_eq!(done["status"], "succeeded");
    assert_eq!(done["result_ref"], "artifact");
    assert!(work.settle(first, "succeeded", &Value::Null).is_err());
    assert!(work.heartbeat(first, None).is_err());
    assert!(work.claim(&["fixture"], TTL).unwrap().is_some());
}

#[tokio::test]
async fn chat_authority_and_revision_fence_cancellation_before_and_after_start() {
    let (_dir, work, db) = fixture(1);
    work.start().await.unwrap();
    queue(&work, "queued", 2);
    let mut command = json!({"type":"work:job:cancel","request_id":" job-change ","job_id":"queued",
        "expected_version":1, "reason":" stop ", "chat_id":"one"});
    assert_eq!(
        work.handle(&command, "other").await.unwrap()["error"],
        "job_outside_active_chat"
    );
    assert_eq!(work.get("queued").unwrap()["status"], "queued");
    let receipt = work.handle(&command, "one").await.unwrap();
    assert_eq!(receipt["type"], "work:accepted");
    assert_eq!(receipt["request_id"], " job-change ");
    assert_eq!(receipt["job"]["cancel_reason"], "stop");
    assert_eq!(receipt["job"]["status"], "cancelled");
    assert_eq!(
        work.handle(&command, "one").await.unwrap()["error"],
        "handler_failed:work:job:cancel"
    );
    command["expected_version"] = 2.into();
    assert_eq!(work.handle(&command, "one").await.unwrap(), receipt);
    assert_eq!(count(&db, "work_event"), 2);
    queue(&work, "leased", 2);
    let lease = claim(&work);
    command["job_id"] = "leased".into();
    assert_eq!(
        work.handle(&command, "one").await.unwrap()["job"]["status"],
        "cancelled"
    );
    assert!(work.start_job(&lease, false).is_err());
    queue(&work, "running", 1);
    let lease = claim(&work);
    let started = work.start_job(&lease, true).unwrap();
    let beat = work
        .heartbeat(&lease, Some(&json!({"percent":50})))
        .unwrap();
    assert_eq!(beat["revision"], started["revision"]);
    assert_eq!(beat["progress"]["percent"], 50);
    let notification = tokio::spawn({
        let (work, lease) = (work.clone(), lease.clone());
        async move { work.cancelled(&lease).await }
    });
    command["job_id"] = "running".into();
    command["expected_version"] = started["revision"].clone();
    let reply = work.handle(&command, "one").await.unwrap();
    assert_eq!(reply["job"]["status"], "running");
    assert_eq!(reply["job"]["cancel_requested"], true);
    tokio::time::timeout(Duration::from_secs(1), notification)
        .await
        .unwrap()
        .unwrap();
    assert!(work.settle(&lease, "succeeded", &Value::Null).is_err());
    let ack = work.settle(&lease, "cancelled", &Value::Null).unwrap();
    assert_eq!(ack["status"], "cancelled");
    assert_eq!(work.state()["scheduler"]["active_jobs"], 0);
    assert_eq!(count(&db, "work_event"), count(&db, "work_outbox"));
    work.shutdown().await.unwrap();
}

#[tokio::test]
async fn native_reopen_fences_old_epochs_and_preserves_unknown_effects_without_dispatch() {
    let (dir, work, db) = fixture(9);
    let mut leased = None;
    for (id, policy, attempts) in [
        ("unstarted", "", 2),
        ("exhausted", "", 1),
        ("async", "retry", 2),
        ("synchronous", "retry", 3),
        ("running", "", 3),
        ("failed", "fail", 2),
        ("cancelled", "retry", 2),
        ("valid", "", 2),
    ] {
        work.enqueue(&json!({"job_id":id,"kind":"fixture","available_at":0,
            "scope":{"chat_id":"one"},"max_attempts":attempts,"priority":if id=="unstarted"{1}else{0},
            "retry_policy":{"on_lease_expiry":policy}})).unwrap();
        let lease = claim(&work);
        assert_eq!(lease.job_id(), id);
        if id == "unstarted" {
            leased = Some(lease);
            continue;
        }
        if id == "exhausted" {
            continue;
        }
        work.start_job(&lease, id == "synchronous").unwrap();
        if id == "cancelled" {
            work.cancel("one", id, "no", None).unwrap();
        }
    }
    let leased = leased.unwrap();
    work.append_event(&json!({"aggregate_kind":"operation","aggregate_id":"stale-op","event_type":"operation.planned"})).unwrap();
    db.execute_batch("INSERT INTO work_operation(operation_id,kind,status,scope_json,request_fingerprint,created_at,updated_at)
        VALUES ('stale-op','fixture','planned','{}','set',0,0);
        UPDATE work_job SET lease_expires_at=1 WHERE job_id<>'valid';
        UPDATE work_outbox SET status='leased',lease_owner='lost',lease_expires_at=1 WHERE event_sequence=1;").unwrap();
    assert!(work.start_job(&leased, false).is_err());
    drop(work);
    let work = WorkService::open(dir.path(), "worker-one", 9).unwrap();
    assert_eq!(work.get("running").unwrap()["status"], "running");
    work.start().await.unwrap();
    let report = &work.state()["last_recovery"];
    assert_eq!(report["recovered_jobs"], 7);
    assert_eq!(report["unknown_effect_jobs"], 2);
    assert_eq!(report["recovered_outbox_items"], 1);
    assert_eq!(report["recovered_operations"], 1);
    assert_eq!(
        db.query_row(
            "SELECT status FROM work_operation WHERE operation_id='stale-op'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "unknown_effect"
    );
    for (id, expected) in [
        ("unstarted", "queued"),
        ("exhausted", "failed"),
        ("async", "queued"),
        ("synchronous", "unknown_effect"),
        ("running", "unknown_effect"),
        ("failed", "failed"),
        ("cancelled", "cancelled"),
        ("valid", "running"),
    ] {
        assert_eq!(work.get(id).unwrap()["status"], expected, "{id}");
    }
    assert_eq!(work.reconcile().unwrap()["recovered_jobs"], 0);
    let renewed = claim(&work);
    assert_eq!(renewed.job_id(), "unstarted");
    assert_eq!(renewed.epoch(), leased.epoch() + 1);
    assert_eq!(renewed.job()["attempt"], 1);
    assert!(work.start_job(&leased, false).is_err());
    assert!(work.heartbeat(&leased, None).is_err());
    assert!(work.settle(&leased, "succeeded", &Value::Null).is_err());
    work.start_job(&renewed, false).unwrap();
    let retried = claim(&work);
    assert_eq!(retried.job_id(), "async");
    assert_eq!(retried.job()["attempt"], 2);
    assert!(work.claim(&["fixture"], TTL).unwrap().is_none());
    assert_eq!(count(&db, "work_event"), count(&db, "work_outbox"));
    work.shutdown().await.unwrap();
}

#[test]
fn matching_worker_and_job_names_do_not_transfer_lease_authority() {
    let (_first, original, db) = fixture(1);
    let (_second, other, _other_db) = fixture(1);
    queue(&original, "same-id", 2);
    queue(&other, "same-id", 2);
    let old = claim(&original);
    let foreign = claim(&other);
    assert_eq!(old.epoch(), foreign.epoch());
    assert!(original.start_job(&foreign, false).is_err());
    assert!(other.heartbeat(&old, None).is_err());
    db.execute_batch("UPDATE work_job SET lease_expires_at=1;")
        .unwrap();
    assert_eq!(original.reconcile().unwrap()["recovered_jobs"], 1);
    let renewed = claim(&original);
    assert_eq!(renewed.epoch(), old.epoch() + 1);
    assert!(original.settle(&old, "succeeded", &Value::Null).is_err());
    original.start_job(&renewed, false).unwrap();
    db.execute_batch("INSERT INTO work_schema_migration VALUES(7,0,'future');")
        .unwrap();
    assert!(original
        .settle(&renewed, "succeeded", &Value::Null)
        .is_err());
    assert_eq!(
        db.query_row("SELECT status FROM work_job", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "running"
    );
}

#[test]
fn rollback_of_legacy_migration_and_backfill_of_fingerprints_are_atomic() {
    let (dir, work, db) = fixture(2);
    let request = json!({"kind":"legacy","scope":{"chat_id":"chat"},"job_id":"upgraded","idempotency_key":"first",
        "input_manifest":{"note":"✅"},"retry_policy":{"on_lease_expiry":"retry"},"max_attempts":3});
    work.enqueue(&request).unwrap();
    let lease = work.claim(&["legacy"], TTL).unwrap().unwrap();
    work.start_job(&lease, false).unwrap();
    drop(work);
    db.execute_batch(
        "UPDATE work_schema_migration SET version=2;
        ALTER TABLE work_job DROP COLUMN sync_handler;
        ALTER TABLE work_job DROP COLUMN continuation;
        ALTER TABLE work_job DROP COLUMN request_fingerprint;
        ALTER TABLE work_event DROP COLUMN request_fingerprint;
        ALTER TABLE work_operation DROP COLUMN request_fingerprint;
        UPDATE work_job SET lease_expires_at=0,artifact_refs_json='[false]';",
    )
    .unwrap();
    assert!(WorkService::open(dir.path(), "upgrade", 1).is_err());
    assert_eq!(
        db.query_row("SELECT max(version) FROM work_schema_migration", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap(),
        2
    );
    assert!(db.prepare("SELECT sync_handler FROM work_job").is_err());
    db.execute_batch("UPDATE work_job SET artifact_refs_json='[]'")
        .unwrap();
    let upgraded = WorkService::open(dir.path(), "upgrade", 1).unwrap();
    let prior = upgraded.enqueue(&request).unwrap();
    assert_eq!(prior["job_id"], "upgraded");
    assert_eq!(prior["status"], "running");
    assert_eq!(
        db.query_row(
            "SELECT length(request_fingerprint) FROM work_job",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        64
    );
    assert_eq!(upgraded.reconcile().unwrap()["unknown_effect_jobs"], 1);
    assert_eq!(
        upgraded.get("upgraded").unwrap()["status"],
        "unknown_effect"
    );
    assert_eq!(count(&db, "work_job"), 1);
}

#[cfg(unix)]
#[test]
fn native_write_refuses_a_redirected_store_before_opening_it() {
    let (dir, work, db) = fixture(1);
    drop(work);
    drop(db);
    let other = tempdir().unwrap();
    let foreign = other.path().join("foreign.sqlite3");
    std::fs::write(&foreign, "leave this file alone").unwrap();
    std::fs::remove_file(path(dir.path())).unwrap();
    std::os::unix::fs::symlink(&foreign, path(dir.path())).unwrap();
    assert!(WorkService::open(dir.path(), "worker", 1).is_err());
    std::fs::remove_file(path(dir.path())).unwrap();
    std::fs::hard_link(&foreign, path(dir.path())).unwrap();
    assert!(WorkService::open(dir.path(), "worker", 1).is_err());
    assert_eq!(std::fs::read(&foreign).unwrap(), b"leave this file alone");
}

const ROUND_TRIP: &str = r#"
import asyncio, json, os, sqlite3, sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock
import ws_dispatch
from core_invariants import request_fingerprint
from work_fabric.models import WorkActor, WorkConflict
from work_fabric.service import WorkService

root=Path(os.environ['VARIANT1_DATA_DIR'])
spec=json.loads((root/'commands.json').read_text(encoding='utf-8'))
db=root/'data'/'work'/'work.sqlite3'
def schema(path):
    with sqlite3.connect(path) as conn:
        return {name:' '.join(sql.split()) for name,sql in conn.execute(
            "SELECT name,sql FROM sqlite_schema WHERE sql IS NOT NULL AND name LIKE '%work%'")}
fresh=WorkService.open(str(root/'reference.sqlite3'))
assert schema(db)==schema(root/'reference.sqlite3'), 'native schema differs'
work=WorkService.open(data_dir=str(root/'data'),worker_id='python')
try:
    work.jobs.create('fixture',scope={'chat_id':'retired'})
except WorkConflict as exc:
    assert str(exc)=='chat retired'
else:
    raise AssertionError('native retirement lost on downgrade')
before=work.repository.list_events()
for event in before:
    assert event.request_fingerprint==request_fingerprint('work.event.append',dict(
        aggregate=dict(kind=event.aggregate_kind,id=event.aggregate_id,version=event.aggregate_version),
        event_type=event.event_type,scope=event.scope.to_dict(),actor=event.actor.to_dict(),
        correlation_id=event.correlation_id,causation_id=event.causation_id,
        payload_ref=event.payload_ref,payload=event.payload)),event.event_type

if sys.argv[1]=='verify':
    result=work.jobs.require('python-created')
    assert result.status=='succeeded' and result.result_ref=='rust-result'
    assert len(work.repository.list_jobs())==3
    assert len(before)==12, [e.event_type for e in before]
else:
    actor=spec['event'].pop('actor')
    repeated=work.events.publish(**spec['event'],actor=WorkActor(actor['kind'],actor['id']))
    assert repeated.sequence==1
    known=work.jobs.create(**spec['job'])
    assert known.job_id=='rust-created' and known.status=='succeeded'
    assert work.repository.list_events()==before
    py=dict(spec['job'],job_id='python-created', idempotency_key='python-input',owner_id='one')
    work.jobs.create(**py)
    pushed=dict(spec['event'],aggregate_id='python-event',idempotency_key='python-publication')
    work.events.publish(**pushed)
    queued=work.jobs.create('fixture',scope={'chat_id':'one'},job_id='cancel-check')
    work.cancel_job(queued.job_id,reason='stopped',expected_revision=1)
    srv=SimpleNamespace(require_runtime=lambda:SimpleNamespace(work=work))
    session=SimpleNamespace(view_role='main',viewed_session_id='one')
    cases=[]
    async def collect():
        for job,revision,request in [('cancel-check',2,' retry '),('python-created',2,'stale'),
                                     ('missing',None,'bad'),('cancel-check',2,''),('',None,'empty')]:
            ws=AsyncMock()
            msg=dict(type='work:job:cancel',job_id=job,expected_version=revision,request_id=request)
            assert await ws_dispatch.dispatch(srv,ws,session,msg)
            cases.append([msg,ws.send_json.await_args.args[0]])
    asyncio.run(collect())
    (root/'return.json').write_text(json.dumps(dict(job=py,event=pushed,cases=cases),ensure_ascii=False),encoding='utf-8')
"#;

fn python_round_trip(root: &Path, mode: &str) {
    let backend = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../backend")
        .canonicalize()
        .unwrap();
    let python = std::env::var_os("VARIANT1_TEST_PYTHON")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            backend.join(if cfg!(windows) {
                ".venv/Scripts/python.exe"
            } else {
                ".venv/bin/python"
            })
        });
    let mut child = std::process::Command::new(python);
    child.current_dir(root).env_clear();
    for key in ["PATH", "SYSTEMROOT", "WINDIR", "TMPDIR", "TEMP", "TMP"] {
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
        .args(["-B", "-X", "utf8", "-c", ROUND_TRIP, mode])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
#[ignore = "requires the backend Python environment"]
async fn python_and_native_share_the_schema_fingerprints_and_terminal_receipts_without_replaying() {
    let (dir, work, db) = fixture(2);
    let commands = json!({
        "event":{"aggregate_kind":"fixture","aggregate_id":"rust-event","event_type":"example",
            "actor":{"kind":"user","id":"one"},"scope":{"chat_id":"one"},"payload":{"small":0.000001,"emoji":"☕"},
            "idempotency_key":"rust-publication","payload_ref":"first","correlation_id":"req"},
        "job":{"kind":"fixture","scope":{"chat_id":"one","attempt":4,"workspace_revision":1},"job_id":"rust-created",
            "input_manifest":{"query":"Résumé 雪","count":u64::MAX,"nested":[1.25,0.000001]},
            "artifact_refs":["asset-1","asset-2"],"retry_policy":{"base_delay_s":0.25},
            "available_at":5.0,"priority":9,"max_attempts":2,"idempotency_key":"rust-input"}
    });
    std::fs::write(dir.path().join("commands.json"), commands.to_string()).unwrap();
    work.append_event(&commands["event"]).unwrap();
    work.enqueue(&commands["job"]).unwrap();
    let owned = claim(&work);
    work.start_job(&owned, false).unwrap();
    work.settle(&owned, "succeeded", &json!({"result_ref":"done"}))
        .unwrap();
    assert!(!work.retire_chat_jobs("retired").unwrap());
    work.shutdown().await.unwrap();
    drop(db);
    python_round_trip(dir.path(), "produce");
    let response: Value =
        serde_json::from_slice(&std::fs::read(dir.path().join("return.json")).unwrap()).unwrap();
    let reopened = WorkService::open(dir.path(), "worker-two", 2).unwrap();
    let same = reopened.enqueue(&response["job"]).unwrap();
    assert_eq!(same["job_id"], "python-created");
    let event = reopened.append_event(&response["event"]).unwrap();
    assert_eq!(event["aggregate"]["id"], "python-event");
    for case in response["cases"].as_array().unwrap() {
        assert_eq!(reopened.handle(&case[0], "one").await.unwrap(), case[1]);
    }
    let lease = claim(&reopened);
    assert_eq!(lease.job_id(), "python-created");
    reopened.start_job(&lease, true).unwrap();
    reopened
        .settle(&lease, "succeeded", &json!({"result_ref":"rust-result"}))
        .unwrap();
    reopened.shutdown().await.unwrap();
    python_round_trip(dir.path(), "verify");
}
