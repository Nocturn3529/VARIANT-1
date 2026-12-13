use anyhow::{bail, ensure, Context, Result};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::Duration,
};
use tokio::{
    sync::{mpsc, watch},
    time::timeout,
};
use variant1_runtime::bridge::Cancellation;
use variant1_runtime::kernel::{
    legacy_runtime, CellRequest, CellResult, KernelConfig, KernelManager, KernelTarget,
};

const PYTHON: &str = r#"import asyncio, json, os, pathlib, sys
from types import SimpleNamespace
sys.path.insert(0,sys.argv[1])
from artifacts.store import ContentAddressedArtifactStore
from kernel_runtime.manager import KernelRuntimeManager, KernelUnavailable
from kernel_runtime.runtime_profile import runtime_profile
from session_runtime import RuntimeIdentity, SessionRuntimeRegistry, SessionRuntimeRepository
root=pathlib.Path(sys.argv[2])
mode=sys.argv[3]
base=root/"data/astb"
if mode in {"hold","contend"}:
    from kernel_runtime.ownership import KernelStorageOwnership
    try:
        owner=KernelStorageOwnership(str(base/"kernels"),str(base/"kernel-cells.sqlite3"),"python-"+mode,restrict=lambda *a,**kw:None)
    except KernelUnavailable:
        if mode=="contend":sys.exit(0)
        raise
    assert mode=="hold"
    print("locked",flush=True)
    sys.stdin.readline()
    owner.close()
    sys.exit(0)
repo=SessionRuntimeRepository(str(base/"astb.sqlite3"))
registry=SessionRuntimeRegistry(repo,identity_factory=lambda chat,new:RuntimeIdentity(catalog_release_id="legacy-release",environment_digest="legacy-environment"))
store=ContentAddressedArtifactStore(str(base/"artifacts"))
catalog=SimpleNamespace(namespace_document=lambda chat,identity,query="":({"schema":"variant1.astb.namespace.v1","capabilities":[],"catalog_release_id":identity.catalog_release_id},{}))
manager=KernelRuntimeManager(registry=registry,broker=SimpleNamespace(max_fanout=8),catalog_service=catalog,
        artifact_store=store,root=str(base/"kernels"),instance_id="python-"+mode,app_root=str(root))

async def execute():
    try:
        registry.ensure_runtime("chat")
        if mode=="pending":
            source=store.put_text("open('should-never-run','w').close()",kind="kernel_cell_source",scope="chat")
            admission=dict(execution_id="lost",chat_id="chat",run_id="run-lost",outer_tool_call_id="call-lost",
                kernel_generation=12,workspace_fingerprint="workspace",workspace_revision=1,started_at=42.0,
                workspace_root_ids=[str(root)],work_scope={"chat_id":"chat","run_id":"run-lost"},
                source_ref=str(source.ref),source_sha256=str(source.sha256),storage_owner=dict(manager._storage_owner.identity))
            manager.cell_ledger.admit(manager.instance_id,admission)
            manager.cell_ledger.admit("foreign",{**admission,"chat_id":"other","kernel_generation":20,"execution_id":"foreign"})
            assert manager.cell_ledger.generation_floor("chat")==12
            assert manager.cell_ledger.generation_floor("other")==20
            return
        if mode=="seed":
            registry.ensure_runtime("other")
            registry.advance_kernel_generation("other",generation_floor=12)
            registry.advance_kernel_generation("chat",generation_floor=4)
            manager.configure_continuity("chat",checkpoint_enabled=True,restore_on_boot=True,configured_by={"actor":"seed"})
            code="value = {'x':41}\nwith open('marker','a') as marker: marker.write('x')\nprint(value['x'])"
        elif mode=="reject":
            from kernel_runtime.manager import KernelAutoRestoreError
            try:
                await manager.execute(chat_id="chat",run_id="run-"+mode,outer_tool_call_id="call-"+mode,
                    code="open('marker','a').write('bad')",workspace_roots=(str(root),))
            except KernelAutoRestoreError as exc:
                assert exc.code=="auto_restore_native_checkpoint_unverified",exc
                return
            raise AssertionError("unverified receipt restored")
        else:
            if mode=="unsigned":
                def unavailable(*args):
                    raise RuntimeError("older Python host")
                manager.cell_ledger.handoff_native_checkpoint=unavailable
            code="assert value['x']==42\nvalue['x'] = 43\nprint(value['x'])"
        result=await manager.execute(chat_id="chat",run_id="run-"+mode,outer_tool_call_id="call-"+mode,code=code,workspace_roots=(str(root),))
        assert result.ok,result.to_dict()
        info={"history":manager.execution_history("chat",labels=True),"profile":runtime_profile().to_dict(),"record":repo.get_runtime("chat").to_dict()}
        (root/(mode+".json")).write_text(json.dumps(info),encoding="utf8")
    finally:
        await manager.shutdown()
asyncio.run(execute())"#;

struct Fixture {
    _scratch: tempfile::TempDir,
    root: PathBuf,
    astb: PathBuf,
    config: KernelConfig,
    backend: PathBuf,
}

impl Fixture {
    fn new() -> Result<Option<Self>> {
        let app = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let backend = app.join("backend");
        if !backend
            .join(if cfg!(windows) {
                ".venv/Scripts/python.exe"
            } else {
                ".venv/bin/python"
            })
            .is_file()
        {
            eprintln!("Skipping legacy integration fixture without the checkout Python");
            return Ok(None);
        }
        let scratch = tempfile::Builder::new()
            .prefix("kernel interop Ω ")
            .tempdir()?;
        let root = scratch.path().canonicalize()?;
        let astb = root.join("data/astb");
        let config = KernelConfig::source(app, &root, "rust")?;
        Ok(Some(Self {
            _scratch: scratch,
            root,
            astb,
            config,
            backend,
        }))
    }

    fn python(&self, mode: &str) -> Command {
        let mut cmd = Command::new(&self.config.command[0]);
        cmd.args(["-I", "-B", "-c", PYTHON])
            .arg(&self.backend)
            .arg(&self.root)
            .arg(mode)
            .current_dir(&self.root)
            .env_clear()
            .envs(
                variant1_execution_hosts::inherited_environment().filter(|(name, _)| {
                    let name = name.to_ascii_uppercase();
                    !name.starts_with("VARIANT1_")
                        && ![
                            "KEY",
                            "TOKEN",
                            "CREDENTIAL",
                            "SECRET",
                            "PASSWORD",
                            "PASSWD",
                            "PROXY",
                        ]
                        .iter()
                        .any(|key| name.contains(key))
                }),
            )
            .env("VARIANT1_DATA_DIR", &self.root)
            .env("VARIANT1_CONFIG", self.root.join("config"))
            .env("VARIANT1_TEST_RUNTIME_ROOT", &self.root)
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .env("PIP_NO_INDEX", "1");
        cmd
    }

    fn run_python(&self, mode: &str) -> Result<Value> {
        let result = self.python(mode).output()?;
        ensure!(
            result.status.success(),
            "Python {mode} failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let path = self.root.join(format!("{mode}.json"));
        Ok(if path.is_file() {
            serde_json::from_slice(&fs::read(path)?)?
        } else {
            Value::Null
        })
    }

    fn open(&self) -> Result<KernelManager> {
        KernelManager::open(self.config.clone())
    }

    fn cell(&self, generation: u64, id: &str, code: &str) -> CellRequest {
        CellRequest {
            chat_id: "chat".into(),
            run_id: format!("run-{id}"),
            outer_tool_call_id: format!("call-{id}"),
            execution_id: id.into(),
            generation,
            cwd: self.root.clone(),
            namespace: json!({"schema":"variant1.astb.namespace.v1","capabilities":[],"catalog_release_id":"legacy-release",
                "session":{"environment_digest":"legacy-environment"}}),
            code: code.into(),
            timeout: Some(Duration::from_secs(20)),
        }
    }
}

async fn run(manager: &KernelManager, cell: CellRequest) -> Result<CellResult> {
    let (_hold, cancel) = watch::channel(false);
    let (tx, _rx) = mpsc::channel(64);
    let handler =
        Arc::new(|_: Value, _: Cancellation| async { bail!("unexpected tool invocation") });
    timeout(
        Duration::from_secs(45),
        manager.execute(cell, handler, cancel, tx),
    )
    .await?
}

#[tokio::test]
async fn real_python_profile_roundtrip_fences_generations_and_preserves_history_without_replay(
) -> Result<()> {
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    let seed = f.run_python("seed")?;
    let database = f.astb.join("astb.sqlite3");
    let original = fs::read(&database)?;
    let cells = f.astb.join("kernel-cells.sqlite3");
    assert!(!Connection::open(&cells)?.table_exists(None, "kernel_generation_watermark")?);
    let manager = f.open()?;
    let runtime = legacy_runtime(&f.astb, "chat")?.context("missing legacy runtime")?;
    assert_eq!(runtime["environment_digest"], "legacy-environment");
    assert_eq!(
        runtime["provider_tool_schema_revision"],
        "ipython.portable.v6"
    );
    assert_eq!(runtime["kernel_generation"], 6);
    assert_eq!(manager.generation("chat")?, 7);
    assert_eq!(manager.generation("other")?, 14);
    assert_eq!(manager.generation("brand-new")?, 1);
    assert_eq!(
        manager.history("chat", 0, 100, None, true)?,
        seed["history"]
    );
    let continuity = manager.continuity_status("chat")?;
    let checkpoint = &continuity["latest_checkpoint"];
    assert_eq!(checkpoint["status"], "captured", "{continuity}");
    assert_eq!(checkpoint["kernel_generation"], 6);
    assert_eq!(continuity["policy"]["effective"]["restore_on_boot"], true);
    let reference = checkpoint["capsule_ref"].as_str().unwrap();
    let other = KernelTarget::new("other", 14, &f.root, f.cell(14, "", "").namespace);
    assert!(manager.inspect_capsule(&other, reference).is_err());
    let original_id = seed["history"]["items"][0]["execution_id"]
        .as_str()
        .unwrap();
    for (run_id, id) in [("unrelated", original_id), ("seed", "different")] {
        let mut request = f.cell(7, run_id, "open('marker','a').write('bad')");
        request.execution_id = id.into();
        assert!(run(&manager, request)
            .await
            .unwrap_err()
            .to_string()
            .contains("already admitted"));
    }
    let native = run(
        &manager,
        f.cell(
            7,
            "native",
            "assert value['x']==41\nvalue['x']+=1\nprint(value['x'])",
        ),
    )
    .await?;
    assert_eq!(native.text.trim(), "42", "{}", native.to_dict());
    assert_eq!(native.to_dict()["runtime_profile"], seed["profile"]);
    assert!(manager.continuity_status("chat")?["legacy_recovery"].is_null());
    let notebook = manager.export_notebook("chat", 0, 100)?;
    let notebook = manager
        .artifacts()?
        .read_bytes_scoped(notebook["artifact_ref"].as_str().unwrap(), "chat")?;
    let notebook: Value = serde_json::from_slice(&notebook)?;
    assert_eq!(notebook["cells"].as_array().unwrap().len(), 2);
    assert!(notebook["cells"][0]["source"]
        .to_string()
        .contains("marker"));
    manager.shutdown().await?;
    assert_eq!(fs::read(&database)?, original);
    let downgrade = f.run_python("downgrade")?;
    assert_eq!(downgrade["record"]["kernel_generation"], 8);
    let manager = f.open()?;
    assert_eq!(manager.generation("chat")?, 9);
    let handoff = manager.continuity_status("chat")?;
    assert_eq!(handoff["latest_checkpoint"]["kernel_generation"], 8);
    assert!(handoff["legacy_recovery"].is_null());
    assert_eq!(
        manager.history("chat", 0, 100, None, true)?,
        downgrade["history"]
    );
    let native = run(&manager, f.cell(9, "reopen", "print(value['x'])")).await?;
    assert_eq!(native.text.trim(), "43", "{}", native.to_dict());
    assert_eq!(fs::read(f.root.join("marker"))?, b"x");
    manager.shutdown().await
}

async fn signed_profile(f: &Fixture) -> Result<Value> {
    f.run_python("seed")?;
    let manager = f.open()?;
    let native = run(
        &manager,
        f.cell(7, "native", "value['x']+=1\nprint(value['x'])"),
    )
    .await?;
    assert_eq!(native.text.trim(), "42");
    let closed = manager.release_idle("chat", 7).await?;
    let checkpoint = closed["checkpoint"].clone();
    assert_eq!(checkpoint["status"], "captured");
    manager.shutdown().await?;
    Ok(checkpoint)
}

#[tokio::test]
async fn unsigned_handoff_cannot_hide_newer_work_or_replace_the_signed_head() -> Result<()> {
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    let signed = signed_profile(&f).await?;
    let python = f.run_python("unsigned")?;
    assert_eq!(python["record"]["kernel_generation"], 8);
    let manager = f.open()?;
    let continuity = manager.continuity_status("chat")?;
    assert_eq!(
        continuity["latest_checkpoint"]["evidence_ref"],
        signed["evidence_ref"]
    );
    let recovery = &continuity["legacy_recovery"];
    assert_eq!(recovery["reason"], "legacy_checkpoint_handoff_missing");
    let candidate = &recovery["recovery_candidate"];
    assert_eq!(candidate["kernel_generation"], 8);
    let reference = candidate["capsule_ref"]
        .as_str()
        .context("missing recovery target")?;
    let bad = run(
        &manager,
        f.cell(9, "blocked", "open('marker','a').write('bad')"),
    )
    .await
    .unwrap_err();
    assert!(
        bad.to_string()
            .contains("legacy_checkpoint_handoff_missing"),
        "{bad}"
    );
    assert_eq!(
        manager.status("chat")?["latest_auto_restore"]["status"],
        "failed"
    );
    assert_eq!(
        manager.history("chat", 0, 100, None, true)?,
        python["history"]
    );
    let target = KernelTarget::new("chat", 10, &f.root, f.cell(10, "", "").namespace);
    let older = signed["previous_recoverable"]["capsule_ref"]
        .as_str()
        .context("missing older capsule")?;
    assert!(manager
        .restore_capsule(target.clone(), older, true)
        .await
        .unwrap_err()
        .to_string()
        .contains("legacy_recovery_generation_mismatch"));
    assert_eq!(manager.generation("chat")?, 10);
    assert_eq!(
        manager.inspect_capsule(&target, reference)?["verified"],
        true
    );
    manager.restore_capsule(target, reference, true).await?;
    let next = run(&manager, f.cell(10, "resumed", "print(value['x'])")).await?;
    assert_eq!(next.text.trim(), "43");
    assert_eq!(fs::read(f.root.join("marker"))?, b"x");
    manager.shutdown().await
}

#[tokio::test]
async fn python_rejects_a_later_unverified_receipt_and_rust_rejects_a_wrong_mac() -> Result<()> {
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    let signed = signed_profile(&f).await?;
    let manager = f.open()?;
    let mut forged = signed.clone();
    forged.as_object_mut().unwrap().remove("evidence_ref");
    forged["boundary"] = "unverified".into();
    let fake = manager
        .artifacts()?
        .put_json(&forged, "kernel_checkpoint_outcome", "chat")?;
    assert_eq!(
        manager.continuity_status("chat")?["latest_checkpoint"]["evidence_ref"],
        signed["evidence_ref"]
    );
    manager.shutdown().await?;
    f.run_python("reject")?;
    let db = Connection::open(f.astb.join("kernel-cells.sqlite3"))?;
    db.execute(
        "INSERT INTO kernel_continuity_evidence(ordinal,chat_id,role,artifact_ref,mac)
        SELECT MAX(ordinal)+1,'chat','kernel_checkpoint_outcome',?,zeroblob(32)
        FROM kernel_continuity_evidence",
        [fake],
    )?;
    drop(db);
    let manager = f.open()?;
    let status = manager.continuity_status("chat")?;
    assert_eq!(status["latest_checkpoint"]["status"], "unavailable");
    assert!(status["legacy_recovery"]["recovery_candidate"].is_null());
    let generation = manager.generation("chat")?;
    let result = run(
        &manager,
        f.cell(generation, "tampered", "open('marker','a').write('bad')"),
    )
    .await;
    assert!(result.is_err());
    assert_eq!(fs::read(f.root.join("marker"))?, b"x");
    manager.shutdown().await
}

#[test]
fn runtime_identity_is_read_only_and_tolerates_sparse_but_not_ineligible_profiles() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let base = dir.path().join("profile");
    assert!(legacy_runtime(&base, "missing")?.is_none());
    assert!(!base.exists());
    fs::create_dir(&base)?;
    let path = base.join("astb.sqlite3");
    assert!(legacy_runtime(&base, "missing")?.is_none());
    assert!(!path.exists());
    let db = Connection::open(&path)?;
    db.execute_batch(
        "CREATE TABLE astb_chat_runtime(
            chat_id TEXT, lifecycle_state TEXT, action_surface TEXT, trust_profile TEXT, selected_category_id TEXT
        );
        INSERT INTO astb_chat_runtime VALUES
         ('a','active','trusted-local.v1','trusted-local.v1','cat'),
         ('b','tombstoned','trusted-local.v1','trusted-local.v1','cat'),
         ('c','active','unrecognized','trusted-local.v1','cat'),
         ('d','active','trusted-local.v1','unrecognized','cat');")?;
    assert_eq!(
        legacy_runtime(&base, "a")?.unwrap()["selected_category_id"],
        "cat"
    );
    assert!(legacy_runtime(&base, "A")?.is_none());
    for id in ["b", "c", "d", "a ", ""] {
        assert!(legacy_runtime(&base, id).is_err());
    }
    db.execute(
        "INSERT INTO astb_chat_runtime SELECT * FROM astb_chat_runtime WHERE chat_id='a'",
        [],
    )?;
    assert!(legacy_runtime(&base, "a").is_err());
    drop(db);
    #[cfg(unix)]
    {
        let target = base.join("elsewhere");
        fs::rename(&path, &target)?;
        std::os::unix::fs::symlink(&target, &path)?;
        assert!(legacy_runtime(&base, "a").is_err());
    }
    Ok(())
}

#[tokio::test]
async fn advancing_legacy_generation_between_selection_and_admission_fences_boot() -> Result<()> {
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    let seed = f.run_python("seed")?;
    let manager = f.open()?;
    assert_eq!(manager.generation("chat")?, 7);
    let db = Connection::open(f.astb.join("astb.sqlite3"))?;
    db.execute(
        "UPDATE astb_chat_runtime SET kernel_generation=9 WHERE chat_id='chat'",
        [],
    )?;
    drop(db);
    let result = run(
        &manager,
        f.cell(7, "race", "open('marker','a').write('bad')"),
    )
    .await
    .unwrap_err();
    assert!(
        result
            .to_string()
            .contains("stale legacy kernel generation"),
        "{result}"
    );
    assert_eq!(
        manager.history("chat", 0, 100, None, true)?,
        seed["history"]
    );
    assert_eq!(fs::read(f.root.join("marker"))?, b"x");
    manager.shutdown().await
}

#[tokio::test]
async fn pending_admissions_preserve_unknown_effects_and_never_assume_foreign_ownership(
) -> Result<()> {
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    f.run_python("pending")?;
    for _ in 0..2 {
        let manager = f.open()?;
        assert_eq!(manager.generation("chat")?, 13);
        assert_eq!(manager.generation("other")?, 21);
        assert_eq!(
            manager.history("other", 0, 10, None, false)?["items"],
            json!([])
        );
        let history = manager.history("chat", 0, 10, None, true)?;
        assert_eq!(history["items"].as_array().unwrap().len(), 1);
        let row = &history["items"][0];
        assert_eq!(row["status"], "unknown_effect");
        assert_eq!(row["error_code"], "kernel_host_interrupted");
        assert_eq!(row["duration_ms"], Value::Null);
        let replay = run(
            &manager,
            f.cell(13, "lost", "open('should-never-run','w').close()"),
        )
        .await
        .unwrap_err();
        assert!(replay.to_string().contains("already admitted"));
        assert!(!f.root.join("should-never-run").exists());
        manager.shutdown().await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_lost_legacy_generation_blocks_live_checkpoint_and_new_cell_admission() -> Result<()> {
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    f.run_python("seed")?;
    let manager = f.open()?;
    let native = run(&manager, f.cell(7, "native", "print(value['x'])")).await?;
    assert_eq!(native.text.trim(), "41");
    let before = manager.continuity_status("chat")?["latest_checkpoint"].clone();
    let db = Connection::open(f.astb.join("astb.sqlite3"))?;
    db.execute(
        "UPDATE astb_chat_runtime SET kernel_generation=8 WHERE chat_id='chat'",
        [],
    )?;
    drop(db);
    assert!(manager.create_capsule("chat", 7).await.is_err());
    assert!(manager.checkpoint("chat", 7, "stale").await.is_err());
    assert!(run(
        &manager,
        f.cell(7, "stale", "open('marker','a').write('bad')")
    )
    .await
    .is_err());
    assert!(manager
        .shutdown()
        .await
        .unwrap_err()
        .to_string()
        .contains("stale legacy kernel generation"));
    let fresh = f.open()?;
    assert_eq!(fresh.generation("chat")?, 9);
    assert_eq!(
        fresh.continuity_status("chat")?["latest_checkpoint"],
        before
    );
    assert_eq!(fs::read(f.root.join("marker"))?, b"x");
    fresh.shutdown().await
}

#[tokio::test]
async fn python_and_rust_cannot_acquire_the_same_kernel_storage_concurrently() -> Result<()> {
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    let mut owner = f
        .python("hold")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut marker = String::new();
    BufReader::new(owner.stdout.take().unwrap()).read_line(&mut marker)?;
    assert_eq!(marker.trim(), "locked");
    assert!(f.open().is_err());
    owner.stdin.take().unwrap().write_all(b"release\n")?;
    assert!(owner.wait()?.success());
    let manager = f.open()?;
    f.run_python("contend")?;
    manager.shutdown().await
}
