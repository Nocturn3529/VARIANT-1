use anyhow::{ensure, Context, Result};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;
use variant1_runtime::broker::{ToolRegistry, ToolRuntime};
use variant1_runtime::kernel::{
    CellRequest, CellResult, KernelConfig, KernelManager, KernelTarget,
};

const WAIT: Duration = Duration::from_secs(30);

struct Submission {
    request: Value,
    job: Value,
}

struct Fixture {
    manager: KernelManager,
    tools: ToolRuntime,
    root: TempDir,
    cwd: PathBuf,
}

impl Fixture {
    fn open(
        configure: impl FnOnce(&mut KernelConfig),
    ) -> Result<Option<(Self, mpsc::UnboundedReceiver<Submission>)>> {
        let app = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let python = app.join(if cfg!(windows) {
            "backend/.venv/Scripts/python.exe"
        } else {
            "backend/.venv/bin/python"
        });
        if !python.is_file() {
            eprintln!(
                "Skipping live session jobs because the checkout CPython environment is absent"
            );
            return Ok(None);
        }
        let root = tempfile::tempdir()?;
        let cwd = root.path().join("project");
        fs::create_dir(&cwd)?;
        let mut config = KernelConfig::source(app, root.path(), "session-jobs")?;
        configure(&mut config);
        let manager = KernelManager::open(config)?;
        let mut registry = ToolRegistry::default();
        let (tx, rx) = mpsc::unbounded_channel();
        registry.artifact_jobs(Arc::new(move |request| {
            let job = json!({
                "job_id":format!("queued-{}",request["kind"].as_str().context("missing job kind")?),
                "kind":request["kind"],"owner":{"kind":request["owner_kind"],"id":request["owner_id"]},
                "scope":request["scope"],"revision":1,"status":"queued",
                "input_manifest":request["input_manifest"]
            });
            let mut running=job.clone();
            running["status"]="running".into();
            running["attempt"]=1.into();
            running["cancel_requested"]=false.into();
            running["lease"]=json!({"owner":"fixture","epoch":1,"expires_at":std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs()+60});
            tx.send(Submission { request:request.clone(), job:running })?;
            Ok(job)
        }));
        let tools = ToolRuntime::with_registry(root.path(), "session-jobs", &manager, registry)?;
        Ok(Some((
            Self {
                manager,
                tools,
                root,
                cwd,
            },
            rx,
        )))
    }

    fn target(&self, chat: &str) -> Result<KernelTarget> {
        self.tools.capsule_target(chat, &self.cwd, &json!({}))
    }

    async fn execute(
        &self,
        chat: &str,
        id: &str,
        code: &str,
        limit: Option<Duration>,
    ) -> Result<CellResult> {
        let mut request = CellRequest {
            chat_id: chat.to_owned(),
            run_id: format!("run-{id}"),
            outer_tool_call_id: format!("outer-{id}"),
            execution_id: id.to_owned(),
            generation: self.manager.generation(chat)?,
            cwd: self.cwd.clone(),
            namespace: json!({}),
            code: code.to_owned(),
            timeout: limit,
        };
        let handler = self.tools.prepare(&mut request, "build")?;
        let (_keep, cancel) = watch::channel(false);
        let (progress, _rx) = mpsc::channel(64);
        timeout(
            WAIT,
            self.manager.execute(request, handler, cancel, progress),
        )
        .await?
    }

    async fn run(&self, chat: &str, id: &str, code: &str) -> Result<CellResult> {
        let result = self
            .execute(chat, id, code, Some(Duration::from_secs(15)))
            .await?;
        ensure!(result.status == "ok", "{id} failed: {}", result.to_dict());
        Ok(result)
    }

    fn read_receipt(&self, chat: &str, outcome: &Value) -> Result<Value> {
        let reference = outcome["result_ref"]
            .as_str()
            .context("missing control receipt")?;
        let store = self.manager.artifacts()?;
        store.stat_semantic(reference, chat, "application/json", "kernel_control_result")?;
        assert!(store.read_bytes_scoped(reference, "outside").is_err());
        Ok(serde_json::from_slice(
            &store.read_bytes_scoped(reference, chat)?,
        )?)
    }

    fn session_calls(&self, chat: &str, cell: &str) -> Result<u64> {
        let db = Connection::open_with_flags(
            self.root
                .path()
                .join("data/astb/kernel-tool-receipts.sqlite3"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        Ok(db.query_row(
            "SELECT count(*) FROM kernel_tool_admission AS a JOIN kernel_tool_outcome AS o USING(id)
             WHERE a.capability='session' AND a.chat_id=? AND json_extract(a.origin,'$.cell_execution_id')=?
                AND a.generation=1 AND o.status='ok' AND length(o.result_sha256)=64",
            [chat,cell], |row| row.get(0),
        )?)
    }

    async fn close(&self) -> Result<()> {
        self.manager.shutdown().await?;
        self.tools.shutdown()
    }
}

#[tokio::test]
async fn launch_switch_blocks_new_cells_and_restores_without_touching_live_chat() -> Result<()> {
    let Some((fixture, _)) = Fixture::open(|config| config.stop_new_kernels = true)? else {
        return Ok(());
    };
    let manager = &fixture.manager;
    let denied = fixture
        .run("alpha", "denied", "raise AssertionError")
        .await
        .unwrap_err();
    assert!(
        denied.to_string().contains("new_kernels_stopped"),
        "{denied:#}"
    );
    assert_eq!(manager.status("alpha")?["state"], "absent");
    assert_eq!(
        manager.history("alpha", 0, 10, None, false)?["items"],
        json!([])
    );
    manager.set_new_kernel_allowed(true);
    let seed = fixture.run("alpha", "seed", "value = 41").await?;
    assert_eq!(seed.generation, 1);
    let capture = manager.create_capsule("alpha", seed.generation).await?;
    let reference = capture["artifact_ref"]
        .as_str()
        .context("missing capsule")?;
    let prior = manager.continuity_status("alpha")?;
    manager.set_new_kernel_allowed(false);
    let running = fixture
        .run("alpha", "retained", "value += 1\nprint(value)")
        .await?;
    assert_eq!(running.pid, seed.pid);
    assert_eq!(running.text.trim(), "42");
    for key in [reference, ""] {
        let fork = manager
            .fork_capsule("alpha", fixture.target("beta")?, key)
            .await
            .unwrap_err();
        assert!(fork.to_string().contains("new_kernels_stopped"), "{fork:#}");
        assert_eq!(manager.status("beta")?["state"], "absent");
        assert_eq!(manager.continuity_status("alpha")?, prior);
        assert!(manager.continuity_status("beta")?["latest_capsule"].is_null());
    }
    assert_eq!(
        manager.release_idle("alpha", seed.generation).await?["status"],
        "closed"
    );
    let before = manager.continuity_status("alpha")?;
    let restore = manager
        .restore_capsule(fixture.target("alpha")?, reference, true)
        .await
        .unwrap_err();
    assert!(
        restore.to_string().contains("new_kernels_stopped"),
        "{restore:#}"
    );
    assert_eq!(manager.status("alpha")?["state"], "absent");
    assert_eq!(manager.continuity_status("alpha")?, before);
    manager.set_new_kernel_allowed(true);
    manager
        .restore_capsule(fixture.target("alpha")?, reference, true)
        .await?;
    let restored = fixture.run("alpha", "verify", "print(value)").await?;
    assert_eq!(restored.text.trim(), "41");
    assert_eq!(restored.generation, 2);
    fixture.close().await
}

#[tokio::test]
async fn shortest_positive_cell_timeout_wins_in_both_directions() -> Result<()> {
    let Some((fixture, _)) =
        Fixture::open(|config| config.cell_timeout = Duration::from_millis(800))?
    else {
        return Ok(());
    };
    let seed = fixture
        .run("alpha", "seed", "import asyncio\nvalue = 1")
        .await?;
    let short = fixture
        .execute(
            "alpha",
            "request-first",
            "await asyncio.sleep(0.5)\nvalue = 2",
            Some(Duration::from_millis(80)),
        )
        .await?;
    assert_eq!(short.status, "timeout", "{}", short.to_dict());
    for (id, limit) in [
        ("operator-first", Some(Duration::from_secs(10))),
        ("zero-request", Some(Duration::ZERO)),
        ("no-request", None),
    ] {
        let result = fixture
            .execute("alpha", id, "await asyncio.sleep(2)\nvalue = 3", limit)
            .await?;
        assert_eq!(result.status, "timeout", "{}", result.to_dict());
        assert_eq!(result.to_dict()["error"]["code"], "kernel_timeout");
        assert_eq!(result.pid, seed.pid);
    }
    let verified = fixture.run("alpha", "verify", "print(value)").await?;
    assert_eq!(verified.text.trim(), "1");
    assert_eq!(verified.pid, seed.pid);
    fixture.close().await
}

#[tokio::test]
async fn namespace_is_bounded_metadata_and_absent_status_keeps_checkpoint_evidence() -> Result<()> {
    let Some((fixture, _)) = Fixture::open(|config| config.checkpoint_enabled = true)? else {
        return Ok(());
    };
    let manager = &fixture.manager;
    let absent = manager.status("alpha")?;
    assert_eq!(absent["state"], "absent");
    for key in [
        "latest_capsule",
        "latest_checkpoint",
        "latest_recoverable_checkpoint",
        "latest_auto_restore",
    ] {
        assert_eq!(absent.get(key), Some(&Value::Null), "{key}");
    }
    let seed = fixture
        .run(
            "alpha",
            "seed",
            "payload = b'never-show-this'\nunsupported = lambda: 1\nother = [1,2]",
        )
        .await?;
    let info = manager.namespace("alpha", 100).await?;
    assert_eq!(info["schema"], "variant1.kernel-namespace-view.v1");
    assert_eq!(info["inspection_mode"], "metadata_only");
    assert_eq!(info["runtime_chat_id"], "alpha");
    assert_eq!(info["kernel_generation"], seed.generation);
    assert_eq!(info["truncated"], false);
    assert!(!info.to_string().contains("never-show-this"));
    let values = info["values"]
        .as_array()
        .context("missing namespace values")?;
    let binary = values
        .iter()
        .find(|row| row["name"] == "payload")
        .context("missing bytes metadata")?;
    assert_eq!(binary["serializer"], "bytes.v1");
    assert_eq!(binary["bytes"], 15);
    assert_eq!(binary["size_known_without_serialization"], true);
    assert!(binary.get("data_b64").is_none());
    assert!(info["names"]
        .as_array()
        .unwrap()
        .contains(&json!("payload")));
    assert!(
        info["excluded"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["name"] == "unsupported"
                && v["reason"].as_str().is_some_and(|s| !s.is_empty()))
    );
    let small = manager.namespace("alpha", 1).await?;
    assert_eq!(small["truncated"], true);
    assert_eq!(
        small["values"].as_array().unwrap().len() + small["excluded"].as_array().unwrap().len(),
        1
    );
    let closed = manager.release_idle("alpha", 1).await?;
    assert_eq!(closed["checkpoint"]["status"], "captured");
    let snapshot = manager.status("alpha")?;
    assert_eq!(snapshot["state"], "absent");
    assert_eq!(
        snapshot["latest_capsule"]["capsule_ref"],
        closed["checkpoint"]["capsule_ref"]
    );
    assert_eq!(snapshot["latest_checkpoint"], closed["checkpoint"]);
    assert_eq!(
        snapshot["latest_recoverable_checkpoint"]["capsule_ref"],
        closed["checkpoint"]["capsule_ref"]
    );
    assert_eq!(
        manager.history("alpha", 0, 10, None, false)?["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    fixture.close().await
}

#[tokio::test]
async fn checkpoint_is_busy_in_its_admitting_cell_then_writes_one_scoped_receipt() -> Result<()> {
    let Some((fixture, mut queue)) = Fixture::open(|_| {})? else {
        return Ok(());
    };
    let manager = &fixture.manager;
    let running=fixture.run("alpha","submit",r#"
import asyncio, os
assert session.continuity()["policy"]["effective"]["checkpoint_enabled"] is False
assert session.configure_continuity(restore_on_boot=True)["policy"]["effective"]["checkpoint_enabled"] is True
value = 1
h = session.checkpoint(reason="after edits", idempotency_key=" explicit ")
assert h.id == "queued-kernel.checkpoint.v1"
assert h.metadata["status"] == "queued" and h.metadata["owner_id"] == "alpha"
while not os.path.exists("continue"):
    await asyncio.sleep(0.01)
value = 2
"#);
    tokio::pin!(running);
    let submission = tokio::select! {
        result=&mut running => anyhow::bail!("cell completed before enqueue: {:?}",result?),
        row=queue.recv()=>row.context("job channel closed")?,
    };
    let request = &submission.request;
    assert_eq!(request["kind"], "kernel.checkpoint.v1");
    assert_eq!(
        request["idempotency_key"],
        "kernel.checkpoint:alpha:explicit"
    );
    assert_eq!(request["owner_kind"], "chat");
    assert_eq!(request["owner_id"], "alpha");
    assert_eq!(request["scope"]["chat_id"], "alpha");
    assert_eq!(request["scope"]["kernel_generation"], 1);
    assert_eq!(request["input_manifest"]["requires_idle_kernel"], true);
    assert_eq!(request["input_manifest"]["reason"], "after edits");
    let busy = timeout(Duration::from_secs(2), manager.control_job(&submission.job)).await??;
    assert_eq!(busy["status"], "busy");
    assert!(busy.get("result_ref").is_none());
    assert!(manager.continuity_status("alpha")?["latest_checkpoint"].is_null());
    fs::write(fixture.cwd.join("continue"), b"")?;
    let seed = running.await?;
    let policy = manager.continuity_status("alpha")?;
    let actor = &policy["policy"]["override"]["configured_by"];
    assert_eq!(actor["run_id"], "run-submit");
    assert_eq!(actor["cell_execution_id"], "submit");
    assert_eq!(actor["outer_tool_call_id"], "outer-submit");
    assert_eq!(actor["kernel_generation"], "1");
    assert!(actor["nested_call_id"]
        .as_str()
        .is_some_and(|s| !s.is_empty()));
    assert_eq!(fixture.session_calls("alpha", "submit")?, 3);
    assert!(queue.try_recv().is_err());
    let outcome = manager.control_job(&submission.job).await?;
    assert_eq!(outcome["status"], "complete");
    assert_eq!(outcome["progress"]["phase"], "complete");
    assert_eq!(outcome["progress"]["status"], "captured");
    let receipt = fixture.read_receipt("alpha", &outcome)?;
    assert_eq!(receipt["boundary"], "after edits");
    assert_eq!(receipt["kernel_generation"], seed.generation);
    assert_eq!(
        receipt,
        manager.continuity_status("alpha")?["latest_checkpoint"]
    );
    let manifest = manager.inspect_capsule(
        &fixture.target("alpha")?,
        receipt["capsule_ref"].as_str().unwrap(),
    )?;
    assert_eq!(
        manifest["manifest"]["cell_cursor"]["execution_id"],
        "submit"
    );
    let verify = fixture
        .run(
            "alpha",
            "verify",
            r#"
assert session.continuity()["latest_checkpoint"]["status"] == "captured"
assert session.configure_continuity(inherit_defaults=True)["policy"]["source"] == "global_default"
print(value)
"#,
        )
        .await?;
    assert_eq!(verify.text.trim(), "2");
    assert_eq!(seed.pid, verify.pid);
    assert_eq!(
        manager.history("alpha", 0, 10, None, false)?["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    fixture.close().await
}

#[tokio::test]
async fn invalid_owner_scope_generation_and_lease_never_authorize_restart() -> Result<()> {
    let Some((fixture, mut queue)) = Fixture::open(|_| {})? else {
        return Ok(());
    };
    let manager = &fixture.manager;
    let first = fixture
        .run(
            "alpha",
            "start",
            r#"
value = 19
session.configure_continuity(restore_on_boot=True)
h = session.restart(reason="explanation only",idempotency_key="start-over")
assert h.metadata["kind"] == "kernel.restart.v1" and h.metadata["terminal"] is False
"#,
        )
        .await?;
    let protected = fixture.run("beta", "other", "value = 99").await?;
    let submission = queue.try_recv()?;
    assert_eq!(
        submission.request["idempotency_key"],
        "kernel.restart:alpha:start-over"
    );
    assert_eq!(
        submission.request["input_manifest"]["reason"],
        "explanation only"
    );
    assert_eq!(fixture.session_calls("alpha", "start")?, 2);
    let job = submission.job;
    for (path, value) in [
        ("/owner/id", json!("beta")),
        ("/owner/kind", json!("workspace")),
        ("/scope/chat_id", json!("beta")),
        ("/input_manifest/runtime_chat_id", json!("beta")),
        ("/scope/kernel_generation", json!(2)),
        ("/input_manifest/kernel_generation", json!(2)),
        ("/input_manifest/requires_idle_kernel", json!(false)),
        ("/kind", json!("arbitrary")),
    ] {
        let mut forged = job.clone();
        *forged
            .pointer_mut(path)
            .context("missing control identity")? = value;
        assert!(manager.control_job(&forged).await.is_err(), "{path}");
    }
    let mut running = job.clone();
    let expires = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs()
        + 60;
    running["status"] = "running".into();
    running["lease"] = json!({"owner":"fixture","epoch":1,"expires_at":expires});
    for (path, value) in [
        ("/status", json!("queued")),
        ("/attempt", json!(2)),
        ("/cancel_requested", json!(true)),
        ("/lease", Value::Null),
        ("/lease/owner", json!("")),
        ("/lease/epoch", json!(0)),
        ("/lease/expires_at", json!(1)),
    ] {
        let mut forged = running.clone();
        *forged.pointer_mut(path).unwrap() = value;
        assert!(manager.control_job(&forged).await.is_err(), "{path}");
    }
    for (chat, pid) in [("alpha", first.pid), ("beta", protected.pid)] {
        let current = manager.status(chat)?;
        assert_eq!(current["pid"], pid);
        assert!(current["latest_checkpoint"].is_null());
    }
    let outcome = manager.control_job(&running).await?;
    assert_eq!(outcome["status"], "complete");
    assert_eq!(outcome["progress"]["status"], "closed");
    let receipt = fixture.read_receipt("alpha", &outcome)?;
    assert_eq!(receipt["checkpoint"]["boundary"], "operator_restart");
    assert_eq!(receipt["checkpoint"]["status"], "captured");
    assert_eq!(receipt["previous_generation"], 1);
    assert_eq!(manager.status("alpha")?["state"], "absent");
    let restored = fixture.run("alpha", "restored", "print(value)").await?;
    assert_eq!(restored.generation, 2);
    assert_eq!(restored.text.trim(), "19");
    assert_eq!(
        manager.status("alpha")?["latest_auto_restore"]["status"],
        "restored"
    );
    let other = fixture.run("beta", "untouched", "print(value)").await?;
    assert_eq!(other.pid, protected.pid);
    assert_eq!(other.text.trim(), "99");
    fixture.close().await
}

#[tokio::test]
async fn delayed_jobs_are_superseded_without_changing_recovery_or_the_replacement() -> Result<()> {
    let Some((fixture, mut queue)) = Fixture::open(|_| {})? else {
        return Ok(());
    };
    let manager = &fixture.manager;
    let seed = fixture
        .run(
            "alpha",
            "queue",
            r#"
session.configure_continuity(restore_on_boot=True)
count = 7
checkpoint_handle = session.checkpoint()
restart_handle = session.restart()
"#,
        )
        .await?;
    let checkpoint = queue.try_recv()?;
    let restart = queue.try_recv()?;
    assert_eq!(
        checkpoint.request["idempotency_key"],
        "kernel.checkpoint:alpha:outer-queue"
    );
    assert_eq!(
        restart.request["idempotency_key"],
        "kernel.restart:alpha:outer-queue"
    );
    assert_eq!(
        checkpoint.request["input_manifest"]["reason"],
        "model_requested"
    );
    assert_eq!(
        restart.request["input_manifest"]["reason"],
        "ipython_restart"
    );
    let closed = manager.restart("alpha", Some(seed.generation)).await?;
    assert_eq!(closed["checkpoint"]["status"], "captured");
    let prior = manager.continuity_status("alpha")?;
    let outcome = manager.control_job(&checkpoint.job).await?;
    assert_eq!(outcome["status"], "superseded");
    assert_eq!(outcome["progress"]["phase"], "superseded");
    let receipt = fixture.read_receipt("alpha", &outcome)?;
    assert_eq!(receipt["status"], "superseded");
    assert_eq!(receipt["expected_generation"], seed.generation);
    assert_eq!(receipt["current_generation"], 0);
    assert_eq!(manager.continuity_status("alpha")?, prior);
    assert_eq!(manager.status("alpha")?["state"], "absent");
    let replacement = fixture
        .run("alpha", "replace", "assert count == 7\ncount = 88")
        .await?;
    assert!(replacement.generation > seed.generation);
    let before = manager.continuity_status("alpha")?;
    let stale = manager.control_job(&restart.job).await?;
    assert_eq!(stale["status"], "superseded");
    assert_eq!(stale["progress"]["phase"], "superseded");
    assert_eq!(
        stale["progress"]["current_generation"],
        replacement.generation
    );
    assert_eq!(stale["progress"]["expected_generation"], seed.generation);
    assert_eq!(
        fixture.read_receipt("alpha", &stale)?["status"],
        "superseded"
    );
    assert_eq!(manager.continuity_status("alpha")?, before);
    let probe = fixture.run("alpha", "probe", "print(count)").await?;
    assert_eq!(probe.pid, replacement.pid);
    assert_eq!(probe.generation, replacement.generation);
    assert_eq!(probe.text.trim(), "88");
    fixture.close().await
}
