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
        let manager = KernelManager::open(KernelConfig::source(app, temp.path(), "broker")?)?;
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
