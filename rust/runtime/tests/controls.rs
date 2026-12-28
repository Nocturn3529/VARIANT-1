use anyhow::{bail, ensure, Result};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;
use variant1_runtime::bridge::{Cancellation, InvokeHandler};
use variant1_runtime::kernel::{CellRequest, KernelConfig, KernelManager};

fn config(root: &Path) -> Result<Option<KernelConfig>> {
    let app = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    if !app
        .join(if cfg!(windows) {
            "worker/.venv/Scripts/python.exe"
        } else {
            "worker/.venv/bin/python"
        })
        .exists()
    {
        eprintln!(
            "Skipping live kernel control test because the checkout Python environment is absent"
        );
        return Ok(None);
    }
    Ok(Some(KernelConfig::source(app, root, "controls")?))
}

fn reject() -> Arc<dyn InvokeHandler> {
    Arc::new(|_: Value, _: Cancellation| async { bail!("unregistered capability") })
}

fn request(root: &Path, id: &str, generation: u64, code: &str) -> CellRequest {
    CellRequest {
        chat_id: "demo".into(),
        run_id: "first".into(),
        outer_tool_call_id: format!("outer-{id}"),
        execution_id: id.into(),
        generation,
        cwd: root.to_path_buf(),
        namespace: json!({"schema":"variant1.astb.namespace.v1","capabilities":[]}),
        code: code.into(),
        timeout: Some(Duration::from_secs(15)),
    }
}

#[tokio::test]
async fn idle_release_rejects_stale_controls_and_preserves_durable_history() -> Result<()> {
    let root = tempfile::tempdir()?;
    let Some(config) = config(root.path())? else {
        return Ok(());
    };
    let manager = KernelManager::open(config.clone())?;
    assert!(KernelManager::open(config.clone()).is_err());
    assert_eq!(manager.status("demo")?["state"], "absent");
    let (_cancel, cancel) = watch::channel(false);
    let (progress, _rx) = mpsc::channel(2);
    let cell = request(
        root.path(),
        "one",
        1,
        "password = 'not-a-real-pass'\nx = 9\nprint(x)",
    );
    let first = manager
        .execute(cell, reject(), cancel.clone(), progress.clone())
        .await?;
    assert_eq!(first.text, "9");
    let status = manager.status("demo")?;
    assert_eq!(status["pid"], first.pid);
    assert_eq!(status["generation"], 1);
    assert_eq!(status["state"], "ready");
    assert_eq!(status["resources"]["limits"]["status"], "disabled");
    assert_eq!(status["resources"]["limits"]["generation"], 1);
    assert!(status["resources"]["pressure"]["process_memory_limit_bytes"].is_null());
    assert!(status["resources"]["pressure"]["process_memory_ratio"].is_null());
    assert_eq!(manager.release_idle("demo", 2).await?["status"], "stale");
    assert_eq!(manager.restart("demo", Some(2)).await?["status"], "stale");
    assert_eq!(
        manager.interrupt("demo", Some(2), "stop")?["status"],
        "stale"
    );
    let view = manager.namespace("demo", 100).await?;
    assert!(view["names"].as_array().unwrap().contains(&json!("x")));
    let history = manager.history("demo", 0, 10, None, true)?;
    assert_eq!(
        history["items"][0]["source_ref"],
        first.to_dict()["ledger"]["source_ref"]
    );
    assert_eq!(history["items"][0]["sequence"], 1);
    assert_eq!(history["next_sequence"], 1);
    assert!(!history.to_string().contains("not-a-real-pass"));
    assert_eq!(
        manager.history("outside", 0, 5, None, false)?["items"],
        json!([])
    );
    assert_eq!(manager.release_idle("demo", 1).await?["status"], "closed");
    assert_eq!(manager.status("demo")?["pid"], Value::Null);
    assert_eq!(manager.generation("demo")?, 2);
    let second = manager
        .execute(
            request(root.path(), "two", 2, "print('x' in globals())"),
            reject(),
            cancel,
            progress,
        )
        .await?;
    assert_eq!(second.text, "False");
    let next = manager.status("demo")?;
    assert_eq!(next["resources"]["limits"]["generation"], 2);
    assert_eq!(next["runtime_profile"], status["runtime_profile"]);
    let tail = manager.history("demo", 900, 1, Some(1), false)?;
    assert_eq!(tail["items"][0]["execution_id"], "two");
    assert_eq!(tail["next_sequence"], 2);
    assert_eq!(manager.restart("demo", Some(2)).await?["status"], "closed");
    manager.shutdown().await?;
    let next = KernelManager::open(config)?;
    assert_eq!(next.generation("demo")?, 3);
    assert_eq!(
        next.history("demo", 1, 2, None, false)?["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    next.shutdown().await
}

#[tokio::test]
async fn targeted_interrupt_works_without_releasing_a_busy_generation() -> Result<()> {
    let root = tempfile::tempdir()?;
    let Some(config) = config(root.path())? else {
        return Ok(());
    };
    let manager = KernelManager::open(config)?;
    let (_keep, cancel) = watch::channel(false);
    let (progress, mut rx) = mpsc::channel(8);
    let cell = request(
        root.path(),
        "in-flight",
        1,
        "import asyncio\nx=42\nprint('owned',flush=True)\nawait asyncio.sleep(60)",
    );
    let session = manager.clone();
    let task = tokio::spawn(async move { session.execute(cell, reject(), cancel, progress).await });
    timeout(Duration::from_secs(10), async {
        while let Some(event) = rx.recv().await {
            if event["type"] == "stdout" {
                break;
            }
        }
    })
    .await?;
    assert_eq!(manager.status("demo")?["state"], "busy");
    assert_eq!(manager.release_idle("demo", 1).await?["status"], "busy");
    assert_eq!(manager.restart("demo", Some(1)).await?["status"], "busy");
    let result = manager.interrupt("demo", Some(1), "steer")?;
    assert_eq!(result["status"], "requested");
    assert_eq!(result["hard_kill_on_grace"], false);
    let interrupted = timeout(Duration::from_secs(5), task).await???;
    ensure!(
        interrupted.status == "cancelled",
        "{}",
        interrupted.to_dict()
    );
    assert!(!interrupted.retired);
    assert_eq!(
        manager.interrupt("demo", Some(1), "stop")?["status"],
        "idle"
    );
    manager.shutdown().await
}

#[tokio::test]
async fn ignored_steer_keeps_the_cell_deadline_and_accepts_a_timely_done() -> Result<()> {
    let root = tempfile::tempdir()?;
    let Some(mut config) = config(root.path())? else {
        return Ok(());
    };
    config.interrupt_grace = Duration::from_millis(500);
    config.cell_timeout = Duration::from_millis(1500);
    let manager = KernelManager::open(config)?;
    let (_keep, cancel) = watch::channel(false);
    let (progress, mut events) = mpsc::channel(16);
    let cell = request(
        root.path(),
        "steer-deadline",
        1,
        r#"
import asyncio
try:
    print("ready", flush=True)
    await asyncio.sleep(30)
except (asyncio.CancelledError, KeyboardInterrupt):
    print("steered", flush=True)
    await asyncio.sleep(30)
"#,
    );
    let host = manager.clone();
    let task = tokio::spawn(async move { host.execute(cell, reject(), cancel, progress).await });
    timeout(Duration::from_secs(30), async {
        while let Some(event) = events.recv().await {
            if event["type"] == "stdout" {
                return Ok::<_, anyhow::Error>(());
            }
        }
        bail!("missing ready marker")
    })
    .await??;
    let steer = manager.interrupt("demo", Some(1), "steer")?;
    assert_eq!(steer["status"], "requested");
    assert_eq!(steer["hard_kill_on_grace"], false);
    let result = timeout(Duration::from_secs(6), task).await???;
    assert!(result.text.contains("steered"), "{}", result.to_dict());
    assert_eq!(result.status, "timeout", "{}", result.to_dict());
    assert!(!result.retired);
    assert_eq!(result.to_dict()["error"]["code"], "kernel_timeout");
    let history = manager.history("demo", 0, 2, None, false)?;
    assert_eq!(history["items"][0]["status"], "timeout");
    let recent = manager.recent_cells("demo")?;
    assert_eq!(recent["items"][0]["status"], "timed_out");
    manager.shutdown().await
}

#[tokio::test]
async fn recover_interrupted_admission_without_invoking_a_worker() -> Result<()> {
    let root = tempfile::tempdir()?;
    let Some(config) = config(root.path())? else {
        return Ok(());
    };
    let prior = KernelManager::open(config.clone())?;
    let reference =
        prior
            .artifacts()?
            .put_text("raise RuntimeError()", "kernel_cell_source", "demo")?;
    prior.shutdown().await?;
    let db = rusqlite::Connection::open(config.root.join("kernel-cells.sqlite3"))?;
    let admission = json!({
        "chat_id":"demo","execution_id":"interrupted","kernel_generation":7,
        "outer_tool_call_id":"outer","run_id":"r","started_at":1.0,
        "source_ref":reference,"source_sha256":reference.rsplit('/').next().unwrap(),
        "workspace_fingerprint":"binding","workspace_root_ids":[],"workspace_revision":0,
        "work_scope":{"chat_id":"demo"}
    });
    db.execute(
        "INSERT INTO kernel_cell_admission VALUES ('interrupted','controls',?1,1.0)",
        [admission.to_string()],
    )?;
    drop(db);
    for _ in 0..2 {
        let manager = KernelManager::open(config.clone())?;
        let history = manager.history("demo", 0, 10, None, false)?;
        assert_eq!(history["items"].as_array().unwrap().len(), 1);
        assert_eq!(history["items"][0]["status"], "unknown_effect");
        assert_eq!(history["items"][0]["duration_ms"], Value::Null);
        assert_eq!(manager.status("demo")?["state"], "absent");
        assert_eq!(manager.generation("demo")?, 8);
        manager.shutdown().await?;
    }
    Ok(())
}

#[tokio::test]
async fn notebook_is_scoped_paginated_and_reproducible() -> Result<()> {
    let root = tempfile::tempdir()?;
    let Some(config) = config(root.path())? else {
        return Ok(());
    };
    let manager = KernelManager::open(config)?;
    let (_send, cancel) = watch::channel(false);
    let (progress, _events) = mpsc::channel(4);
    let inputs=[
        "print('removed')\nclear_output(wait=True)\nprint('retained\\r\\nこんにちは\\u2028next')\n",
        r#"handle=display({"text/plain":"old"},raw=True,display_id="same")
handle.update({"application/json":{"n":2},"text/html":"<b>new</b>"},raw=True,metadata={"phase":"after"})
42"#,
        "print('before')\nraise ValueError('expected')",
        "display({'image/png':'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII='},raw=True)\nprint('Z'*280000)",
    ];
    for (i, code) in inputs.into_iter().enumerate() {
        let result = manager
            .execute(
                request(root.path(), &format!("event{i}"), 1, code),
                reject(),
                cancel.clone(),
                progress.clone(),
            )
            .await?;
        assert_eq!(
            result.status,
            if i == 2 { "error" } else { "ok" },
            "{}",
            result.text
        );
    }
    let store = manager.artifacts()?;
    let first = manager.export_notebook("demo", 0, 0)?;
    assert_eq!(first["cells"], 4);
    assert_eq!(first["last_sequence"], 4);
    let id = first["artifact_ref"].as_str().unwrap();
    assert!(store.read_bytes_scoped(id, "other").is_err());
    let meta = store.stat_semantic(id, "demo", "application/json", "kernel_notebook")?;
    assert_eq!(first["bytes"], meta.bytes);
    let notebook: Value = serde_json::from_slice(&store.read_bytes_scoped(id, "demo")?)?;
    let cells = &notebook["cells"];
    assert_eq!(cells[0]["outputs"].as_array().unwrap().len(), 1);
    assert!(!cells[0]["outputs"].to_string().contains("removed"));
    assert_eq!(cells[1]["outputs"][0]["data"]["application/json"]["n"], 2);
    assert_eq!(
        cells[1]["outputs"][0]["metadata"]["variant1"]["display_id"],
        "same"
    );
    assert_eq!(
        cells[2]["outputs"].as_array().unwrap().last().unwrap()["ename"],
        "ValueError"
    );
    assert!(cells[3]["outputs"][0]["data"]["image/png"]
        .as_str()
        .unwrap()
        .starts_with("iVBOR"));
    assert_eq!(manager.export_notebook("other", 0, 500)?["cells"], 0);
    let page = manager.export_notebook("demo", 1, 2)?;
    assert_eq!(page["cells"], 2);
    assert_eq!(page["last_sequence"], 3);
    let empty = manager.export_notebook("demo", 4, 2)?;
    assert_eq!(empty["last_sequence"], 0);
    assert_eq!(manager.export_notebook("demo", 0, 0)?, first);
    assert_eq!(manager.export_notebook("demo", 1, 2)?, page);
    assert_eq!(manager.export_notebook("demo", 4, 2)?, empty);
    manager.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn monitor_tracks_scoped_resources_and_separates_late_background_output() -> Result<()> {
    let root = tempfile::tempdir()?;
    let Some(mut config) = config(root.path())? else {
        return Ok(());
    };
    let limit = 1024 * 1024 * 1024;
    config.job_limits.process_memory_bytes = limit;
    config.job_limits.job_memory_bytes = 2 * limit;
    config.job_limits.max_processes = 8;
    config.job_limits.cpu_percent = 90;
    let requested = json!(config.job_limits);
    let manager = KernelManager::open(config)?;
    let before = manager.status("demo")?;
    assert_eq!(before["state"], "absent");
    assert!(before["resources"].is_null());
    let (_send, token) = watch::channel(false);
    let (progress, _rx) = mpsc::channel(4);
    let mut cell = request(
        root.path(),
        "resource",
        1,
        r#"
import os, time, threading, subprocess, sys
ledger_value = 'large'*25000
sub = subprocess.Popen([sys.executable,'-c','import time; time.sleep(60)'])
def late():
    until = time.monotonic() + 30
    while time.monotonic() < until:
        if os.path.isfile("release-background"):
            print("late-background-marker")
            return
        time.sleep(0.01)
threading.Thread(target=late,daemon=True).start()
os.write(1,b'raw-unattributed\n')
print("active")
"#,
    );
    let roots = json!([root.path(), root.path().join("second")]);
    let namespace =
        json!({"capabilities":[],"work_scope":{"workspace_revision":8},"workspace_root_ids":roots});
    cell.namespace = namespace.clone();
    let mut warm = request(root.path(), "warm", 1, "pass");
    warm.namespace = namespace.clone();
    manager
        .execute(warm, reject(), token.clone(), progress.clone())
        .await?;
    let baseline = manager.status("demo")?;
    let idle_count = baseline["resources"]["tree"]["processes"].as_u64().unwrap();
    assert!(idle_count > 0);
    #[cfg(unix)]
    assert_eq!(idle_count, 1);
    let first = manager
        .execute(cell, reject(), token.clone(), progress.clone())
        .await?;
    assert_eq!(first.text, "active");
    std::fs::write(root.path().join("release-background"), [])?;
    let rows = manager.live_inventory()?;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row["chat_id"], "demo");
    assert_eq!(row["last_cell"]["execution_id"], "resource");
    assert_eq!(row["workspace_revision"], 8);
    assert_eq!(row["workspace_roots"], roots);
    let history = manager.history("demo", 0, 1, None, false)?;
    assert_eq!(
        row["workspace_fingerprint"],
        history["items"][0]["workspace_fingerprint"]
    );
    let info = &row["resources"];
    assert_eq!(row["runtime_profile"], before["runtime_profile"]);
    assert_eq!(
        first.to_dict()["runtime_profile"],
        before["runtime_profile"]
    );
    assert_eq!(info["limits"]["generation"], first.generation);
    assert_eq!(info["limits"]["requested"], requested);
    if cfg!(windows) {
        assert_eq!(info["limits"]["status"], "applied");
        assert_eq!(info["limits"]["ownership"], "windows_job");
        assert_eq!(info["limits"]["applied"], requested);
    } else {
        assert_eq!(info["limits"]["status"], "unsupported");
        assert_eq!(info["limits"]["ownership"], "posix_session");
        assert_eq!(
            info["limits"]["applied"],
            json!({
                "process_memory_bytes":null,"job_memory_bytes":null,"max_processes":null,"cpu_percent":null
            })
        );
    }
    assert_eq!(
        info["pressure"]["process_memory_basis"],
        "interpreter_rss_over_requested_process_memory"
    );
    assert_eq!(info["measurement_source"], "live_interpreter");
    assert_eq!(info["process"]["pid"], first.pid);
    let rss = info["process"]["rss_bytes"].as_u64().unwrap();
    assert!(rss > 0);
    assert_eq!(info["pressure"]["process_memory_limit_bytes"], limit);
    assert_eq!(
        info["pressure"]["process_memory_ratio"],
        (rss.min(limit) as f64 / limit as f64 * 1e6).round() / 1e6
    );
    assert!(info["tree"]["rss_bytes"].as_u64().unwrap() >= rss);
    assert!(info["tree"]["processes"].as_u64().unwrap() > idle_count);
    assert_eq!(info["output"]["execution_id"], "resource");
    assert!(
        info["namespace"]["contributors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["name"] == "ledger_value"),
        "{info}"
    );
    timeout(Duration::from_secs(5), async {
        loop {
            let output = &manager.status("demo").unwrap()["background_output"];
            if output["tail"]
                .to_string()
                .contains("late-background-marker")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    let mut second = request(
        root.path(),
        "next",
        1,
        "sub.terminate()\n_ = sub.wait()\nprint('new-cell')",
    );
    second.namespace = namespace;
    let follow = manager.execute(second, reject(), token, progress).await?;
    assert_eq!(follow.text, "new-cell");
    assert!(
        follow.to_dict()["truncation"]["stale_events"]
            .as_u64()
            .unwrap()
            > 0
    );
    let status = manager.status("demo")?;
    assert_eq!(
        status["namespace_sync"]["skipped"],
        baseline["namespace_sync"]["skipped"].as_u64().unwrap() + 2
    );
    assert_eq!(status["resources"]["tree"]["processes"], idle_count);
    assert_eq!(status["resources"]["limits"], info["limits"]);
    assert_eq!(
        manager.release_idle("demo", first.generation).await?["status"],
        "closed"
    );
    assert!(manager.status("demo")?["resources"].is_null());
    manager.shutdown().await
}

#[tokio::test]
async fn data_profile_keeps_its_pinned_identity_and_default_resource_policy() -> Result<()> {
    let root = tempfile::tempdir()?;
    let Some(mut config) = config(root.path())? else {
        return Ok(());
    };
    config.profile = "data.v1".into();
    let python = config.command[0].clone();
    let manager = KernelManager::open(config)?;
    let before = manager.status("demo")?;
    let profile = &before["runtime_profile"];
    assert_eq!(profile["profile_id"], "data.v1");
    assert!(before["resources"].is_null());
    let check = std::process::Command::new(python)
        .current_dir(root.path())
        .args([
            "-I",
            "-B",
            "-c",
            r#"
import importlib.metadata as m, json, sys
try:
    if not all(m.version(k) == v for k, v in json.loads(sys.argv[1]).items()):
        sys.exit(3)
except m.PackageNotFoundError:
    sys.exit(3)
"#,
        ])
        .arg(profile["packages"].to_string())
        .status()?;
    if check.code() == Some(3) {
        eprintln!("Skipping data profile import because optional package pins are unavailable");
        return manager.shutdown().await;
    }
    ensure!(check.success(), "failed to inspect the data profile");
    let (_keep, cancel) = watch::channel(false);
    let (tx, _rx) = mpsc::channel(8);
    let mut cell = request(
        root.path(),
        "data",
        1,
        r#"
import pandas as pd, pyarrow as pa
frame = pd.DataFrame({"n":[2,3]})
round_trip = pa.Table.from_pandas(frame).to_pandas()
print(int(round_trip["n"].sum()))
"#,
    );
    cell.timeout = Some(Duration::from_secs(90));
    let result = manager.execute(cell, reject(), cancel, tx).await?;
    ensure!(result.status == "ok", "{}", result.to_dict());
    assert_eq!(result.text, "5");
    let row = manager.status("demo")?;
    assert_eq!(row["runtime_profile"], *profile);
    assert_eq!(result.to_dict()["runtime_profile"], *profile);
    assert_eq!(row["resources"]["limits"]["status"], "disabled");
    assert_eq!(row["resources"]["limits"]["generation"], result.generation);
    assert!(row["resources"]["pressure"]["process_memory_ratio"].is_null());
    assert!(row["resources"]["process"]["rss_bytes"].as_u64().unwrap() > 0);
    manager.shutdown().await
}

#[tokio::test]
async fn capacity_and_expiry_never_evict_active_or_pinned_generations() -> Result<()> {
    let root = tempfile::tempdir()?;
    let Some(mut config) = config(root.path())? else {
        return Ok(());
    };
    config.max_live_kernels = 1;
    config.idle_lifetime = Duration::from_millis(25);
    let manager = KernelManager::open(config)?;
    let pin = manager.pin_chat("demo")?;
    let (_send, cancel) = watch::channel(false);
    let (tx, _rx) = mpsc::channel(4);
    let first = request(root.path(), "pinned", 1, "saved=5");
    manager
        .execute(first, reject(), cancel.clone(), tx.clone())
        .await?;
    let mut other = request(root.path(), "second", 1, "print('another')");
    other.chat_id = "other".into();
    assert!(manager
        .execute(other.clone(), reject(), cancel.clone(), tx.clone())
        .await
        .is_err());
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(manager.reap_idle().await?, 0);
    assert_eq!(manager.status("demo")?["state"], "ready");
    drop(pin);
    let response = manager.execute(other, reject(), cancel, tx).await?;
    assert_eq!(response.text, "another");
    assert_eq!(manager.generation("demo")?, 2);
    assert_eq!(manager.status("demo")?["state"], "absent");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(manager.reap_idle().await?, 1);
    assert!(manager.live_inventory()?.is_empty());
    manager.shutdown().await
}
