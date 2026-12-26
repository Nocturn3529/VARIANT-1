//! Run the checkout's CPython worker only when worker/.venv is installed.

use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::{mpsc, watch, Notify};
use tokio::time::timeout;
use variant1_runtime::artifacts::ArtifactStore;
use variant1_runtime::bridge::{Cancellation, InvokeHandler};
use variant1_runtime::kernel::{CellRequest, CellResult, KernelConfig, KernelManager};

const WAIT: Duration = Duration::from_secs(45);

struct Scratch(TempDir);

impl Scratch {
    fn app() -> &'static Path {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
    }

    fn create() -> Result<Option<Self>> {
        let python = Self::app().join(if cfg!(windows) {
            "worker/.venv/Scripts/python.exe"
        } else {
            "worker/.venv/bin/python"
        });
        if !python.is_file() {
            eprintln!(
                "Skipping CPython kernel integration because {} is absent",
                python.display()
            );
            return Ok(None);
        }
        let scratch = Self(tempfile::Builder::new().prefix("kernel Ω ").tempdir()?);
        fs::create_dir(scratch.workspace())?;
        Ok(Some(scratch))
    }

    fn workspace(&self) -> PathBuf {
        self.0.path().join("project 東京")
    }

    fn data(&self) -> PathBuf {
        self.0.path().join("data/astb")
    }

    fn open(&self, instance: &str) -> Result<KernelManager> {
        let config = KernelConfig::source(Self::app(), self.0.path(), instance)?;
        KernelManager::open(config)
    }

    fn cell(
        &self,
        manager: &KernelManager,
        chat: &str,
        id: &str,
        code: &str,
    ) -> Result<CellRequest> {
        Ok(CellRequest {
            chat_id: chat.into(),
            run_id: format!("run-{id}"),
            outer_tool_call_id: format!("outer-{id}"),
            execution_id: id.into(),
            generation: manager.generation(chat)?,
            cwd: self.workspace(),
            namespace: json!({"schema": "variant1.astb.namespace.v1", "capabilities": []}),
            code: code.into(),
            timeout: Some(Duration::from_secs(20)),
        })
    }

    fn ledger(&self) -> Result<Connection> {
        Ok(Connection::open_with_flags(
            self.data().join("kernel-cells.sqlite3"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?)
    }
}

fn no_calls() -> Arc<dyn InvokeHandler> {
    Arc::new(|_: Value, _: Cancellation| async { bail!("unexpected capability invocation") })
}

fn mount_reader(request: &mut CellRequest) {
    request.namespace["capabilities"] = json!([{
        "alias": "read_file", "ref_id": "cap-read", "effect_class": "read",
        "params": {"path": {"type": "string", "required": true}}
    }]);
}

async fn execute(
    manager: &KernelManager,
    request: CellRequest,
    handler: Arc<dyn InvokeHandler>,
) -> Result<(CellResult, Vec<Value>)> {
    let (_keep_open, cancel) = watch::channel(false);
    let (progress, mut rx) = mpsc::channel(64);
    let result = timeout(WAIT, manager.execute(request, handler, cancel, progress)).await??;
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    Ok((result, events))
}

async fn run(manager: &KernelManager, request: CellRequest) -> Result<CellResult> {
    Ok(execute(manager, request, no_calls()).await?.0)
}

#[tokio::test]
async fn interpreter_pid_must_match_launcher_or_windows_job_member() -> Result<()> {
    let Some(scratch) = Scratch::create()? else {
        return Ok(());
    };
    let mut config = KernelConfig::source(Scratch::app(), scratch.0.path(), "redirector")?;
    let mut command = vec![
        config.command[0].clone(),
        "-I".into(),
        "-B".into(),
        "-c".into(),
        "import subprocess,sys;sys.exit(subprocess.call(sys.argv[1:]))".into(),
    ];
    command.append(&mut config.command);
    config.command = command;
    let manager = KernelManager::open(config)?;
    let cell = scratch.cell(&manager, "chat", "pid", "import os\nprint(os.getpid())")?;
    let attempt = run(&manager, cell).await;
    if cfg!(windows) {
        let result = attempt?;
        let status = manager.status("chat")?;
        assert_eq!(result.pid, result.text.trim().parse::<u32>()?);
        assert_eq!(status["pid"], result.pid);
        assert_eq!(status["resources"]["process"]["pid"], result.pid);
        assert_eq!(
            status["resources"]["measurement_source"],
            "live_interpreter"
        );
    } else {
        let error = attempt.unwrap_err();
        assert!(
            format!("{error:#}").contains("worker readiness identity"),
            "{error:#}"
        );
        assert_eq!(manager.history_head("chat")?, 0);
    }
    manager.shutdown().await
}

#[tokio::test]
async fn real_workers_keep_chat_state_separate_and_report_python_exceptions() -> Result<()> {
    let Some(scratch) = Scratch::create()? else {
        return Ok(());
    };
    let manager = scratch.open("state")?;
    let first = scratch.cell(
        &manager,
        "alpha",
        "seed",
        r#"
import asyncio, os, sys
assert sys.implementation.name == "cpython"
assert "server" not in sys.modules
assert not any(k.startswith("VARIANT1_RUST_") for k in os.environ)
notes = [41]
await asyncio.sleep(0)
display("display-東京")
print("worker", os.getpid())
"#,
    )?;
    let (seed, events) = execute(&manager, first, no_calls()).await?;
    assert_eq!(seed.status, "ok", "{}", seed.to_dict());
    assert_eq!(seed.execution_id, "seed");
    assert!(seed.text.contains(&format!("worker {}", seed.pid)));
    for kind in ["stdout", "display", "done"] {
        assert!(
            events
                .iter()
                .any(|ev| ev["type"] == kind && ev["id"] == "seed"),
            "{events:?}"
        );
    }
    let other = run(
        &manager,
        scratch.cell(
            &manager,
            "beta",
            "other",
            "assert 'notes' not in globals()\nnotes = [99]",
        )?,
    )
    .await?;
    assert_eq!(other.status, "ok", "{}", other.to_dict());
    assert_ne!(seed.pid, other.pid);
    let mut rebound = scratch.cell(&manager, "alpha", "rebound", "notes.clear()")?;
    rebound.cwd = scratch.0.path().to_owned();
    let err = run(&manager, rebound).await.unwrap_err();
    assert!(err.to_string().contains("workspace"), "{err:#}");
    let failure = run(
        &manager,
        scratch.cell(
            &manager,
            "alpha",
            "exception",
            "notes.append(1)\nraise ValueError('ordinary failure')",
        )?,
    )
    .await?;
    assert_eq!(failure.status, "error");
    assert_eq!(failure.terminal["error"]["name"], "ValueError");
    assert!(!failure.retired);
    let next = run(
        &manager,
        scratch.cell(&manager, "alpha", "next", "print(sum(notes))")?,
    )
    .await?;
    assert_eq!(next.status, "ok", "{}", next.to_dict());
    assert_eq!((next.generation, next.pid), (seed.generation, seed.pid));
    assert_eq!(next.text.trim(), "42");
    manager.shutdown().await
}

#[tokio::test]
async fn mounted_python_proxy_round_trips_multipart_binary_once_and_then_unmounts() -> Result<()> {
    let Some(scratch) = Scratch::create()? else {
        return Ok(());
    };
    let manager = scratch.open("nested")?;
    let bytes = (0..=255u8).collect::<Vec<_>>().repeat(4096);
    let digest = format!("{:x}", Sha256::digest(&bytes));
    let encoded = STANDARD.encode(bytes);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&calls);
    let handler = Arc::new(move |request: Value, cancellation: Cancellation| {
        observed.lock().unwrap().push(request);
        let encoded = encoded.clone();
        async move {
            ensure!(
                !cancellation.is_cancelled(),
                "unexpected proxy cancellation"
            );
            Ok(json!({"ok": true, "result": {
                "raw": {"$variant1_bytes": encoded},
                "literal": {"$variant1_literal": {"$variant1_bytes": "ordinary text"}}
            }}))
        }
    });
    let mut cell = scratch.cell(
        &manager,
        "nested",
        "proxy",
        r#"
import hashlib
reply = await tools.read_file.async_(path="東京.txt")
assert reply["literal"] == {"$variant1_bytes": "ordinary text"}
assert type(reply["raw"]) is bytes
print(hashlib.sha256(reply["raw"]).hexdigest())
"#,
    )?;
    mount_reader(&mut cell);
    let (result, _) = execute(&manager, cell, handler).await?;
    assert_eq!(result.status, "ok", "{}", result.to_dict());
    assert_eq!(result.text.trim(), digest);
    let after = run(
        &manager,
        scratch.cell(
            &manager,
            "nested",
            "unmount",
            "assert 'read_file' not in tools.aliases()\nprint(len(reply['raw']))",
        )?,
    )
    .await?;
    assert_eq!(after.status, "ok", "{}", after.to_dict());
    assert_eq!(after.text.trim(), "1048576");
    assert_eq!(
        (result.pid, result.generation),
        (after.pid, after.generation)
    );
    manager.shutdown().await?;
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    let call = &calls[0];
    assert_eq!(call["op"], "invoke");
    assert_eq!(call["ref_id"], "cap-read");
    assert_eq!(call["args"]["path"], "東京.txt");
    assert_eq!(call["execution_id"], "proxy");
    assert_eq!(call["outer_tool_call_id"], "outer-proxy");
    assert_eq!(call["invocation_mode"], "async");
    assert_eq!(call["generation"], result.generation);
    assert!(call.get("mac").is_none());
    Ok(())
}

fn artifact(store: &ArtifactStore, reference: &str) -> Result<Vec<u8>> {
    let raw = store.read_bytes_scoped(reference, "durable")?;
    assert_eq!(
        reference,
        format!("artifact://sha256/{:x}", Sha256::digest(&raw))
    );
    assert!(store.read_bytes_scoped(reference, "unrelated").is_err());
    Ok(raw)
}

fn verify_ledger(scratch: &Scratch, code: &str, result: &CellResult) -> Result<()> {
    let db = scratch.ledger()?;
    let (source_ref, result_ref, generation, status): (String, String, u64, String) = db
        .query_row(
            "SELECT source_ref,result_ref,kernel_generation,status FROM kernel_cell_ledger
         WHERE execution_id=? AND chat_id='durable'",
            [&result.execution_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
    assert_eq!(
        (generation, status),
        (result.generation, result.status.clone())
    );
    let store = ArtifactStore::open(scratch.data().join("artifacts"))?;
    assert_eq!(artifact(&store, &source_ref)?, code.as_bytes());
    let persisted: Value = serde_json::from_slice(&artifact(&store, &result_ref)?)?;
    assert_eq!(persisted["execution_id"], result.execution_id);
    assert_eq!(persisted["status"], result.status);
    let profile = &persisted["runtime_profile"];
    assert_eq!(profile, &result.to_dict()["runtime_profile"]);
    assert_eq!(profile["profile_id"], "core.v1");
    let mut unsigned = profile.clone();
    unsigned.as_object_mut().unwrap().remove("digest");
    let digest = Sha256::digest(serde_json::to_vec(&unsigned)?);
    assert_eq!(profile["digest"], format!("{digest:x}"));
    let output = &persisted["output_evidence"];
    let evidence = artifact(
        &store,
        output["ref"].as_str().context("missing output evidence")?,
    )?;
    assert_eq!(output["bytes"], evidence.len());
    assert_eq!(output["sha256"], format!("{:x}", Sha256::digest(&evidence)));
    let events: Value = serde_json::from_slice(&evidence)?;
    assert_eq!(events["schema"], "variant1.kernel-output-events.v1");
    let events = events["events"]
        .as_array()
        .context("missing evidence events")?;
    if result.status == "ok" {
        let stdout: String = events
            .iter()
            .filter(|event| event["name"] == "stdout")
            .filter_map(|event| event["body"]["data"].as_str())
            .collect();
        assert_eq!(stdout.trim(), result.text.trim());
    }
    Ok(())
}

#[tokio::test]
async fn worker_exit_preserves_the_effect_and_durable_admission_across_restart() -> Result<()> {
    let Some(scratch) = Scratch::create()? else {
        return Ok(());
    };
    let manager = scratch.open("before")?;
    let marker = scratch.workspace().join("effect.bin");
    let code = format!(
        "import os\nbefore_crash = 1\nwith open({}, 'ab') as f:\n    f.write(b'x')\nos._exit(7)",
        serde_json::to_string(&marker)?,
    );
    let lost = run(&manager, scratch.cell(&manager, "durable", "crash", &code)?).await?;
    assert!(lost.retired, "{}", lost.to_dict());
    assert_eq!(lost.status, "unknown_effect");
    assert_eq!(fs::read(&marker)?, b"x");
    let mut stale = scratch.cell(&manager, "durable", "stale", &code)?;
    stale.generation = lost.generation;
    let err = run(&manager, stale).await.unwrap_err();
    assert!(
        err.to_string().contains("stale kernel generation"),
        "{err:#}"
    );
    let next = run(
        &manager,
        scratch.cell(
            &manager,
            "durable",
            "fresh",
            "assert 'before_crash' not in globals()\nprint('clean')",
        )?,
    )
    .await?;
    assert!(next.generation > lost.generation);
    assert_eq!(next.text.trim(), "clean");
    manager.shutdown().await?;
    drop(manager);
    let replacement = scratch.open("after")?;
    assert!(replacement.generation("durable")? > next.generation);
    for (origin, id) in [("different-origin", "crash"), ("crash", "different-id")] {
        let mut duplicate = scratch.cell(&replacement, "durable", origin, &code)?;
        duplicate.execution_id = id.into();
        let error = run(&replacement, duplicate).await.unwrap_err();
        assert!(
            format!("{error:#}").contains("already admitted"),
            "{error:#}"
        );
    }
    assert_eq!(fs::read(&marker)?, b"x");
    let recovered = run(
        &replacement,
        scratch.cell(&replacement, "durable", "after", "print('still live')")?,
    )
    .await?;
    assert_eq!(recovered.text.trim(), "still live");
    replacement.shutdown().await?;
    drop(replacement);
    verify_ledger(&scratch, &code, &lost)?;
    verify_ledger(&scratch, "print('still live')", &recovered)?;
    let count: u64 = scratch.ledger()?.query_row(
        "SELECT count(*) FROM kernel_cell_admission WHERE json_extract(payload_json,'$.chat_id')='durable'",
        [], |row| row.get(0),
    )?;
    assert_eq!(count, 3);
    Ok(())
}

#[tokio::test]
async fn cold_replays_cannot_evict_another_chats_only_live_worker() -> Result<()> {
    let Some(scratch) = Scratch::create()? else {
        return Ok(());
    };
    let mut config = KernelConfig::source(Scratch::app(), scratch.0.path(), "replay")?;
    config.max_live_kernels = 1;
    let manager = KernelManager::open(config)?;
    let first = run(&manager, scratch.cell(&manager, "A", "first", "print(1)")?).await?;
    assert_eq!(first.status, "ok");
    let live = run(
        &manager,
        scratch.cell(&manager, "B", "second", "unsaved = 42")?,
    )
    .await?;
    assert_eq!(live.status, "ok");
    assert_eq!(manager.status("A")?["state"], "absent");
    let mut duplicate_id = scratch.cell(&manager, "C", "third", "raise AssertionError")?;
    duplicate_id.execution_id = first.execution_id.clone();
    let mut duplicate_origin = scratch.cell(&manager, "A", "first", "raise AssertionError")?;
    duplicate_origin.execution_id = "fourth".into();
    for request in [duplicate_id, duplicate_origin] {
        let chat = request.chat_id.clone();
        let error = run(&manager, request).await.unwrap_err();
        assert!(error.to_string().contains("already admitted"), "{error:#}");
        assert_eq!(manager.status(&chat)?["state"], "absent");
        let state = manager.status("B")?;
        assert_eq!(state["state"], "ready");
        assert_eq!(state["generation"], live.generation);
        assert_eq!(state["pid"], live.pid);
    }
    let probe = run(
        &manager,
        scratch.cell(&manager, "B", "probe", "print(unsaved)")?,
    )
    .await?;
    assert_eq!(probe.text.trim(), "42");
    assert_eq!(probe.pid, live.pid);
    assert_eq!(probe.generation, live.generation);
    manager.shutdown().await?;
    let unexpected_boots: u64 = scratch.ledger()?.query_row(
        "SELECT count(*) FROM kernel_generation_watermark WHERE chat_id='C' OR (chat_id='A' AND generation>1)",
        [], |row| row.get(0),
    )?;
    assert_eq!(unexpected_boots, 0);
    Ok(())
}

#[tokio::test]
async fn cancellation_before_and_after_admission_prevents_late_effects() -> Result<()> {
    let Some(scratch) = Scratch::create()? else {
        return Ok(());
    };
    let manager = scratch.open("cancellation")?;
    let marker = scratch.workspace().join("unexpected");
    let write = format!("open({}, 'wb').close()", serde_json::to_string(&marker)?);
    let (_keep_open, cancelled) = watch::channel(true);
    let (tx, _rx) = mpsc::channel(64);
    let early = scratch.cell(&manager, "cancel", "early", &write)?;
    let error = timeout(WAIT, manager.execute(early, no_calls(), cancelled, tx))
        .await?
        .unwrap_err();
    assert!(
        error.to_string().contains("cancelled before admission"),
        "{error:#}"
    );
    let admissions: u64 = scratch.ledger()?.query_row(
        "SELECT count(*) FROM kernel_cell_admission WHERE execution_id='early'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(admissions, 0);
    assert!(!marker.exists());
    let active = scratch.cell(
        &manager,
        "cancel",
        "active",
        &format!("import asyncio\nprint('running', flush=True)\nawait asyncio.sleep(60)\n{write}"),
    )?;
    let (stop, cancelled) = watch::channel(false);
    let (progress, mut events) = mpsc::channel::<Value>(64);
    let cancel_on_output = async move {
        while let Some(event) = events.recv().await {
            if event["type"] == "stdout"
                && event["text"]
                    .as_str()
                    .is_some_and(|s| s.contains("running"))
            {
                stop.send_replace(true);
                return Ok(());
            }
        }
        bail!("worker did not report progress before cancellation")
    };
    let (cell, cancellation) = timeout(WAIT, async {
        tokio::join!(
            manager.execute(active, no_calls(), cancelled, progress),
            cancel_on_output
        )
    })
    .await?;
    let cell = cell?;
    cancellation?;
    assert_eq!(cell.status, "cancelled", "{}", cell.to_dict());
    let after = run(
        &manager,
        scratch.cell(&manager, "cancel", "after", "print('usable')")?,
    )
    .await?;
    assert_eq!(after.text.trim(), "usable");
    assert_eq!((after.generation, after.pid), (cell.generation, cell.pid));
    manager.shutdown().await?;
    assert!(!marker.exists());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancellation_settles_an_admitted_nested_call_before_chat_reuse() -> Result<()> {
    let Some(scratch) = Scratch::create()? else {
        return Ok(());
    };
    let manager = scratch.open("nested-cancellation")?;
    let mut request = scratch.cell(
        &manager,
        "nested",
        "pending",
        "await tools.read_file.async_(path='pending')\nlate_effect = 1",
    )?;
    mount_reader(&mut request);
    let started = Arc::new(Notify::new());
    let settled = Arc::new(Notify::new());
    let signal = started.clone();
    let completion = settled.clone();
    let handler = Arc::new(move |_: Value, cancellation: Cancellation| {
        let started = signal.clone();
        let settled = completion.clone();
        async move {
            started.notify_one();
            cancellation.cancelled().await;
            settled.notify_one();
            Ok(json!({"ok": false, "error": {"code": "cancelled", "message": "Request cancelled"}}))
        }
    });
    let (stop, cancel) = watch::channel(false);
    let (progress, _events) = mpsc::channel(64);
    let (cell, ()) = timeout(WAIT, async {
        tokio::join!(manager.execute(request, handler, cancel, progress), async {
            started.notified().await;
            stop.send_replace(true);
            settled.notified().await;
        })
    })
    .await?;
    let cell = cell?;
    assert_eq!(cell.status, "cancelled", "{}", cell.to_dict());
    let next = run(
        &manager,
        scratch.cell(
            &manager,
            "nested",
            "reuse",
            "assert 'late_effect' not in globals()",
        )?,
    )
    .await?;
    assert_eq!(next.status, "ok", "{}", next.to_dict());
    manager.shutdown().await
}

#[tokio::test]
async fn tombstone_waits_for_a_booting_interpreter_to_exit_before_acknowledging() -> Result<()> {
    use variant1_runtime::identity::birth;
    let Some(scratch) = Scratch::create()? else {
        return Ok(());
    };
    let mut config = KernelConfig::source(Scratch::app(), scratch.0.path(), "retired-boot")?;
    config.command.truncate(1);
    config.command.extend(["-I","-B","-c",
        "import os,pathlib,time;pathlib.Path('boot.pid').write_text(str(os.getpid()));time.sleep(60)"
    ].map(str::to_owned));
    let manager = KernelManager::open(config)?;
    let request = scratch.cell(&manager, "boot", "never", "open('unreachable','w').close()")?;
    let host = manager.clone();
    let running = tokio::spawn(async move { run(&host, request).await });
    let pid = timeout(WAIT, async {
        loop {
            if let Some(pid) = fs::read_to_string(scratch.workspace().join("boot.pid"))
                .ok()
                .and_then(|v| v.parse::<u32>().ok())
            {
                return pid;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await?;
    let identity = birth(pid)?;
    let result = timeout(Duration::from_secs(10), manager.tombstone_chat("boot")).await??;
    assert_eq!(result["status"], "tombstoned");
    assert!(!birth(pid).is_ok_and(|stamp| stamp == identity));
    let error = running.await?.unwrap_err();
    assert!(
        error.to_string().contains("cancelled during boot"),
        "{error:#}"
    );
    assert!(!scratch.workspace().join("unreachable").exists());
    let count: u64 =
        scratch
            .ledger()?
            .query_row("SELECT count(*) FROM kernel_cell_admission", [], |r| {
                r.get(0)
            })?;
    assert_eq!(count, 0);
    manager.shutdown().await
}

#[tokio::test]
async fn unsettled_foreign_receipt_keeps_tombstone_pending() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let config = KernelConfig::packaged(&std::env::current_exe()?, temp.path(), "pending")?;
    let manager = KernelManager::open(config.clone())?;
    let db = Connection::open(config.root.join("kernel-cells.sqlite3"))?;
    db.execute(
        "INSERT INTO kernel_cell_admission VALUES ('incomplete','foreign',?1,2.0)",
        [
            json!({"chat_id":"retired","execution_id":"incomplete","kernel_generation":8})
                .to_string(),
        ],
    )?;
    let error = manager.tombstone_chat("retired").await.unwrap_err();
    assert!(
        error.to_string().contains("unsettled admissions"),
        "{error:#}"
    );
    assert!(manager.is_tombstoned("retired")?);
    let pending: bool = db.query_row(
        "SELECT completed_at IS NULL FROM kernel_chat_tombstone WHERE chat_id='retired'",
        [],
        |r| r.get(0),
    )?;
    assert!(pending);
    let other = manager.tombstone_chat("other").await?;
    assert_eq!(other["status"], "tombstoned");
    assert_eq!(manager.generation("live")?, 1);
    manager.shutdown().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_tombstone_drains_nested_and_queued_cells_without_checkpointing_or_touching_the_project(
) -> Result<()> {
    use variant1_runtime::identity::birth;
    let Some(scratch) = Scratch::create()? else {
        return Ok(());
    };
    let manager = scratch.open("retirement")?;
    manager.configure_continuity("chat", &json!({"restore_on_boot":true}))?;
    let first = run(
        &manager,
        scratch.cell(
            &manager,
            "chat",
            "first",
            "x=41\nopen('project.txt','w').write('keep')",
        )?,
    )
    .await?;
    let identity = birth(first.pid)?;
    let checkpoint = manager
        .checkpoint("chat", first.generation, "operator_checkpoint")
        .await?;
    assert_eq!(checkpoint["status"], "captured", "{checkpoint}");
    let sibling = run(
        &manager,
        scratch.cell(&manager, "peer", "other", "other=1")?,
    )
    .await?;
    let pin = manager.pin_chat("chat")?;
    let db = scratch.ledger()?;
    let evidence = || {
        db.query_row(
            "SELECT count(*) FROM kernel_continuity_evidence WHERE chat_id='chat'",
            [],
            |r| r.get::<_, u64>(0),
        )
    };
    let count = evidence()?;
    let mut active = scratch.cell(
        &manager,
        "chat",
        "nested",
        "await tools.read_file.async_(path='fixture')",
    )?;
    mount_reader(&mut active);
    let started = Arc::new(Notify::new());
    let settled = Arc::new(std::sync::atomic::AtomicBool::default());
    let begin = started.clone();
    let end = settled.clone();
    let handler = Arc::new(move |_: Value, cancel: Cancellation| {
        let begin = begin.clone();
        let end = end.clone();
        async move {
            begin.notify_one();
            cancel.cancelled().await;
            tokio::time::sleep(Duration::from_millis(20)).await;
            end.store(true, std::sync::atomic::Ordering::Release);
            Ok(json!({"ok":false,"error":{"code":"cancelled","message":"interrupted"}}))
        }
    });
    let host = manager.clone();
    let running = tokio::spawn(async move { execute(&host, active, handler).await });
    timeout(WAIT, started.notified()).await?;
    let queued = scratch.cell(
        &manager,
        "chat",
        "queued",
        "open('should-never-run','w').close()",
    )?;
    let host = manager.clone();
    let waiting = tokio::spawn(async move { run(&host, queued).await });
    timeout(WAIT, async {
        while manager.status("chat")?["queued_cells"] != 1 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    let astb = Connection::open(scratch.data().join("astb.sqlite3"))?;
    astb.execute_batch(
        "CREATE TABLE astb_chat_runtime(
           chat_id TEXT PRIMARY KEY,lifecycle_state TEXT,action_surface TEXT,trust_profile TEXT,
           continuation_state TEXT,kernel_generation INTEGER
         );
         INSERT INTO astb_chat_runtime VALUES ('chat','active','trusted-local.v1','trusted-local.v1','owner_tombstoned',1);"
    )?;
    let (a, b) = timeout(WAIT, async {
        tokio::join!(
            manager.tombstone_chat("chat"),
            manager.tombstone_chat("chat")
        )
    })
    .await?;
    let result = a?;
    assert_eq!(result, b?);
    assert_eq!(result["status"], "tombstoned");
    assert_eq!(result["generation"], 1);
    assert!(settled.load(std::sync::atomic::Ordering::Acquire));
    assert!(!birth(first.pid).is_ok_and(|stamp| stamp == identity));
    assert!(waiting.await?.is_err());
    let (active, _) = running.await??;
    assert_eq!(active.status, "cancelled", "{}", active.to_dict());
    assert_eq!(manager.status("chat")?["state"], "absent");
    assert!(manager.generation("chat").is_err());
    assert!(manager.pin_chat("chat").is_err());
    assert!(manager.checkpoint("chat", 1, "manual").await.is_err());
    assert!(manager.session_runtime("chat").is_err());
    assert_eq!(evidence()?, count);
    let committed:u64=db.query_row(
        "SELECT count(*) FROM kernel_cell_admission a JOIN kernel_cell_ledger l USING(execution_id) WHERE l.chat_id='chat'",[],|r|r.get(0)
    )?;
    assert_eq!(committed, 2);
    assert_eq!(fs::read(scratch.workspace().join("project.txt"))?, b"keep");
    assert!(!scratch.workspace().join("should-never-run").exists());
    assert!(manager
        .artifacts()?
        .stat(
            checkpoint["capsule_ref"].as_str().unwrap(),
            Some("chat"),
            true
        )
        .is_ok());
    let other = run(
        &manager,
        scratch.cell(&manager, "peer", "still-live", "print(other)")?,
    )
    .await?;
    assert_eq!(other.pid, sibling.pid);
    assert_eq!(other.text.trim(), "1");
    drop(pin);
    manager.shutdown().await?;
    assert_eq!(evidence()?, count);
    let reopened = scratch.open("reopened")?;
    assert!(reopened.is_tombstoned("chat")?);
    assert_eq!(reopened.tombstone_chat("chat").await?, result);
    reopened.shutdown().await
}

#[tokio::test]
async fn hard_stop_after_steer_retires_a_worker_without_a_terminal_reply() -> Result<()> {
    let Some(scratch) = Scratch::create()? else {
        return Ok(());
    };
    let mut config = KernelConfig::source(Scratch::app(), scratch.0.path(), "stop-after-steer")?;
    config.interrupt_grace = Duration::from_millis(500);
    let manager = KernelManager::open(config)?;
    let request = scratch.cell(
        &manager,
        "a",
        "ignore-both",
        r#"
import asyncio
for stage in ("ready", "steered", "stopped"):
    try:
        print(stage, flush=True)
        await asyncio.sleep(30)
    except (asyncio.CancelledError, KeyboardInterrupt):
        pass
"#,
    )?;
    let (_keep, cancel) = watch::channel(false);
    let (progress, mut events) = mpsc::channel::<Value>(16);
    let host = manager.clone();
    let task =
        tokio::spawn(async move { host.execute(request, no_calls(), cancel, progress).await });
    for (marker, intent) in [("ready", "steer"), ("steered", "stop")] {
        timeout(WAIT, async {
            loop {
                let event = events.recv().await.context("missing worker marker")?;
                if event["type"] == "stdout"
                    && event["text"].as_str().is_some_and(|s| s.trim() == marker)
                {
                    return Ok::<_, anyhow::Error>(());
                }
            }
        })
        .await??;
        let reply = manager.interrupt("a", Some(1), intent)?;
        assert_eq!(reply["status"], "requested");
        assert_eq!(reply["hard_kill_on_grace"], intent == "stop");
    }
    let result = timeout(Duration::from_secs(6), task).await???;
    assert!(result.text.contains("stopped"), "{}", result.to_dict());
    assert!(result.retired);
    assert_eq!(result.status, "unknown_effect");
    assert_eq!(manager.generation("a")?, 2);
    assert_eq!(
        manager.recent_cells("a")?["items"][0]["status"],
        "unknown_effect"
    );
    manager.shutdown().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steer_bounds_an_unsettled_nested_cancellation() -> Result<()> {
    let Some(scratch) = Scratch::create()? else {
        return Ok(());
    };
    let mut config = KernelConfig::source(Scratch::app(), scratch.0.path(), "bounded-drain")?;
    config.interrupt_grace = Duration::from_millis(300);
    let manager = KernelManager::open(config)?;
    let mut request = scratch.cell(
        &manager,
        "nested",
        "unsettled",
        "await tools.read_file.async_(path='synthetic')",
    )?;
    mount_reader(&mut request);
    let started = Arc::new(Notify::new());
    let cancelled = Arc::new(Notify::new());
    let begin = started.clone();
    let end = cancelled.clone();
    let handler = Arc::new(move |_: Value, cancel: Cancellation| {
        let begin = begin.clone();
        let end = end.clone();
        async move {
            begin.notify_one();
            cancel.cancelled().await;
            end.notify_one();
            std::future::pending::<Result<Value>>().await
        }
    });
    let host = manager.clone();
    let task = tokio::spawn(async move { execute(&host, request, handler).await });
    timeout(WAIT, started.notified()).await?;
    let steer = manager.interrupt("nested", Some(1), "steer")?;
    assert_eq!(steer["status"], "requested");
    timeout(Duration::from_secs(3), cancelled.notified()).await?;
    let (result, _) = timeout(Duration::from_secs(6), task).await???;
    assert!(result.retired);
    assert_eq!(result.status, "unknown_effect");
    assert_eq!(
        result.to_dict()["error"]["code"],
        "kernel_execution_unconfirmed"
    );
    assert_eq!(manager.generation("nested")?, 2);
    manager.shutdown().await
}

#[tokio::test]
async fn terminal_intent_survives_an_interpreter_that_catches_interrupts() -> Result<()> {
    let Some(scratch) = Scratch::create()? else {
        return Ok(());
    };
    let manager = scratch.open("intents")?;
    let mut timed = scratch.cell(
        &manager,
        "a",
        "deadline",
        r#"
import asyncio
caught = []
try:
    await asyncio.sleep(60)
except (asyncio.CancelledError, KeyboardInterrupt):
    caught.append('deadline')
"#,
    )?;
    timed.timeout = Some(Duration::from_millis(350));
    let timed = run(&manager, timed).await?;
    assert_eq!(timed.status, "timeout", "{}", timed.to_dict());
    assert_eq!(timed.to_dict()["reply_status"], "ok");
    assert_eq!(timed.to_dict()["error"]["code"], "kernel_timeout");
    assert!(!timed.retired);
    let request = scratch.cell(
        &manager,
        "a",
        "steer-stop",
        r#"
for intent in ('steer','stop'):
    try:
        print('waiting-' + intent, flush=True)
        await asyncio.sleep(60)
    except (asyncio.CancelledError, KeyboardInterrupt):
        caught.append(intent)
"#,
    )?;
    let (_keep, cancel) = watch::channel(false);
    let (progress, mut events) = mpsc::channel::<Value>(32);
    let control = async {
        for intent in ["steer", "stop"] {
            let expected = format!("waiting-{intent}");
            loop {
                let event = events.recv().await.context("no interrupt marker")?;
                if event["type"] == "stdout"
                    && event["text"]
                        .as_str()
                        .is_some_and(|s| s.contains(&expected))
                {
                    break;
                }
            }
            let reply = manager.interrupt("a", Some(1), intent)?;
            assert_eq!(reply["status"], "requested");
            assert_eq!(reply["hard_kill_on_grace"], intent == "stop");
        }
        Ok::<(), anyhow::Error>(())
    };
    let (cell, controls) = timeout(WAIT, async {
        tokio::join!(
            manager.execute(request, no_calls(), cancel, progress),
            control
        )
    })
    .await?;
    controls?;
    let cell = cell?;
    assert_eq!(cell.status, "cancelled", "{}", cell.to_dict());
    assert_eq!(cell.to_dict()["reply_status"], "ok");
    assert_eq!(cell.to_dict()["error"]["code"], "kernel_cell_cancelled");
    assert_eq!(cell.pid, timed.pid);
    let rows = manager.history("a", 0, 10, None, false)?;
    assert_eq!(rows["items"][0]["status"], "timeout");
    assert_eq!(rows["items"][1]["status"], "cancelled");
    let verify = run(
        &manager,
        scratch.cell(&manager, "a", "verify", "print(caught)")?,
    )
    .await?;
    assert_eq!(verify.text.trim(), "['deadline', 'steer', 'stop']");
    assert_eq!(verify.pid, cell.pid);
    manager.shutdown().await
}

#[tokio::test]
async fn local_dispatch_rejection_keeps_state_and_distinguishes_never_submitted_cells() -> Result<()>
{
    let Some(scratch) = Scratch::create()? else {
        return Ok(());
    };
    let manager = scratch.open("prewrite")?;
    let seed = run(&manager, scratch.cell(&manager, "a", "seed", "value=41")?).await?;
    let mut rejected = scratch.cell(&manager, "a", "bad", "value=0")?;
    rejected.timeout = Some(Duration::MAX);
    let result = run(&manager, rejected).await?;
    assert_eq!(result.status, "error", "{}", result.to_dict());
    assert_eq!(
        result.to_dict()["error"]["code"],
        "kernel_cell_not_submitted"
    );
    assert_eq!(result.to_dict()["reply_status"], "");
    assert!(!result.retired);
    let verify = run(
        &manager,
        scratch.cell(&manager, "a", "verify", "print(value)")?,
    )
    .await?;
    assert_eq!(verify.text.trim(), "41");
    assert_eq!(verify.pid, seed.pid);
    manager.shutdown().await
}

#[tokio::test]
async fn dropped_caller_settles_owned_cell_before_next_dispatch() -> Result<()> {
    let Some(scratch) = Scratch::create()? else {
        return Ok(());
    };
    let manager = scratch.open("dropped")?;
    let request = scratch.cell(
        &manager,
        "a",
        "drop",
        "import asyncio\nvalue=17\nprint('started',flush=True)\nawait asyncio.sleep(60)\nvalue=0",
    )?;
    let (_keep, cancel) = watch::channel(false);
    let (tx, mut rx) = mpsc::channel(16);
    let owner = manager.clone();
    let task = tokio::spawn(async move { owner.execute(request, no_calls(), cancel, tx).await });
    timeout(WAIT, async {
        loop {
            let event = rx.recv().await.context("worker finished before marker")?;
            if event["type"] == "stdout" {
                break;
            }
        }
        Ok::<(), anyhow::Error>(())
    })
    .await??;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    let next = run(
        &manager,
        scratch.cell(&manager, "a", "next", "print(value)")?,
    )
    .await?;
    assert_eq!(next.text.trim(), "17");
    let rows = manager.history("a", 0, 10, None, false)?;
    assert_eq!(rows["items"][0]["status"], "cancelled");
    assert_eq!(rows["items"][1]["status"], "ok");
    manager.shutdown().await
}
