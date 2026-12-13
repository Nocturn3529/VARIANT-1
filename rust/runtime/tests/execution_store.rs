use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;
use tempfile::TempDir;
use variant1_runtime::execution_store::{
    normalize_owner, normalize_recipe, normalize_scope, ExecutionArtifacts, ExecutionStore,
    TerminalLaunch, Transition,
};

#[derive(Default)]
struct Artifacts {
    segments: Mutex<HashMap<(String, String), Vec<u8>>>,
    fail: AtomicBool,
    during_read: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl ExecutionArtifacts for Artifacts {
    fn put_bytes(&self, data: &[u8], media_type: &str, kind: &str, scope: &str) -> Result<String> {
        ensure!(!self.fail.load(Ordering::SeqCst), "CAS unavailable");
        assert_eq!(media_type, "application/octet-stream");
        assert_eq!(kind, "execution_output_segment");
        let reference = format!("artifact://sha256/{:x}", Sha256::digest(data));
        self.segments
            .lock()
            .unwrap()
            .insert((reference.clone(), scope.to_owned()), data.to_vec());
        Ok(reference)
    }
    fn read_bytes_scoped(&self, reference: &str, scope: &str) -> Result<Vec<u8>> {
        let callback = self.during_read.lock().unwrap().take();
        if let Some(callback) = callback {
            callback();
        }
        self.segments
            .lock()
            .unwrap()
            .get(&(reference.to_owned(), scope.to_owned()))
            .cloned()
            .context("out of scope")
    }
}

struct Database {
    root: TempDir,
    artifacts: Arc<Artifacts>,
}

impl Database {
    fn new() -> Result<Self> {
        Ok(Self {
            root: tempfile::tempdir()?,
            artifacts: Arc::new(Artifacts::default()),
        })
    }
    fn path(&self) -> std::path::PathBuf {
        self.root.path().join("execution").join("execution.sqlite3")
    }
    fn open(&self) -> Result<ExecutionStore> {
        ExecutionStore::open(self.path(), self.artifacts.clone(), 64)
    }
}

fn owner(chat: &str) -> Value {
    json!({"kind":"chat","id":chat,"scope":{
        "chat_id":chat,"workspace_id":"ws","workspace_revision":7,"worktree_id":"work",
        "kernel_generation":12,"branch_id":"main","goal_run_id":"run"
    }})
}

fn recipe() -> Value {
    json!({"argv":["test","a b","東京"],"cwd":"/example","restart":"on_failure","max_attempts":3})
}

fn launch() -> TerminalLaunch {
    TerminalLaunch {
        profile: "zsh".into(),
        cwd: "/work".into(),
        cols: 80,
        rows: 24,
        launch_fingerprint: "fingerprint".into(),
        initial_write_id: "input_unique".into(),
    }
}

fn terminal(db: &ExecutionStore, id: &str) -> Result<Value> {
    assert!(db.reserve_terminal(id, &owner("c"), &launch(), "a")?.fresh);
    db.activate_reserved_terminal(id, 111, 22.123456, "posix_pty", &json!({"true_pty":true}))
}

fn process(db: &ExecutionStore, id: &str) -> Result<Value> {
    assert!(db.reserve_process(id, &owner("c"), &recipe(), "a")?.fresh);
    db.activate_reserved_process(id, 222, 33.654321)
}

#[test]
fn durable_terminal_reservation_fences_replay_before_and_after_dispatch() -> Result<()> {
    let database = Database::new()?;
    {
        let db = database.open()?;
        let r = db.reserve_terminal("t", &owner("c"), &launch(), "a")?;
        assert!(r.fresh);
        assert_eq!(r.record["state"], "starting");
        assert_eq!(r.record["attachments"], 0);
        assert!(r.record["pid"].is_null());
        let event = db.list_events("terminal", "t", 0, None, 1)?.remove(0);
        assert_eq!(event["type"], "terminal.dispatch_reserved");
        assert_eq!(event["payload"]["initial_write_id"], "input_unique");
    }
    let db = database.open()?;
    let mut retry = launch();
    retry.initial_write_id = "never-replay".into();
    let replay = db.reserve_terminal("t", &owner("c"), &retry, "new")?;
    assert!(!replay.fresh);
    assert_eq!(
        replay.record["initial_input"],
        json!({"write_id":"input_unique","state":"unknown_effect","written_bytes":null})
    );
    retry.launch_fingerprint = "different".into();
    assert!(db
        .reserve_terminal("t", &owner("c"), &retry, "new")
        .is_err());
    assert!(db
        .reserve_terminal("t", &owner("other"), &launch(), "a")
        .is_err());
    assert_eq!(
        db.reconcile_stale_backends("new")?,
        json!({"terminals":["t"],"processes":[]})
    );
    assert!(db
        .activate_reserved_terminal("t", 123, 10.0, "test", &json!({}))
        .is_err());
    let replay = db.reserve_terminal("t", &owner("c"), &launch(), "new")?;
    assert!(!replay.fresh);
    assert_eq!(replay.record["state"], "unknown_effect");
    Ok(())
}

#[test]
fn activation_receipts_and_dimensions_preserve_terminal_wire_shape() -> Result<()> {
    let database = Database::new()?;
    let db = database.open()?;
    let record = terminal(&db, "term")?;
    assert_eq!(record["schema"], "variant1.execution-terminal.v1");
    assert_eq!(record["dimensions"], json!({"cols":80,"rows":24}));
    assert_eq!(record["pid_started_at"], 22.123456);
    assert_eq!(record["attachments"], 1);
    assert_eq!(record["revision"], 2);
    assert!(record["exited_at"].is_null());
    assert!(db
        .activate_reserved_terminal("term", 111, 22.0, "test", &json!({}))
        .is_err());
    assert_eq!(db.resize_terminal("term", 80, 24)?, record);
    assert_eq!(db.resize_terminal("term", 92, 40)?["revision"], 3);
    assert_eq!(
        db.adjust_terminal_attachments("term", -8)?["attachments"],
        0
    );
    assert_eq!(db.adjust_terminal_attachments("term", 1)?["attachments"], 1);
    let queued =
        json!({"write_id":"input_unique","state":"queued","written_bytes":0,"accepted_bytes":4});
    db.record_action("terminal", "term", "terminal.input_queued", &queued)?;
    assert_eq!(
        db.terminal_launch("term")?,
        ("fingerprint".into(), queued.clone())
    );
    assert_eq!(
        db.reserve_terminal("term", &owner("c"), &launch(), "a")?
            .record["initial_input"],
        queued
    );
    assert_eq!(
        db.reserve_terminal("term", &owner("c"), &launch(), "b")?
            .record["initial_input"]["state"],
        "unknown_effect"
    );
    let written = json!({"write_id":"input_unique","state":"written","written_bytes":4});
    db.record_action("terminal", "term", "terminal.input_written", &written)?;
    assert_eq!(
        db.input_receipts("terminal", "term")?,
        vec![written.clone()]
    );
    assert_eq!(
        db.reserve_terminal("term", &owner("c"), &launch(), "b")?
            .record["initial_input"],
        written
    );
    let events = db.list_events("terminal", "term", 1, None, 100)?;
    assert_eq!(events.len(), 6);
    assert_eq!(events[0]["schema"], "variant1.execution-event.v1");
    assert_eq!(events[0]["type"], "terminal.started");
    assert_eq!(
        events[1]["payload"],
        json!({"previous_cols":80,"previous_rows":24,"cols":92,"rows":40})
    );
    assert_eq!(events[5]["revision"], 5);
    assert_eq!(events[5]["event_id"].as_str().unwrap().len(), 36);
    Ok(())
}

#[test]
fn process_reservation_and_revision_races_have_one_winner() -> Result<()> {
    let database = Database::new()?;
    let db = Arc::new(database.open()?);
    let gate = Arc::new(Barrier::new(8));
    let mut threads = Vec::new();
    for _ in 0..8 {
        let db = db.clone();
        let gate = gate.clone();
        threads.push(thread::spawn(move || {
            gate.wait();
            db.reserve_process("same", &owner("c"), &recipe(), "a")
                .unwrap()
                .fresh
        }));
    }
    assert_eq!(
        threads
            .into_iter()
            .map(|t| t.join().unwrap())
            .filter(|&won| won)
            .count(),
        1
    );
    assert!(db
        .reserve_process("same", &owner("other"), &recipe(), "a")
        .is_err());
    let mut other = recipe();
    other["argv"][1] = "different".into();
    assert!(db
        .reserve_process("same", &owner("c"), &other, "a")
        .is_err());
    let active = db.activate_reserved_process("same", 88, 13.5)?;
    assert_eq!(active["schema"], "variant1.execution-process.v1");
    assert_eq!(active["state"], "running");
    assert_eq!(active["health"], json!({"status":"unchecked"}));
    assert_eq!(active["recipe"]["restart_delay_s"], 0.25);
    assert!(active["recipe"]["environment_profile_id"].is_null());
    assert!(db.activate_reserved_process("same", 90, 14.0).is_err());
    let change = Transition {
        expected_revision: Some(2),
        health: Some(json!({"status":"ok"})),
        payload: json!({"check":"started"}),
        ..Transition::default()
    };
    let healthy = db.transition("process", "same", "healthy", change.clone())?;
    assert!(db.transition("process", "same", "failed", change).is_err());
    assert_eq!(db.get("process", "same", None)?, healthy);
    assert_eq!(
        db.live_ids_for_chat("c")?,
        (vec![], vec!["same".to_owned()])
    );
    let ended = db.transition(
        "process",
        "same",
        "exited",
        Transition {
            exit_code: Some(0),
            expected_revision: Some(3),
            ..Transition::default()
        },
    )?;
    assert!(ended["exited_at"].as_f64().unwrap() > 0.0);
    assert_eq!(ended["exit_code"], 0);
    assert!(db.live_ids_for_chat("c")?.1.is_empty());
    let replay = db.reserve_process("same", &owner("c"), &recipe(), "b")?;
    assert!(!replay.fresh);
    assert_eq!(replay.record, ended);
    let events = db.list_events("process", "same", 0, None, 99)?;
    assert_eq!(events.len(), 4);
    assert_eq!(
        events[1]["payload"],
        json!({"from":"starting","to":"running","pid":88,"attempt":1,"exit_code":null})
    );
    assert_eq!(events[2]["payload"]["check"], "started");
    Ok(())
}

#[test]
fn scope_and_chat_visibility_filter_before_limits_and_include_all_pins() -> Result<()> {
    let database = Database::new()?;
    let db = database.open()?;
    let scope = normalize_scope(&owner("c"))?;
    let t = terminal(&db, "visible")?;
    process(&db, "proc")?;
    let mut mismatched = owner("c");
    mismatched["id"] = "another-chat".into();
    db.reserve_terminal("owner_mismatch", &mismatched, &launch(), "a")?;
    for i in 0..6 {
        db.reserve_terminal(&format!("other{i}"), &owner("different"), &launch(), "a")?;
    }
    assert_eq!(db.list_for_chat("terminal", "c", 1)?, vec![t.clone()]);
    assert!(db.get_for_chat("terminal", "owner_mismatch", "c").is_err());
    assert!(db.list_for_chat("process", " ", 10)?.is_empty());
    assert_eq!(db.list_events_for_chat("c", 0, 99)?.len(), 4);
    assert_eq!(
        db.list("terminal", "chat", "c", Some(&scope), 1)?,
        vec![t.clone()]
    );
    assert_eq!(db.get("terminal", "visible", Some(&scope))?, t);
    assert_eq!(db.list_events("", "", 0, Some(&scope), 10)?.len(), 5);
    for key in [
        "chat_id",
        "workspace_id",
        "workspace_revision",
        "kernel_generation",
        "branch_id",
        "goal_run_id",
        "worktree_id",
    ] {
        let mut caller = scope.clone();
        caller.as_object_mut().unwrap().remove(key);
        assert!(db.get("process", "proc", Some(&caller)).is_err(), "{key}");
        assert!(
            db.list("terminal", "", "", Some(&caller), 100)?.is_empty(),
            "{key}"
        );
        assert!(
            db.list_events("", "", 0, Some(&caller), 100)?.is_empty(),
            "{key}"
        );
    }
    let mut caller = scope;
    caller["goal_id"] = "not-pinned".into();
    assert_eq!(db.get("terminal", "visible", Some(&caller))?, t);
    Ok(())
}

fn reconstruct(page: &Value) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    for frame in page["frames"].as_array().unwrap() {
        let data = STANDARD.decode(frame["data_base64"].as_str().unwrap())?;
        assert_eq!(frame["bytes"], data.len());
        assert_eq!(frame["text"], String::from_utf8_lossy(&data).as_ref());
        output.extend(data);
    }
    Ok(output)
}

#[test]
fn archived_and_live_output_preserve_cursor_slices_across_restart() -> Result<()> {
    let database = Database::new()?;
    let db = database.open()?;
    terminal(&db, "term")?;
    assert_eq!(
        db.append_output("terminal", "term", "terminal", &[0xff; 80])?,
        (0, 80)
    );
    assert_eq!(
        db.append_output("terminal", "term", "stderr", &[42; 30])?,
        (80, 110)
    );
    assert_eq!(
        db.append_output("terminal", "term", "stderr", &[])?,
        (110, 110)
    );
    assert_eq!(db.get("terminal", "term", None)?["live_start_cursor"], 80);
    let page = db.read_output("terminal", "term", 3, 10, 3, true)?;
    assert_eq!(page["schema"], "variant1.execution-output-page.v1");
    assert_eq!(page["entity"], json!({"kind":"terminal","id":"term"}));
    assert_eq!(page["next_cursor"], 90);
    assert_eq!(page["end_cursor"], 110);
    assert_eq!(page["more"], true);
    let first = &page["frames"][0];
    assert_eq!(first["artifact_offset"], 3);
    assert_eq!(first["bytes"], 77);
    let reference = first["artifact_ref"].as_str().unwrap();
    assert!(database
        .artifacts
        .read_bytes_scoped(reference, "execution:process:term")
        .is_err());
    assert_eq!(
        database
            .artifacts
            .read_bytes_scoped(reference, "execution:terminal:term")?,
        [0xff; 80]
    );
    assert_eq!(page["frames"][1]["stream"], "stderr");
    drop(db);
    let db = database.open()?;
    let tail = db.read_output("terminal", "term", 76, 100, 7, false)?;
    assert_eq!(reconstruct(&tail)?, [&[0xff; 4][..], &[42; 30]].concat());
    assert_eq!(tail["more"], false);
    assert!(db
        .read_output("terminal", "term", -1, 10, 10, false)
        .is_err());
    assert!(db
        .read_output("terminal", "term", 111, 10, 10, false)
        .is_err());
    assert!(db
        .append_output("terminal", "term", "stdout", &vec![1; 1_048_577])
        .is_err());
    Ok(())
}

#[test]
fn repeated_compaction_and_short_pages_are_lossless() -> Result<()> {
    let database = Database::new()?;
    let db = database.open()?;
    process(&db, "p")?;
    let mut expected = Vec::new();
    for i in 0..120 {
        let data = vec![i as u8; i % 23 + 1];
        let start = expected.len() as i64;
        expected.extend_from_slice(&data);
        let end = expected.len() as i64;
        assert_eq!(
            db.append_output("process", "p", "stdout", &data)?,
            (start, end)
        );
        let row = db.get("process", "p", None)?;
        assert!((0..=64).contains(&(end - row["live_start_cursor"].as_i64().unwrap())));
    }
    let mut cursor = 0;
    let mut observed = Vec::new();
    while cursor < expected.len() as i64 {
        let page = db.read_output("process", "p", cursor, 47, 7, false)?;
        let next = page["next_cursor"].as_i64().unwrap();
        assert!(next > cursor && next - cursor <= 47);
        assert!(page["frames"].as_array().unwrap().len() <= 7);
        observed.extend(reconstruct(&page)?);
        cursor = next;
    }
    assert_eq!(observed, expected);
    Ok(())
}

#[test]
fn compaction_failure_rolls_back_and_snapshot_stays_coherent_during_a_concurrent_write(
) -> Result<()> {
    let database = Database::new()?;
    let db = Arc::new(database.open()?);
    process(&db, "p")?;
    db.append_output("process", "p", "stdout", &[1; 40])?;
    database.artifacts.fail.store(true, Ordering::SeqCst);
    assert!(db
        .append_output("process", "p", "stdout", &[2; 30])
        .is_err());
    assert_eq!(db.get("process", "p", None)?["output_cursor"], 40);
    database.artifacts.fail.store(false, Ordering::SeqCst);
    assert_eq!(
        db.append_output("process", "p", "stdout", &[2; 30])?,
        (40, 70)
    );
    let writer = db.clone();
    *database.artifacts.during_read.lock().unwrap() = Some(Box::new(move || {
        writer
            .append_output("process", "p", "stderr", &[3; 80])
            .unwrap();
    }));
    let snapshot = db.read_output("process", "p", 0, 200, 20, false)?;
    assert_eq!(snapshot["end_cursor"], 70);
    assert_eq!(reconstruct(&snapshot)?, [&[1; 40][..], &[2; 30]].concat());
    assert_eq!(db.get("process", "p", None)?["output_cursor"], 150);
    Ok(())
}

#[test]
fn reconciliation_preserves_birth_precision_and_does_not_restart_or_claim_stale_handles(
) -> Result<()> {
    let database = Database::new()?;
    let db = database.open()?;
    terminal(&db, "t")?;
    process(&db, "p")?;
    db.reserve_process("mine", &owner("other"), &recipe(), "new")?;
    let probes = Mutex::new(Vec::new());
    let kills = Mutex::new(Vec::new());
    let report = db.reconcile_stale_backends_with(
        "new",
        |pid, start| {
            probes.lock().unwrap().push((pid, start));
            json!({"pid":pid,"exists":true,"identity_matches":true})
        },
        |pid, start| {
            kills.lock().unwrap().push((pid, start));
            pid == 111
        },
    )?;
    assert_eq!(report, json!({"terminals":["t"],"processes":["p"]}));
    let expected = [(111, 22.123456), (222, 33.654321)];
    assert_eq!(*probes.lock().unwrap(), expected);
    assert_eq!(*kills.lock().unwrap(), expected);
    let t = db.get("terminal", "t", None)?;
    assert_eq!(t["state"], "unknown_effect");
    assert_eq!(t["recovery"]["status"], "pid_terminated_on_reconcile");
    let p = db.get("process", "p", None)?;
    assert_eq!(p["recovery"]["status"], "pid_alive_unattached");
    assert_eq!(p["recovery"]["automatic_restart_suppressed"], true);
    assert_eq!(p["recovery"]["controllable"], false);
    assert!(
        !db.reserve_process("p", &owner("c"), &recipe(), "new")?
            .fresh
    );
    assert_eq!(
        db.reconcile_stale_backends("new")?,
        json!({"terminals":[],"processes":[]})
    );
    db.transition("process", "mine", "failed", Transition::default())?;
    assert!(db.has_live_worktree_owner_with(
        "work",
        |_, _| json!({"exists":true,"identity_matches":true})
    )?);
    assert!(!db.has_live_worktree_owner_with(
        "work",
        |_, _| json!({"exists":true,"identity_matches":false})
    )?);
    Ok(())
}

#[test]
fn persisted_schema_and_legacy_launch_without_receipt_are_compatible() -> Result<()> {
    let database = Database::new()?;
    drop(database.open()?);
    {
        let conn = Connection::open(database.path())?;
        conn.execute_batch(
            r#"INSERT INTO execution_terminal(terminal_id,owner_kind,owner_id,scope_json,profile,cwd,
                    cols,rows,state,transport,capabilities_json,backend_instance_id,created_at,updated_at)
               VALUES('old','chat','c','{"chat_id":"c"}','shell','/tmp',80,24,
                      'exited','test','{}','before',12.5,12.5);"#,
        )?;
    }
    let db = database.open()?;
    assert_eq!(db.get_for_chat("terminal", "old", "c")?["created_at"], 12.5);
    assert!(db
        .reserve_terminal("old", &owner("c"), &launch(), "new")
        .is_err());
    process(&db, "p")?;
    let conn = Connection::open_with_flags(database.path(), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mode: String = conn.query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
    assert_eq!(mode, "wal");
    let (scope, recipe, health): (String, String, String) = conn.query_row(
        "SELECT scope_json,recipe_json,health_json FROM execution_process WHERE process_id='p'",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    assert_eq!(
        serde_json::from_str::<Value>(&scope)?["workspace_revision"],
        7
    );
    assert_eq!(serde_json::from_str::<Value>(&recipe)?["argv"][2], "東京");
    assert_eq!(health, r#"{"status":"unchecked"}"#);
    Ok(())
}

#[test]
fn invalid_models_and_failed_transitions_leave_no_rows_or_events() -> Result<()> {
    let database = Database::new()?;
    let db = database.open()?;
    assert!(normalize_owner(&json!({"kind":"chat","id":" "})).is_err());
    assert!(normalize_scope(&json!({"attempt":-1})).is_err());
    assert!(normalize_recipe(&json!({"argv":[],"cwd":"/"})).is_err());
    assert!(db
        .reserve_process(
            "p",
            &owner("c"),
            &json!({"argv":["bad"],"cwd":"/","restart":"unknown"}),
            "a"
        )
        .is_err());
    assert!(db.list_events("", "", 0, None, 25)?.is_empty());
    let initial = terminal(&db, "t")?;
    assert!(db
        .transition("terminal", "t", "healthy", Transition::default())
        .is_err());
    assert!(db
        .transition(
            "terminal",
            "t",
            "exited",
            Transition {
                payload: json!(["invalid"]),
                ..Transition::default()
            }
        )
        .is_err());
    assert_eq!(db.get("terminal", "t", None)?, initial);
    assert_eq!(db.list_events("terminal", "t", 0, None, 10)?.len(), 2);
    Ok(())
}

#[test]
fn scoped_artifacts_survive_real_cas_and_database_reopen() -> Result<()> {
    use variant1_runtime::artifacts::ArtifactStore;
    let root = tempfile::tempdir()?;
    let path = root.path().join("execution.sqlite3");
    let cas = root.path().join("artifacts");
    let data = [b'x'; 90];
    {
        let store = ExecutionStore::open(&path, Arc::new(ArtifactStore::open(&cas)?), 64)?;
        process(&store, "proc")?;
        store.append_output("process", "proc", "stdout", &data)?;
    }
    let artifacts = Arc::new(ArtifactStore::open(&cas)?);
    let store = ExecutionStore::open(path, artifacts.clone(), 64)?;
    let page = store.read_output("process", "proc", 0, 2, 2, true)?;
    let reference = page["frames"][0]["artifact_ref"].as_str().unwrap();
    assert!(artifacts
        .read_bytes_scoped(reference, "execution:terminal:proc")
        .is_err());
    let bytes = store.read_output("process", "proc", 0, 100, 10, false)?;
    assert_eq!(reconstruct(&bytes)?, data);
    Ok(())
}

#[test]
#[ignore = "requires the backend Python environment for cross-language SQLite and CAS compatibility"]
fn python_and_rust_read_each_others_execution_rows_and_artifacts() -> Result<()> {
    use variant1_runtime::artifacts::ArtifactStore;
    let backend = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../backend");
    let python = backend.join(if cfg!(windows) {
        ".venv/Scripts/python.exe"
    } else {
        ".venv/bin/python"
    });
    let root = tempfile::tempdir()?;
    let path = root.path().join("execution.sqlite3");
    let cas = root.path().join("artifacts");
    let expected = {
        let db = ExecutionStore::open(&path, Arc::new(ArtifactStore::open(&cas)?), 64)?;
        terminal(&db, "t")?;
        process(&db, "p")?;
        db.append_output("process", "p", "stdout", &[0xff; 92])?;
        db.append_output("process", "p", "stderr", "日本語".as_bytes())?;
        let launch = db.terminal_launch("t")?;
        json!({
            "terminal": db.get("terminal", "t", None)?,
            "process": db.get("process", "p", None)?,
            "events": db.list_events("", "", 0, None, 100)?,
            "page": db.read_output("process", "p", 4, 200, 10, false)?,
            "launch": launch
        })
    };
    let script = r#"
import json, sys
sys.path.insert(0, sys.argv[1])
from execution_hosts import ExecutionRepository, ExecutionOwner
from artifacts import ContentAddressedArtifactStore
db = ExecutionRepository(sys.argv[2], artifact_store=ContentAddressedArtifactStore(sys.argv[3]),
                         live_spool_bytes=64)
read = {
    "terminal": db.get_terminal("t").to_dict(),
    "process": db.get_process("p").to_dict(),
    "events": [row.to_dict() for row in db.list_events()],
    "page": db.read_output("process", "p", after_cursor=4, max_bytes=200, max_frames=10).to_dict(),
    "launch": db.terminal_launch("t")
}
db.create_terminal(terminal_id="python", owner=ExecutionOwner.from_mapping(read["terminal"]["owner"]),
                   profile="zsh", cwd="/work", cols=80, rows=24, transport="test", capabilities={},
                   pid=44, pid_started_at=123.123456, backend_instance_id="python",
                   launch_fingerprint="fingerprint", initial_write_id="input_unique")
db.append_output("terminal","python","terminal",bytes(range(128)))
db.record_action("terminal","python","terminal.input_written",
                 {"write_id":"input_unique","state":"written","written_bytes":12})
print(json.dumps({"read":read, "wrote":db.get_terminal("python").to_dict(),
                  "page":db.read_output("terminal","python",after_cursor=2).to_dict()}))
"#;
    let output = std::process::Command::new(python)
        .args(["-I", "-B", "-c", script])
        .arg(&backend)
        .arg(&path)
        .arg(&cas)
        .current_dir(root.path())
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let actual: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(actual["read"], expected);
    let db = ExecutionStore::open(&path, Arc::new(ArtifactStore::open(&cas)?), 64)?;
    assert_eq!(db.get("terminal", "python", None)?, actual["wrote"]);
    assert_eq!(
        db.read_output("terminal", "python", 2, 65536, 200, false)?,
        actual["page"]
    );
    let replay = db.reserve_terminal("python", &owner("c"), &launch(), "rust")?;
    assert!(!replay.fresh);
    assert_eq!(replay.record["initial_input"]["state"], "written");
    Ok(())
}

#[test]
fn reconciliation_settles_undelivered_input_receipts_once_without_changing_completed_writes(
) -> Result<()> {
    let tmp = Database::new()?;
    let db = tmp.open()?;
    terminal(&db, "t")?;
    process(&db, "p")?;
    for (kind, id) in [("process", "p"), ("terminal", "t")] {
        for (write, state) in [
            ("input_unique", "queued"),
            ("input_unique", "writing"),
            ("next", "queued"),
            ("done", "written"),
        ] {
            db.record_action(kind,id,&format!("{kind}.input_{state}"), &json!({
                "state":state,"write_id":write,"accepted_bytes":4,"written_bytes":if state=="written"{4}else{0}
            }))?;
        }
    }
    db.reconcile_stale_backends_with(
        "b",
        |_, _| json!({"identity_matches":false}),
        |_, _| panic!("unsafe termination"),
    )?;
    for (kind, id) in [("process", "p"), ("terminal", "t")] {
        let receipts = db.input_receipts(kind, id)?;
        assert_eq!(receipts.len(), 3);
        for receipt in receipts {
            if receipt["write_id"] == "done" {
                assert_eq!(receipt["state"], "written");
                assert_eq!(receipt["written_bytes"], 4);
            } else {
                assert_eq!(receipt["state"], "unknown_effect");
                assert!(receipt["written_bytes"].is_null());
            }
        }
    }
    assert_eq!(db.terminal_launch("t")?.1["state"], "unknown_effect");
    let events = db.list_events("", "", 0, None, 100)?;
    db.reconcile_stale_backends("c")?;
    assert_eq!(db.list_events("", "", 0, None, 100)?, events);
    Ok(())
}

#[test]
fn unproven_or_mismatched_recovery_observations_never_authorize_termination() -> Result<()> {
    for observation in [
        json!({"exists":true,"identity_matches":true}),
        json!({"pid":223,"exists":true,"identity_matches":true}),
        json!({"pid":222,"exists":false,"identity_matches":true}),
        json!({"pid":222,"exists":true,"identity_matches":true,"observed_started_at":33.654329}),
        json!({"pid":222,"exists":true,"identity_matches":false,"observed_started_at":33.654321}),
    ] {
        let tmp = Database::new()?;
        let db = tmp.open()?;
        process(&db, "p")?;
        db.reconcile_stale_backends_with(
            "new",
            |_, _| observation.clone(),
            |_, _| panic!("unproven ownership"),
        )?;
        let prior = db.get("process", "p", None)?;
        assert_eq!(prior["state"], "unknown_effect");
        assert_eq!(prior["recovery"]["terminated"], false);
    }
    Ok(())
}

#[test]
fn denied_or_inconsistent_birth_probes_keep_only_their_own_worktree_fenced() -> Result<()> {
    let tmp = Database::new()?;
    let db = tmp.open()?;
    process(&db, "p")?;
    let denied = |pid: u32, _: f64| json!({"pid":pid,"exists":false,"identity_matches":false,"probe_error":"PermissionDenied"});
    db.reconcile_stale_backends_with("b", denied, |_, _| panic!("unproven identity"))?;
    drop(db);
    let db = tmp.open()?;
    let record = db.get("process", "p", None)?;
    let recovery = &record["recovery"];
    assert_eq!(recovery["status"], "ownership_unconfirmed");
    assert_eq!(
        recovery["process_observation"]["probe_error"],
        "PermissionDenied"
    );
    assert_eq!(recovery["automatic_restart_suppressed"], true);
    assert_eq!(recovery["controllable"], false);
    assert_eq!(recovery["dispatch_activated"], true);
    assert_eq!(record["state"], "unknown_effect");
    assert!(db.has_live_worktree_owner_with("work", denied)?);
    assert!(!db.has_live_worktree_owner_with("other", |_, _| panic!("out of scope"))?);
    for seen in [
        json!({"pid":222,"exists":true,"identity_matches":false,"observed_started_at":33.654321}),
        json!({"pid":222,"exists":true,"identity_matches":true,"probe_error":"io"}),
        json!({"pid":221,"exists":false,"identity_matches":false}),
        json!({}),
    ] {
        assert!(db.has_live_worktree_owner_with("work", |_, _| seen.clone())?);
    }
    for seen in [
        json!({"pid":222,"exists":true,"identity_matches":false,"observed_started_at":33.654327}),
        json!({"pid":222,"exists":false,"identity_matches":false,"probe_error":"NotFound"}),
    ] {
        assert!(!db.has_live_worktree_owner_with("work", |_, _| seen.clone())?);
    }
    assert_eq!(db.get("process", "p", None)?, record);
    Ok(())
}

#[test]
fn unreaped_descendants_and_unconfirmed_restarts_outlive_the_launcher_identity() -> Result<()> {
    for (state, health) in [
        (
            "running",
            json!({"leader_alive":false,"owned_descendant_count":2}),
        ),
        (
            "running",
            json!({"leader_alive":false,"owned_descendant_count":null,"tree_liveness_error":"denied"}),
        ),
        ("restarting", json!({"status":"unchecked"})),
    ] {
        let tmp = Database::new()?;
        let db = tmp.open()?;
        process(&db, "p")?;
        db.transition(
            "process",
            "p",
            state,
            Transition {
                exit_code: Some(7),
                health: Some(health.clone()),
                ..Transition::default()
            },
        )?;
        db.reconcile_stale_backends_with(
            "b",
            |pid, birth| json!({"pid":pid,"exists":true,"identity_matches":true,"observed_started_at":birth}),
            |_, _| panic!("stale launcher identity"),
        )?;
        drop(db);
        let db = tmp.open()?;
        let p = db.get("process", "p", None)?;
        assert_eq!(p["health"], health);
        assert_eq!(p["exit_code"], 7);
        assert_eq!(p["recovery"]["status"], "ownership_unconfirmed");
        assert!(db.has_live_worktree_owner_with("work", |pid, _| {
            json!({"pid":pid,"exists":false,"identity_matches":false,"probe_error":"NotFound"})
        })?);
        db.reconcile_stale_backends_with(
            "c",
            |_, _| panic!("already fenced"),
            |_, _| panic!("replay"),
        )?;
        assert_eq!(db.get("process", "p", None)?, p);
    }
    Ok(())
}

#[test]
fn missing_birth_and_unconfirmed_terminal_cleanup_never_authorize_signals() -> Result<()> {
    let tmp = Database::new()?;
    let db = tmp.open()?;
    db.reserve_terminal("t", &owner("c"), &launch(), "a")?;
    db.activate_reserved_terminal("t", 111, 0.0, "test", &json!({}))?;
    db.reconcile_stale_backends_with(
        "b",
        |pid, _| json!({"pid":pid,"exists":true,"identity_matches":true}),
        |_, _| panic!("no birth"),
    )?;
    assert_eq!(
        db.get("terminal", "t", None)?["recovery"]["status"],
        "ownership_unconfirmed"
    );
    assert!(db.has_live_worktree_owner_with("work", |pid, _| {
        json!({"pid":pid,"exists":true,"identity_matches":false,"observed_started_at":22.1})
    })?);
    let gone = |pid: u32, _: f64| json!({"pid":pid,"exists":false,"identity_matches":false,"probe_error":"NotFound"});
    assert!(!db.has_live_worktree_owner_with("work", gone)?);
    terminal(&db, "lost")?;
    db.transition(
        "terminal",
        "lost",
        "unknown_effect",
        Transition {
            recovery: Some(json!({"cleanup_error":"unable to verify exit"})),
            ..Transition::default()
        },
    )?;
    assert!(db.has_live_worktree_owner_with("work", gone)?);
    Ok(())
}
