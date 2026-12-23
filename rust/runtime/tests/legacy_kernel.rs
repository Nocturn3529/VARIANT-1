use anyhow::{bail, ensure, Context, Result};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    sync::{mpsc, watch},
    time::timeout,
};
use variant1_kernel_supervisor::bridge::canonicalize;
use variant1_runtime::artifacts::ArtifactStore;
use variant1_runtime::bridge::Cancellation;
use variant1_runtime::broker::{ToolRegistry, ToolRuntime};
use variant1_runtime::kernel::{
    legacy_runtime, CellRequest, CellResult, KernelConfig, KernelManager, KernelTarget,
};

struct Fixture {
    _scratch: tempfile::TempDir,
    root: PathBuf,
    astb: PathBuf,
    config: KernelConfig,
}

impl Fixture {
    fn new() -> Result<Option<Self>> {
        let app = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let worker_root = app.join("worker");
        if !worker_root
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
        }))
    }

    fn cells(&self) -> Result<Connection> {
        fs::create_dir_all(&self.astb)?;
        let db = Connection::open(self.astb.join("kernel-cells.sqlite3"))?;
        db.execute_batch(include_str!("fixtures/legacy/kernel_cells.sql"))?;
        Ok(db)
    }

    fn pending(&self) -> Result<()> {
        let db = self.cells()?;
        let store = ArtifactStore::open(self.astb.join("artifacts"))?;
        let source = store.put_text(
            "open('should-never-run','w').close()",
            "kernel_cell_source",
            "chat",
        )?;
        let owner = json!({"schema":"variant1.kernel-owner.v1","state":"released","instance_id":"old","created_at":1,"released_at":2});
        fs::write(self.astb.join("kernels.owner.lock"), format!("\0{owner}"))?;
        for (instance, chat, generation, id) in [
            ("old", "chat", 12, "lost"),
            ("foreign", "other", 20, "foreign"),
        ] {
            let payload = json!({"execution_id":id,"chat_id":chat,"run_id":"run-lost","outer_tool_call_id":"call-lost",
                "kernel_generation":generation,"workspace_fingerprint":"workspace","workspace_revision":1,"started_at":42.0,
                "workspace_root_ids":[self.root],"work_scope":{"chat_id":"chat","run_id":"run-lost"},
                "source_ref":source,"source_sha256":source.rsplit('/').next().unwrap(),"storage_owner":owner});
            db.execute(
                "INSERT INTO kernel_cell_admission VALUES(?,?,?,42)",
                params![id, instance, payload.to_string()],
            )?;
        }
        Ok(())
    }

    fn seed(&self, mode: &str) -> Result<Value> {
        let cells = self.cells()?;
        let db = Connection::open(self.astb.join("astb.sqlite3"))?;
        db.execute_batch(include_str!("fixtures/legacy/kernel_runtime.sql"))?;
        let mut data: Value = serde_json::from_str(include_str!("fixtures/legacy/kernel.json"))?;
        let identity = self.bind_checkpoint(&mut data["kernel_capsule_manifest"])?;
        let env = match mode {
            "interactive" | "rebased" => self.environment(mode, &identity)?,
            "seed" => "legacy-environment".into(),
            _ => bail!("unknown synthetic profile"),
        };
        db.execute(
            "UPDATE astb_chat_runtime SET environment_digest=? WHERE chat_id='chat'",
            [&env],
        )?;
        drop(db);
        data["record"] = legacy_runtime(&self.astb, "chat")?.unwrap();
        let store = ArtifactStore::open(self.astb.join("artifacts"))?;
        let scope = "chat";
        let code = data["kernel_cell_source"].as_str().unwrap();
        let source = store.put_text(code, "kernel_cell_source", scope)?;
        let output = store.put_json(
            &data["kernel_output_evidence"],
            "kernel_output_evidence",
            scope,
        )?;
        assert_eq!(data["kernel_cell_result"]["output_evidence"]["ref"], output);
        let result = store.put_json(&data["kernel_cell_result"], "kernel_cell_result", scope)?;
        let row = &mut data["history"]["items"][0];
        assert_eq!(row["source_ref"], source);
        assert_eq!(row["result_ref"], result);
        row["workspace_root_ids"] = json!([self.root]);
        cells.execute(
            "INSERT INTO kernel_cell_ledger VALUES(
            1,?,'chat','run-seed','call-seed',6,0,?,?,?,?,?,?,?,'ok',1,?,?,?,'',1)",
            params![
                row["execution_id"].as_str().unwrap(),
                row["workspace_fingerprint"].as_str().unwrap(),
                row["workspace_root_ids"].to_string(),
                row["work_scope"].to_string(),
                source,
                row["source_sha256"].as_str().unwrap(),
                result,
                row["result_sha256"].as_str().unwrap(),
                row["started_at"].as_f64().unwrap(),
                row["completed_at"].as_f64().unwrap(),
                row["duration_ms"].as_f64().unwrap()
            ],
        )?;
        fs::write(self.root.join("marker"), "x")?;
        store.put_json(
            &data["kernel_continuity_policy"],
            "kernel_continuity_policy",
            scope,
        )?;
        let value = store.put_json(&data["kernel_capsule_value"], "kernel_capsule_value", scope)?;
        let manifest = &mut data["kernel_capsule_manifest"];
        assert_eq!(manifest["values"][0]["artifact_ref"], value);
        manifest["environment_digest"] = env.into();
        let capsule = store.put_json(manifest, "kernel_capsule_manifest", scope)?;
        for role in [
            "kernel_capsule_pointer",
            "kernel_checkpoint_attempt",
            "kernel_checkpoint_outcome",
        ] {
            data[role]["capsule_ref"] = capsule.clone().into();
            let reference = store.put_json(&data[role], role, scope)?;
            if role == "kernel_checkpoint_attempt" {
                data["kernel_checkpoint_outcome"]["attempt_ref"] = reference.into();
            }
        }
        Ok(data)
    }

    fn bind_checkpoint(&self, manifest: &mut Value) -> Result<String> {
        // The sample was captured on Darwin arm64. Model a same-machine upgrade
        // using the local worker's platform and the disposable workspace.
        let python = std::process::Command::new(&self.config.command[0])
            .current_dir(&self.root)
            .env_clear()
            .envs(
                ["SYSTEMROOT", "WINDIR", "PATH", "TMPDIR", "TEMP", "TMP"]
                    .into_iter()
                    .filter_map(|k| std::env::var_os(k).map(|v| (k, v))),
            )
            .env("HOME", &self.root)
            .env("USERPROFILE", &self.root)
            .args([
                "-IBS",
                "-c",
                r#"
import json, os, platform, sys
info = dict(system=platform.system(), release=platform.release(), machine=platform.machine(),
            python_executable_name=os.path.basename(sys.executable))
python = dict(implementation=platform.python_implementation(), version=platform.python_version(),
              major_minor=f"{sys.version_info.major}.{sys.version_info.minor}")
identity = "\0".join((info["system"], info["machine"], str(sys.version_info[:3])))
print(json.dumps([python, info, identity]))
"#,
            ])
            .output()?;
        ensure!(python.status.success(), "worker identity unavailable");
        let (interpreter, platform, identity): (Value, Value, String) =
            serde_json::from_slice(&python.stdout)?;
        manifest["workspace_digest"] = Self::digest(json!({
            "schema":"variant1.kernel-workspace-context.v1","roots":[self.root]
        }))?
        .into();
        manifest["python_digest"] = Self::digest(interpreter.clone())?.into();
        manifest["python"] = interpreter;
        manifest["platform_digest"] = Self::digest(platform.clone())?.into();
        manifest["platform"] = platform;
        Ok(identity)
    }

    fn environment(&self, mode: &str, identity: &str) -> Result<String> {
        let package: Value = serde_json::from_str(include_str!("../../../package.json"))?;
        let app = package["version"].as_str().unwrap();
        let input = if mode == "interactive" {
            format!("{identity}\0{app}")
        } else {
            format!("{app}\0legacy-release\0worker.ipython.v2")
        };
        Ok(format!("{:x}", Sha256::digest(input)))
    }

    fn digest(mut value: Value) -> Result<String> {
        canonicalize(&mut value)?;
        Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(&value)?)))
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
async fn legacy_policy_import_survives_authority_establishment_without_rewriting_history(
) -> Result<()> {
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    let cells = f.cells()?;
    assert!(!cells.table_exists(None, "kernel_capsule_authority")?);
    drop(cells);
    let store = ArtifactStore::open(f.astb.join("artifacts"))?;
    let data: Value = serde_json::from_str(include_str!("fixtures/legacy/kernel.json"))?;
    let original = &data["kernel_continuity_policy"];
    let reference = store.put_json(original, "kernel_continuity_policy", "chat")?;
    drop(store);
    for _ in 0..2 {
        let manager = f.open()?;
        let policy = manager.continuity_status("chat")?["policy"].take();
        assert_eq!(policy["defaults"]["checkpoint_enabled"], false);
        assert_eq!(policy["effective"]["restore_on_boot"], true);
        let mut saved = policy["override"].clone();
        assert_eq!(
            saved.as_object_mut().unwrap().remove("evidence_ref"),
            Some(reference.clone().into())
        );
        assert_eq!(saved, *original);
        manager.shutdown().await?;
    }
    let count: u64 = f.cells()?.query_row(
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
    let manager = f.open()?;
    assert_eq!(
        manager.continuity_status("chat")?["policy"],
        seeded["policy"]
    );
    let options = json!({"checkpoint_enabled":false,"configured_by":{"name":"review Ω"}});
    let mut disabled = json!({});
    for (chat, revision) in [("chat", 2), ("other", 1)] {
        let state = manager.configure_continuity(chat, &options)?;
        assert_eq!(state["policy"]["override"]["revision"], revision);
        disabled[chat] = state["policy"].clone();
    }
    manager.shutdown().await?;
    let manager = f.open()?;
    for chat in ["chat", "other"] {
        let policy = manager.continuity_status(chat)?["policy"].take();
        assert_eq!(policy, disabled[chat]);
        assert_eq!(policy["override"]["configured_by"]["name"], "review Ω");
        assert_eq!(policy["effective"]["checkpoint_enabled"], false);
        assert_eq!(policy["effective"]["restore_on_boot"], false);
    }
    let inherited = manager.configure_continuity("chat", &json!({"inherit_defaults":true}))?;
    manager.shutdown().await?;
    let manager = f.open()?;
    let policy = &manager.continuity_status("chat")?["policy"];
    assert_eq!(policy, &inherited["policy"]);
    assert_eq!(policy["override"]["revision"], 3);
    assert_eq!(policy["override"]["mode"], "inherit");
    assert_eq!(policy["effective"]["restore_on_boot"], true);
    assert_eq!(
        manager.continuity_status("other")?["policy"],
        disabled["other"]
    );
    assert_eq!(
        f.cells()?.query_row(
            "SELECT count(*) FROM kernel_generation_watermark",
            [],
            |r| r.get::<_, u32>(0)
        )?,
        0
    );
    manager.shutdown().await
}

#[tokio::test]
async fn interrupted_or_unverified_policy_changes_never_enable_restore() -> Result<()> {
    let Some(mut f) = Fixture::new()? else {
        return Ok(());
    };
    f.config.checkpoint_enabled = true;
    f.config.restore_on_boot = true;
    let manager = f.open()?;
    let seeded = manager.configure_continuity("chat", &json!({"restore_on_boot":true}))?;
    manager.shutdown().await?;
    assert!(manager
        .configure_continuity("chat", &json!({"checkpoint_enabled":false}))
        .is_err());
    let manager = f.open()?;
    let mut other = seeded["policy"]["override"].clone();
    other.as_object_mut().unwrap().remove("evidence_ref");
    other["runtime_chat_id"] = "other".into();
    other["revision"] = 999.into();
    manager
        .artifacts()?
        .put_json(&other, "kernel_continuity_policy", "other")?;
    let db = Connection::open(f.astb.join("kernel-cells.sqlite3"))?;
    db.execute_batch(
        "CREATE TRIGGER ignore_policy BEFORE INSERT ON kernel_continuity_evidence
        WHEN NEW.role='kernel_continuity_policy' BEGIN SELECT RAISE(IGNORE); END;",
    )?;
    let disabled = json!({"checkpoint_enabled":false});
    assert!(manager.configure_continuity("chat", &disabled).is_err());
    let blocked = manager.continuity_status("chat")?["policy"].take();
    assert_eq!(blocked["override"]["revision"], 1);
    assert_eq!(
        blocked["override"]["evidence_ref"],
        seeded["policy"]["override"]["evidence_ref"]
    );
    db.execute_batch("DROP TRIGGER ignore_policy")?;
    drop(db);
    manager.shutdown().await?;
    let manager = f.open()?;
    assert_eq!(manager.continuity_status("chat")?["policy"], blocked);
    for (chat, revision) in [("chat", 2), ("other", 1)] {
        let state = manager.continuity_status(chat)?["policy"].take();
        assert_eq!(
            state["override"]["reason"],
            "continuity_policy_unverified_change"
        );
        assert_eq!(state["effective"]["restore_on_boot"], false);
        assert_eq!(state["effective"]["checkpoint_enabled"], false);
        assert!(manager.configure_continuity(chat, &disabled).is_err());
        let review = manager.continuity_for_review(chat, "local-test")?;
        let reset = &review["policy"]["recovery"];
        let generation = reset["generation"].as_u64().context("missing generation")?;
        let prior = reset["expected_revision"]
            .as_u64()
            .context("missing revision")?;
        let proof = reset["proof"].as_str().context("missing local review")?;
        assert!(manager
            .reset_unverified_continuity(chat, "other-owner", generation, prior, proof)
            .is_err());
        let repaired =
            manager.reset_unverified_continuity(chat, "local-test", generation, prior, proof)?;
        assert_eq!(repaired["policy"]["effective"]["restore_on_boot"], false);
        assert_eq!(repaired["policy"]["override"]["revision"], revision);
    }
    manager.shutdown().await
}

#[tokio::test]
async fn late_legacy_checkpoint_requires_manual_recovery_after_authority_establishment(
) -> Result<()> {
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    let manager = f.open()?;
    manager.continuity_status("other")?;
    manager.shutdown().await?;
    f.seed("seed")?;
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
    assert_eq!(fs::read(f.root.join("marker"))?, b"x");
    manager.shutdown().await
}

#[tokio::test]
async fn a_newer_unverified_record_does_not_supersede_an_imported_checkpoint() -> Result<()> {
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    f.seed("seed")?;
    let manager = f.open()?;
    let previous = manager.continuity_status("chat")?["latest_checkpoint"].take();
    assert_eq!(previous["status"], "captured");
    let mut unsigned = previous.clone();
    unsigned.as_object_mut().unwrap().remove("evidence_ref");
    unsigned["boundary"] = "unverified".into();
    manager
        .artifacts()?
        .put_json(&unsigned, "kernel_checkpoint_outcome", "chat")?;
    manager.shutdown().await?;
    let manager = f.open()?;
    assert_eq!(
        manager.continuity_status("chat")?["latest_checkpoint"],
        previous
    );
    assert_eq!(fs::read(f.root.join("marker"))?, b"x");
    manager.shutdown().await
}

#[tokio::test]
async fn an_unrelated_chat_does_not_claim_or_consume_an_existing_checkpoint() -> Result<()> {
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    let previous = f.seed("seed")?;
    let manager = f.open()?;
    assert!(manager.continuity_status("other")?["latest_checkpoint"].is_null());
    manager.shutdown().await?;
    let db = Connection::open(f.astb.join("kernel-cells.sqlite3"))?;
    for table in ["kernel_generation_watermark", "kernel_continuity_evidence"] {
        assert_eq!(
            db.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r
                .get::<_, u32>(0))?,
            0
        );
    }
    drop(db);
    let manager = f.open()?;
    let status = manager.continuity_status("chat")?;
    assert_eq!(status["latest_checkpoint"]["kernel_generation"], 6);
    assert!(status["legacy_recovery"].is_null());
    assert_eq!(
        manager.history("chat", 0, 100, None, true)?,
        previous["history"]
    );
    let cell = run(&manager, f.cell(7, "restored", "print(value['x'])")).await?;
    assert_eq!(cell.text.trim(), "41");
    assert_eq!(fs::read(f.root.join("marker"))?, b"x");
    manager.shutdown().await
}

fn append_legacy_checkpoint(f: &Fixture) -> Result<()> {
    let db = Connection::open(f.astb.join("astb.sqlite3"))?;
    db.execute(
        "UPDATE astb_chat_runtime SET kernel_generation=8 WHERE chat_id='chat'",
        [],
    )?;
    drop(db);
    let cells = f.cells()?;
    let store = ArtifactStore::open(f.astb.join("artifacts"))?;
    let source = store.put_text("value['x'] = 43", "kernel_cell_source", "chat")?;
    cells.execute("INSERT INTO kernel_cell_ledger(
        execution_id,chat_id,run_id,outer_tool_call_id,kernel_generation,workspace_revision,
        workspace_fingerprint,workspace_root_ids_json,work_scope_json,source_ref,source_sha256,
        result_ref,result_sha256,status,execution_count,started_at,completed_at,duration_ms,error_code,created_at
    ) VALUES('later','chat','late-run','late-call',8,0,'workspace',?,json_object('chat_id','chat'),
        ?,?,'','','ok',1,3.0,4.0,1000.0,'',4.0)",params![json!([f.root]).to_string(),source,source.rsplit('/').next().unwrap()])?;
    let mut data: Value = serde_json::from_str(include_str!("fixtures/legacy/kernel.json"))?;
    let value = store.put_json(&json!({"x":43}), "kernel_capsule_value", "chat")?;
    let manifest = &mut data["kernel_capsule_manifest"];
    manifest["kernel_generation"] = 8.into();
    manifest["cell_cursor"] = json!({"sequence":cells.last_insert_rowid(),"execution_id":"later"});
    manifest["capsule_id"] = "capsule_later".into();
    f.bind_checkpoint(manifest)?;
    manifest["artifact_refs"] = json!([value]);
    manifest["values"][0]["artifact_ref"] = value.clone().into();
    manifest["values"][0]["sha256"] = value.rsplit('/').next().unwrap().into();
    let capsule = store.put_json(manifest, "kernel_capsule_manifest", "chat")?;
    for role in ["kernel_checkpoint_attempt", "kernel_checkpoint_outcome"] {
        data[role]["kernel_generation"] = 8.into();
        data[role]["capsule_ref"] = capsule.clone().into();
        let reference = store.put_json(&data[role], role, "chat")?;
        if role == "kernel_checkpoint_attempt" {
            data["kernel_checkpoint_outcome"]["attempt_ref"] = reference.into();
        }
    }
    Ok(())
}

#[tokio::test]
async fn unsigned_handoff_cannot_hide_newer_work_or_replace_the_signed_head() -> Result<()> {
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    let signed = signed_profile(&f).await?;
    append_legacy_checkpoint(&f)?;
    let manager = f.open()?;
    let before = manager.history("chat", 0, 100, None, true)?;
    assert_eq!(before["items"][2]["execution_id"], "later");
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
    assert_eq!(manager.history("chat", 0, 100, None, true)?, before);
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
async fn legacy_profile_roundtrip_fences_generations_and_preserves_history_without_replay(
) -> Result<()> {
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    let seed = f.seed("seed")?;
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
    let manager = f.open()?;
    let carried = run(
        &manager,
        f.cell(8, "continue", "assert value['x']==42\nvalue['x']=43"),
    )
    .await?;
    assert_eq!(carried.to_dict()["status"], "ok");
    let history = manager.history("chat", 0, 100, None, true)?;
    manager.shutdown().await?;
    let manager = f.open()?;
    assert_eq!(manager.generation("chat")?, 9);
    let handoff = manager.continuity_status("chat")?;
    assert_eq!(handoff["latest_checkpoint"]["kernel_generation"], 8);
    assert!(handoff["legacy_recovery"].is_null());
    assert_eq!(manager.history("chat", 0, 100, None, true)?, history);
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
        let seed = f.seed(mode)?;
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
    let seed = f.seed("seed")?;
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
    f.seed("seed")?;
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
async fn later_unverified_receipts_do_not_replace_signed_heads_and_invalid_macs_block_restore(
) -> Result<()> {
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
async fn pending_and_complete_tombstones_prevent_execution_and_recover_after_restart() -> Result<()>
{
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
    let retired = f.open()?;
    assert!(run(
        &retired,
        f.cell(1, "no-reuse", "open('should-never-run','w').close()")
    )
    .await
    .is_err());
    retired.shutdown().await?;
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
    let retired = f.open()?;
    assert!(run(
        &retired,
        f.cell(1, "no-reuse", "open('should-never-run','w').close()")
    )
    .await
    .is_err());
    retired.shutdown().await?;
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
    let seed = f.seed("seed")?;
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
    f.pending()?;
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
    f.seed("seed")?;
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
async fn existing_and_native_owners_exclude_concurrent_kernel_writers() -> Result<()> {
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    fs::create_dir_all(&f.astb)?;
    for name in ["kernel-cells.sqlite3.owner.lock", "kernels.owner.lock"] {
        let owner = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(f.astb.join(name))?;
        owner.try_lock()?;
        assert!(f.open().is_err());
        owner.unlock()?;
        let manager = f.open()?;
        assert!(owner.try_lock().is_err());
        manager.shutdown().await?;
        drop(manager);
        owner.try_lock()?;
    }
    Ok(())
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
