use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::{fs, path::Path, time::Duration};
use tokio::sync::{mpsc, watch};
use variant1_host::sessions::{interactive::Ledger, SessionHead, SessionStore};
use variant1_runtime::broker::{ToolRegistry, ToolRuntime};
use variant1_runtime::kernel::{CellRequest, KernelConfig, KernelManager};

fn start(store: &SessionStore, ledger: &Ledger, head: &SessionHead) -> Result<SessionHead> {
    let msg = json!({"text":"make a report","ticket_id":"ticket"});
    assert_eq!(
        ledger.admit(&head.session_id, &msg, "run", "admission")?,
        None
    );
    let user =
        json!({"role":"user","text":msg["text"],"ticket_id":"ticket","transcript_id":"turn:run"});
    ledger.append_input(store, head, &[user], "run", "admission", 0)
}

fn item<'a>(report: &'a Value, key: &str, value: &str) -> &'a Value {
    report["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row[key] == value)
        .unwrap_or_else(|| panic!("missing {key}={value} in {report}"))
}

fn offline(root: &Path) -> Result<(KernelManager, ToolRuntime)> {
    let manager = KernelManager::open(KernelConfig::packaged(
        &std::env::current_exe()?,
        root,
        "reopened",
    )?)?;
    let tools = ToolRuntime::open(root, "reopened", &manager)?;
    Ok((manager, tools))
}

#[tokio::test]
async fn turn_changes_only_belongs_to_the_visible_owner_and_prioritizes_unconfirmed_work(
) -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let (manager, tools) = offline(&root)?;
    let store = SessionStore::open(&root)?;
    let ledger = Ledger::open(&root)?;
    let initial = store.create("local", "request")?;
    let chat = &initial.session_id;
    let page = store.session_page(chat, false, None)?.unwrap();
    assert_eq!(page.session["branch_id"], initial.branch_id);
    assert_eq!(page.session["project_revision"], 0);
    let head = start(&store, &ledger, &initial)?;
    for i in 0..66 {
        let permit = ledger.reserve_call(
            chat,
            "run",
            "admission",
            &format!("dispatch{i}"),
            "fixture",
            &json!({"code":"private source"}),
        )?;
        ledger.finish_call(permit, "succeeded", "ok", 2)?;
    }
    let _permit = ledger.reserve_cell(
        chat,
        "run",
        "admission",
        "lost",
        "ipython",
        &json!({}),
        "unanswered",
    )?;
    let pending = store.turn_changes(&ledger, &tools, chat, "run")?;
    assert_eq!(pending["items"][0]["status"], "pending");
    ledger.interrupt(chat, "run", "admission")?;
    let report = store.turn_changes(&ledger, &tools, chat, "run")?;
    assert_eq!(report["branch_id"], initial.branch_id);
    assert_eq!(report["items"][0]["status"], "unknown_effect");
    assert_eq!(report["truncated"], true);
    assert_eq!(report["items"].as_array().unwrap().len(), 64);
    assert!(!report.to_string().contains("private source"));
    let other = store.create("other", "second")?;
    assert!(store
        .turn_changes(&ledger, &tools, &other.session_id, "run")
        .is_err());
    assert!(store.turn_changes(&ledger, &tools, chat, "other").is_err());
    let old = json!({"role":"assistant","run_id":"old","text":"Claims a write",
        "steps":[{"kind":"tool","label":"fake","tool":"ipython","call_id":"unanswered","result_preview":"do not leak"}]});
    store.append(&head, &[old])?;
    assert_eq!(
        store.turn_changes(&ledger, &tools, chat, "old")?["items"],
        json!([])
    );
    assert_eq!(store.turn_changes(&ledger, &tools, chat, "run")?, report);
    manager.shutdown().await?;
    tools.shutdown()
}

#[tokio::test]
async fn turn_changes_reopens_real_scoped_cell_patch_check_and_artifact_without_replaying(
) -> Result<()> {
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
        eprintln!("No local worker environment, skipping real-worker fixture");
        return Ok(());
    }
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let cwd = root.join("project");
    fs::create_dir_all(cwd.join("sub"))?;
    fs::write(cwd.join("sub/one.csv"), "old row\n")?;
    fs::write(cwd.join("remove.txt"), "gone")?;
    fs::write(cwd.join("unrelated.txt"), "keep")?;
    let store = SessionStore::open(&root)?;
    let ledger = Ledger::open(&root)?;
    let chat = store.create("test", "request")?.session_id;
    let revision = store.set_project_snapshot(&chat, cwd.to_str())?["project_revision"].clone();
    let head = start(&store, &ledger, &store.head(&chat)?)?;
    let mut registry = ToolRegistry::default();
    registry.review_patch(|_,preview,_|Box::pin(async move{
        Ok(json!({"approved":true,"approval_id":preview["approval_id"],"preview_digest":preview["preview_digest"]}))
    }))?;
    let manager = KernelManager::open(KernelConfig::source(app, &root, "local")?)?;
    let tools = ToolRuntime::with_registry(&root, "local", &manager, registry)?;
    let generation = manager.generation(&chat)?;
    let blob = manager
        .artifacts()?
        .put_text("artifact contents", "test_data", &chat)?;
    let code = format!(
        r#"
import sys
tools.apply_patch(changes=[dict(path="sub/one.csv",content="name,total\nA,7\n"),dict(path="second.csv",action="create",content="B,4\n"),dict(path="remove.txt",action="delete")])
artifacts.blob(ref="{blob}").save("report.csv")
assert tools.run_command(argv=[sys.executable, "-c", "print('hidden command')"],check=True)["exit_code"] == 0
assert tools.run_command(argv=[sys.executable, "-c", "raise SystemExit(9)"])["exit_code"] == 9
try:
    tools.run_command(argv=[sys.executable, "-c", "raise SystemExit(8)"], check=True)
except Exception as exc:
    assert exc.receipt["status"] == "unknown_effect"
else:
    raise AssertionError("expected failed check")
with open("untracked.txt", "w") as f:
    f.write("outside patch")
print("A 7")
print("password=private_sample_123")
"#
    );
    let permit = ledger.reserve_cell(
        &chat,
        "run",
        "admission",
        "outer",
        "ipython",
        &json!({"code":code}),
        "execution",
    )?;
    let mut request = CellRequest {
        chat_id: chat.clone(),
        run_id: "run".into(),
        outer_tool_call_id: "outer".into(),
        execution_id: "execution".into(),
        generation,
        cwd: cwd.clone(),
        code,
        timeout: Some(Duration::from_secs(30)),
        namespace: json!({"work_scope":{"chat_id":chat,"branch_id":head.branch_id,
            "conversation_id":head.conversation_id,"kernel_generation":generation,"workspace_revision":revision},
            "workspace_root_ids":[cwd]}),
    };
    let handler = tools.prepare(&mut request, "build")?;
    let (_keep, cancel) = watch::channel(false);
    let (tx, _rx) = mpsc::channel(32);
    let result = manager.execute(request, handler, cancel, tx).await?;
    ensure!(
        result.status == "ok",
        "cell failed {:?}",
        result.to_dict()["error"]
    );
    ledger.finish_call(permit, "succeeded", "ok", 2)?;
    store.complete_reply(
        &head,
        "ticket",
        &json!({"role":"assistant","run_id":"run","text":"Done","steps":[
        {"kind":"tool","label":"Python","tool":"ipython","status":"ok","call_id":"execution",
        "result_preview":variant1_runtime::display::text(&json!(result.text),800,true)}]}),
    )?;
    ledger.settle(
        &chat,
        "run",
        "admission",
        &json!({"run_id":"run","status":"ok","settled":true,"settled_at":5.25}),
        "Done",
    )?;
    let report = store.turn_changes(&ledger, &tools, &chat, "run")?;
    assert_eq!(report["truncated"], false);
    let cell = item(&report, "kind", "cell");
    assert_eq!(cell["status"], "ok");
    assert_eq!(cell["verification"], "current");
    assert!(cell["result_preview"].as_str().unwrap().contains("A 7"));
    assert_eq!(cell["sequence"], 1);
    assert_eq!(report["items"][0]["status"], "unknown_effect");
    assert_eq!(report["items"][0]["kind"], "check");
    assert_eq!(report["items"][0]["exit_code"], 8);
    assert!(report["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["label"] == "Command check"
            && row["exit_code"] == 0
            && row["status"] == "ok"));
    assert_eq!(item(&report, "label", "Command exit")["exit_code"], 9);
    assert_eq!(item(&report, "label", "Command exit")["status"], "error");
    assert_eq!(item(&report, "path", "report.csv")["artifact_ref"], blob);
    assert_eq!(item(&report, "action", "delete")["verification"], "current");
    assert_eq!(item(&report, "action", "add")["verification"], "current");
    assert_eq!(item(&report, "action", "update")["verification"], "current");
    for secret in [
        "private_sample",
        "unrelated",
        "untracked",
        "artifact contents",
        "hidden command",
        "old row",
        "name,total",
        root.to_str().unwrap(),
    ] {
        assert!(!report.to_string().contains(secret), "unexpected {secret}");
    }
    manager.shutdown().await?;
    tools.shutdown()?;
    drop((tools, manager, ledger, store));
    let (manager, tools) = offline(&root)?;
    let store = SessionStore::open(&root)?;
    let ledger = Ledger::open(&root)?;
    ledger.startup()?;
    let recheck = || store.turn_changes(&ledger, &tools, &chat, "run");
    assert_eq!(recheck()?, report);
    let receipts = root.join("data/file-patches/receipts");
    let backup = root.join("receipt-backup");
    fs::rename(&receipts, &backup)?;
    let without_receipt = recheck()?;
    assert_eq!(
        item(&without_receipt, "label", "Patch receipt unconfirmed")["status"],
        "unknown_effect"
    );
    assert!(without_receipt["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["kind"] != "patch"));
    assert!(!receipts.exists());
    fs::rename(backup, &receipts)?;
    let digest = cell["artifact_ref"]
        .as_str()
        .unwrap()
        .strip_prefix("artifact://sha256/")
        .unwrap();
    let file = root
        .join("data/astb/artifacts")
        .join(&digest[..2])
        .join(&digest[2..4])
        .join(digest);
    let original = fs::read(&file)?;
    let corrupted = vec![b'@'; original.len()];
    fs::write(&file, corrupted)?;
    let damaged = recheck()?;
    let unverified = item(&damaged, "kind", "cell");
    assert_eq!(unverified["verification"], "unverified");
    assert!(unverified.get("artifact_ref").is_none() && unverified.get("result_preview").is_none());
    fs::write(file, original)?;
    assert_eq!(recheck()?, report);
    fs::write(cwd.join("sub/one.csv"), "now different")?;
    fs::remove_file(cwd.join("second.csv"))?;
    fs::write(cwd.join("remove.txt"), "new file")?;
    let changed = recheck()?;
    assert_eq!(
        item(&changed, "action", "delete")["verification"],
        "changed"
    );
    assert_eq!(item(&changed, "action", "add")["verification"], "missing");
    assert_eq!(
        item(&changed, "action", "update")["verification"],
        "changed"
    );
    assert_eq!(
        item(&changed, "action", "update")["id"],
        item(&report, "action", "update")["id"]
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        fs::rename(cwd.join("sub"), root.join("outside"))?;
        symlink(root.join("outside"), cwd.join("sub"))?;
        symlink(cwd.join("unrelated.txt"), cwd.join("second.csv"))?;
        fs::hard_link(cwd.join("report.csv"), root.join("link"))?;
        let unsafe_paths = recheck()?;
        for key in ["add", "update"] {
            assert_eq!(
                item(&unsafe_paths, "action", key)["verification"],
                "unverified"
            );
        }
        assert_eq!(
            item(&unsafe_paths, "path", "report.csv")["verification"],
            "unverified"
        );
    }
    let other = root.join("other");
    fs::create_dir(&other)?;
    fs::write(other.join("second.csv"), "B,4\n")?;
    store.set_project_snapshot(&chat, other.to_str())?;
    let moved = recheck()?;
    assert_eq!(item(&moved, "action", "add")["verification"], "earlier");
    assert!(item(&moved, "action", "add").get("path").is_none());
    store.set_project_snapshot(&chat, cwd.to_str())?;
    assert_eq!(
        item(&recheck()?, "action", "add")["verification"],
        "earlier"
    );
    assert_eq!(fs::read(cwd.join("unrelated.txt"))?, b"keep");
    manager.shutdown().await?;
    tools.shutdown()
}
