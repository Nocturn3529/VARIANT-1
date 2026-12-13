use super::*;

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
