use super::*;
use std::{fs, path::Path, time::Duration};

#[cfg(unix)]
#[tokio::test]
async fn final_owner_unlocks_even_with_an_inherited_open_file_description() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ext = Extensions::open(root.path(), "0.1.0", vec![])?;
    let workers = PluginWorkers::open(ext.clone())?;
    let inherited = workers.0.owner.0.try_clone()?;
    let client = workers.clone();
    workers.shutdown().await;
    drop(workers);
    assert!(PluginWorkers::open(ext.clone()).is_err());
    drop(client);
    let reopened = PluginWorkers::open(ext.clone())?;
    assert!(inherited.try_lock().is_err());
    let pending_write = reopened.activity()?;
    drop(reopened);
    assert!(PluginWorkers::open(ext.clone()).is_err());
    drop(pending_write);
    let latest = PluginWorkers::open(ext)?;
    assert!(inherited.try_lock().is_err());
    drop(latest);
    inherited.try_lock()?;
    inherited.unlock()?;
    Ok(())
}

fn package(source: &Path, version: &str) -> Result<()> {
    fs::create_dir_all(source)?;
    let manifest = json!({"schema_version":2,"id":"queued.demo","version":version,"name":"Queued",
        "contributes":{"capabilities":[{"id":"call.write","effect_class":"write","handler":"demo:apply"}]}});
    fs::write(source.join("variant1.plugin.json"), manifest.to_string())?;
    Ok(())
}

fn invocation() -> Value {
    json!({"package_id":"queued.demo","contribution_id":"call.write","idempotency_key":"test"})
}

#[tokio::test]
async fn queued_writes_fail_without_launch_after_a_grant_change() -> Result<()> {
    for change in ["disable", "pin", "mount", "source"] {
        let tmp = tempfile::tempdir()?;
        let source = tmp.path().join("package");
        package(&source, "1.0.0")?;
        let ext =
            Extensions::open(tmp.path(), "0.1.0", vec![])?.with_python(std::env::current_exe()?)?;
        let installed = ext.install(&source, true, &|| false)?;
        let workers = PluginWorkers::open(ext.clone())?;
        let slots = workers.0.slots.acquire_many(8).await?;
        let handle = workers.submit("chat", &invocation(), &json!({})).await?;
        let id = handle["operation_id"].as_str().unwrap();
        let flight = workers.lock().pending[id].clone();
        assert_eq!(workers.operation(id)?["status"], "prepared");
        match change {
            "disable" => {
                ext.set_enabled("queued.demo", false)?;
            }
            "pin" => {
                package(&source, "2.0.0")?;
                ext.install(&source, false, &|| false)?;
                ext.pin("chat", "queued.demo", "2.0.0")?;
            }
            "mount" => {
                ext.dev_mount(&source, "chat")?;
            }
            _ => fs::write(
                Path::new(installed["source_path"].as_str().unwrap()).join("unexpected"),
                "change",
            )?,
        }
        drop(slots);
        assert!(
            tokio::time::timeout(Duration::from_secs(5), flight.result())
                .await?
                .is_err()
        );
        let row = workers.operation(id)?;
        assert_eq!(row["status"], "failed", "{change}");
        assert_eq!(row["error"]["code"], "grant_expired", "{change}");
        assert_eq!(row["attempt_count"], 0);
        assert_eq!(workers.lock().generation, 0);
        workers.shutdown().await;
    }
    Ok(())
}

#[tokio::test]
async fn dispatch_rechecks_after_worker_readiness_and_preserves_other_chats() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let source = tmp.path().join("package");
    package(&source, "1.0.0")?;
    let ext = Extensions::open(tmp.path(), "0.1.0", vec![])?;
    ext.install(&source, true, &|| false)?;
    let workers = PluginWorkers::open(ext.clone())?;
    let resolve = |chat| Invocation::resolve(&ext, chat, &invocation(), json!({}), "capabilities");
    let request = resolve("chat")?;
    let peer = resolve("peer")?;
    let grant = request.grant();
    let row = ledger::prepare(&ext, &request)?;
    assert!(grant.check_source(&ext, &|| false)?);
    ext.dev_mount(&source, "chat")?;
    assert!(peer.grant().check_source(&ext, &|| false)?);
    let id = row["operation_id"].as_str().unwrap();
    let stale = ledger::transition(
        &ext,
        id,
        "prepared",
        "dispatched",
        Some((1, grant)),
        Value::Null,
    )?;
    assert_eq!(stale["status"], "failed");
    assert_eq!(stale["error"]["code"], "grant_expired");
    assert_eq!(stale["attempt_count"], 0);
    workers.shutdown().await;
    Ok(())
}
