use anyhow::{ensure, Result};
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::{env, fs};
use variant1_runtime::artifacts::ArtifactStore;
use variant1_runtime::broker::{ToolRegistry, ToolRuntime};
use variant1_runtime::coding::{CodingConfig, CodingRuntime};
use variant1_runtime::execution_store::ExecutionStore;
use variant1_runtime::kernel::{KernelConfig, KernelManager};

const EXECUTION: &str = "VARIANT1_EXECUTION_DB";
const CODING: &str = "VARIANT1_CODING_DB";
const MANAGED: &str = "VARIANT1_CODING_WORKTREE_ROOT";
const FIXTURE: &str = "VARIANT1_EXECUTION_PATHS_FIXTURE";

fn database(path: &Path) -> Result<ExecutionStore> {
    let artifacts = Arc::new(ArtifactStore::open(path.parent().unwrap().join("cas"))?);
    ExecutionStore::open(path, artifacts, 1024)
}

#[test]
fn refuse_existing_unrelated_sqlite_and_orphaned_sidecars() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("database");
    Connection::open(&path)?.execute_batch("CREATE TABLE notes (note TEXT)")?;
    let initial = fs::read(&path)?;
    assert!(database(&path).is_err());
    assert_eq!(fs::read(&path)?, initial);
    for ext in ["-wal", "-shm", "-journal"] {
        let sidecar = dir.path().join(format!("new{ext}"));
        fs::write(&sidecar, b"retained")?;
        assert!(database(&dir.path().join("new")).is_err());
        assert!(!dir.path().join("new").exists());
        assert_eq!(fs::read(&sidecar)?, b"retained");
    }
    Ok(())
}

#[test]
#[cfg(target_os = "macos")]
fn macos_var_aliases_share_the_same_private_locks() -> Result<()> {
    let tmp = tempfile::tempdir_in("/private/var/tmp")?;
    let actual = tmp.path().join("data");
    let alias = Path::new("/").join(actual.strip_prefix("/private")?);
    assert!(alias.starts_with("/var"));
    let mut host = ToolRegistry::default();
    let config = host.execution_paths(&alias, true)?;
    assert_eq!(config.managed_root, actual.join("coding/worktrees"));
    assert!(ToolRegistry::default()
        .execution_paths(&actual, true)
        .is_err());
    drop(host);
    ToolRegistry::default().execution_paths(&actual, true)?;
    Ok(())
}

#[test]
fn reject_hardlinked_databases_locks_and_sqlite_sidecars() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let external = dir.path().join("external");
    fs::write(&external, b"unchanged")?;
    for (index, suffix) in ["", "-wal", "-shm", "-journal", ".owner.lock"]
        .iter()
        .enumerate()
    {
        for kind in ["execution", "coding"] {
            let data = dir.path().join(format!("{kind}-{index}"));
            let folder = data.join(kind);
            fs::create_dir_all(&folder)?;
            if !suffix.is_empty() {
                fs::File::create(folder.join(format!("{kind}.sqlite3")))?;
            }
            fs::hard_link(&external, folder.join(format!("{kind}.sqlite3{suffix}")))?;
            assert!(ToolRegistry::default()
                .execution_paths(&data, true)
                .is_err());
            assert_eq!(fs::read(&external)?, b"unchanged");
        }
    }
    let data = dir.path().join("active");
    let db = database(&data)?;
    fs::hard_link(&data, dir.path().join("second"))?;
    assert!(db.list_for_chat("terminal", "a", 1).is_err());
    Ok(())
}

#[test]
#[cfg(unix)]
fn symlinks_and_database_replacement_do_not_redirect_storage() -> Result<()> {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir()?;
    let other = dir.path().join("other");
    fs::create_dir(&other)?;
    for relative in [
        "execution",
        "execution/execution.sqlite3",
        "execution/execution.sqlite3-wal",
        "execution/execution.sqlite3.owner.lock",
        "coding",
        "coding/coding.sqlite3",
        "coding/coding.sqlite3-journal",
        "coding/worktrees",
        "coding/worktrees/.variant1.owner.lock",
    ] {
        let data = tempfile::tempdir()?;
        let slot = data.path().join(relative);
        fs::create_dir_all(slot.parent().unwrap())?;
        symlink(&other, &slot)?;
        assert!(
            ToolRegistry::default()
                .execution_paths(data.path(), true)
                .is_err(),
            "{relative}"
        );
    }
    assert_eq!(fs::read_dir(&other)?.count(), 0);
    let path = dir.path().join("execution");
    let db = database(&path)?;
    fs::rename(&path, dir.path().join("was-execution"))?;
    fs::write(&path, b"replacement")?;
    assert!(db.list_for_chat("terminal", "a", 1).is_err());
    assert_eq!(fs::read(path)?, b"replacement");
    Ok(())
}

fn isolated(root: &Path, mode: &str) -> Result<Command> {
    let mut child = Command::new(env::current_exe()?);
    child
        .args(["--exact", "storage_fixture", "--ignored", "--nocapture"])
        .current_dir(root)
        .env_clear()
        .env(FIXTURE, mode)
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("VARIANT1_DATA_DIR", root.join("profile"))
        .env("VARIANT1_SECRETSTORE_KEY", root.join("fixture-key"))
        .env(EXECUTION, root.join("selected/runs.sqlite3"))
        .env(CODING, root.join("selected/coding.sqlite3"))
        .env(MANAGED, root.join("trees Δ"));
    for key in ["PATH", "SYSTEMROOT", "WINDIR", "TMP", "TEMP", "TMPDIR"] {
        if let Some(value) = env::var_os(key) {
            child.env(key, value);
        }
    }
    Ok(child)
}

#[test]
#[ignore = "isolated subprocess for environment selectors"]
fn storage_fixture() -> Result<()> {
    let Ok(mode) = env::var(FIXTURE) else {
        return Ok(());
    };
    let root = env::current_dir()?;
    let profile = root.join("profile");
    let data = profile.join("data");
    let mut registry = ToolRegistry::default();
    if mode == "invalid" {
        assert!(registry.execution_paths(&data, false).is_err());
        return Ok(());
    }
    let installed = mode == "installed";
    let config = registry.execution_paths(&data, installed)?;
    let defaults = CodingConfig::new(&data);
    if installed {
        assert_eq!(config.database, defaults.database);
        assert_eq!(config.managed_root, defaults.managed_root);
    } else {
        let pinned = root.canonicalize()?;
        assert_eq!(
            config.database,
            pinned.join("selected").join("coding.sqlite3")
        );
        assert_eq!(config.managed_root, pinned.join("trees Δ"));
        assert!(ToolRegistry::default()
            .execution_paths(&root.join("other"), false)
            .is_err());
    }
    let kernels = KernelManager::open(KernelConfig::packaged(
        &env::current_exe()?,
        &profile,
        "storage",
    )?)?;
    let tools = ToolRuntime::with_registry(&profile, "storage", &kernels, registry)?;
    let service = tools.execution();
    let mut swapped = config.clone();
    swapped.database = root.join("unowned/other.db");
    assert!(CodingRuntime::configured(swapped, kernels.artifacts()?, service.clone()).is_err());
    assert!(!root.join("unowned").exists());
    let coding = CodingRuntime::configured(config, kernels.artifacts()?, service.clone())?;
    tools.set_coding(coding)?;
    tools.shutdown()?;
    drop(tools);
    assert!(ToolRegistry::default()
        .execution_paths(&data, installed)
        .is_err());
    drop(service);
    ToolRegistry::default().execution_paths(&data, installed)?;
    Ok(())
}

#[test]
fn installed_profiles_ignore_inherited_selectors_and_source_profiles_pin_them() -> Result<()> {
    for mode in ["installed", "source"] {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        ensure!(isolated(&root, mode)?.status()?.success());
        assert_eq!(
            root.join("profile/data/execution/execution.sqlite3")
                .exists(),
            mode == "installed"
        );
        assert_eq!(
            root.join("selected/runs.sqlite3").exists(),
            mode == "source"
        );
        assert_eq!(root.join("trees Δ").exists(), mode == "source");
    }
    Ok(())
}

#[test]
fn unsafe_source_selectors_fail_without_silent_fallback() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    for (key, value) in [
        (EXECUTION, PathBuf::from("relative.db")),
        (CODING, tmp.path().join("sub/../traversal")),
        (MANAGED, root.join("selected")),
        (CODING, root.join("selected/runs.sqlite3")),
        (CODING, root.join("selected/runs.sqlite3-wal")),
    ] {
        ensure!(isolated(&root, "invalid")?
            .env(key, value)
            .status()?
            .success());
    }
    assert!(!root
        .join("profile/data/execution/execution.sqlite3")
        .exists());
    Ok(())
}
