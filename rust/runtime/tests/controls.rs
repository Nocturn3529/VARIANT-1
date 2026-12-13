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
            "backend/.venv/Scripts/python.exe"
        } else {
            "backend/.venv/bin/python"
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
