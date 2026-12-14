#[path = "broker/review.rs"]
mod review;

use anyhow::{ensure, Result};
use rusqlite::Connection;
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use variant1_runtime::broker::{ToolRegistry, ToolRuntime};
use variant1_runtime::kernel::{CellRequest, CellResult, KernelConfig, KernelManager};

struct Fixture {
    manager: KernelManager,
    tools: ToolRuntime,
    temp: tempfile::TempDir,
    cwd: PathBuf,
}

impl Fixture {
    fn new(registry: ToolRegistry) -> Result<Option<Self>> {
        Self::with_fanout(registry, 8)
    }

    fn with_fanout(registry: ToolRegistry, fanout: usize) -> Result<Option<Self>> {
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
            eprintln!("Skipping broker cells without the checkout Python environment");
            return Ok(None);
        }
        let temp = tempfile::tempdir()?;
        let cwd = temp.path().join("project Δ");
        fs::create_dir(&cwd)?;
        let mut config = KernelConfig::source(app, temp.path(), "broker")?;
        config.fanout = fanout;
        let manager = KernelManager::open(config)?;
        let tools = ToolRuntime::with_registry(temp.path(), "broker", &manager, registry)?;
        Ok(Some(Self {
            manager,
            tools,
            temp,
            cwd,
        }))
    }

    fn request(&self, id: &str, code: &str) -> Result<CellRequest> {
        Ok(CellRequest {
            chat_id: "alpha".into(),
            run_id: "r1".into(),
            outer_tool_call_id: format!("outer-{id}"),
            execution_id: id.to_owned(),
            generation: self.manager.generation("alpha")?,
            cwd: self.cwd.clone(),
            namespace: json!({}),
            code: code.to_owned(),
            timeout: Some(Duration::from_secs(10)),
        })
    }

    async fn invoke(&self, category: &str, id: &str, code: &str) -> Result<CellResult> {
        let mut request = self.request(id, code)?;
        let handler = self.tools.prepare(&mut request, category)?;
        let (_keep, cancel) = watch::channel(false);
        let (progress, _rx) = mpsc::channel(4);
        let response = self
            .manager
            .execute(request, handler, cancel, progress)
            .await?;
        ensure!(response.status == "ok", "{}", response.to_dict());
        Ok(response)
    }

    async fn close(self) -> Result<()> {
        self.manager.shutdown().await?;
        self.tools.shutdown()
    }
}

#[tokio::test]
async fn real_build_invocations_survive_a_category_switch_and_share_one_owner() -> Result<()> {
    let Some(fixture) = Fixture::new(ToolRegistry::default())? else {
        return Ok(());
    };
    fs::write(fixture.cwd.join("item.txt"), "line 1\r\n東京\n")?;
    let selection = fixture.tools.select("alpha", "build")?;
    assert_eq!(selection["category_id"], "build");
    assert_eq!(fixture.manager.status("alpha")?["state"], "absent");
    let response = fixture
        .invoke(
            "",
            "one",
            r#"
import sys, asyncio
assert tools.read_file(path="item.txt") == "line 1\r\n東京\n"
assert "item.txt" in tools.glob(pattern="*.txt")
assert "東京" in tools.grep(pattern="東京")
saved = tools.read_file
reply = await tools.run_command.async_(argv=[sys.executable, "-c", "print('子')"])
assert reply["exit_code"] == 0 and reply["stdout"].strip() == "子"
owner = reply["process"]
print(owner.inspect()["state"])
"#,
        )
        .await?;
    assert_eq!(response.text.trim(), "exited");
    let next = fixture
        .invoke(
            "operate",
            "two",
            r#"
assert 'read_file' not in tools.aliases()
assert (await saved.async_(path='item.txt')).endswith('東京\n')
print(owner.refresh().metadata['state'])
"#,
        )
        .await?;
    assert_eq!(next.pid, response.pid);
    assert_eq!(next.text.trim(), "exited");
    let receipts = Connection::open(
        fixture
            .temp
            .path()
            .join("data/astb/kernel-tool-receipts.sqlite3"),
    )?;
    let rows: i64 = receipts.query_row(
        "SELECT COUNT(*) FROM kernel_tool_outcome WHERE status='ok'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(rows, 7);
    drop(receipts);
    fixture.close().await
}

#[tokio::test]
async fn launched_command_errors_preserve_uncertainty_and_keyed_replays_do_not_run() -> Result<()> {
    use sha2::{Digest, Sha256};
    let Some(fixture) = Fixture::new(ToolRegistry::default())? else {
        return Ok(());
    };
    fixture
        .invoke(
            "build",
            "commands",
            r#"
import sys
def attempted(code, **args):
    try:
        tools.run_command(**args)
    except Exception as error:
        assert error.code == code, (error, error.receipt)
        assert error.receipt["status"] == "unknown_effect", error.receipt
        assert error.receipt["error"] == {"code":code,"retryable":False,"may_have_applied":True}
        assert not error.receipt["terminate"]
    else:
        raise AssertionError("Command returned a confirmed result")

prefix = [sys.executable, "-I", "-S", "-c"]
failed = prefix + ["with open('launched','ab') as f: f.write(b'x')\nraise SystemExit(7)"]
for _ in range(2):
    attempted("tool_error", argv=failed, check=True, idempotency_key="fail")
completed = tools.run_command(argv=failed, idempotency_key="fail")
assert not completed["ok"] and completed["exit_code"] == 7
try:
    tools.run_command(argv=prefix + ["raise SystemExit(0)"], idempotency_key="fail")
except Exception as error:
    assert "reserved" in str(error), error
    assert error.receipt["status"] == "failed" and "error" not in error.receipt
else:
    raise AssertionError("Conflicting recipe was admitted")
delayed = prefix + ["with open('delayed','ab') as f: f.write(b'y')\nimport time; time.sleep(30)"]
attempted("command_timeout", argv=delayed, timeout=2, idempotency_key="slow")
"#,
        )
        .await?;
    let service = fixture.tools.execution();
    let store = service.store();
    let id = |key: &str| {
        format!(
            "proc_{:x}",
            Sha256::digest(format!("process\0chat\0alpha\0{key}"))
        )
    };
    let original = store.get("process", &id("fail"), None)?;
    let stale_id = id("stale");
    store.reserve_process(
        &stale_id,
        &original["owner"],
        &original["recipe"],
        "prior-host",
    )?;
    store.reconcile_stale_backends_with("broker", |_, _| json!({}), |_, _| false)?;
    let stale = store.get("process", &stale_id, None)?;
    assert_eq!(stale["state"], "unknown_effect");
    assert_eq!(stale["recovery"]["dispatch_unconfirmed"], true);
    fixture
        .invoke(
            "build",
            "recovered",
            r#"
for _ in range(2):
    attempted("tool_error", argv=failed, idempotency_key="stale")
"#,
        )
        .await?;
    assert_eq!(store.get("process", &stale_id, None)?, stale);
    assert_eq!(fs::read(fixture.cwd.join("launched"))?, b"x");
    assert_eq!(fs::read(fixture.cwd.join("delayed"))?, b"y");
    let db = Connection::open_with_flags(
        fixture
            .temp
            .path()
            .join("data/astb/kernel-tool-receipts.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let counts: (u64, u64, u64, u64) = db.query_row(
        "SELECT COUNT(*),SUM(o.status='unknown_effect' AND o.code='tool_error'),
                SUM(o.status='unknown_effect' AND o.code='command_timeout'),SUM(o.status='failed')
         FROM kernel_tool_admission a LEFT JOIN kernel_tool_outcome o USING(id)
         WHERE a.capability='run_command'",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )?;
    assert_eq!(counts, (7, 4, 1, 1));
    drop(db);
    drop(service);
    fixture.close().await
}

#[tokio::test]
async fn command_deadline_and_pre_spawn_refusal_keep_distinct_receipts_on_replay() -> Result<()> {
    use sha2::{Digest, Sha256};
    use variant1_runtime::execution_store::Transition;
    let Some(fixture) = Fixture::new(ToolRegistry::default())? else {
        return Ok(());
    };
    fixture.invoke(
        "build",
        "cancelled-command",
        r#"
import pathlib, sys
blocked = [sys.executable, "-I", "-S", "-c", "with open('ran','ab') as f: f.write(b'x')\nimport time; time.sleep(30)"]
try:
    await tools.run_command.async_(argv=blocked, timeout=30, _deadline_ms=2000)
except Variant1CapabilityError as error:
    assert error.code == "cancelled", error
    assert error.receipt["status"] == "unknown_effect" and error.receipt["error"]["may_have_applied"]
else:
    raise AssertionError("Deadline returned a confirmed result")
absent = [str(pathlib.Path.cwd() / "no-such-program.exe")]
for _ in range(2):
    try:
        tools.run_command(argv=absent, idempotency_key="refused")
    except Variant1CapabilityError as error:
        assert error.code == "tool_error" and error.receipt["status"] == "failed", error.receipt
    else:
        raise AssertionError("Missing executable returned a result")
"#,
    ).await?;
    assert_eq!(fs::read(fixture.cwd.join("ran"))?, b"x");
    let id = format!(
        "proc_{:x}",
        Sha256::digest(b"process\0chat\0alpha\0refused")
    );
    let service = fixture.tools.execution();
    let store = service.store();
    let refused = store.get("process", &id, None)?;
    assert_eq!(refused["recovery"]["never_started"], true);
    let legacy = store.transition(
        "process",
        &id,
        "failed",
        Transition {
            recovery: Some(json!({"error":"original launch failed","controllable":false})),
            event_type: "process.failed".into(),
            ..Transition::default()
        },
    )?;
    fixture
        .invoke(
            "build",
            "unproven-command",
            r#"
try:
    tools.run_command(argv=absent, idempotency_key="refused")
except Variant1CapabilityError as error:
    assert error.code == "tool_error" and error.receipt["status"] == "unknown_effect", error.receipt
else:
    raise AssertionError("Legacy launch lost uncertainty")
"#,
        )
        .await?;
    assert_eq!(store.get("process", &id, None)?, legacy);
    drop(service);
    fixture.close().await
}

#[tokio::test]
async fn denied_patch_has_no_effect_and_an_approved_request_edits_the_bound_file() -> Result<()> {
    let Some(fixture) = Fixture::new(ToolRegistry::default())? else {
        return Ok(());
    };
    fixture
        .invoke(
            "build",
            "denied",
            r#"
try:
    tools.apply_patch(path="target.txt", content="unapproved")
except Exception as error:
    assert "approval" in str(error), str(error)
else:
    raise AssertionError("unauthorized patch")
"#,
        )
        .await?;
    assert!(!fixture.cwd.join("target.txt").exists());
    fixture.close().await?;
    let mut registry = ToolRegistry::default();
    registry.approve_patch(|call| {
        call.chat_id == "alpha" && call.args["path"] == "target.txt" && call.args["content"] == "ok"
    });
    let Some(fixture) = Fixture::new(registry)? else {
        return Ok(());
    };
    fixture
        .invoke(
            "build",
            "approved",
            r#"
tools.apply_patch(path="target.txt", content="ok")
assert tools.read_file(path="target.txt") == "ok"
"#,
        )
        .await?;
    assert_eq!(fs::read(fixture.cwd.join("target.txt"))?, b"ok");
    fixture.close().await
}

#[tokio::test]
async fn host_callback_receives_a_pinned_origin_and_verified_chat_scope() -> Result<()> {
    let mut registry = ToolRegistry::default();
    registry.register(
        json!({
            "alias":"ask_user","category_id":"operate","signature":"ask_user(question)",
            "params":{"question":{"type":"string","required":true}},
        }),
        |call, signal| {
            Box::pin(async move {
                assert_eq!(call.chat_id, "alpha");
                assert_eq!(call.generation, 1);
                assert_eq!(call.owner["scope"]["chat_id"], "alpha");
                assert_eq!(call.origin["cell_execution_id"], "op");
                assert_eq!(call.origin["outer_tool_call_id"], "outer-op");
                assert!(!signal.is_cancelled());
                Ok(call.args["question"].clone())
            })
        },
    )?;
    let Some(fixture) = Fixture::new(registry)? else {
        return Ok(());
    };
    let response = fixture
        .invoke("operate", "op", "print(tools.ask_user(question='echo'))")
        .await?;
    assert_eq!(response.text.trim(), "echo");
    let mut wrong = fixture.request("bad", "pass")?;
    wrong.namespace["work_scope"] = json!({"chat_id":"another"});
    assert!(fixture.tools.prepare(&mut wrong, "").is_err());
    let mut stale = fixture.request("stale", "pass")?;
    stale.generation += 1;
    assert!(fixture.tools.prepare(&mut stale, "build").is_err());
    let mut wrong_release = fixture.request("old", "pass")?;
    wrong_release.namespace["work_scope"] = json!({"catalog_release_id":"wrong"});
    assert!(fixture.tools.prepare(&mut wrong_release, "build").is_err());
    let mut valid = fixture.request("valid", "pass")?;
    fixture.tools.prepare(&mut valid, "")?;
    assert_eq!(valid.namespace["selected_category_id"], "operate");
    assert_eq!(valid.namespace["work_scope"]["kernel_generation"], 1);
    assert_eq!(
        valid.namespace["work_scope"]["catalog_release_id"],
        valid.namespace["catalog_release_id"]
    );
    assert_eq!(valid.namespace["workspace_root_ids"], json!([fixture.cwd]));
    fixture.close().await
}

#[tokio::test]
async fn second_owner_cannot_reconcile_live_admissions() -> Result<()> {
    let Some(fixture) = Fixture::new(ToolRegistry::default())? else {
        return Ok(());
    };
    let db = Connection::open(
        fixture
            .temp
            .path()
            .join("data/astb/kernel-tool-receipts.sqlite3"),
    )?;
    db.execute("INSERT INTO kernel_tool_admission VALUES ('pending','alpha','r1',1,'{}','run_command','digest',0)", [])?;
    assert!(ToolRuntime::open(fixture.temp.path(), "broker", &fixture.manager).is_err());
    let count = || {
        db.query_row("SELECT count(*) FROM kernel_tool_outcome", [], |r| {
            r.get::<_, i64>(0)
        })
    };
    assert_eq!(count()?, 0);
    fixture.tools.shutdown()?;
    drop(fixture.tools);
    let recovered = ToolRuntime::open(fixture.temp.path(), "broker", &fixture.manager)?;
    assert_eq!(count()?, 1);
    let status: String = db.query_row(
        "SELECT status FROM kernel_tool_outcome WHERE id='pending'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(status, "unknown_effect");
    fixture.manager.shutdown().await?;
    recovered.shutdown()
}

#[tokio::test]
async fn artifact_handles_read_binary_and_save_only_scoped_grants_across_mounts() -> Result<()> {
    let Some(fixture) = Fixture::new(ToolRegistry::default())? else {
        return Ok(());
    };
    let store = fixture.manager.artifacts()?;
    let data: Vec<u8> = (0..=255).cycle().take(830_000).collect();
    let granted = store.put_bytes(&data, "application/octet-stream", "binary", "alpha")?;
    let foreign = store.put_text("other chat", "private", "beta")?;
    let code = format!(
        r#"
import hashlib
blob = artifacts.blob(ref="{granted}")
assert blob.read_bytes() == bytes(range(256))*3242 + bytes(range(48))
assert hashlib.sha256(blob.read_bytes()).hexdigest() == "{granted}".split("/")[-1]
try:
    artifacts.read_bytes(ref="{foreign}")
except Exception:
    print("denied")
else:
    raise AssertionError("foreign artifact")
"#
    );
    assert_eq!(
        fixture.invoke("build", "art", &code).await?.text.trim(),
        "denied"
    );
    fixture
        .invoke(
            "operate",
            "second",
            r#"
result = blob.save("copied.bin")
assert result["verified"] and result["bytes"] == 830000
assert b'export-receipt' in result['receipt'].read_bytes()
try:
    blob.save("copied.bin")
except Exception as exc:
    assert "exists" in str(exc).lower()
else:
    raise AssertionError("silently overwrote target")
"#,
        )
        .await?;
    assert_eq!(fs::read(fixture.cwd.join("copied.bin"))?, data);
    fixture.close().await
}

#[tokio::test]
async fn a_scoped_handle_can_cancel_when_the_only_normal_slot_is_busy() -> Result<()> {
    let mut registry = ToolRegistry::default();
    registry.register(
        json!({"alias":"ask_user","category_id":"operate","signature":"ask_user(question)",
            "params":{"question":{"type":"string","required":true}}}),
        |call, _| {
            Box::pin(async move {
                call.set_receipt_metadata(json!({"phase":"offered"}))?;
                Ok(
                    json!({"$variant1_handle":{"service":"scoped","kind":"request","id":"fixture",
                    "generation":1,"revision":1,"metadata":{},"_dispatch":call.dispatch,
                    "methods":{"schema":"variant1.remote-handle-methods.v1","items":[
                        {"name":"wait","params":[],"returns":"str"},
                        {"name":"cancel","control":true,"params":[],"returns":"str"}
                    ]}}}),
                )
            })
        },
    )?;
    let signal = std::sync::Arc::new(tokio::sync::Notify::new());
    registry.register_handles(
        "scoped",
        move |call, _| {
            let signal = signal.clone();
            Box::pin(async move {
                ensure!(
                    call.chat_id == "alpha" && call.args["handle"]["id"] == "fixture",
                    "bad identity"
                );
                call.set_receipt_metadata(json!({"phase":call.args["method"]}))?;
                if call.args["method"] == "cancel" {
                    signal.notify_one();
                    Ok(json!("cancelled"))
                } else {
                    tokio::time::timeout(Duration::from_secs(3), signal.notified()).await?;
                    Ok(json!("finished"))
                }
            })
        },
        |call| {
            call.chat_id == "alpha"
                && call.args["handle"]["id"] == "fixture"
                && call.args["method"] == "cancel"
        },
    )?;
    let Some(fixture) = Fixture::with_fanout(registry, 1)? else {
        return Ok(());
    };
    fixture
        .invoke(
            "operate",
            "waiting",
            r#"
import asyncio
ticket = tools.ask_user(question="test")
waiting = asyncio.create_task(ticket.wait.async_())
await asyncio.sleep(.1)
assert await ticket.cancel.async_() == 'cancelled'
assert await waiting == 'finished'
"#,
        )
        .await?;
    let db = Connection::open(
        fixture
            .temp
            .path()
            .join("data/astb/kernel-tool-receipts.sqlite3"),
    )?;
    let count:i64=db.query_row("SELECT count(DISTINCT json_extract(metadata,'$.phase')) FROM kernel_tool_outcome WHERE status='ok'",[],|r|r.get(0))?;
    assert_eq!(count, 3);
    fixture.close().await
}

#[tokio::test]
async fn custom_callback_unknown_effect_reaches_worker_and_ledger() -> Result<()> {
    let mut registry = ToolRegistry::default();
    registry.register(
        json!({"alias":"ask_user","category_id":"operate","signature":"ask_user(question)",
        "params":{"question":{"type":"string","required":true}}}),
        |call, _| {
            Box::pin(async move {
                call.set_receipt_metadata(json!({"phase":"submitted"}))?;
                Err(
                    variant1_runtime::broker::unknown_effect("acknowledgement missing")
                        .context("offer sent"),
                )
            })
        },
    )?;
    let Some(app) = Fixture::new(registry)? else {
        return Ok(());
    };
    let result=app.invoke("operate","uncertain",r#"
try:
    tools.ask_user(question="demo")
except RuntimeError as e:
    print(e.code, e.receipt["status"], e.receipt["result_metadata"]["phase"], len(e.receipt["receipt_id"]))
else:
    raise AssertionError("unacknowledged call reported success")
"#).await?;
    assert_eq!(
        result.text.trim(),
        "unknown_effect unknown_effect submitted 64"
    );
    let db = Connection::open(
        app.temp
            .path()
            .join("data/astb/kernel-tool-receipts.sqlite3"),
    )?;
    let status: String = db.query_row(
        "SELECT status FROM kernel_tool_outcome WHERE code='unknown_effect'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(status, "unknown_effect");
    drop(db);
    app.close().await
}

#[tokio::test]
async fn headless_workers_are_bound_to_their_keys_and_remain_restricted_after_mount() -> Result<()>
{
    use variant1_runtime::broker::worker_runtime_id;
    let mut registry = ToolRegistry::default();
    registry.register(
        json!({"alias":"ask_user","category_id":"operate","signature":"ask_user(question)",
        "params":{"question":{"type":"string","required":true}}}),
        |_, _| Box::pin(async move { panic!("interactive action from headless worker") }),
    )?;
    let Some(app) = Fixture::new(registry)? else {
        return Ok(());
    };
    let key = "task abc";
    let id = worker_runtime_id("automation", key)?;
    assert_eq!(id, "worker:automation:task-abc");
    assert!(worker_runtime_id("child", "alpha").is_err());
    assert!(worker_runtime_id("automation", &"x".repeat(500))?.len() <= 240);
    app.tools.select_worker(&id, "build", "automation", key)?;
    assert!(app
        .tools
        .select_worker(&id, "build", "automation", "task-abc")
        .is_err());
    assert!(app.tools.select(&id, "build").is_err());
    let mut wrong = app.request("cross", "pass")?;
    assert!(app
        .tools
        .prepare_worker(&mut wrong, "build", "automation", key)
        .is_err());
    for (source, raw) in [("automation", key), ("child", "childchat_fresh")] {
        let mut request = app.request(
            source,
            r#"
assert callable(tools.read_file) and not hasattr(tools,"apply_patch")
toolbelt.mount(category="operate")
assert not hasattr(tools,"ask_user")
assert "children" not in globals()
assert "peers" not in globals()
toolbelt.mount(category="explore")
assert "browser" not in globals() and "computer" not in globals()
toolbelt.mount(category="build")
print(session.status()["chat_id"])
"#,
        )?;
        request.chat_id = worker_runtime_id(source, raw)?;
        request.generation = app.manager.generation(&request.chat_id)?;
        assert!(app.tools.prepare(&mut request, "build").is_err());
        if source == "child" {
            assert!(app
                .tools
                .prepare_worker(&mut request, "build", source, raw)
                .is_err());
            app.tools.worker_assignment(source, raw, Some("alpha"))?;
        }
        let handler = app
            .tools
            .prepare_worker(&mut request, "build", source, raw)?;
        assert_eq!(request.namespace["worker"]["restricted"], true);
        let expected = request.chat_id.clone();
        let (_sender, cancel) = watch::channel(false);
        let (tx, _rx) = mpsc::channel(5);
        let reply = app.manager.execute(request, handler, cancel, tx).await?;
        assert_eq!(reply.status, "ok", "{}", reply.to_dict());
        assert_eq!(reply.text.trim(), expected);
    }
    app.close().await
}

#[tokio::test]
async fn approved_patch_links_review_to_receipt_and_enforces_chat_scope() -> Result<()> {
    use variant1_runtime::coding::CodingRuntime;
    let mut registry = ToolRegistry::default();
    registry.approve_patch(|call| call.args["path"] == "approved.txt");
    let Some(f) = Fixture::new(registry)? else {
        return Ok(());
    };
    let git = |args: &[&str]| -> Result<()> {
        let status = std::process::Command::new("git")
            .current_dir(&f.cwd)
            .args([
                "-c",
                "core.hooksPath=",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "user.name=Fixture",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env("GIT_CONFIG_GLOBAL", f.temp.path().join("no-config"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .status()?;
        ensure!(status.success(), "failed to initialize fixture");
        Ok(())
    };
    git(&["init", "--quiet"])?;
    fs::write(f.cwd.join("approved.txt"), "before")?;
    git(&["add", "--", "approved.txt"])?;
    git(&["commit", "--quiet", "-m", "initial"])?;
    let data = f.temp.path().join("data");
    let coding = CodingRuntime::open(&data, f.manager.artifacts()?, f.tools.execution())?;
    f.tools.set_coding(coding.clone())?;
    assert!(f.tools.set_coding(coding.clone()).is_err());
    f.invoke(
        "build",
        "review-first",
        r#"
tools.apply_patch(path='approved.txt',content='after')
assert tools.read_file('approved.txt') == 'after'
"#,
    )
    .await?;
    let db = Connection::open_with_flags(
        data.join("astb/kernel-tool-receipts.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let review_id:String=db.query_row("SELECT json_extract(metadata,'$.coding_review_id') FROM kernel_tool_outcome WHERE json_extract(metadata,'$.coding_review_id') IS NOT NULL",[],|r|r.get(0))?;
    let scope = f.tools.select("alpha", "build")?;
    let owner = json!({"chat_id":"alpha","kernel_generation":1,"catalog_release_id":scope["catalog_release_id"]});
    let review = coding.review(&review_id, &owner)?;
    assert_eq!(review["summary"]["origin"], "apply_patch");
    assert_eq!(
        coding.review_files(&review_id, &owner)?[0]["path"],
        "approved.txt"
    );
    assert!(coding
        .review(&review_id, &json!({"chat_id":"other"}))
        .is_err());
    assert_eq!(fs::read_to_string(f.cwd.join("approved.txt"))?, "after");
    f.close().await
}

#[tokio::test]
async fn catalog_inspection_is_read_only_and_pinned_or_stale_edits_are_refused() -> Result<()> {
    let Some(f) = Fixture::new(ToolRegistry::default())? else {
        return Ok(());
    };
    let services = &f.tools;
    let db = rusqlite::Connection::open(f.temp.path().join("data/astb/kernel-mounts.sqlite3"))?;
    let data_version = || db.query_row("PRAGMA data_version", [], |r| r.get::<_, u64>(0));
    let before = data_version()?;
    let disabled = json!({"run_command":"blocked_by_operator"});
    let skills = json!({"items":[{"name":"fixture"}]});
    let inventory = || services.tools_state("alpha", skills.clone(), json!({}), &disabled);
    let first = inventory()?;
    assert_eq!(first, inventory()?);
    assert_eq!(first["type"], "tools");
    assert_eq!(first["skills"], skills);
    assert_eq!(first["catalog"]["source"], "absent");
    assert_eq!(first["catalog"]["exists"], false);
    assert_eq!(first["catalog"]["mutation_effective_enabled"], false);
    let item = |name: &str| {
        first["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == name)
            .unwrap()
            .clone()
    };
    assert_eq!(item("read_file")["available"], true);
    assert_eq!(
        item("apply_patch")["disabled_reason"],
        "approval_unavailable"
    );
    assert_eq!(
        item("run_command")["disabled_reason"],
        "blocked_by_operator"
    );
    assert_eq!(item("run_command")["available"], false);
    let blocked = first["catalog"]["catalog_index"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["alias"] == "run_command")
        .unwrap();
    assert_eq!(blocked["enabled"], false);
    assert_eq!(blocked["disabled_reason"], "blocked_by_operator");
    let global = services.tools_state("", json!([]), json!({}), &json!({}))?;
    assert!(global["catalog"].is_null());
    assert!(services
        .tools_state("alpha", json!([]), json!({}), &json!({"glob":false}))
        .is_err());
    assert!(services.catalog_status("childchat_other").is_err());
    assert!(services
        .catalog_prompt("worker:other", "read_file", true)
        .is_err());
    assert!(services.catalog_top_k("alpha", "read_file", 0).is_err());
    let hits = services.catalog_top_k("alpha", "read_file", 2)?;
    assert_eq!(hits[0]["alias"], "read_file");
    assert_eq!(f.manager.status("alpha")?["state"], "absent");
    assert_eq!(data_version()?, before);
    let selected = services.select("alpha", "build")?;
    let revision = selected["mount_revision"].as_u64().unwrap();
    let release = selected["catalog_release_id"].as_str().unwrap();
    let projected = services.catalog_prompt("alpha", "please select operate", false)?;
    assert_eq!(projected["auto_mounted"], false);
    assert_eq!(projected["selected_category_id"], "build");
    assert_eq!(projected["mount_revision"], revision);
    assert_eq!(services.catalog_status("beta")?["source"], "absent");
    assert_eq!(inventory()?["catalog"]["selected_category_id"], "build");
    let generation = f.manager.generation("alpha")?;
    f.invoke("", "selection", "resident=41").await?;
    let pin = f.manager.pin_chat("alpha")?;
    assert!(services
        .catalog_reset("alpha", generation, release, revision)
        .is_err());
    drop(pin);
    assert!(services
        .catalog_rebase("alpha", generation, release, revision, release)
        .is_err());
    f.invoke("", "retained", "assert resident==41").await?;
    assert_eq!(
        f.manager.release_idle("alpha", generation).await?["status"],
        "closed"
    );
    let next = f.manager.generation("alpha")?;
    assert!(services
        .catalog_reset("alpha", generation, release, revision)
        .is_err());
    assert!(services
        .catalog_reset("alpha", next, release, revision + 1)
        .is_err());
    assert!(services
        .catalog_reset("alpha", next, "not-the-pinned-release", revision)
        .is_err());
    assert!(services
        .catalog_rebase("alpha", next, release, revision, "wrong-target")
        .is_err());
    assert_eq!(inventory()?["catalog"]["mount_revision"], revision);
    let changed = services.catalog_reset("alpha", next, release, revision)?;
    assert_eq!(changed["mount_revision"], revision + 1);
    assert!(services
        .catalog_reset("alpha", next, release, revision)
        .is_err());
    assert!(services.catalog_status("alpha")?["selected_category_id"].is_null());
    assert_eq!(services.catalog_status("beta")?["source"], "absent");
    f.close().await
}

#[tokio::test]
async fn idle_reset_keeps_the_interpreter_and_revokes_saved_proxies_across_remount() -> Result<()> {
    let Some(f) = Fixture::new(ToolRegistry::default())? else {
        return Ok(());
    };
    fs::write(f.cwd.join("probe"), "inside")?;
    let first = f
        .invoke(
            "build",
            "before",
            r#"
import sys
resident = 42
reader = tools.read_file
old_search = toolbelt.search
old_handle = tools.run_command(argv=[sys.executable, "-c", "pass"])["process"]
assert reader(path="probe") == "inside"
assert old_handle.inspect()["state"] == "exited"
"#,
        )
        .await?;
    let current = f.tools.catalog_status("alpha")?;
    assert_eq!(current["idle_reset_supported"], true);
    let release = current["catalog_release_id"].as_str().unwrap();
    let revision = current["mount_revision"].as_u64().unwrap();
    assert!(f
        .tools
        .catalog_rebase("alpha", first.generation, release, revision, release)
        .is_err());
    let reset = f
        .tools
        .catalog_reset("alpha", first.generation, release, revision)?;
    assert_eq!(reset["mount_revision"], revision + 1);
    assert_eq!(reset["mutation_reset"]["preserved"], true);
    let after = f.invoke("", "after", r#"
assert resident == 42
assert "read_file" not in tools.aliases()
def check_revoked():
    for old in (lambda: reader(path="probe"), lambda: old_search(query="read_file"), old_handle.inspect):
        try:
            old()
        except Exception:
            pass
        else:
            raise AssertionError("retired reference still authorized")
check_revoked()
"#).await?;
    assert_eq!((first.generation, first.pid), (after.generation, after.pid));
    let fresh = f
        .invoke(
            "build",
            "remount",
            r#"
check_revoked()
assert tools.read_file(path="probe") == "inside"
assert resident == 42
"#,
        )
        .await?;
    assert_eq!(fresh.pid, first.pid);
    f.close().await
}

#[tokio::test]
async fn retirement_preserves_project_and_other_grants_but_fences_existing_handles() -> Result<()> {
    use variant1_runtime::bridge::Cancellation;
    let Some(f) = Fixture::new(ToolRegistry::default())? else {
        return Ok(());
    };
    let file = f.cwd.join("project.txt");
    fs::write(&file, "preserve Δ")?;
    let cas = f.manager.artifacts()?;
    let reference = cas.put_bytes(b"shared", "text/plain", "fixture", "alpha")?;
    assert_eq!(
        cas.put_bytes(b"shared", "text/plain", "fixture", "beta")?,
        reference
    );
    f.invoke(
        "build",
        "before",
        "print(tools.read_file(path='project.txt'))",
    )
    .await?;
    let mut cell = f.request("saved", "pass")?;
    let old = f.tools.prepare(&mut cell, "build")?;
    let sibling = f.tools.select("beta", "build")?;
    assert!(f.tools.tombstone_chat("alpha").is_err());
    f.manager.tombstone_chat("alpha").await?;
    let result = f.tools.tombstone_chat("alpha")?;
    assert_eq!(result["status"], "tombstoned", "{result}");
    assert!(result["grants_revoked"].as_u64().unwrap() >= 1);
    let denied = old
        .invoke(
            json!({"op":"invoke","execution_id":"saved","generation":cell.generation,
        "outer_tool_call_id":"outer-saved","request_id":"late"}),
            Cancellation::default(),
        )
        .await?;
    assert_eq!(denied["error"]["code"], "stale_execution_admission");
    assert!(f.tools.prepare(&mut cell, "build").is_err());
    assert!(f.tools.catalog_status("alpha").is_err());
    assert!(f.tools.select("alpha", "build").is_err());
    assert_eq!(
        f.tools.select("beta", "build")?["category_id"],
        sibling["category_id"]
    );
    let repeated = f.tools.tombstone_chat("alpha")?;
    assert_eq!(repeated["grants_revoked"], 0);
    assert_eq!(repeated["catalog_rows"], 0);
    assert!(cas.read_bytes_scoped(&reference, "alpha").is_err());
    assert_eq!(cas.read_bytes_scoped(&reference, "beta")?, b"shared");
    assert_eq!(fs::read_to_string(file)?, "preserve Δ");
    f.close().await
}

#[tokio::test]
async fn retirement_defers_revocation_until_unsettled_admissions_are_reconciled() -> Result<()> {
    let Some(f) = Fixture::new(ToolRegistry::default())? else {
        return Ok(());
    };
    let cas = f.manager.artifacts()?;
    let reference = cas.put_bytes(b"retained", "text/plain", "fixture", "alpha")?;
    let db = Connection::open(f.temp.path().join("data/astb/kernel-tool-receipts.sqlite3"))?;
    db.execute("INSERT INTO kernel_tool_admission VALUES ('pending','alpha','r1',1,'{}','run_command','digest',0)",[])?;
    f.manager.tombstone_chat("alpha").await?;
    let pending = f.tools.tombstone_chat("alpha")?;
    assert_eq!(pending["pending"], true);
    assert_eq!(pending["unsettled_receipts"], 1);
    assert_eq!(cas.read_bytes_scoped(&reference, "alpha")?, b"retained");
    f.tools.shutdown()?;
    drop(f.tools);
    let recovered = ToolRuntime::open(f.temp.path(), "broker", &f.manager)?;
    assert_eq!(
        db.query_row(
            "SELECT status FROM kernel_tool_outcome WHERE id='pending'",
            [],
            |row| row.get::<_, String>(0)
        )?,
        "unknown_effect"
    );
    let done = recovered.tombstone_chat("alpha")?;
    assert_eq!(done["status"], "tombstoned");
    assert!(cas.read_bytes_scoped(&reference, "alpha").is_err());
    f.manager.shutdown().await?;
    recovered.shutdown()?;
    Ok(())
}

#[tokio::test]
async fn changing_route_fanout_reuses_the_kernel_and_never_accepts_worker_override() -> Result<()> {
    let Some(f) = Fixture::with_fanout(ToolRegistry::default(), 4)? else {
        return Ok(());
    };
    let mut invalid = f.request("invalid", "")?;
    invalid.namespace = json!({"host_fanout":0});
    assert!(f.tools.prepare(&mut invalid, "build").is_err());
    assert_eq!(f.manager.status("alpha")?["state"], "absent");
    fs::write(f.cwd.join("msg"), "ready")?;
    let mut pid = None;
    for (id, limit) in [("local", 1), ("cloud", 4), ("again", 1)] {
        let mut req=f.request(id,r#"
import asyncio
persistent_read = globals().get('persistent_read', tools.read_file)
assert await asyncio.gather(*[persistent_read.async_(path='msg') for _ in range(6)]) == ['ready'] * 6
print('ok')
"#)?;
        req.namespace = json!({"host_fanout":limit});
        let handler = f.tools.prepare(&mut req, "build")?;
        assert!(req.namespace.get("host_fanout").is_none());
        let (_keep, stop) = watch::channel(false);
        let (progress, _rx) = mpsc::channel(32);
        let cell = f.manager.execute(req, handler, stop, progress).await?;
        assert_eq!(cell.status, "ok", "{}", cell.to_dict());
        assert_eq!(cell.text.trim(), "ok");
        assert_eq!(*pid.get_or_insert(cell.pid), cell.pid);
    }
    f.close().await
}

#[tokio::test]
async fn checkpoint_between_reset_and_next_cell_restores_values_without_tool_grants() -> Result<()>
{
    let Some(f) = Fixture::new(ToolRegistry::default())? else {
        return Ok(());
    };
    f.manager.configure_continuity(
        "alpha",
        &json!({"restore_on_boot":true,"configured_by":{"principal_actor_id":"operator"}}),
    )?;
    let first = f
        .invoke(
            "build",
            "original",
            r#"
values = [17, 24]
archived = tools.read_file
with open("marker", "a") as marker:
    marker.write("once")
"#,
        )
        .await?;
    let catalog = f.tools.catalog_status("alpha")?;
    let reset = f.tools.catalog_reset(
        "alpha",
        first.generation,
        catalog["catalog_release_id"].as_str().unwrap(),
        catalog["mount_revision"].as_u64().unwrap(),
    )?;
    let closed = f.manager.release_idle("alpha", first.generation).await?;
    assert_eq!(closed["checkpoint"]["status"], "captured", "{closed}");
    let resumed = f
        .invoke(
            "",
            "after-restore",
            r#"
assert values == [17,24]
assert "read_file" not in tools.aliases()
assert "archived" not in globals()
"#,
        )
        .await?;
    assert_eq!(resumed.generation, first.generation + 1);
    assert_eq!(fs::read_to_string(f.cwd.join("marker"))?, "once");
    let state = f.tools.catalog_status("alpha")?;
    assert_eq!(state["mount_revision"], reset["mount_revision"]);
    assert!(state["selected_category_id"].is_null());
    f.close().await
}
