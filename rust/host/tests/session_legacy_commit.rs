use flate2::{write::ZlibEncoder, Compression};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::{tempdir, TempDir};
use variant1_host::sessions::{SessionHead, SessionStore};

fn open(root: &Path) -> SessionStore {
    for key in [
        "VARIANT1_CONVERSATION_DB",
        "VARIANT1_AGENT_SNAPSHOT_DIR",
        "VARIANT1_AGENT_SNAPSHOT_DB",
    ] {
        assert!(std::env::var_os(key).is_none(), "unset {key}");
    }
    SessionStore::open(root).unwrap()
}

struct Case {
    store: SessionStore,
    owner: SessionHead,
    db: Connection,
    root: TempDir,
}

impl Case {
    fn new() -> Self {
        let root = tempdir().unwrap();
        let store = open(root.path());
        let owner = store.create("Owner", "legacy-owner").unwrap();
        let dir = root.path().join("data/agent");
        assert!(!store.legacy_commit_pending(&owner.session_id).unwrap());
        assert!(!dir.join("snapshots.sqlite3").exists());
        std::fs::create_dir_all(&dir).unwrap();
        let db = Connection::open(dir.join("snapshots.sqlite3")).unwrap();
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE agent_threads(
               thread_id TEXT PRIMARY KEY, chat_id TEXT, run_id TEXT, source TEXT, status TEXT,
               head_seq INTEGER, head_snapshot_id TEXT, updated_at REAL, model TEXT, resumable INTEGER,
               state_schema_version INTEGER, machine_revision TEXT, action_surface TEXT,
               provider_tool_schema_revision TEXT, tombstoned_at REAL, terminal_at REAL);
             CREATE INDEX idx_agent_threads_chat ON agent_threads(chat_id,source,updated_at DESC);
             CREATE TABLE agent_snapshots(
               thread_id TEXT, seq INTEGER, snapshot_id TEXT, parent_snapshot_id TEXT, run_id TEXT,
               updated_at REAL, completed_node TEXT, next_node TEXT, codec_version TEXT,
               privacy_revision INTEGER, state_blob BLOB, payload_sha256 TEXT, PRIMARY KEY(thread_id,seq));"
        ).unwrap();
        Self {
            store,
            owner,
            db,
            root,
        }
    }

    fn graph(&self) -> Value {
        json!({
            "thread_id":"thread", "run_id":"run", "chat_id":self.owner.session_id, "source":"chat",
            "status":"awaiting_transcript", "graph_revision":"chat.ipython.v2", "state_schema_version":1,
            "action_surface":"trusted-local.v1","provider_tool_schema_revision":"ipython.portable.v6",
            "task":{"model_name":"model-A"}, "output":{"reply":"東京","transcript_committed":false},
            "work_scope":{"chat_id":self.owner.session_id,"branch_id":self.owner.branch_id,
                "conversation_id":self.owner.conversation_id},
            "messages":[{"role":"user","content":"where?"},{"role":"assistant","content":"東京"}],
            "created_at":1.0, "updated_at":2.0
        })
    }

    fn save(&self, graph: &Value, from: &str, to: &str) {
        let data = serde_json::to_vec(graph).unwrap();
        let digest = Sha256::digest(
            serde_json::to_vec(&json!({
                "codec_version":"json.zlib.v1","completed_node":from,"next_node":to,
                "privacy_revision":1,"state":graph
            }))
            .unwrap(),
        );
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&data).unwrap();
        let blob = encoder.finish().unwrap();
        let thread = graph["thread_id"].as_str().unwrap();
        let stamp = graph["updated_at"].as_f64().unwrap();
        let id = format!("saved-{thread}");
        self.db.execute(
            "INSERT OR REPLACE INTO agent_threads VALUES(?1,?2,'run','chat',?3,1,?4,?5,'model-A',1,
             1,'chat.ipython.v2','trusted-local.v1','ipython.portable.v6',NULL,NULL)",
            params![thread,self.owner.session_id,graph["status"].as_str(),id,stamp],
        ).unwrap();
        self.db.execute(
            "INSERT OR REPLACE INTO agent_snapshots VALUES(?,1,?,'','run',?,?,?,'json.zlib.v1',1,?,?)",
            params![thread,id,stamp,from,to,blob,format!("{digest:x}")],
        ).unwrap();
    }

    fn pending(&self) -> bool {
        self.store
            .legacy_commit_pending(&self.owner.session_id)
            .unwrap()
    }
}

#[test]
fn pending_is_chat_scoped_read_only_and_survives_age_and_model_changes() {
    let case = Case::new();
    let sibling = case.store.create("Other", "other").unwrap();
    case.save(&case.graph(), "finalize", "end");
    let sid = &case.owner.session_id;
    case.store
        .set_model_route(sid, &json!({"mode":"local","model":"model-B"}))
        .unwrap();
    assert!(case.pending());
    assert!(!case
        .store
        .legacy_commit_pending(&sibling.session_id)
        .unwrap());
    assert!(!case
        .store
        .legacy_commit_pending(&format!(" {sid}"))
        .unwrap());
    let Case {
        root, store, db, ..
    } = case;
    drop(db);
    drop(store);
    let path = root.path().join("data/agent/snapshots.sqlite3");
    let before = std::fs::read(&path).unwrap();
    let reopened = open(root.path());
    assert!(reopened.legacy_commit_pending(sid).unwrap());
    assert_eq!(before, std::fs::read(&path).unwrap());
    for suffix in ["wal", "shm", "journal"] {
        assert!(!path.with_extension(format!("sqlite3-{suffix}")).exists());
    }
}

#[test]
fn final_model_boundary_is_distinct_from_tools_running_and_settled_stops() {
    let case = Case::new();
    let mut graph = case.graph();
    graph["output"] = json!({});
    graph["status"] = json!("running");
    case.save(&graph, "model_step", "main_finalize");
    assert!(!case.pending());
    graph["main"] = json!({"loop":{"route":"finalize","reply":"東京"}});
    case.save(&graph, "model_step", "main_finalize");
    assert!(case.pending());
    let mut pending_tool = graph.clone();
    pending_tool["messages"][1]["tool_calls"] = json!([{"id":"call1"}]);
    case.save(&pending_tool, "model_step", "main_finalize");
    assert!(!case.pending());
    case.save(&graph, "model_step", "main_finalize");
    for (run, settled, pending) in [
        ("prior", true, true),
        ("run", false, true),
        ("run", true, false),
    ] {
        case.store
            .set_last_run_receipt(
                &case.owner.session_id,
                &json!({
                    "run_id":run,"status":"cancelled","settled":settled
                }),
                "",
            )
            .unwrap();
        assert_eq!(case.pending(), pending);
    }
}

#[test]
fn committed_corrupt_foreign_and_detached_heads_are_ineligible() {
    let case = Case::new();
    let graph = case.graph();
    for (key, value) in [
        ("/work_scope/branch_id", json!("sibling")),
        ("/work_scope/conversation_id", json!("foreign")),
        ("/chat_id", json!("foreign")),
        ("/run_id", json!("other")),
        ("/output/transcript_committed", json!(true)),
        ("/task/model_name", json!("unknown")),
    ] {
        let mut invalid = graph.clone();
        *invalid.pointer_mut(key).unwrap() = value;
        case.save(&invalid, "finalize", "end");
        assert!(!case.pending(), "{key}");
    }
    for sql in [
        "UPDATE agent_snapshots SET payload_sha256=lower(hex(zeroblob(32)))",
        "UPDATE agent_snapshots SET state_blob=X'00'",
        "UPDATE agent_snapshots SET parent_snapshot_id='stale'",
        "UPDATE agent_snapshots SET run_id='other'",
        "UPDATE agent_threads SET updated_at=10; UPDATE agent_snapshots SET updated_at=10",
        "UPDATE agent_threads SET head_snapshot_id='other'",
        "UPDATE agent_threads SET tombstoned_at=3",
        "UPDATE agent_threads SET terminal_at=3,resumable=0",
    ] {
        case.save(&graph, "finalize", "end");
        assert!(case.pending());
        case.db.execute_batch(sql).unwrap();
        assert!(!case.pending(), "{sql}");
    }
}

#[test]
fn only_the_latest_unambiguous_thread_can_protect_an_answer() {
    let case = Case::new();
    let mut graph = case.graph();
    case.save(&graph, "finalize", "end");
    graph["thread_id"] = json!("second");
    case.save(&graph, "finalize", "end");
    assert!(!case.pending());
    graph["updated_at"] = json!(3);
    graph["status"] = json!("running");
    case.save(&graph, "prepare", "loop_init");
    assert!(!case.pending());
    case.db
        .execute_batch("UPDATE agent_threads SET tombstoned_at=4 WHERE thread_id='second'")
        .unwrap();
    assert!(!case.pending());
}

#[test]
fn a_committed_transcript_or_newer_canonical_head_prevents_revival() {
    for token in ["run", "turn:run", "other"] {
        let case = Case::new();
        let mut graph = case.graph();
        if token != "other" {
            graph["updated_at"] = json!(4_000_000_000.0);
        }
        case.save(&graph, "finalize", "end");
        assert!(case.pending());
        case.store
            .append(
                &case.owner,
                &[
                    json!({"role":"user","text":"question","transcript_id":token}),
                    json!({"role":"assistant","text":"answer"}),
                ],
            )
            .unwrap();
        assert!(!case.pending(), "{token}");
    }
}

#[test]
fn retirement_of_a_thread_runtime_or_branch_invalidates_pending_evidence() {
    let case = Case::new();
    case.save(&case.graph(), "finalize", "end");
    let dir = case.root.path().join("data/astb");
    std::fs::create_dir_all(&dir).unwrap();
    let runtime = Connection::open(dir.join("astb.sqlite3")).unwrap();
    runtime
        .execute_batch(
            "CREATE TABLE chat_thread_ref(chat_id TEXT, thread_id TEXT, deleted_at REAL);
         CREATE TABLE astb_chat_runtime(chat_id TEXT,lifecycle_state TEXT,tombstoned_at REAL,
            deletion_saga_state TEXT,action_surface TEXT,trust_profile TEXT,continuation_state TEXT,
            creation_saga_state TEXT);",
        )
        .unwrap();
    let sid = &case.owner.session_id;
    runtime
        .execute("INSERT INTO chat_thread_ref VALUES(?,'thread',NULL)", [sid])
        .unwrap();
    runtime.execute("INSERT INTO astb_chat_runtime VALUES(?,'active',NULL,'','trusted-local.v1','trusted-local.v1','ready','complete')",[sid]).unwrap();
    assert!(case.pending());
    runtime
        .execute_batch("UPDATE chat_thread_ref SET deleted_at=3")
        .unwrap();
    assert!(!case.pending());
    runtime
        .execute_batch("UPDATE chat_thread_ref SET deleted_at=NULL,chat_id='other'")
        .unwrap();
    assert!(!case.pending());
    runtime
        .execute_batch("DELETE FROM chat_thread_ref; UPDATE astb_chat_runtime SET tombstoned_at=4")
        .unwrap();
    assert!(!case.pending());
    runtime
        .execute_batch("UPDATE astb_chat_runtime SET tombstoned_at=NULL")
        .unwrap();
    assert!(case.pending());
    case.store
        .tombstone(&case.store.deletion_plan(sid).unwrap())
        .unwrap();
    assert!(!case.pending());
}

#[test]
#[ignore = "requires the backend Python environment"]
fn python_model_answer_is_protected_until_the_transcript_is_written() {
    let root = tempdir().unwrap();
    let store = open(root.path());
    let owner = store.create("Python", "python").unwrap();
    drop(store);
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
    let mut worker = Command::new(python);
    worker.current_dir(root.path()).env_clear();
    for key in ["PATH", "SYSTEMROOT", "WINDIR", "TEMP", "TMP", "TMPDIR"] {
        if let Some(value) = std::env::var_os(key) {
            worker.env(key, value);
        }
    }
    let status = worker.env("HOME",root.path()).env("USERPROFILE",root.path())
        .env("VARIANT1_DATA_DIR",root.path()).env("VARIANT1_CONFIG",root.path().join("config"))
        .env("VARIANT1_SECRETSTORE_KEY",root.path().join("secretstore.key"))
        .args(["-I","-B","-X","utf8","-c",r#"
import asyncio, sys
from pathlib import Path
sys.path.insert(0,sys.argv[1])
from agent_engine.sqlite_snapshot_store import SQLiteRunSnapshotStore
from agent_engine.presets import chat_task_default
from agent_engine.runner import run_main_chat_task
from assistant_turn import AssistantTurn
from tests.test_agent_engine import FakePorts, SPEC
from run_context import Variant1RunContext, bind_run_context
from work_fabric.scope import WorkScope

async def run(sid):
    snapshots = SQLiteRunSnapshotStore(str(Path.cwd()/'data/agent/snapshots.sqlite3'))
    context = Variant1RunContext.create(source="chat", work_scope=WorkScope(chat_id=sid), metadata={"chat_id":sid})
    with bind_run_context(context):
        await run_main_chat_task(
            config=chat_task_default().with_overrides(checkpoints=True),
            text="original question", base_system="test system", full_tspec=[SPEC],
            convo_tail=[], images=[], is_resume=False, resume_snap=None,
            ports=FakePorts([AssistantTurn(text="already answered")]).build(),
            snapshot_store=snapshots,
        )
    pending = await snapshots.load_latest_for_chat(sid)
    assert pending.status=="awaiting_transcript"
    Path("run-id").write_text(pending.run_id,encoding="utf-8")
asyncio.run(run(sys.argv[2]))
"#]).arg(backend).arg(&owner.session_id).status().unwrap();
    assert!(status.success());
    let store = open(root.path());
    let sid = &owner.session_id;
    assert!(store.legacy_commit_pending(sid).unwrap());
    let run = std::fs::read_to_string(root.path().join("run-id")).unwrap();
    store
        .append(
            &owner,
            &[
                json!({"role":"user","text":"original question","transcript_id":run}),
                json!({"role":"assistant","text":"already answered"}),
            ],
        )
        .unwrap();
    assert!(!store.legacy_commit_pending(sid).unwrap());
}
