use anyhow::Result;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::time::{SystemTime, UNIX_EPOCH};
use variant1_runtime::kernel::{KernelConfig, KernelManager, KERNEL_JOBS};

fn python_job(kind: &str) -> Result<Value> {
    let deadline = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() + 60;
    Ok(json!({
        "kind":kind, "owner":{"kind":"chat","id":"chat"},
        "scope":{"chat_id":"chat","kernel_generation":7},
        "input_manifest":{"runtime_chat_id":"chat","requires_idle_kernel":true,
            "reason":if kind == "kernel.restart.v1" {"ipython_restart"} else {"model_requested"}},
        "status":"running","attempt":1,"cancel_requested":false,
        "max_attempts":120,"retry_policy":{"base_delay_s":0.25,"max_delay_s":2.0},
        "lease":{"owner":"scheduler","epoch":1,"expires_at":deadline}
    }))
}

#[tokio::test]
async fn cold_python_controls_are_superseded_without_starting_a_replacement() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut cfg = KernelConfig::packaged(&std::env::current_exe()?, temp.path(), "prior")?;
    KernelManager::open(cfg.clone())?.shutdown().await?;
    let db = Connection::open(cfg.root.join("kernel-cells.sqlite3"))?;
    db.execute(
        "INSERT INTO kernel_generation_watermark VALUES ('chat',7)",
        [],
    )?;
    cfg.instance_id = "current".into();
    let manager = KernelManager::open(cfg)?;
    for kind in KERNEL_JOBS {
        let result = manager.control_job(&python_job(kind)?).await?;
        assert_eq!(result["status"], "superseded");
        assert_eq!(result["progress"]["expected_generation"], 7);
        assert_eq!(result["progress"]["current_generation"], 0);
        let reference = result["result_ref"].as_str().unwrap();
        let store = manager.artifacts()?;
        let receipt: Value = serde_json::from_slice(&store.read_bytes_scoped(reference, "chat")?)?;
        assert_eq!(receipt["status"], "superseded");
        assert!(store.read_bytes_scoped(reference, "other").is_err());
    }
    assert_eq!(manager.generation("chat")?, 8);
    let last: u64 = db.query_row(
        "SELECT generation FROM kernel_generation_watermark WHERE chat_id='chat'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(last, 7);
    manager.shutdown().await
}

#[tokio::test]
async fn missing_generation_only_accepts_the_exact_first_attempt_python_contract() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let cfg = KernelConfig::packaged(&std::env::current_exe()?, temp.path(), "current")?;
    let manager = KernelManager::open(cfg)?;
    let job = python_job("kernel.restart.v1")?;
    for (path, value) in [
        ("/scope/kernel_generation", json!(0)),
        ("/scope/chat_id", json!("other")),
        ("/owner/kind", json!("workspace")),
        ("/owner/id", json!("other")),
        ("/input_manifest/runtime_chat_id", json!("other")),
        ("/input_manifest/requires_idle_kernel", json!(false)),
        ("/input_manifest/reason", json!("x".repeat(513))),
        ("/max_attempts", json!(1)),
        ("/retry_policy", json!({})),
        ("/status", json!("queued")),
        ("/attempt", json!(2)),
        ("/cancel_requested", json!(true)),
        ("/lease/epoch", json!(0)),
        ("/lease/owner", json!(" ")),
        ("/lease/expires_at", json!(0)),
    ] {
        let mut invalid = job.clone();
        *invalid.pointer_mut(path).unwrap() = value;
        assert!(manager.control_job(&invalid).await.is_err(), "{path}");
    }
    for (key, value) in [
        ("extra", json!(true)),
        ("kernel_generation", Value::Null),
        ("kernel_generation", json!(8)),
    ] {
        let mut invalid = job.clone();
        invalid["input_manifest"][key] = value;
        assert!(manager.control_job(&invalid).await.is_err(), "{key}");
    }
    assert!(manager.artifacts()?.list_scope("chat", 100, "")?.is_empty());
    manager.shutdown().await
}
