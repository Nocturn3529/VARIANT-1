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
use variant1_runtime::broker::{ToolRegistry, ToolRuntime};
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
store=ContentAddressedArtifactStore(str(base/"artifacts"))
host=SimpleNamespace(version=json.loads((pathlib.Path(sys.argv[1]).parent/"package.json").read_text(encoding="utf8"))["version"])
if mode=="real-host":
    from runtime_profiles import identity_for_profile
    from session_catalog.profiles import ACTION_SURFACE
    from session_catalog.catalog import COVERED_BROKER_HANDLER_NAMES
    from session_catalog.service import CatalogService
    from session_catalog.mutation import MUTATION_HANDLER
    from capability_broker import CapabilityBroker
    from tools import ToolRegistry
    tools=ToolRegistry()
    registry=SessionRuntimeRegistry(repo,identity_factory=lambda chat,new:identity_for_profile(host,catalog,ACTION_SURFACE))
    broker=CapabilityBroker(registry=tools,runtime_registry=registry,
        enabled_resolver=lambda:{"read_file",MUTATION_HANDLER,"remote_handle_dispatch",*COVERED_BROKER_HANDLER_NAMES},
        artifact_store=store)
    catalog=CatalogService(database_path=str(base/"astb.sqlite3"),artifact_store=store,registry=tools,
        broker=broker,runtime_registry=registry,enabled_resolver=broker.enabled_resolver,mutation_allowed=lambda:True)
else:
    environment="legacy-environment"
    if mode=="interactive":
        from runtime_profiles import environment_digest
        environment=environment_digest(host)
    elif mode=="rebased":
        from session_catalog.service import environment_digest
        environment=environment_digest(app_version=host.version,catalog_release_id="legacy-release")
    registry=SessionRuntimeRegistry(repo,identity_factory=lambda chat,new:RuntimeIdentity(catalog_release_id="legacy-release",environment_digest=environment))
    catalog=SimpleNamespace(namespace_document=lambda chat,identity,query="":({"schema":"variant1.astb.namespace.v1","capabilities":[],"catalog_release_id":identity.catalog_release_id},{}))
    broker=SimpleNamespace(max_fanout=8)
manager=KernelRuntimeManager(registry=registry,broker=broker,catalog_service=catalog,
        artifact_store=store,root=str(base/"kernels"),instance_id="python-"+mode,app_root=str(root))

async def execute():
    try:
        registry.ensure_runtime("chat")
        if mode.startswith("policy-"):
            from kernel_runtime.capsules import KernelCheckpointPolicy
            from kernel_runtime.contracts import KernelContinuityError
            manager.checkpoint_policy=KernelCheckpointPolicy(enabled=True,restore_on_boot=True)
            actor={"name":"Python Ω","mode":mode}
            before=manager.continuity_status("chat")["policy"]
            if mode=="policy-enable":
                manager.configure_continuity("chat",restore_on_boot=True,configured_by=actor)
            elif mode=="policy-disable":
                for chat in ("chat","other"):
                    manager.configure_continuity(chat,checkpoint_enabled=False,configured_by=actor)
            elif mode=="policy-inherit":
                manager.configure_continuity("chat",inherit_defaults=True,configured_by=actor)
            elif mode=="policy-unsigned":
                doc=dict(before["override"],runtime_chat_id="other",revision=999,
                    policy_id="unsigned",checkpoint_enabled=True,restore_on_boot=True)
                del doc["evidence_ref"]
                store.put_json(doc,kind="kernel_continuity_policy",scope="other")
            elif mode in {"policy-fail","policy-stale"}:
                if mode=="policy-stale":
                    await manager.shutdown()
                try:
                    manager.configure_continuity("chat",checkpoint_enabled=False,configured_by=actor)
                except KernelContinuityError as exc:
                    assert exc.code=="continuity_policy_persistence_failed",exc
                else:
                    raise AssertionError("unverified continuity handoff accepted")
            else:
                assert mode=="policy-read",mode
            assert not manager._leases
            assert manager.cell_ledger.generation_floor("chat")==0
            assert manager.cell_ledger.generation_floor("other")==0
            info={chat:manager.continuity_status(chat)["policy"] for chat in ("chat","other")}
            info["before"]=before
            (root/(mode+".json")).write_text(json.dumps(info),encoding="utf8")
            return
        if mode=="tombstoned":
            assert manager.cell_ledger.generation_floor("other")==0
            try:
                await manager.execute(chat_id="chat",run_id="after",outer_tool_call_id="no-reuse",
                    code="open('should-never-run','w').close()",workspace_roots=(str(root),))
            except RuntimeError as exc:
                assert "kernel chat tombstoned" in str(exc),exc
                return
            raise AssertionError("a retired runtime was admitted")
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
        if mode in {"seed","interactive","rebased","real-host","handoff-ignored","handoff-proof"}:
            registry.ensure_runtime("other")
            registry.advance_kernel_generation("other",generation_floor=12)
            registry.advance_kernel_generation("chat",generation_floor=4)
            manager.configure_continuity("chat",checkpoint_enabled=True,restore_on_boot=True,configured_by={"actor":"seed"})
            code="value = {'x':41}\nwith open('marker','a') as marker: marker.write('x')\nprint(value['x'])"
        elif mode=="python-next":
            code="assert value['x']==41\nvalue['x']+=1\nprint(value['x'])"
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
        if mode in {"handoff-ignored","handoff-proof"}:
            ledger=manager.cell_ledger
            if mode=="handoff-proof":
                sign=ledger.handoff_native_checkpoint
                def prove(owner,instance,head,chat,generation,sequence,execution,attempt,outcome):
                    from dataclasses import replace
                    assert head.watermark==0
                    for args in (
                        (instance+"-old",head,chat,generation,sequence,execution),
                        (instance,replace(head,established=0),chat,generation,sequence,execution),
                        (instance,head,"other",generation,sequence,execution),
                        (instance,head,chat,generation+1,sequence,execution),
                        (instance,head,chat,generation,sequence+1,execution),
                        (instance,head,chat,generation,sequence,execution+"-old"),
                    ):
                        try:
                            sign(owner,*args,attempt,outcome)
                        except RuntimeError:
                            pass
                        else:
                            raise AssertionError("stale handoff accepted")
                    sign(owner,instance,head,chat,generation,sequence,execution,attempt,outcome)
                ledger.handoff_native_checkpoint=prove
            checkpoint=await manager.checkpoint("chat",reason="handoff-check")
            assert checkpoint["status"]=="captured",checkpoint
            if mode=="handoff-proof":
                assert "native_handoff" not in checkpoint,checkpoint
                ledger.handoff_native_checkpoint=sign
            else:
                assert checkpoint["native_handoff"]["status"]=="failed",checkpoint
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
async fn unchanged_python_policy_survives_authority_establishment_and_rollback() -> Result<()> {
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    let prior = f.run_python("policy-enable")?;
    let cells = f.astb.join("kernel-cells.sqlite3");
    assert!(!Connection::open(&cells)?.table_exists(None, "kernel_capsule_authority")?);
    let manager = f.open()?;
    let status = manager.continuity_status("chat")?;
    assert_eq!(status["policy"]["defaults"]["checkpoint_enabled"], false);
    assert_eq!(status["policy"]["effective"]["restore_on_boot"], true);
    assert_eq!(status["policy"]["override"], prior["chat"]["override"]);
    manager.shutdown().await?;
    let rolled_back = f.run_python("policy-read")?;
    assert_eq!(rolled_back["chat"], prior["chat"]);
    let count: u64 = Connection::open(cells)?.query_row(
        "SELECT COUNT(*) FROM kernel_continuity_evidence WHERE role='kernel_continuity_policy'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(count, 0);
    Ok(())
}

#[tokio::test]
async fn policy_disable_and_inheritance_roundtrip_before_any_cell_or_generation() -> Result<()> {
    let Some(mut f) = Fixture::new()? else {
        return Ok(());
    };
    f.config.checkpoint_enabled = true;
    f.config.restore_on_boot = true;
    let manager = f.open()?;
    let seeded = manager.configure_continuity("chat", &json!({"restore_on_boot":true}))?;
    manager.shutdown().await?;
    let disabled = f.run_python("policy-disable")?;
    assert_eq!(disabled["before"], seeded["policy"]);
    assert_eq!(disabled["chat"]["override"]["revision"], 2);
    assert_eq!(disabled["other"]["override"]["revision"], 1);
    let manager = f.open()?;
    for chat in ["chat", "other"] {
        let status = manager.continuity_status(chat)?;
        assert_eq!(status["policy"], disabled[chat]);
        assert_eq!(
            status["policy"]["override"]["configured_by"]["name"],
            "Python Ω"
        );
        assert_eq!(status["policy"]["effective"]["checkpoint_enabled"], false);
        assert_eq!(status["policy"]["effective"]["restore_on_boot"], false);
    }
    manager.shutdown().await?;
    let inherited = f.run_python("policy-inherit")?;
    assert_eq!(inherited["before"], disabled["chat"]);
    let manager = f.open()?;
    let policy = &manager.continuity_status("chat")?["policy"];
    assert_eq!(policy, &inherited["chat"]);
    assert_eq!(policy["override"]["revision"], 3);
    assert_eq!(policy["override"]["mode"], "inherit");
    assert_eq!(policy["effective"]["restore_on_boot"], true);
    assert_eq!(
        manager.continuity_status("other")?["policy"],
        disabled["other"]
    );
    manager.shutdown().await
}

#[tokio::test]
async fn refused_or_interrupted_policy_handoffs_cannot_enable_restore_or_replace_signed_evidence(
) -> Result<()> {
    let Some(mut f) = Fixture::new()? else {
        return Ok(());
    };
    f.config.checkpoint_enabled = true;
    f.config.restore_on_boot = true;
    let manager = f.open()?;
    let seeded = manager.configure_continuity("chat", &json!({"restore_on_boot":true}))?;
    manager.shutdown().await?;
    assert_eq!(f.run_python("policy-stale")?["chat"], seeded["policy"]);
    let unsigned = f.run_python("policy-unsigned")?;
    assert_eq!(
        unsigned["other"]["override"]["reason"],
        "continuity_policy_unverified_change"
    );
    assert_eq!(unsigned["other"]["effective"]["restore_on_boot"], false);
    let cells = f.astb.join("kernel-cells.sqlite3");
    Connection::open(&cells)?.execute_batch(
        "CREATE TRIGGER ignore_policy BEFORE INSERT ON kernel_continuity_evidence
        WHEN NEW.role='kernel_continuity_policy' BEGIN SELECT RAISE(IGNORE); END;",
    )?;
    let interrupted = f.run_python("policy-fail")?;
    assert_eq!(interrupted["before"], seeded["policy"]);
    let blocked = &interrupted["chat"];
    assert_eq!(
        blocked["override"]["reason"],
        "continuity_policy_unverified_change"
    );
    assert_eq!(
        blocked["override"]["evidence_ref"],
        seeded["policy"]["override"]["evidence_ref"]
    );
    assert_eq!(blocked["override"]["revision"], 1);
    assert_eq!(blocked["effective"]["checkpoint_enabled"], false);
    assert_eq!(blocked["effective"]["restore_on_boot"], false);
    Connection::open(&cells)?.execute_batch("DROP TRIGGER ignore_policy")?;
    let manager = f.open()?;
    assert_eq!(&manager.continuity_status("chat")?["policy"], blocked);
    assert_eq!(
        manager.continuity_status("other")?["policy"],
        unsigned["other"]
    );
    manager.shutdown().await?;
    let repaired = f.run_python("policy-disable")?;
    assert_eq!(repaired["chat"]["override"]["revision"], 2);
    assert_eq!(repaired["other"]["override"]["revision"], 1);
    let manager = f.open()?;
    assert_eq!(
        manager.continuity_status("chat")?["policy"],
        repaired["chat"]
    );
    assert_eq!(
        manager.continuity_status("other")?["policy"],
        repaired["other"]
    );
    manager.shutdown().await
}

#[tokio::test]
async fn another_chats_authority_accepts_proven_python_checkpoints_before_native_boot() -> Result<()>
{
    for seed_before_native in [false, true] {
        let Some(f) = Fixture::new()? else {
            return Ok(());
        };
        if seed_before_native {
            f.run_python("seed")?;
        }
        let manager = f.open()?;
        assert!(manager.continuity_status("other")?["latest_checkpoint"].is_null());
        manager.shutdown().await?;
        if !seed_before_native {
            f.run_python("handoff-proof")?;
        }
        let previous = f.run_python("python-next")?;
        assert_eq!(previous["record"]["kernel_generation"], 7);
        let db = Connection::open(f.astb.join("kernel-cells.sqlite3"))?;
        let count = |sql| db.query_row(sql, [], |r| r.get::<_, u64>(0));
        assert_eq!(
            count("SELECT count(*) FROM kernel_generation_watermark")?,
            0
        );
        assert_eq!(
            count("SELECT count(*) FROM kernel_continuity_evidence WHERE chat_id='other'")?,
            0
        );
        assert_eq!(
            count(
                "SELECT count(*) FROM kernel_continuity_evidence WHERE chat_id='chat'
            AND role IN ('kernel_checkpoint_attempt','kernel_checkpoint_outcome')"
            )?,
            if seed_before_native { 2 } else { 6 }
        );
        drop(db);
        let manager = f.open()?;
        let continuity = manager.continuity_status("chat")?;
        let latest = &continuity["latest_checkpoint"];
        assert_eq!(latest["status"], "captured", "{continuity}");
        assert_eq!(latest["kernel_generation"], 7);
        assert_eq!(latest["previous_recoverable"]["kernel_generation"], 6);
        assert!(continuity["legacy_recovery"].is_null());
        assert_eq!(
            manager.history("chat", 0, 100, None, true)?,
            previous["history"]
        );
        let cell = run(&manager, f.cell(8, "restored", "print(value['x'])")).await?;
        assert_eq!(cell.text.trim(), "42");
        assert_eq!(fs::read(f.root.join("marker"))?, b"x");
        manager.shutdown().await?;
    }
    Ok(())
}

#[tokio::test]
async fn dropped_handoff_member_rolls_back_the_pair_and_requires_manual_recovery() -> Result<()> {
    for role in ["kernel_checkpoint_attempt", "kernel_checkpoint_outcome"] {
        let Some(f) = Fixture::new()? else {
            return Ok(());
        };
        let manager = f.open()?;
        manager.continuity_status("other")?;
        manager.shutdown().await?;
        let path = f.astb.join("kernel-cells.sqlite3");
        Connection::open(&path)?.execute_batch(&format!(
            "CREATE TRIGGER drop_one BEFORE INSERT ON kernel_continuity_evidence
             WHEN NEW.role='{role}' BEGIN SELECT RAISE(IGNORE); END;"
        ))?;
        f.run_python("handoff-ignored")?;
        let db = Connection::open(&path)?;
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM kernel_continuity_evidence
            WHERE role IN ('kernel_checkpoint_attempt','kernel_checkpoint_outcome')",
                [],
                |r| r.get::<_, u64>(0)
            )?,
            0
        );
        db.execute_batch("DROP TRIGGER drop_one;")?;
        drop(db);
        let manager = f.open()?;
        let status = manager.continuity_status("chat")?;
        assert!(status["latest_checkpoint"].is_null());
        assert_eq!(
            status["legacy_recovery"]["reason"],
            "legacy_checkpoint_handoff_missing"
        );
        assert_eq!(
            status["legacy_recovery"]["recovery_candidate"]["kernel_generation"],
            6
        );
        manager.shutdown().await?;
        f.run_python("reject")?;
        assert_eq!(fs::read(f.root.join("marker"))?, b"x");
    }
    Ok(())
}

#[tokio::test]
async fn python_checks_the_signed_head_before_the_chats_first_native_boot() -> Result<()> {
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    let manager = f.open()?;
    manager.continuity_status("other")?;
    manager.shutdown().await?;
    f.run_python("seed")?;
    let manager = f.open()?;
    let signed = manager.continuity_status("chat")?["latest_checkpoint"].clone();
    assert_eq!(signed["status"], "captured");
    let mut unsigned = signed.clone();
    unsigned.as_object_mut().unwrap().remove("evidence_ref");
    unsigned["boundary"] = "unsigned".into();
    manager
        .artifacts()?
        .put_json(&unsigned, "kernel_checkpoint_outcome", "chat")?;
    manager.shutdown().await?;
    f.run_python("reject")?;
    assert_eq!(fs::read(f.root.join("marker"))?, b"x");
    let manager = f.open()?;
    assert_eq!(
        manager.continuity_status("chat")?["latest_checkpoint"]["evidence_ref"],
        signed["evidence_ref"]
    );
    manager.shutdown().await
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

#[tokio::test]
async fn canonical_python_digests_require_the_exact_release_and_never_override_an_explicit_pin(
) -> Result<()> {
    for mode in ["interactive", "rebased"] {
        let Some(f) = Fixture::new()? else {
            return Ok(());
        };
        let seed = f.run_python(mode)?;
        let manager = f.open()?;
        assert_eq!(
            seed["record"]["environment_digest"].as_str().unwrap().len(),
            64
        );
        let bad = f.cell(7, "wrong-pin", "open('marker','a').write('bad')");
        let error = run(&manager, bad).await.unwrap_err();
        assert!(
            format!("{error:#}").contains("legacy_checkpoint_environment_mismatch"),
            "{error:#}"
        );
        assert_eq!(
            manager.history("chat", 0, 100, None, true)?,
            seed["history"]
        );
        let mut request = f.cell(manager.generation("chat")?, "matched", "print(value['x'])");
        request.namespace["session"] = json!({});
        let first = run(&manager, request).await?;
        assert_eq!(first.text.trim(), "41", "{}", first.to_dict());
        manager.shutdown().await?;
        let manager = f.open()?;
        let mut request = f.cell(
            manager.generation("chat")?,
            "native-reopen",
            "print(value['x'])",
        );
        request.namespace["session"] = json!({});
        let reopened = run(&manager, request).await?;
        assert_eq!(reopened.text.trim(), "41", "{}", reopened.to_dict());
        assert_eq!(fs::read(f.root.join("marker"))?, b"x");
        manager.shutdown().await?;
    }
    Ok(())
}

#[tokio::test]
async fn real_host_catalog_transition_requires_explicit_scoped_recovery_before_user_code(
) -> Result<()> {
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    let seed = f.run_python("real-host")?;
    let manager = f.open()?;
    let tools = ToolRuntime::with_registry(&f.root, "rust", &manager, ToolRegistry::default())?;
    let status = tools.catalog_status("chat")?;
    assert_eq!(status["rebase_required"], true);
    assert_eq!(
        status["catalog_release_id"],
        seed["record"]["catalog_release_id"]
    );
    assert!(tools.select("chat", "build").is_err());
    assert_eq!(fs::read(f.root.join("marker"))?, b"x");
    let generation = manager.generation("chat")?;
    assert_eq!(status["control_generation"], generation);
    let changed = tools.catalog_rebase(
        "chat",
        generation,
        status["catalog_release_id"].as_str().unwrap(),
        status["mount_revision"].as_u64().unwrap(),
        status["current_catalog_release_id"].as_str().unwrap(),
    )?;
    assert_eq!(changed["changed"], true);
    assert!(tools.catalog_status("chat")?["selected_category_id"].is_null());
    tools.select("chat", "build")?;
    let mut blocked = f.cell(7, "blocked", "open('marker','a').write('bad')");
    let handler = tools.prepare(&mut blocked, "build")?;
    assert_ne!(
        blocked.namespace["catalog_release_id"],
        seed["record"]["catalog_release_id"]
    );
    let (_hold, cancel) = watch::channel(false);
    let (tx, _events) = mpsc::channel(64);
    let error = timeout(
        Duration::from_secs(45),
        manager.execute(blocked, handler, cancel, tx),
    )
    .await?
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("legacy_checkpoint_catalog_mismatch"),
        "{error:#}"
    );
    let state = manager.continuity_status("chat")?;
    let outcome = &state["latest_auto_restore"];
    assert_eq!(
        outcome["checkpoint_evidence_ref"],
        state["latest_checkpoint"]["evidence_ref"]
    );
    let candidate = &outcome["legacy_recovery"]["recovery_candidate"];
    assert_eq!(
        candidate["capsule_ref"], state["latest_checkpoint"]["capsule_ref"],
        "{state}"
    );
    assert_eq!(
        manager.history("chat", 0, 100, None, true)?,
        seed["history"]
    );
    assert_eq!(fs::read(f.root.join("marker"))?, b"x");
    let target = tools.capsule_target("chat", &f.root, &json!({}))?;
    let reference = candidate["capsule_ref"]
        .as_str()
        .context("missing recovery candidate")?;
    let restored = manager.restore_capsule(target, reference, true).await?;
    assert_eq!(restored["capsule_ref"], reference);
    let mut resumed = f.cell(manager.generation("chat")?, "resumed", "print(value['x'])");
    let handler = tools.prepare(&mut resumed, "build")?;
    let (_hold, cancel) = watch::channel(false);
    let (tx, _events) = mpsc::channel(64);
    let result = timeout(
        Duration::from_secs(45),
        manager.execute(resumed, handler, cancel, tx),
    )
    .await??;
    assert_eq!(result.text.trim(), "41", "{}", result.to_dict());
    assert_eq!(fs::read(f.root.join("marker"))?, b"x");
    manager.shutdown().await?;
    tools.shutdown()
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
async fn session_runtime_exposes_only_valid_budgets_and_nonempty_state() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let config = KernelConfig::packaged(&std::env::current_exe()?, temp.path(), "budget")?;
    let manager = KernelManager::open(config.clone())?;
    let path = config.root.join("astb.sqlite3");
    assert_eq!(manager.session_runtime("chat")?, json!({}));
    assert!(!path.exists());
    let db = Connection::open(path)?;
    db.execute_batch(
        "CREATE TABLE astb_chat_runtime(
            chat_id TEXT, lifecycle_state TEXT, action_surface TEXT, trust_profile TEXT,
            continuation_state TEXT, mutation_authority_actor TEXT
        );
        INSERT INTO astb_chat_runtime VALUES
         ('chat','active','trusted-local.v1','trusted-local.v1','','private');",
    )?;
    assert_eq!(
        manager.session_runtime("chat")?,
        json!({"budget_limits":{},"budget_used":{}})
    );
    db.execute_batch(
        "ALTER TABLE astb_chat_runtime ADD COLUMN budget_limits_json TEXT NOT NULL DEFAULT '{}';
         ALTER TABLE astb_chat_runtime ADD COLUMN budget_used_json TEXT NOT NULL DEFAULT '{}';
         UPDATE astb_chat_runtime SET continuation_state='waiting', budget_used_json=json_object('calls',2),
          budget_limits_json=json_object('time',32.5,'cost',0);"
    )?;
    assert_eq!(
        manager.session_runtime("chat")?,
        json!({
            "continuation_state":"waiting", "budget_limits":{"time":32.5,"cost":0}, "budget_used":{"calls":2}
        })
    );
    assert_eq!(manager.session_runtime("other")?, json!({}));
    for input in [
        "[]",
        "null",
        "{",
        r#"{"calls":false}"#,
        r#"{"calls":"42"}"#,
        r#"{"calls":1e999}"#,
        r#"{"":2}"#,
        r#"{"bad\nkey":1}"#,
        &json!({("x".repeat(129)): 1}).to_string(),
    ] {
        db.execute("UPDATE astb_chat_runtime SET budget_used_json=?1", [input])?;
        assert!(manager.session_runtime("chat").is_err(), "{input}");
        assert_eq!(manager.history_head("chat")?, 0);
    }
    db.execute(
        "UPDATE astb_chat_runtime SET budget_used_json='{}',budget_limits_json='false'",
        [],
    )?;
    assert!(manager.session_runtime("chat").is_err());
    manager.shutdown().await
}

#[tokio::test]
async fn pending_and_complete_tombstones_prevent_python_downgrade_and_recover_after_restart(
) -> Result<()> {
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    let manager = f.open()?;
    let path = f.astb.join("kernel-cells.sqlite3");
    let db = Connection::open(&path)?;
    db.execute_batch(
        "CREATE TRIGGER unavailable_completion BEFORE UPDATE ON kernel_chat_tombstone
         BEGIN SELECT RAISE(ABORT,'completion unavailable'); END;",
    )?;
    assert!(!manager.is_tombstoned("chat")?);
    assert!(manager.tombstone_chat("chat").await.is_err());
    assert!(manager.is_tombstoned("chat")?);
    assert!(manager.generation("chat").is_err());
    assert!(manager
        .configure_continuity("chat", &json!({"restore_on_boot":true}))
        .is_err());
    assert_eq!(manager.generation("other")?, 1);
    let pending: bool = db.query_row(
        "SELECT completed_at IS NULL FROM kernel_chat_tombstone WHERE chat_id='chat'",
        [],
        |r| r.get(0),
    )?;
    assert!(pending);
    db.execute_batch("DROP TRIGGER unavailable_completion")?;
    drop(db);
    manager.shutdown().await?;
    f.run_python("tombstoned")?;
    let manager = f.open()?;
    assert!(manager.generation("chat").is_err());
    let first = manager.tombstone_chat("chat").await?;
    assert_eq!(first["status"], "tombstoned");
    assert_eq!(first, manager.tombstone_chat("chat").await?);
    assert!(manager.history_head("chat").is_err());
    assert!(manager.session_runtime("chat").is_err());
    assert!(!manager.is_tombstoned("Chat")?);
    assert!(manager.tombstone_chat("chat ").await.is_err());
    let db = Connection::open(&path)?;
    let complete: bool = db.query_row(
        "SELECT completed_at IS NOT NULL FROM kernel_chat_tombstone WHERE chat_id='chat'",
        [],
        |r| r.get(0),
    )?;
    assert!(complete);
    assert!(db
        .execute("DELETE FROM kernel_chat_tombstone WHERE chat_id='chat'", [])
        .is_err());
    assert!(db
        .execute("UPDATE kernel_chat_tombstone SET completed_at=NULL", [])
        .is_err());
    drop(db);
    manager.shutdown().await?;
    f.run_python("tombstoned")?;
    assert!(!f.root.join("should-never-run").exists());
    let manager = f.open()?;
    assert_eq!(manager.tombstone_chat("chat").await?, first);
    assert!(manager.generation("chat").is_err());
    assert_eq!(manager.generation("other")?, 1);
    manager.shutdown().await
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

#[tokio::test]
async fn cold_history_is_scoped_to_committed_rows_and_pinned_to_the_requested_cursor() -> Result<()>
{
    let temp = tempfile::tempdir()?;
    let config = KernelConfig::packaged(&std::env::current_exe()?, temp.path(), "read-only")?;
    let cells = config.root.join("kernel-cells.sqlite3");
    let manager = KernelManager::open(config.clone())?;
    let db = Connection::open(cells)?;
    let store = |chat: &str, id: &str, scope: &str, source: &str, hash: &str| -> Result<u64> {
        db.execute(
            "INSERT INTO kernel_cell_ledger(
                execution_id,chat_id,run_id,outer_tool_call_id,kernel_generation,workspace_revision,
                workspace_fingerprint,workspace_root_ids_json,work_scope_json,source_ref,source_sha256,
                result_ref,result_sha256,status,execution_count,started_at,completed_at,duration_ms,error_code,created_at
            ) VALUES (?1,?2,'run','outer',3,4,'workspace','[]',json_object('chat_id',?3),
                       ?4,?5,'','','ok',1,1.0,2.0,1000.0,'',3.0)", rusqlite::params![id,chat,scope,source,hash])?;
        Ok(db.last_insert_rowid() as u64)
    };
    let commit = |chat: &str, id: &str| store(chat, id, chat, "", "");
    assert_eq!(manager.history_head("a")?, 0);
    let first = commit("a", "a1")?;
    let child = commit("childchat_test", "child")?;
    let boundary = commit("a", "a2")?;
    assert_eq!(manager.history_head("a")?, boundary);
    assert_eq!(manager.history_head("childchat_test")?, child);
    db.execute(
        "INSERT INTO kernel_cell_admission VALUES ('pending','unverified',?1,4.0)",
        [json!({"execution_id":"pending","chat_id":"a","kernel_generation":4}).to_string()],
    )?;
    manager.shutdown().await?;
    let manager = KernelManager::open(config.clone())?;
    assert_eq!(manager.history_head("a")?, boundary);
    let page = manager.history_through("a", 0, 1, None, false, Some(boundary))?;
    assert_eq!(page["next_sequence"], first);
    assert_eq!(page["through_sequence"], boundary);
    assert_eq!(page["items"][0]["execution_id"], "a1");
    assert!(page["items"][0].get("label").is_none());
    let later = commit("a", "a3")?;
    let page = manager.history_through("a", first, 10, None, true, Some(boundary))?;
    assert_eq!(page["next_sequence"], boundary);
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["items"][0]["execution_id"], "a2");
    assert_eq!(page["items"][0]["label"], "");
    assert_eq!(manager.history_head("a")?, later);
    let default = manager.history("a", 0, 0, None, false)?;
    assert_eq!(default["limit"], 100);
    assert_eq!(default["items"].as_array().unwrap().len(), 3);
    let empty = manager.history_through("a", boundary, 10, None, false, Some(boundary))?;
    assert_eq!(empty["items"], json!([]));
    assert_eq!(empty["next_sequence"], boundary);
    let tail = manager.history_through("a", later, 100, Some(1), false, Some(boundary))?;
    assert_eq!(tail["items"][0]["execution_id"], "a2");
    assert_eq!(
        manager.history("a", boundary, 100, None, false)?["next_sequence"],
        later
    );
    assert_eq!(
        manager.history_through("a", u64::MAX, 1, None, false, Some(u64::MAX))?["items"],
        json!([])
    );
    assert_eq!(manager.history_head("A")?, 0);
    let source = manager
        .artifacts()?
        .put_text("first line", "kernel_cell_source", "a")?;
    let hash = source.rsplit('/').next().unwrap();
    store("a", "incorrect-digest", "a", &source, "wrong")?;
    store("a", "correct-digest", "a", &source, hash)?;
    store("b", "no-grant", "b", &source, hash)?;
    store("c", "foreign-scope", "a", &source, hash)?;
    let labels = manager.history("a", later, 50, None, true)?;
    assert_eq!(labels["items"][0]["label"], "");
    assert_eq!(labels["items"][1]["label"], "first line");
    assert_eq!(
        manager.history("b", 0, 10, None, true)?["items"][0]["label"],
        ""
    );
    assert!(manager.history("c", 0, 10, None, false).is_err());
    for invalid in ["", "a ", "childchat_", "childchat_bad/scope"] {
        assert!(manager.history_head(invalid).is_err());
        assert!(manager
            .history_through(invalid, 0, 1, None, false, None)
            .is_err());
    }
    assert!(!config.root.join("astb.sqlite3").exists());
    let boots: i64 = db.query_row(
        "SELECT COUNT(*) FROM kernel_generation_watermark",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(boots, 0);
    manager.shutdown().await
}
