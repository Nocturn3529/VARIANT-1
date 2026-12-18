use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::tempdir;
use variant1_host::workspace::WorkReader;

fn fixture(profile: &Path) -> (WorkReader, PathBuf) {
    assert!(
        std::env::var_os("VARIANT1_WORK_DB").is_none(),
        "unset VARIANT1_WORK_DB for disposable work tests"
    );
    (
        WorkReader::from_profile(profile),
        profile.join("data/work/work.sqlite3"),
    )
}

fn store(path: &Path) -> Connection {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let db = Connection::open(path).unwrap();
    db.execute_batch(r#"
        PRAGMA journal_mode=WAL;
        CREATE TABLE work_schema_migration(version INTEGER PRIMARY KEY);
        INSERT INTO work_schema_migration VALUES (5),(6);
        CREATE TABLE work_event AS SELECT 1 sequence, 'evt' event_id, 'test' aggregate_kind, 'agg' aggregate_id,
            2 aggregate_version, 'example' event_type, '{"chat_id":"other"}' scope_json, 'system' actor_kind,
            'variant1' actor_id, '' correlation_id, '' causation_id, '' idempotency_key, 'never-public' request_fingerprint,
            '' payload_ref, '{"value":"other-only"}' payload_json, 42.5 created_at;
        INSERT INTO work_event SELECT 2, 'e2', 'test', 'agg',3,'example','{"chat_id":"other"}',
            'system','variant1', '', '', '', 'never-public', '', '{}', 43;
        INSERT INTO work_event SELECT 3, 'e3', 'test', 'agg',4,'example',
            '{"scope":{"chat_id":"scope-a","workspace_revision":7,"goal_id":" 🎯 "}}',
            'user','alice', 'corr', 'cause', 'once', 'never-public', 'artifact','{"text":"résumé"}',44;
        INSERT INTO work_event SELECT 4, 'e4', 'test', 'agg',5,'global','{}',
            'system','variant1', '', '', '', 'never-public', '', '{}', 45;
        CREATE TABLE work_job AS SELECT 'b' job_id, 'chat' owner_kind, 'owner' owner_id, 'fixture' kind,
            'queued' status, '{"chat_id":"scope-a"}' scope_json, 'scope-a' chat_id, 3 priority, 1 revision,
            '{"question":42}' input_manifest_json, '["ref-1"]' artifact_refs_json, '' lease_owner, 0 lease_epoch,
            NULL lease_expires_at, 0 continuation, 0 attempt, 1 max_attempts, '{}' retry_policy_json,
            '{}' progress_json, 4 event_cursor, '' result_ref, '' diagnostics_ref, '' idempotency_key,
            'never-public' request_fingerprint, 0 cancel_requested, '' cancel_reason, 14.0 available_at, 14.0 created_at,
            NULL started_at, NULL heartbeat_at, 42.0 updated_at, NULL completed_at, '' error;
        INSERT INTO work_job SELECT * FROM work_job;
        UPDATE work_job SET job_id='a' WHERE rowid=2;
        INSERT INTO work_job SELECT * FROM work_job WHERE job_id='a';
        UPDATE work_job SET job_id='z', priority=9, status='succeeded', kind='archive' WHERE rowid=3;
        INSERT INTO work_job SELECT * FROM work_job WHERE job_id='a';
        UPDATE work_job SET job_id='hidden', chat_id='other', scope_json='{"chat_id":"other"}',
            input_manifest_json='{"value":"other-only"}', updated_at=100 WHERE rowid=4;
    "#).unwrap();
    db
}

#[tokio::test]
async fn only_inspects_work_and_never_creates_an_offline_profile() {
    let dir = tempdir().unwrap();
    let (reader, _) = fixture(dir.path());
    for command in ["chat:project:set", "work:job:cancel", "work:event"] {
        assert_eq!(
            reader
                .handle(&json!({"type": command}), "scope-a", None)
                .await,
            None
        );
    }
    let msg =
        json!({"type":"work:get","after_sequence":9,"request_id":"new","runtime":{"started":true}});
    let snapshot = reader.handle(&msg, "", None).await.unwrap();
    assert_eq!(
        snapshot,
        json!({
            "type":"work:snapshot","schema":"variant1.work-snapshot.v1","request_id":"new","chat_id":null,
            "after_sequence":9,"cursor":9,"events":[],"jobs":[],
            "runtime":{"schema":"variant1.work-runtime.v1","started":false}
        })
    );
    for (name, field) in [("work:events", "events"), ("work:jobs", "jobs")] {
        let reply = reader
            .handle(&json!({"type":name}), "scope-a", None)
            .await
            .unwrap();
        assert_eq!(reply[field], json!([]));
        assert!(reply.get("runtime").is_none());
    }
    assert_eq!(
        reader
            .handle(&msg, "", Some(&json!({"started":true})))
            .await
            .unwrap()["error"],
        "handler_failed:work:get"
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn scoped_snapshots_advance_over_hidden_events_and_keep_public_fields_only() {
    let dir = tempdir().unwrap();
    let (reader, path) = fixture(dir.path());
    let _writer = store(&path);
    let mut page = json!({"type":"work:events","chat_id":"other","request_id":"page","limit":1});
    let first = reader
        .handle(&page, "scope-a", Some(&Value::Null))
        .await
        .unwrap();
    assert_eq!(
        first,
        json!({"type":"work:events","schema":"variant1.work-events.v1","chat_id":"scope-a",
        "request_id":"page","events":[],"cursor":2,"after_sequence":0})
    );
    page["after_sequence"] = first["cursor"].clone();
    let next = reader
        .handle(&page, "scope-a", Some(&Value::Null))
        .await
        .unwrap();
    assert_eq!(next["cursor"], 3);
    assert_eq!(next["events"][0]["scope"]["workspace_revision"], 7);
    assert_eq!(next["events"][0]["scope"]["goal_id"], "🎯");
    assert_eq!(
        next["events"][0]["actor"],
        json!({"id":"alice","kind":"user"})
    );
    assert_eq!(next["events"][0]["payload"]["text"], "résumé");
    let runtime = json!({"database":"never-public","started":true,"scheduler":{"active_jobs":1}});
    let reply = reader
        .handle(
            &json!({"type":"work:get","chat_id":"other","after_sequence":-20}),
            "scope-a",
            Some(&runtime),
        )
        .await
        .unwrap();
    assert_eq!(reply["after_sequence"], 0);
    assert_eq!(reply["cursor"], 4);
    assert_eq!(
        reply["runtime"],
        json!({"started":true,"scheduler":{"active_jobs":1}})
    );
    assert_eq!(reply["events"][1]["type"], "global");
    assert_eq!(reply["events"][1]["scope"]["chat_id"], "");
    assert_eq!(reply["events"][1]["causation_id"], Value::Null);
    assert_eq!(reply["events"].as_array().unwrap().len(), 2);
    let jobs = reply["jobs"].as_array().unwrap();
    assert_eq!(
        jobs.iter()
            .map(|j| j["job_id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["z", "a", "b"]
    );
    assert_eq!(
        jobs[1]["lease"],
        json!({"owner":null,"epoch":0,"expires_at":0.0,"continuation":false})
    );
    assert_eq!(jobs[1]["artifact_refs"], json!(["ref-1"]));
    assert!(!reply.to_string().contains("never-public"));
    assert!(!reply.to_string().contains("other-only"));
}

#[tokio::test]
async fn job_filters_see_only_commits_and_invalid_data_returns_a_correlated_error() {
    let dir = tempdir().unwrap();
    let (reader, path) = fixture(dir.path());
    let writer = store(&path);
    let msg = json!({"type":"work:jobs","statuses":["queued","queued"],"kind":"fixture","limit":"1",
        "request_id":"job-query","session_id":"scope-a","after_sequence":"ignored"});
    writer
        .execute_batch("BEGIN IMMEDIATE; UPDATE work_job SET status='cancelled' WHERE job_id='a';")
        .unwrap();
    let before = reader.handle(&msg, "scope-a", None).await.unwrap();
    assert_eq!(before["jobs"].as_array().unwrap().len(), 1);
    assert_eq!(before["jobs"][0]["job_id"], "a");
    writer.execute_batch("COMMIT;").unwrap();
    assert_eq!(
        reader.handle(&msg, "scope-a", None).await.unwrap()["jobs"][0]["job_id"],
        "b"
    );
    let mut invalid = msg.clone();
    invalid["kind"] = "' OR 1=1 --".into();
    assert_eq!(
        reader.handle(&invalid, "scope-a", None).await.unwrap()["jobs"],
        json!([])
    );
    invalid["statuses"] = json!(["invalid"]);
    let error = json!({"type":"error","error":"handler_failed:work:jobs","request_id":"job-query","session_id":"scope-a"});
    assert_eq!(
        reader.handle(&invalid, "scope-a", None).await.unwrap(),
        error
    );
    for mutation in [
        "UPDATE work_job SET artifact_refs_json='[1]'",
        "UPDATE work_job SET input_manifest_json='true'",
        r#"UPDATE work_job SET scope_json='{"chat_id":"other"}'"#,
        r#"UPDATE work_job SET scope_json='{"kernel_generation":-3}'"#,
        "INSERT INTO work_schema_migration VALUES(7)",
        "DELETE FROM work_schema_migration WHERE version=5",
    ] {
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();
        writer.execute_batch(mutation).unwrap();
        writer.execute_batch("COMMIT").unwrap();
        assert_eq!(
            reader.handle(&msg, "scope-a", None).await.unwrap(),
            error,
            "{mutation}"
        );
        writer.execute_batch(r#"DELETE FROM work_schema_migration WHERE version=7;
            INSERT OR IGNORE INTO work_schema_migration VALUES(5);
            UPDATE work_job SET input_manifest_json='{}',artifact_refs_json='[]',scope_json='{"chat_id":"scope-a"}' WHERE chat_id='scope-a';"#).unwrap();
    }
}

#[tokio::test]
async fn full_pages_resume_at_the_last_visible_item_and_keep_independent_job_caps() {
    let dir = tempdir().unwrap();
    let (reader, path) = fixture(dir.path());
    let db = store(&path);
    db.execute_batch(
        "WITH RECURSIVE many(n) AS (VALUES(5) UNION ALL SELECT n+1 FROM many WHERE n < 510)
         INSERT INTO work_event SELECT n, 'event-'||n, 'test', 'agg', n, 'public', '{}',
            'system', 'variant1', '', '', '', '', '', '{}', n FROM many;
         WITH RECURSIVE many(n) AS (VALUES(5) UNION ALL SELECT n+1 FROM many WHERE n < 510)
         INSERT INTO work_job SELECT j.* FROM many CROSS JOIN work_job AS j WHERE j.rowid=1;
         UPDATE work_job SET job_id='job-'||rowid WHERE rowid>4;",
    )
    .unwrap();
    let snapshot = reader
        .handle(&json!({"type":"work:get","limit":999}), "scope-a", None)
        .await
        .unwrap();
    assert_eq!(snapshot["events"].as_array().unwrap().len(), 500);
    assert_eq!(snapshot["jobs"].as_array().unwrap().len(), 200);
    assert_eq!(snapshot["cursor"], 502);
    let rest = reader
        .handle(
            &json!({"type":"work:events","after_sequence":snapshot["cursor"]}),
            "scope-a",
            None,
        )
        .await
        .unwrap();
    assert_eq!(rest["events"][0]["sequence"], 503);
    assert_eq!(rest["events"].as_array().unwrap().len(), 8);
    assert_eq!(rest["cursor"], 510);
    for (limit, expected) in [(999, 500), (0, 100), (-1, 1)] {
        let jobs = reader
            .handle(&json!({"type":"work:jobs","limit":limit}), "scope-a", None)
            .await
            .unwrap();
        assert_eq!(jobs["jobs"].as_array().unwrap().len(), expected);
    }
}

#[tokio::test]
async fn large_payloads_and_job_manifests_survive_a_single_read_snapshot() {
    let dir = tempdir().unwrap();
    let (reader, path) = fixture(dir.path());
    let db = store(&path);
    let data = "नमस्ते 🍃\r\n".repeat(64_000);
    let record = json!({"number":u64::MAX, "body":data});
    let serialized = record.to_string();
    assert!(serialized.len() > 1_048_576);
    db.execute(
        "UPDATE work_event SET payload_json=? WHERE sequence=3",
        [&serialized],
    )
    .unwrap();
    db.execute(
        "UPDATE work_job SET input_manifest_json=? WHERE job_id='z'",
        [&serialized],
    )
    .unwrap();
    let snapshot = reader
        .handle(&json!({"type":"work:get"}), "scope-a", None)
        .await
        .unwrap();
    assert_eq!(snapshot["events"][0]["payload"], record);
    assert_eq!(snapshot["jobs"][0]["input_manifest"], record);
}

const PYTHON_ORACLE: &str = r#"
import asyncio, json, os
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock

import ws_dispatch
from work_fabric.models import WorkActor
from work_fabric.scope import WorkScope
from work_fabric.service import WorkService

root = Path(os.environ['VARIANT1_DATA_DIR'])
work = WorkService.open(data_dir=str(root/'data'), worker_id='local-fixture')
runtime = SimpleNamespace(work=work, sessions=SimpleNamespace(get_active=lambda: ''))
srv = SimpleNamespace(require_runtime=lambda: runtime)
other = WorkScope(chat_id='other')
viewer = WorkScope(chat_id='one', workspace_id='area', workspace_revision=3, goal_id='goal',
                   goal_run_id='run', step_id='step', attempt=2, branch_id='branch',
                   worktree_id='worktree', conversation_id='conversation', kernel_generation=1,
                   catalog_release_id='release')
for number in range(2):
    work.events.publish('hidden', aggregate_kind='fixture', aggregate_id=f'private-{number}', scope=other)
work.events.publish('visible', aggregate_kind='fixture', aggregate_id='mine', scope=viewer,
                    actor=WorkActor('user','me'), correlation_id='corr', causation_id='cause',
                    idempotency_key='unique', payload_ref='artifact', payload={'n':2**63+7,'text':'📚 डाटा'})
work.events.publish('public', aggregate_kind='fixture', aggregate_id='public')
for job_id, scope, kind in [('j-a',viewer,'asset'), ('j-b',viewer,'asset'), ('j-c',viewer,'document'),
                            ('j-d', other, 'hidden'), ('j-e',WorkScope(),'global')]:
    work.jobs.create(kind, job_id=job_id, scope=scope, priority=-5, max_attempts=3,
        input_manifest={'files':['é', 'b'], 'nested':{'case':True}, 'weight':1.5},
        retry_policy={'attempts':3}, artifact_refs=['ref-1','ref-2'], idempotency_key='new-'+job_id)
work.cancel_job('j-b',reason='test')
cases = []

async def check(msg,chat='one'):
    socket = AsyncMock()
    session = SimpleNamespace(view_role='main',viewed_session_id=chat)
    assert await ws_dispatch.dispatch(srv, socket, session, msg)
    socket.send_json.assert_awaited_once()
    cases.append([msg,chat,socket.send_json.await_args.args[0]])

async def run():
    for chat in ('one','other',''):
        for kind in ('work:get','work:events','work:jobs'):
            await check(dict(type=kind,chat_id='untrusted',request_id='with-id'), chat)
    for limit in (1,0,True,False,'0',' 2 ',2.4,-10,720,'bad',None,{},[1]):
        await check(dict(type='work:events',request_id='events',limit=limit))
    for offset in (0,1,'2',3,7,999,-9,False,2**63,1.7,'bad'):
        await check(dict(type='work:get',limit=1,after_sequence=offset,session_id='other'))
    for statuses in (['queued'],['queued','queued','cancelled'],['failed'],[],None,'invalid',['bad'],[None]):
        await check(dict(type='work:jobs',request_id='📚'*530,kind='asset',statuses=statuses))
    for kind in ('asset', 'document', 'global', 'hidden', 'unknown'):
        await check(dict(type='work:jobs',kind=kind,after_sequence='ignored',limit=1))
    await check(dict(type='work:jobs',kind='asset',statuses=['cancelled'],request_id=123))
    await check(dict(type='work:get',limit='bad',chat_id='other',id='id'))

asyncio.run(run())
(root/'frames.json').write_text(json.dumps([work.state(),cases],ensure_ascii=False),encoding='utf-8')
"#;

#[tokio::test]
#[ignore = "requires the backend Python environment"]
async fn matches_python_work_websocket_on_the_same_disposable_repository() {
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
    let dir = tempdir().unwrap();
    let root = dir.path();
    let (reader, file) = fixture(root);
    let mut child = Command::new(&python);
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
        .env("PYTHONPATH", &backend)
        .args(["-B", "-X", "utf8", "-c", PYTHON_ORACLE])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let (state, cases): (Value, Vec<(Value, String, Value)>) =
        serde_json::from_slice(&std::fs::read(root.join("frames.json")).unwrap()).unwrap();
    assert_eq!(cases.len(), 48);
    let before = std::fs::read(&file).unwrap();
    for (msg, chat, expected) in cases {
        let runtime = if msg["type"] == "work:get" {
            &state
        } else {
            &Value::Null
        };
        let actual = reader.handle(&msg, &chat, Some(runtime)).await.unwrap();
        assert_eq!(actual, expected, "{chat} {msg}");
    }
    assert_eq!(before, std::fs::read(&file).unwrap());
}
