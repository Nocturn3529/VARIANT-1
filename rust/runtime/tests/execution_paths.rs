use anyhow::{ensure, Result};
use rusqlite::Connection;
use serde_json::json;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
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

fn python(mode: &str) -> Command {
    let backend = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../backend");
    let mut cmd = Command::new(backend.join(if cfg!(windows) {
        ".venv/Scripts/python.exe"
    } else {
        ".venv/bin/python"
    }));
    cmd.args(["-I","-B","-c",r#"
import os, sys
sys.path.insert(0, sys.argv[1])
from execution_hosts.storage_ownership import StorageOwnership
from execution_hosts import ExecutionOwner, ExecutionRepository
from coding.repository import CodingRepository
from work_fabric.scope import WorkScope
from artifacts import ContentAddressedArtifactStore
mode = sys.argv[2]
try:
    store = StorageOwnership(*(os.environ[k] for k in (
        "VARIANT1_EXECUTION_DB", "VARIANT1_CODING_DB", "VARIANT1_CODING_WORKTREE_ROOT")))
except OSError:
    assert mode == "busy"
else:
    assert mode != "busy"
    db = ExecutionRepository(path=store.execution,artifact_store=ContentAddressedArtifactStore(os.path.abspath("python-cas")))
    coding = CodingRepository(path=store.coding)
    if mode == "seed":
        scope = WorkScope(chat_id="alpha")
        db.create_terminal(terminal_id="legacy",owner=ExecutionOwner("chat","alpha",scope),
            profile="custom",cwd=os.getcwd(),cols=80,rows=24,transport="pipe",capabilities={},
            pid=0,pid_started_at=0,backend_instance_id="legacy")
        coding.upsert_repository(repository_id="repo_a",root=os.getcwd(),git_dir="fixture",common_dir="fixture",
            object_format="sha1", default_branch="main",head_oid="a"*40,branch="main",remotes=[],scope=scope)
        coding.create_worktree_reservation(worktree_id="tree_a",repository_id="repo_a",
            root=os.path.join(store.managed_root,"repo_a","tree_a"),branch="dev",base_ref="main",
            base_oid="a"*40,purpose="coding",scope=scope)
        print("owned",flush=True)
        sys.stdin.readline()
    else:
        row=db.get_terminal("legacy")
        assert row.state=="unknown_effect" and not row.recovery["terminated"]
        assert any(event.event_type=="terminal.fixture" for event in db.list_events())
        assert coding.get_worktree("tree_a").state=="creating"
    store.close()
"#]).arg(backend).arg(mode);
    cmd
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
    let interop = mode == "interop";
    if interop {
        let mut seed = python("seed")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut line = String::new();
        BufReader::new(seed.stdout.take().unwrap()).read_line(&mut line)?;
        assert_eq!(line.trim(), "owned");
        assert!(registry.execution_paths(&data, false).is_err());
        drop(seed.stdin.take());
        ensure!(seed.wait()?.success());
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
    if interop {
        ensure!(python("busy").status()?.success());
        assert_eq!(
            service
                .store()
                .get_for_chat("terminal", "legacy", "alpha")?["state"],
            "unknown_effect"
        );
        service
            .store()
            .record_action("terminal", "legacy", "terminal.fixture", &json!({}))?;
        assert_eq!(
            coding.worktree("tree_a", &json!({"chat_id":"alpha"}))?["state"],
            "creating"
        );
        assert!(coding
            .worktree("tree_a", &json!({"chat_id":"beta"}))
            .is_err());
    }
    tools.set_coding(coding)?;
    tools.shutdown()?;
    drop(tools);
    assert!(ToolRegistry::default()
        .execution_paths(&data, installed)
        .is_err());
    drop(service);
    ToolRegistry::default().execution_paths(&data, installed)?;
    if interop {
        ensure!(python("verify").status()?.success());
    }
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

#[test]
#[ignore = "requires the backend Python environment for cross-language storage ownership"]
fn python_and_rust_hosts_handoff_execution_and_worktree_state_without_replay() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    ensure!(isolated(&root, "interop")?.status()?.success());
    ensure!(isolated(&root, "invalid")?
        .env(MANAGED, root.join("wrong"))
        .status()?
        .success());
    #[cfg(unix)]
    {
        let external = root.join("external");
        fs::create_dir(&external)?;
        std::os::unix::fs::symlink(&external, root.join("trees Δ/repo_a"))?;
        ensure!(isolated(&root, "invalid")?.status()?.success());
        assert_eq!(fs::read_dir(&external)?.count(), 0);
    }
    let db = Connection::open(root.join("selected/coding.sqlite3"))?;
    let state: String = db.query_row(
        "SELECT state FROM coding_worktree WHERE worktree_id='tree_a'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(state, "creating");
    Ok(())
}
