use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tempfile::TempDir;
use tokio::{
    sync::{mpsc, watch},
    time::timeout,
};
use variant1_runtime::bridge::{Cancellation, InvokeHandler};
use variant1_runtime::kernel::{
    CellRequest, CellResult, KernelConfig, KernelManager, KernelTarget,
};

const WAIT: Duration = Duration::from_secs(45);
const SEED: &str = r#"leaf = {"count": 7}
items = [leaf,leaf]
mirror = items
binary = b"\x00\xff"
pair = (1,"नमस्ते")
skip = lambda: 1
print("seeded")"#;
const CHECK: &str = r#"assert items is mirror
assert items[0] is items[1] is leaf
assert pair == (1,"नमस्ते") and binary == b"\x00\xff"
assert "skip" not in globals()
print(leaf["count"])"#;

struct Fixture {
    root: TempDir,
    config: KernelConfig,
    cwd: PathBuf,
}

impl Fixture {
    fn new() -> Result<Option<Self>> {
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
            .is_file()
        {
            eprintln!(
                "Skipping live continuity test because the checkout CPython environment is absent"
            );
            return Ok(None);
        }
        let root = tempfile::tempdir()?;
        let config = KernelConfig::source(app, root.path(), "continuity")?;
        let cwd = root.path().join("workspace");
        fs::create_dir(&cwd)?;
        Ok(Some(Self { root, config, cwd }))
    }

    fn open(&self) -> Result<KernelManager> {
        KernelManager::open(self.config.clone())
    }

    fn target(&self, chat: &str, generation: u64) -> KernelTarget {
        KernelTarget::new(chat, generation, &self.cwd, namespace())
    }

    fn request(&self, chat: &str, generation: u64, id: &str, source: &str) -> CellRequest {
        CellRequest {
            chat_id: chat.to_owned(),
            generation,
            run_id: format!("run-{id}"),
            outer_tool_call_id: format!("outer-{id}"),
            execution_id: id.to_owned(),
            cwd: self.cwd.clone(),
            namespace: namespace(),
            code: source.to_owned(),
            timeout: Some(Duration::from_secs(25)),
        }
    }

    async fn run(
        &self,
        manager: &KernelManager,
        chat: &str,
        id: &str,
        source: &str,
    ) -> Result<CellResult> {
        let request = self.request(chat, manager.generation(chat)?, id, source);
        let result = execute(manager, request).await?;
        ensure!(
            result.status == "ok",
            "cell {id} failed: {}",
            result.to_dict()
        );
        Ok(result)
    }
}

fn namespace() -> Value {
    json!({"schema":"variant1.astb.namespace.v1","capabilities":[]})
}

fn reject() -> Arc<dyn InvokeHandler> {
    Arc::new(|_: Value, _: Cancellation| async { bail!("unexpected capability invocation") })
}

async fn execute(manager: &KernelManager, request: CellRequest) -> Result<CellResult> {
    let (_keep, cancel) = watch::channel(false);
    let (progress, _events) = mpsc::channel(64);
    timeout(WAIT, manager.execute(request, reject(), cancel, progress)).await?
}

fn history(manager: &KernelManager, chat: &str) -> Result<Vec<String>> {
    let result = manager.history(chat, 0, 100, None, false)?;
    result["items"]
        .as_array()
        .context("missing history")?
        .iter()
        .map(|item| {
            Ok(item["execution_id"]
                .as_str()
                .context("missing cell identifier")?
                .to_owned())
        })
        .collect()
}

fn enable(manager: &KernelManager, chat: &str) -> Result<()> {
    let status = manager.configure_continuity(
        chat,
        &json!({"restore_on_boot":true,"configured_by":{"principal_actor_id":"operator"}}),
    )?;
    assert_eq!(status["policy"]["effective"]["checkpoint_enabled"], true);
    assert_eq!(status["policy"]["effective"]["restore_on_boot"], true);
    Ok(())
}

fn reference(manifest: &Value) -> Result<&str> {
    manifest["artifact_ref"]
        .as_str()
        .context("missing capsule reference")
}

#[tokio::test]
async fn explicit_capture_and_restore_preserve_identity_and_omit_controls_from_history(
) -> Result<()> {
    let Some(fixture) = Fixture::new()? else {
        return Ok(());
    };
    let manager = fixture.open()?;
    assert_eq!(
        manager.continuity_status("a")?["policy"]["effective"]["checkpoint_enabled"],
        false
    );
    assert_eq!(
        fixture.run(&manager, "a", "seed", SEED).await?.text,
        "seeded"
    );
    let initial = manager.create_capsule("a", 1).await?;
    assert_eq!(
        initial["cell_cursor"],
        json!({"sequence":1,"execution_id":"seed"})
    );
    let values = initial["values"]
        .as_array()
        .context("missing manifest values")?;
    assert!(values
        .iter()
        .any(|v| v["name"] == "mirror" && v["alias_of"] == "items"));
    assert!(initial["excluded_values"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["name"] == "skip" && v["reason"] == "callable"));
    let second = manager.create_capsule("a", 1).await?;
    assert_eq!(second["parent_capsule_ref"], reference(&initial)?);
    assert_eq!(second["incremental"]["reused_values"], values.len());
    let id = reference(&second)?;
    let inspection = manager.inspect_capsule(&fixture.target("a", 1), id)?;
    assert_eq!(inspection["verified"], true);
    assert_eq!(inspection["compatibility"]["verdict"], "compatible");
    fixture
        .run(&manager, "a", "mutate", "leaf['count']=88\nstale=1")
        .await?;
    let restored = manager
        .restore_capsule(fixture.target("a", 1), id, true)
        .await?;
    assert_eq!(restored["capsule_ref"], id);
    assert_eq!(restored["namespace_reinstalled"], true);
    assert!(restored["removed_names"]
        .as_array()
        .unwrap()
        .contains(&json!("stale")));
    assert_eq!(restored["lineage"]["persisted"], true);
    let verified = fixture
        .run(
            &manager,
            "a",
            "verify",
            &format!("assert 'stale' not in globals()\n{CHECK}"),
        )
        .await?;
    assert_eq!(verified.text, "7");
    let checkpoint = manager.checkpoint("a", 1, "model_requested").await?;
    assert_eq!(checkpoint["status"], "captured", "{checkpoint}");
    assert_eq!(history(&manager, "a")?, ["seed", "mutate", "verify"]);
    assert_eq!(
        manager.continuity_status("a")?["latest_checkpoint"],
        checkpoint
    );
    manager.shutdown().await
}

#[tokio::test]
async fn release_restart_and_reopen_restore_checkpoints_without_replaying_user_code() -> Result<()>
{
    let Some(fixture) = Fixture::new()? else {
        return Ok(());
    };
    let manager = fixture.open()?;
    enable(&manager, "a")?;
    let seed=format!("{SEED}\nwith open('effects.txt','a',encoding='utf-8',newline='') as output:\n    output.write('seed\\n')");
    fixture.run(&manager, "a", "seed", &seed).await?;
    let release = manager.release_idle("a", 1).await?;
    assert_eq!(release["status"], "closed", "{release}");
    assert_eq!(release["checkpoint"]["boundary"], "operator_release");
    assert_eq!(release["checkpoint"]["status"], "captured");
    assert_eq!(manager.generation("a")?, 2);
    let after_release = fixture
        .run(
            &manager,
            "a",
            "after-release",
            &format!("{CHECK}\nleaf['count']+=1"),
        )
        .await?;
    assert_eq!(after_release.text, "7");
    let restored = manager.continuity_status("a")?;
    assert_eq!(restored["latest_auto_restore"]["status"], "restored");
    assert_eq!(
        restored["latest_auto_restore"]["checkpoint_evidence_ref"],
        release["checkpoint"]["evidence_ref"]
    );
    let restarted = manager.restart("a", Some(2)).await?;
    assert_eq!(restarted["status"], "closed", "{restarted}");
    assert_eq!(restarted["checkpoint"]["boundary"], "operator_restart");
    assert_eq!(restarted["checkpoint"]["status"], "captured");
    assert_eq!(manager.generation("a")?, 3);
    let after_restart = fixture
        .run(
            &manager,
            "a",
            "after-restart",
            &format!("{CHECK}\nleaf['count']+=1"),
        )
        .await?;
    assert_eq!(after_restart.text, "8");
    manager.shutdown().await?;
    let mut config = fixture.config.clone();
    config.instance_id = "continuity-next".into();
    let reopened = KernelManager::open(config)?;
    let state = reopened.continuity_status("a")?;
    assert_eq!(
        state["latest_checkpoint"]["boundary"], "backend_shutdown",
        "{state}"
    );
    assert_eq!(state["latest_checkpoint"]["status"], "captured");
    assert_eq!(
        state["policy"]["override"]["configured_by"]["principal_actor_id"],
        "operator"
    );
    assert_eq!(reopened.generation("a")?, 4);
    assert_eq!(
        fixture
            .run(&reopened, "a", "after-reopen", CHECK)
            .await?
            .text,
        "9"
    );
    assert_eq!(
        fs::read_to_string(fixture.cwd.join("effects.txt"))?,
        "seed\n"
    );
    assert_eq!(
        history(&reopened, "a")?,
        ["seed", "after-release", "after-restart", "after-reopen"]
    );
    reopened.shutdown().await
}
#[tokio::test]
#[ignore = "requires the checkout CPython and VARIANT1_RUST_TEST_WORKER pointing to a packaged worker"]
async fn source_packaged_source_preserves_pinned_state_and_never_replays_effects() -> Result<()> {
    let fixture = Fixture::new()?.context("missing checkout CPython")?;
    let path = PathBuf::from(
        std::env::var_os("VARIANT1_RUST_TEST_WORKER").context("missing packaged worker")?,
    );
    let mut config = KernelConfig::packaged(&path, fixture.root.path(), "packaged")?;
    config.boot_timeout = Duration::from_secs(40);
    let manager = fixture.open()?;
    enable(&manager, "a")?;
    let code = format!("{SEED}\nwith open('effects','a') as marker: marker.write('s')");
    fixture.run(&manager, "a", "seed", &code).await?;
    manager.shutdown().await?;

    let manager = KernelManager::open(config)?;
    let code = format!(
        "{CHECK}\n{}",
        r#"
import sys, os
from pathlib import Path
assert sys.frozen
assert Path(os.environ['PATH'].split(os.pathsep)[0]).samefile(Path(sys.executable).parent)
assert 'VARIANT1_RUST_TEST_WORKER' not in os.environ
leaf['count'] += 1
with open('effects','a') as marker: marker.write('p')"#
    );
    let packaged = fixture.run(&manager, "a", "packaged", &code).await?;
    assert_eq!(packaged.text.trim(), "7");
    assert_eq!(packaged.generation, 2);
    assert_eq!(
        manager.continuity_status("a")?["latest_auto_restore"]["status"],
        "restored"
    );
    manager.shutdown().await?;

    let manager = fixture.open()?;
    let resumed = fixture
        .run(
            &manager,
            "a",
            "unpacked",
            &format!("{CHECK}\nimport sys\nassert not getattr(sys,'frozen',False)"),
        )
        .await?;
    assert_eq!(resumed.text.trim(), "8");
    assert_eq!(resumed.generation, 3);
    assert_eq!(
        manager.continuity_status("a")?["latest_auto_restore"]["status"],
        "restored"
    );
    assert_eq!(history(&manager, "a")?, ["seed", "packaged", "unpacked"]);
    assert_eq!(fs::read(fixture.cwd.join("effects"))?, b"sp");
    manager.shutdown().await
}

#[tokio::test]
async fn even_portable_values_require_matching_native_bindings_and_interpreter_for_automatic_restore(
) -> Result<()> {
    let Some(fixture) = Fixture::new()? else {
        return Ok(());
    };
    let manager = fixture.open()?;
    for (chat, source) in [
        ("bound", "value=17"),
        (
            "version",
            "import platform\nplatform.python_version = lambda: '3.13.999'\nvalue=17",
        ),
    ] {
        enable(&manager, chat)?;
        fixture
            .run(&manager, chat, &format!("seed-{chat}"), source)
            .await?;
        manager.release_idle(chat, 1).await?;
        let mut request = fixture.request(
            chat,
            2,
            &format!("blocked-{chat}"),
            "open('never','w').close()",
        );
        let reason = if chat == "bound" {
            request.namespace["catalog_release_id"] = "different".into();
            "auto_restore_binding_mismatch"
        } else {
            "auto_restore_interpreter_mismatch"
        };
        let error = execute(&manager, request).await.unwrap_err();
        assert!(format!("{error:#}").contains(reason), "{error:#}");
        assert_eq!(
            manager.continuity_status(chat)?["latest_auto_restore"]["reason"],
            reason
        );
        assert_eq!(history(&manager, chat)?, [format!("seed-{chat}")]);
        assert!(!fixture.cwd.join("never").exists());
    }
    manager.shutdown().await
}

#[tokio::test]
async fn signed_checkpoint_cannot_automatically_roll_back_a_later_cell_after_crash() -> Result<()> {
    let Some(fixture) = Fixture::new()? else {
        return Ok(());
    };
    let manager = fixture.open()?;
    enable(&manager, "a")?;
    fixture.run(&manager, "a", "seed", "saved = 7").await?;
    let release = manager.release_idle("a", 1).await?;
    let checkpoint = &release["checkpoint"];
    let reference = checkpoint["capsule_ref"]
        .as_str()
        .context("missing checkpoint")?;
    let crash = fixture.request(
        "a", 2, "crash",
        "import os\nassert saved == 7\nsaved = 99\nwith open('effect','ab') as f:\n    f.write(b'x')\nos._exit(7)",
    );
    let lost = execute(&manager, crash).await?;
    assert!(lost.retired);
    assert_eq!(lost.status, "unknown_effect");
    assert_eq!(fs::read(fixture.cwd.join("effect"))?, b"x");
    manager.shutdown().await?;
    let manager = fixture.open()?;
    assert_eq!(manager.generation("a")?, 3);
    let next = fixture.request("a", 3, "blocked", "open('never','w').close()");
    let failure = execute(&manager, next).await.unwrap_err();
    assert!(
        format!("{failure:#}").contains("auto_restore_checkpoint_stale"),
        "{failure:#}"
    );
    let status = manager.continuity_status("a")?;
    assert_eq!(status["latest_checkpoint"], *checkpoint);
    assert_eq!(status["latest_auto_restore"]["status"], "failed");
    assert_eq!(
        status["latest_auto_restore"]["reason"],
        "auto_restore_checkpoint_stale"
    );
    assert_eq!(history(&manager, "a")?, ["seed", "crash"]);
    assert!(!fixture.cwd.join("never").exists());
    let db = rusqlite::Connection::open_with_flags(
        fixture.config.root.join("kernel-cells.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let admitted: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM kernel_cell_admission WHERE execution_id='blocked')",
        [],
        |row| row.get(0),
    )?;
    assert!(!admitted);
    drop(db);
    let target = fixture.target("a", manager.generation("a")?);
    manager.restore_capsule(target, reference, true).await?;
    assert_eq!(
        fixture
            .run(&manager, "a", "verify", "print(saved)")
            .await?
            .text,
        "7"
    );
    assert_eq!(history(&manager, "a")?, ["seed", "crash", "verify"]);
    assert_eq!(fs::read(fixture.cwd.join("effect"))?, b"x");
    manager.shutdown().await
}

#[tokio::test]
async fn explicit_restore_wins_over_a_newer_configured_checkpoint() -> Result<()> {
    let Some(fixture) = Fixture::new()? else {
        return Ok(());
    };
    let manager = fixture.open()?;
    enable(&manager, "a")?;
    fixture.run(&manager, "a", "original", SEED).await?;
    let original = manager.create_capsule("a", 1).await?;
    fixture
        .run(&manager, "a", "newer", "leaf['count']=123\nlater=True")
        .await?;
    let closed = manager.restart("a", Some(1)).await?;
    assert_eq!(closed["checkpoint"]["status"], "captured");
    assert_ne!(closed["checkpoint"]["capsule_ref"], reference(&original)?);
    let before = manager.continuity_status("a")?["latest_auto_restore"].clone();
    let restored = manager
        .restore_capsule(fixture.target("a", 2), reference(&original)?, true)
        .await?;
    assert_eq!(restored["kernel_generation"], 2);
    assert_eq!(restored["capsule_ref"], reference(&original)?);
    assert_eq!(
        fixture
            .run(
                &manager,
                "a",
                "verify",
                &format!("assert 'later' not in globals()\n{CHECK}")
            )
            .await?
            .text,
        "7"
    );
    assert_eq!(
        manager.continuity_status("a")?["latest_auto_restore"],
        before
    );
    assert_eq!(history(&manager, "a")?, ["original", "newer", "verify"]);
    manager.shutdown().await
}

#[tokio::test]
async fn wrong_chat_cannot_inspect_restore_or_grant_but_an_authorized_fork_is_independent(
) -> Result<()> {
    let Some(fixture) = Fixture::new()? else {
        return Ok(());
    };
    let manager = fixture.open()?;
    fixture.run(&manager, "source", "source-seed", SEED).await?;
    let original = manager.create_capsule("source", 1).await?;
    let id = reference(&original)?;
    let target = fixture.target("target", 1);
    assert!(manager.inspect_capsule(&target, id).is_err());
    assert!(manager
        .restore_capsule(target.clone(), id, true)
        .await
        .is_err());
    assert!(manager
        .fork_capsule("wrong", target.clone(), id)
        .await
        .is_err());
    assert!(manager
        .fork_capsule("source", fixture.target("source", 1), id)
        .await
        .is_err());
    assert!(manager
        .artifacts()?
        .list_scope("target", 10, "")?
        .is_empty());
    assert_eq!(manager.generation("target")?, 1);
    assert_eq!(manager.status("target")?["pid"], Value::Null);
    assert!(history(&manager, "target")?.is_empty());
    let forked = manager.fork_capsule("source", target.clone(), id).await?;
    assert_eq!(forked["created_capsule"], false);
    assert_eq!(forked["source_runtime_chat_id"], "source");
    assert_eq!(forked["target_runtime_chat_id"], "target");
    assert_eq!(forked["restore"]["capsule_ref"], id);
    assert_eq!(forked["restore"]["lineage"]["persisted"], true);
    assert_eq!(manager.inspect_capsule(&target, id)?["verified"], true);
    assert!(history(&manager, "target")?.is_empty());
    let result = fixture
        .run(
            &manager,
            "target",
            "target-check",
            &format!("{CHECK}\nleaf['count']=100"),
        )
        .await?;
    assert_eq!(result.text, "7");
    let source = fixture
        .run(
            &manager,
            "source",
            "source-check",
            "assert items is mirror\nprint(leaf['count'])",
        )
        .await?;
    assert_eq!(source.text, "7");
    let fresh = manager
        .fork_capsule("target", fixture.target("child", 1), "")
        .await?;
    assert_eq!(fresh["created_capsule"], true);
    assert_ne!(fresh["capsule_ref"], id);
    assert_eq!(
        fixture
            .run(&manager, "child", "child-check", CHECK)
            .await?
            .text,
        "100"
    );
    assert_eq!(
        history(&manager, "source")?,
        ["source-seed", "source-check"]
    );
    assert_eq!(history(&manager, "target")?, ["target-check"]);
    assert_eq!(history(&manager, "child")?, ["child-check"]);
    manager.shutdown().await
}

#[tokio::test]
async fn workspace_sensitive_values_block_automatic_restore_before_cell_admission() -> Result<()> {
    let Some(fixture) = Fixture::new()? else {
        return Ok(());
    };
    let manager = fixture.open()?;
    enable(&manager, "a")?;
    fixture
        .run(
            &manager,
            "a",
            "typed",
            r#"from kernel_runtime.runtime_profile import KernelRuntimeProfile
settings = KernelRuntimeProfile("fixture", 27, "3.13", {})
portable = "text"
assert settings.revision == 27"#,
        )
        .await?;
    let closed = manager.release_idle("a", 1).await?;
    assert_eq!(closed["checkpoint"]["status"], "captured", "{closed}");
    let reference = closed["checkpoint"]["capsule_ref"].as_str().unwrap();
    let other = fixture.root.path().join("separate");
    fs::create_dir(&other)?;
    let inspection =
        manager.inspect_capsule(&KernelTarget::new("a", 2, &other, namespace()), reference)?;
    assert_eq!(
        inspection["compatibility"]["verdict"], "partial",
        "{inspection}"
    );
    assert_eq!(
        inspection["compatibility"]["skipped_names"],
        json!(["settings"])
    );
    let mut request = fixture.request(
        "a",
        2,
        "must-not-run",
        "with open('ran','w') as output:\n    output.write('unexpected')",
    );
    request.cwd = other.clone();
    let error = execute(&manager, request).await.unwrap_err();
    ensure!(
        format!("{error:#}").contains("auto_restore_exact_compatibility_required"),
        "{error:#}"
    );
    assert!(!other.join("ran").exists());
    assert_eq!(history(&manager, "a")?, ["typed"]);
    let status = manager.continuity_status("a")?;
    assert_eq!(status["latest_auto_restore"]["status"], "failed");
    assert_eq!(
        status["latest_auto_restore"]["reason"],
        "auto_restore_exact_compatibility_required"
    );
    assert_eq!(manager.status("a")?["pid"], Value::Null);
    assert_eq!(manager.generation("a")?, 3);
    let recovered = fixture
        .run(&manager, "a", "recovered", "print(settings.revision)")
        .await?;
    assert_eq!(recovered.text, "27");
    manager.shutdown().await
}

#[tokio::test]
async fn stale_and_busy_controls_cannot_mutate_a_live_worker_or_replace_its_receipt() -> Result<()>
{
    let Some(fixture) = Fixture::new()? else {
        return Ok(());
    };
    let manager = fixture.open()?;
    fixture.run(&manager, "source", "fork-seed", SEED).await?;
    fixture.run(&manager, "a", "seed", SEED).await?;
    let receipt = manager.checkpoint("a", 1, "explicit").await?;
    let reference = receipt["capsule_ref"]
        .as_str()
        .context("checkpoint failed")?;
    let request = fixture.request(
        "a",
        1,
        "long-running",
        "import asyncio\nleaf['count']=12\nprint('busy',flush=True)\nawait asyncio.sleep(45)",
    );
    let (_keep, cancel) = watch::channel(false);
    let (tx, mut rx) = mpsc::channel(8);
    let active = manager.clone();
    let execution =
        tokio::spawn(async move { active.execute(request, reject(), cancel, tx).await });
    timeout(WAIT, async {
        while let Some(event) = rx.recv().await {
            if event["type"] == "stdout" {
                return Ok(());
            }
        }
        bail!("worker did not report execution")
    })
    .await??;
    for (generation, denied) in [(2, "stale kernel generation"), (1, "kernel_busy")] {
        let checks = timeout(Duration::from_secs(3), async {
            [
                manager.create_capsule("a", generation).await,
                manager.checkpoint("a", generation, "delayed").await,
                manager
                    .restore_capsule(fixture.target("a", generation), reference, true)
                    .await,
                manager
                    .fork_capsule("source", fixture.target("a", generation), "")
                    .await,
            ]
        })
        .await?;
        for result in checks {
            assert_eq!(result.unwrap_err().to_string(), denied);
        }
    }
    assert!(manager.continuity_status("source")?["latest_capsule"].is_null());
    assert_eq!(
        manager.continuity_status("a")?["latest_checkpoint"],
        receipt
    );
    assert_eq!(
        manager.interrupt("a", Some(1), "steer")?["status"],
        "requested"
    );
    let interrupted = timeout(WAIT, execution).await???;
    assert_eq!(interrupted.status, "cancelled");
    assert_eq!(
        fixture
            .run(&manager, "a", "continued", "print(leaf['count'])")
            .await?
            .text,
        "12"
    );
    let other = fixture.root.path().join("unrelated");
    fs::create_dir(&other)?;
    let mismatched = KernelTarget::new("a", 1, &other, namespace());
    assert!(manager
        .fork_capsule("source", mismatched.clone(), "")
        .await
        .is_err());
    assert!(manager.continuity_status("source")?["latest_capsule"].is_null());
    assert!(manager
        .restore_capsule(mismatched, reference, true)
        .await
        .is_err());
    assert_eq!(
        manager.continuity_status("a")?["latest_checkpoint"],
        receipt
    );
    assert_eq!(
        history(&manager, "a")?,
        ["seed", "long-running", "continued"]
    );
    manager.shutdown().await
}
#[tokio::test]
async fn corrupt_checkpoint_bytes_block_explicit_and_automatic_restore_before_model_code(
) -> Result<()> {
    let Some(fixture) = Fixture::new()? else {
        return Ok(());
    };
    let manager = fixture.open()?;
    enable(&manager, "a")?;
    fixture
        .run(&manager, "a", "seed", "payload = b'owned bytes'")
        .await?;
    let closed = manager.release_idle("a", 1).await?;
    let id = closed["checkpoint"]["capsule_ref"]
        .as_str()
        .context("missing checkpoint")?;
    let target = fixture.target("a", 2);
    let inspection = manager.inspect_capsule(&target, id)?;
    let saved = inspection["manifest"]["values"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == "payload")
        .unwrap();
    let hash = saved["sha256"].as_str().unwrap();
    let blob = fixture
        .config
        .root
        .join("artifacts")
        .join(&hash[..2])
        .join(&hash[2..4])
        .join(hash);
    assert_eq!(fs::read(&blob)?, b"owned bytes");
    fs::write(&blob, b"wrong bytes")?;
    assert!(manager.inspect_capsule(&target, id).is_err());
    assert!(manager.restore_capsule(target, id, true).await.is_err());
    assert_eq!(manager.generation("a")?, 2);
    let request = fixture.request(
        "a",
        2,
        "corrupt-blocked",
        "with open('forbidden','w') as output:\n    output.write('unexpected')",
    );
    assert!(execute(&manager, request).await.is_err());
    assert_eq!(manager.generation("a")?, 3);
    assert_eq!(manager.status("a")?["pid"], Value::Null);
    assert_eq!(
        manager.continuity_status("a")?["latest_auto_restore"]["status"],
        "failed"
    );
    assert!(!fixture.cwd.join("forbidden").exists());
    assert_eq!(history(&manager, "a")?, ["seed"]);
    let db = rusqlite::Connection::open_with_flags(
        fixture.config.root.join("kernel-cells.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let admitted: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM kernel_cell_admission WHERE execution_id='corrupt-blocked')",
        [],
        |row| row.get(0),
    )?;
    assert!(!admitted);
    drop(db);
    manager.shutdown().await
}

#[tokio::test]
async fn failed_checkpoint_receipt_keeps_worker_alive_and_operator_retry_is_recoverable(
) -> Result<()> {
    let Some(fixture) = Fixture::new()? else {
        return Ok(());
    };
    let manager = fixture.open()?;
    enable(&manager, "a")?;
    let initial = fixture
        .run(&manager, "a", "seed", "marker='before'")
        .await?;
    let prior = manager.checkpoint("a", 1, "explicit").await?;
    fixture
        .run(&manager, "a", "changed", "marker='after'")
        .await?;
    let db = rusqlite::Connection::open(fixture.config.root.join("kernel-cells.sqlite3"))?;
    db.execute_batch("CREATE TRIGGER fail_receipt BEFORE INSERT ON kernel_continuity_evidence WHEN NEW.role='kernel_checkpoint_outcome'
        BEGIN SELECT RAISE(ABORT,'injected checkpoint write failure'); END;")?;
    let refused = manager.restart("a", Some(1)).await?;
    assert_eq!(refused["status"], "checkpoint_failed", "{refused}");
    assert_eq!(
        refused["checkpoint"]["reason"],
        "checkpoint_receipt_write_failed"
    );
    assert_eq!(manager.status("a")?["pid"], initial.pid);
    assert_eq!(manager.generation("a")?, 1);
    let latest = manager.continuity_status("a")?;
    assert_eq!(
        latest["latest_checkpoint"]["reason"],
        "checkpoint_receipt_missing"
    );
    assert_eq!(
        latest["latest_recoverable_checkpoint"]["evidence_ref"],
        prior["evidence_ref"]
    );
    assert_ne!(
        latest["latest_capsule"]["capsule_ref"],
        prior["capsule_ref"]
    );
    assert_eq!(
        fixture
            .run(&manager, "a", "still-live", "print(marker)")
            .await?
            .text,
        "after"
    );
    db.execute_batch("DROP TRIGGER fail_receipt;")?;
    drop(db);
    let retry = manager.release_idle("a", 1).await?;
    assert_eq!(retry["status"], "closed");
    assert_eq!(retry["checkpoint"]["status"], "captured");
    assert_eq!(
        fixture
            .run(&manager, "a", "verified", "print(marker)")
            .await?
            .text,
        "after"
    );
    assert_eq!(
        history(&manager, "a")?,
        ["seed", "changed", "still-live", "verified"]
    );
    manager.shutdown().await
}

#[tokio::test]
async fn disabled_defaults_and_disabled_override_do_not_resurrect_an_older_checkpoint() -> Result<()>
{
    let Some(fixture) = Fixture::new()? else {
        return Ok(());
    };
    let manager = fixture.open()?;
    let absent = manager.checkpoint("a", 1, "explicit").await?;
    assert_eq!(absent["reason"], "kernel_not_live");
    assert_eq!(absent["kernel_generation"], 0);
    assert!(history(&manager, "a")?.is_empty());
    fixture
        .run(&manager, "a", "seed", "token='initial'")
        .await?;
    let forced = manager.checkpoint("a", 1, "explicit").await?;
    assert_eq!(forced["status"], "captured");
    let skipped = manager.release_idle("a", 1).await?;
    assert_eq!(skipped["checkpoint"]["reason"], "policy_disabled");
    enable(&manager, "a")?;
    let manual = fixture
        .run(&manager, "a", "after-skip", "print('token' in globals())")
        .await?;
    assert_eq!(manual.text, "False");
    let state = manager.continuity_status("a")?;
    assert_eq!(state["latest_auto_restore"]["reason"], "checkpoint_skipped");
    assert_eq!(
        state["latest_recoverable_checkpoint"]["capsule_ref"],
        forced["capsule_ref"]
    );
    let disabled = manager.configure_continuity("a", &json!({"checkpoint_enabled":false}))?;
    assert_eq!(disabled["policy"]["effective"]["restore_on_boot"], false);
    let closed = manager.restart("a", Some(2)).await?;
    assert_eq!(closed["checkpoint"]["reason"], "policy_disabled");
    assert!(manager.checkpoint("a", 2, "stale").await.is_err());
    assert_eq!(
        manager.continuity_status("a")?["latest_checkpoint"],
        closed["checkpoint"]
    );
    manager.shutdown().await
}
#[tokio::test]
async fn stale_fork_cannot_move_the_source_capsule_pointer_before_target_admission() -> Result<()> {
    let Some(fixture) = Fixture::new()? else {
        return Ok(());
    };
    let manager = fixture.open()?;
    fixture.run(&manager, "source", "seed", SEED).await?;
    let before = manager.continuity_status("source")?;
    assert!(before["latest_capsule"].is_null());
    let next = manager.generation("target")?;
    let stale = manager
        .fork_capsule("source", fixture.target("target", next + 1), "")
        .await;
    assert!(stale.is_err());
    let after = manager.continuity_status("source")?;
    assert_eq!(after["latest_capsule"], before["latest_capsule"]);
    assert!(manager.artifacts()?.list_scope("target", 5, "")?.is_empty());
    manager.shutdown().await
}
#[tokio::test]
async fn an_oversize_value_blocks_release_without_dropping_uncheckpointed_state() -> Result<()> {
    let Some(fixture) = Fixture::new()? else {
        return Ok(());
    };
    let manager = fixture.open()?;
    enable(&manager, "a")?;
    let first = fixture
        .run(
            &manager,
            "a",
            "large",
            "oversize = bytes(8 * 1024 * 1024 + 1)\nretained = 123",
        )
        .await?;
    let denied = manager.release_idle("a", 1).await?;
    assert_eq!(denied["status"], "checkpoint_failed", "{denied}");
    assert_eq!(denied["checkpoint"]["status"], "failed");
    assert_eq!(denied["checkpoint"]["reason"], "capsule_value_too_large");
    assert_eq!(manager.status("a")?["pid"], first.pid);
    assert_eq!(manager.generation("a")?, 1);
    let cleaned = fixture
        .run(
            &manager,
            "a",
            "clean",
            "assert len(oversize) == 8388609\ndel oversize\nprint(retained)",
        )
        .await?;
    assert_eq!(cleaned.text, "123");
    let closed = manager.release_idle("a", 1).await?;
    assert_eq!(closed["status"], "closed");
    assert_eq!(
        fixture
            .run(&manager, "a", "recovered", "print(retained)")
            .await?
            .text,
        "123"
    );
    manager.shutdown().await
}
