use anyhow::{ensure, Result};
use rusqlite::Connection;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{fs, path::Path, process::Command};
use variant1_runtime::{
    broker::{worker_runtime_id, ToolRuntime},
    kernel::{CellRequest, KernelConfig, KernelManager},
};

const TASK: &str = "worker:automation:daily-digest";
const KEY: &str = "daily digest";
const CHILD: &str = "childchat_example";
const PARENT: &str = "parent";

struct Host {
    manager: KernelManager,
    tools: ToolRuntime,
}

impl Host {
    fn open(root: &Path) -> Result<Self> {
        let config = KernelConfig::packaged(&std::env::current_exe()?, root, "worker-test")?;
        let manager = KernelManager::open(config)?;
        let tools = ToolRuntime::open(root, "worker-test", &manager)?;
        Ok(Self { manager, tools })
    }

    fn cell(&self, root: &Path, chat: &str, run: &str) -> Result<CellRequest> {
        Ok(CellRequest {
            chat_id: chat.into(),
            run_id: run.into(),
            outer_tool_call_id: format!("outer-{run}"),
            execution_id: format!("cell-{run}"),
            generation: self.manager.generation(chat)?,
            cwd: root.to_owned(),
            namespace: json!({}),
            code: "raise AssertionError('never replay')".into(),
            timeout: None,
        })
    }

    fn automation(&self) -> Result<Value> {
        self.tools.worker_assignment("automation", KEY, None)
    }

    async fn close(self) -> Result<()> {
        self.manager.shutdown().await?;
        self.tools.shutdown()
    }
}

fn legacy(root: &Path) -> Result<Connection> {
    let dir = root.join("data/astb");
    fs::create_dir_all(&dir)?;
    let db = Connection::open(dir.join("astb.sqlite3"))?;
    db.execute_batch(include_str!(
        "../../host/src/sessions/interactive/schema.sql"
    ))?;
    db.execute_batch("CREATE TABLE astb_child_handle(child_id TEXT,child_chat_id TEXT,parent_chat_id TEXT,
        action_surface TEXT,status TEXT,deletion_state TEXT,run_generation INTEGER,
        usage_rollup_state TEXT,work_scope_json TEXT,outcome_run_id TEXT);
        INSERT INTO astb_child_handle VALUES ('child_1','childchat_example','parent','trusted-local.v1','completed','',7,
        'complete',json_object('chat_id','childchat_example'),'prior-run');")?;
    for (id, marker, graph) in [
        (TASK, "worker:automation", "worker.ipython.v2"),
        (PARENT, "complete", "chat.ipython.v2"),
        (CHILD, "child:parent", "chat.ipython.v2"),
    ] {
        db.execute("INSERT INTO astb_chat_runtime(chat_id,lifecycle_state,action_surface,provider_tool_schema_revision,
            graph_revision,catalog_release_id,environment_digest,trust_profile,kernel_generation,disclosure_profile_id,
            disclosure_profile_revision,creation_saga_state,selected_category_id,mount_revision,created_at,updated_at)
            VALUES(?1,'active','trusted-local.v1','ipython.portable.v6',?2,'',?3,'trusted-local.v1',6,
            'disclosure.topk.v1','1',?4,'build',3,10,10)",(id,graph,"a".repeat(64),marker))?;
    }
    Ok(db)
}

fn receipts(root: &Path) -> Result<Connection> {
    Ok(Connection::open(
        root.join("data/astb/kernel-tool-receipts.sqlite3"),
    )?)
}

fn records(db: &Connection, table: &str) -> Result<usize> {
    Ok(
        db.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
            row.get(0)
        })?,
    )
}

fn snapshot(root: &Path) -> Result<std::collections::BTreeMap<String, String>> {
    let mut files = std::collections::BTreeMap::new();
    for entry in fs::read_dir(root.join("data/astb"))? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type()?.is_file() && !name.ends_with("-shm") {
            let fingerprint = match fs::read(entry.path()) {
                Ok(bytes) => format!("{:x}", Sha256::digest(bytes)),
                #[cfg(windows)]
                Err(error)
                    if error.raw_os_error() == Some(33)
                        && matches!(
                            name.as_str(),
                            "kernel-cells.sqlite3.owner.lock"
                                | "kernels.owner.lock"
                                | "kernel-tool-receipts.sqlite3.owner.lock"
                        ) =>
                {
                    let info = entry.metadata()?;
                    format!(
                        "held:{}:{:?}:{:?}",
                        info.len(),
                        info.created()?,
                        info.modified()?
                    )
                }
                Err(error) => return Err(error.into()),
            };
            files.insert(name, fingerprint);
        }
    }
    Ok(files)
}

#[tokio::test]
async fn listing_workers_never_claims_a_key_starts_a_kernel_or_mounts_a_category() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let host = Host::open(root)?;
    let absent = snapshot(root)?;
    assert_eq!(host.tools.worker_status("automation", KEY)?, None);
    assert_eq!(host.tools.worker_status("child", CHILD)?, None);
    assert_eq!(snapshot(root)?, absent);
    let db = legacy(root)?;
    db.execute_batch("PRAGMA journal_mode=WAL; UPDATE astb_chat_runtime SET mount_revision=7;")?;
    let before = snapshot(root)?;
    let status = host.tools.worker_status("automation", KEY)?.unwrap();
    assert_eq!(status["runtime_id"], TASK);
    assert_eq!(status["lifecycle_state"], "active");
    assert_eq!(status["assignment_state"], "pinned");
    assert_eq!(status["selected_category_id"], "build");
    assert_eq!(status["mount_revision"], 7);
    assert_eq!(status["restricted"], true);
    for private in [
        "legacy",
        "environment_digest",
        "budget_limits",
        "budget_used",
        "identity_json",
        "key_hash",
        "capabilities",
    ] {
        assert!(status.get(private).is_none());
    }
    let child = host.tools.worker_status("child", CHILD)?.unwrap();
    assert_eq!(child["parent_chat_id"], PARENT);
    assert_eq!(snapshot(root)?, before);
    assert!(host.manager.live_inventory()?.is_empty());
    let receipt = receipts(root)?;
    assert_eq!(records(&receipt, "kernel_worker_binding")?, 0);
    assert_eq!(records(&receipt, "kernel_worker_profile")?, 0);
    db.execute(
        "UPDATE astb_chat_runtime SET continuation_state='paused_budget_exhausted' WHERE chat_id=?",
        [TASK],
    )?;
    assert!(host.tools.worker_status("automation", KEY).is_err());
    db.execute(
        "UPDATE astb_chat_runtime SET continuation_state='ready' WHERE chat_id=?",
        [TASK],
    )?;
    drop(db);
    let file = root.join("data/astb/astb.sqlite3");
    let closed = fs::read(&file)?;
    assert_eq!(
        host.tools.worker_status("automation", KEY)?,
        Some(status.clone())
    );
    assert_eq!(fs::read(file)?, closed);
    assert_eq!(host.automation()?, status);
    assert!(host
        .tools
        .worker_status("automation", "daily-digest")
        .is_err());
    assert_eq!(records(&receipt, "kernel_worker_binding")?, 1);
    drop(receipt);
    host.close().await?;
    let cold = Host::open(root)?;
    let before = snapshot(root)?;
    assert_eq!(cold.tools.worker_status("automation", KEY)?, Some(status));
    assert!(cold
        .tools
        .worker_status("automation", "daily-digest")
        .is_err());
    assert_eq!(snapshot(root)?, before);
    cold.close().await
}

#[tokio::test]
async fn worker_prompt_requires_a_durable_admission_and_the_current_receipt() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let host = Host::open(root)?;
    let db = legacy(root)?;
    db.execute_batch("PRAGMA journal_mode=WAL;")?;
    let passive = host.tools.worker_status("automation", KEY)?.unwrap();
    let before = snapshot(root)?;
    let prompt = |key: &str, receipt: &Value| {
        host.tools
            .worker_prompt("automation", key, None, receipt, true)
    };
    assert!(prompt(KEY, &passive).is_err());
    assert_eq!(snapshot(root)?, before);
    let admitted = host.automation()?;
    assert_eq!(admitted, passive);
    let pinned = snapshot(root)?;
    let text = prompt(KEY, &admitted)?;
    for expected in [
        "This automation worker",
        "Current category is build.",
        "tools.read_file",
        "tools.glob",
        "tools.grep",
        "tools.run_command",
        "artifacts.manifest",
        "session.status",
        "toolbelt.search",
        "toolbelt.mount",
    ] {
        assert!(text.contains(expected), "missing {expected}");
    }
    for absent in [
        TASK,
        KEY,
        "tools.web_search",
        "tools.apply_patch",
        "tools.ask_user",
        "browser.",
        "computer.",
        "children.",
        "peers.",
        "connectors.",
        "session.report_outcome",
        "session.context",
        "session.checkpoint",
        "toolbelt.mutate",
    ] {
        assert!(!text.contains(absent), "unexpected {absent}");
    }
    assert!(prompt("daily-digest", &admitted).is_err());
    assert!(host
        .tools
        .worker_prompt("automation", KEY, Some(PARENT), &admitted, false)
        .is_err());
    assert!(host
        .tools
        .worker_prompt("child", CHILD, Some(PARENT), &admitted, false)
        .is_err());
    let mut forged = admitted.clone();
    forged["extra"] = json!("forged");
    assert!(prompt(KEY, &forged).is_err());
    assert_eq!(snapshot(root)?, pinned);
    host.tools
        .select_worker(TASK, "explore", "automation", KEY)?;
    let selected = snapshot(root)?;
    assert!(prompt(KEY, &admitted).is_err());
    let latest = host.tools.worker_status("automation", KEY)?.unwrap();
    assert!(prompt(KEY, &latest)?.contains("Current category is explore."));
    assert_eq!(snapshot(root)?, selected);
    assert!(host.manager.live_inventory()?.is_empty());
    drop(db);
    host.close().await
}

#[tokio::test]
async fn worker_prompt_retains_child_layout_and_omits_disabled_services() -> Result<()> {
    use std::sync::Arc;
    use variant1_runtime::{
        broker::ToolRegistry, children, context::SessionContext, skills, web_search,
    };

    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let open = |enable_context: bool| -> Result<Host> {
        let manager = KernelManager::open(KernelConfig::packaged(
            &std::env::current_exe()?,
            root,
            "worker-test",
        )?)?;
        let mut registry = ToolRegistry::default();
        children::register(
            &mut registry,
            Arc::new(|_| anyhow::bail!("unexpected child call")),
        )?;
        if enable_context {
            SessionContext::open(
                &root.join("data"),
                &manager,
                Arc::new(|_| anyhow::bail!("unexpected context read")),
            )?
            .register(&mut registry)?;
        }
        let mut skill = skills::descriptor();
        skill["methods"][1]["enabled"] = false.into();
        skill["methods"][0]["description"] = "untrusted prompt text".into();
        registry.register(skill, |_, _| panic!("unexpected skill call"))?;
        registry.register(web_search::descriptor(), |_, _| panic!("unexpected search"))?;
        let tools = ToolRuntime::with_registry(root, "worker-test", &manager, registry)?;
        Ok(Host { manager, tools })
    };
    let previous = {
        let prior = open(false)?;
        let receipt = prior
            .tools
            .worker_assignment("child", CHILD, Some(PARENT))?;
        prior.close().await?;
        receipt
    };
    let host = open(true)?;
    let child = "childchat_new";
    let fresh = host.tools.worker_assignment("child", child, Some(PARENT))?;
    let task = host.automation()?;
    let before = snapshot(root)?;
    let old = host
        .tools
        .worker_prompt("child", CHILD, Some(PARENT), &previous, true)?;
    let new = host
        .tools
        .worker_prompt("child", child, Some(PARENT), &fresh, true)?;
    assert!(!old.contains("session.context"));
    assert!(new.contains("session.context"));
    for text in [&old, &new] {
        assert!(text.contains("This child worker"));
        assert!(text.contains("session.report_outcome"));
        assert!(text.contains("tools.web_search"));
        assert!(text.contains("skills.search"));
        for absent in [
            PARENT,
            CHILD,
            child,
            "children.",
            "skills.inspect",
            "untrusted prompt text",
        ] {
            assert!(!text.contains(absent), "unexpected {absent}");
        }
    }
    for wrong in [None, Some("other-parent")] {
        assert!(host
            .tools
            .worker_prompt("child", child, wrong, &fresh, false)
            .is_err());
    }
    assert!(host
        .tools
        .worker_prompt("child", child, Some(PARENT), &previous, false)
        .is_err());
    let automated = host
        .tools
        .worker_prompt("automation", KEY, None, &task, false)?;
    assert!(!automated.contains("session.context"));
    assert!(!automated.contains("session.report_outcome"));
    assert!(!automated.contains("tools.web_search"));
    assert!(host
        .tools
        .worker_prompt("automation", KEY, None, &task, true)?
        .contains("tools.web_search"));
    assert!(host.manager.live_inventory()?.is_empty());
    assert_eq!(snapshot(root)?, before);
    host.close().await
}

#[tokio::test]
async fn preexisting_receipt_key_is_respected_without_upgrading_on_status_or_collision(
) -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let dir = root.join("data/astb");
    fs::create_dir_all(&dir)?;
    let db = receipts(root)?;
    db.execute_batch("CREATE TABLE kernel_worker_binding(chat_id TEXT PRIMARY KEY, source TEXT NOT NULL,key_hash TEXT NOT NULL);")?;
    let hash = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&json!(["automation", KEY]))?)
    );
    db.execute(
        "INSERT INTO kernel_worker_binding VALUES (?1,'automation',?2)",
        (TASK, &hash),
    )?;
    let host = Host::open(root)?;
    let info = host.tools.worker_status("automation", KEY)?.unwrap();
    assert!(host
        .tools
        .worker_prompt("automation", KEY, None, &info, false)
        .is_err());
    assert!(host
        .tools
        .worker_status("automation", "daily-digest")
        .is_err());
    assert!(host
        .tools
        .worker_assignment("automation", "daily-digest", None)
        .is_err());
    assert_eq!(records(&db, "kernel_worker_profile")?, 0);
    assert_eq!(host.automation()?, info);
    assert_eq!(records(&db, "kernel_worker_profile")?, 1);
    assert_eq!(
        db.query_row("SELECT key_hash FROM kernel_worker_binding", [], |r| r
            .get::<_, String>(
            0
        ))?,
        hash
    );
    host.close().await
}

#[tokio::test]
async fn orphaned_threads_and_children_cannot_be_claimed_as_new_workers() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let db = legacy(root)?;
    db.execute(
        "DELETE FROM astb_chat_runtime WHERE chat_id=?1 OR chat_id=?2",
        (TASK, CHILD),
    )?;
    db.execute_batch("CREATE TABLE chat_thread_ref (chat_id TEXT,thread_id TEXT,source TEXT);")?;
    db.execute(
        "INSERT INTO chat_thread_ref VALUES (?,'prior-job','automation')",
        [TASK],
    )?;
    let host = Host::open(root)?;
    assert!(host.automation().is_err());
    assert!(host
        .tools
        .worker_assignment("child", CHILD, Some(PARENT))
        .is_err());
    assert_eq!(records(&receipts(root)?, "kernel_worker_binding")?, 0);
    assert_eq!(host.tools.worker_status("automation", "other")?, None);
    host.tools.worker_assignment("automation", "other", None)?;
    host.close().await
}

#[tokio::test]
async fn assignment_pins_ownership_and_categories_across_cold_starts_without_legacy_writes(
) -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    drop(legacy(root)?);
    let old = root.join("data/astb/astb.sqlite3");
    let before = fs::read(&old)?;
    let first = Host::open(root)?;
    let assignment = first.automation()?;
    assert_eq!(assignment["runtime_id"], TASK);
    assert_eq!(assignment["graph_revision"], "worker.ipython.v2");
    assert_eq!(
        assignment["provider_tool_schema_revision"],
        "ipython.portable.v6"
    );
    assert_eq!(assignment["selected_category_id"], "build");
    assert_eq!(assignment["mount_revision"], 3);
    assert_eq!(assignment["restricted"], true);
    assert_eq!(assignment["mutation_enabled"], false);
    assert!(assignment.get("legacy").is_none());
    assert_eq!(first.manager.generation(TASK)?, 7);
    assert!(first
        .tools
        .worker_assignment("automation", "daily-digest", None)
        .is_err());
    assert!(first
        .tools
        .worker_assignment("automation", KEY, Some(PARENT))
        .is_err());
    let mut req = first.cell(root, TASK, "current")?;
    first
        .tools
        .prepare_worker(&mut req, "", "automation", KEY)?;
    assert_eq!(req.namespace["selected_category_id"], "build");
    assert_eq!(
        req.namespace["worker"],
        json!({"source":"automation","restricted":true})
    );
    assert!(req.namespace["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["alias"] != "apply_patch"));
    let change = first
        .tools
        .select_worker(TASK, "explore", "automation", KEY)?;
    assert_eq!(change["mount_revision"], 4);
    first.close().await?;
    let second = Host::open(root)?;
    let next = second.automation()?;
    assert_eq!(next["selected_category_id"], "explore");
    assert_eq!(next["mount_revision"], 4);
    assert_eq!(next["catalog_release_id"], assignment["catalog_release_id"]);
    assert!(second
        .tools
        .worker_assignment("automation", "daily-digest", None)
        .is_err());
    second.close().await?;
    assert_eq!(fs::read(old)?, before);
    Ok(())
}

#[tokio::test]
async fn legacy_children_require_the_trusted_parent_and_terminal_ownership_record() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let db = legacy(root)?;
    let host = Host::open(root)?;
    let assign = |parent| host.tools.worker_assignment("child", CHILD, parent);
    assert!(assign(None).is_err());
    assert!(assign(Some("wrong")).is_err());
    assert!(assign(Some(CHILD)).is_err());
    assert!(host
        .tools
        .select_worker(CHILD, "build", "child", CHILD)
        .is_err());
    assert_eq!(records(&receipts(root)?, "kernel_worker_binding")?, 0);
    for status in ["running", "interrupted", "queued", "unknown_effect"] {
        db.execute("UPDATE astb_child_handle SET status=?", [status])?;
        assert!(assign(Some(PARENT)).is_err());
    }
    db.execute("UPDATE astb_child_handle SET status='completed'", [])?;
    db.execute(
        "UPDATE astb_child_handle SET usage_rollup_state='pending'",
        [],
    )?;
    assert!(assign(Some(PARENT)).is_err());
    db.execute("UPDATE astb_child_handle SET usage_rollup_state='complete',work_scope_json=json_object('chat_id',?)",[PARENT])?;
    assert!(assign(Some(PARENT)).is_err());
    db.execute(
        "UPDATE astb_child_handle SET work_scope_json=json_object('chat_id',?)",
        [CHILD],
    )?;
    let receipt = assign(Some(PARENT))?;
    assert_eq!(receipt["parent_chat_id"], PARENT);
    assert_eq!(receipt["graph_revision"], "worker.ipython.v2");
    let mut prior = host.cell(root, CHILD, "prior-run")?;
    assert!(host
        .tools
        .prepare_worker(&mut prior, "", "child", CHILD)
        .is_err());
    assert_eq!(prior.namespace, json!({}));
    let mut cell = host.cell(root, CHILD, "child-run")?;
    cell.namespace = json!({"work_scope":{"chat_id":CHILD},"parent_chat_id":"not-an-owner"});
    host.tools.prepare_worker(&mut cell, "", "child", CHILD)?;
    assert!(cell.namespace.get("parent_chat_id").is_none());
    db.execute("UPDATE astb_child_handle SET run_generation=8", [])?;
    assert!(assign(Some(PARENT)).is_err());
    db.execute("UPDATE astb_child_handle SET run_generation=7", [])?;
    db.execute(
        "UPDATE astb_chat_runtime SET continuation_state='paused_budget_exhausted' WHERE chat_id=?",
        [PARENT],
    )?;
    assert!(host
        .tools
        .select_worker(CHILD, "build", "child", CHILD)
        .is_err());
    db.execute(
        "UPDATE astb_chat_runtime SET continuation_state='ready' WHERE chat_id=?",
        [PARENT],
    )?;
    db.execute(
        "INSERT INTO astb_child_handle SELECT * FROM astb_child_handle",
        [],
    )?;
    assert!(assign(Some(PARENT)).is_err());
    host.close().await
}

#[tokio::test]
async fn admission_rechecks_schema_authority_and_pinned_profile_after_mount() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let db = legacy(root)?;
    let host = Host::open(root)?;
    host.automation()?;
    host.tools.select_worker(TASK, "build", "automation", KEY)?;
    for change in [
        "creation_saga_state='complete'",
        "trust_profile='untrusted'",
        "action_surface='other'",
        "graph_revision='chat.ipython.v2'",
        "provider_tool_schema_revision='ipython.portable.v5'",
        "disclosure_profile_id='different'",
        "disclosure_profile_revision='2'",
        "continuation_state='paused_budget_exhausted'",
        "lifecycle_state='deleting'",
        "tombstoned_at=10",
        "selected_category_id='unknown'",
        "selected_category_id='operate'",
        "mount_revision=0",
        "environment_digest=replace(environment_digest,'a','b')",
        "catalog_release_id='different'",
        "mutation_write_enabled=1",
        "overlay_revision=1",
        r#"budget_limits_json='{"tokens":1}',budget_used_json='{"tokens":1}'"#,
        "budget_used_json='[]'",
    ] {
        db.execute(
            "CREATE TEMP TABLE saved AS SELECT * FROM astb_chat_runtime WHERE chat_id=?",
            [TASK],
        )?;
        db.execute(
            &format!("UPDATE astb_chat_runtime SET {change} WHERE chat_id=?"),
            [TASK],
        )?;
        assert!(host.automation().is_err(), "{change}");
        assert!(
            host.tools
                .select_worker(TASK, "build", "automation", KEY)
                .is_err(),
            "{change}"
        );
        db.execute("DELETE FROM astb_chat_runtime WHERE chat_id=?", [TASK])?;
        db.execute_batch("INSERT INTO astb_chat_runtime SELECT * FROM saved; DROP TABLE saved;")?;
    }
    host.automation()?;
    db.execute("DELETE FROM astb_chat_runtime WHERE chat_id=?", [TASK])?;
    assert!(host.automation().is_err());
    host.close().await
}

#[tokio::test]
async fn imported_outer_tool_calls_are_never_submitted_as_a_fresh_worker_run() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let db = legacy(root)?;
    let host = Host::open(root)?;
    for state in ["dispatched", "succeeded", "failed", "unknown_effect"] {
        db.execute("INSERT INTO astb_outer_tool_call(chat_id,run_id,call_id,tool_name,request_fingerprint,state,created_at,updated_at)
            VALUES (?1,?2,'previous-call','ipython','digest',?2,0,0)",(TASK,state))?;
        let mut request = host.cell(root, TASK, state)?;
        assert!(host
            .tools
            .prepare_worker(&mut request, "build", "automation", KEY)
            .is_err());
        assert_eq!(request.namespace, json!({}));
    }
    db.execute("INSERT INTO astb_run_settlement(chat_id,admission_id,run_id,receipt_json,final_reply,reply_truncated,settled_at)
        VALUES (?,'complete','settled','{}','',0,10)",[TASK])?;
    db.execute(
        "INSERT INTO astb_budget_charge(chat_id,run_id,usage_json,event_id,created_at)
         VALUES (?,'charged','{}','prior-charge',10)",
        [TASK],
    )?;
    for run in ["settled", "charged"] {
        let mut request = host.cell(root, TASK, run)?;
        assert!(host
            .tools
            .prepare_worker(&mut request, "build", "automation", KEY)
            .is_err());
    }
    let mut fresh = host.cell(root, TASK, "new-assignment")?;
    host.tools
        .prepare_worker(&mut fresh, "build", "automation", KEY)?;
    assert_eq!(records(&receipts(root)?, "kernel_tool_admission")?, 0);
    assert_eq!(records(&db, "astb_outer_tool_call")?, 4);
    host.close().await
}

#[tokio::test]
async fn unassigned_child_select_and_prepare_deny_namespace_authority_without_writes() -> Result<()>
{
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let host = Host::open(root)?;
    let mut cell = host.cell(root, CHILD, "attempt")?;
    let spoof =
        json!({"scope":{"chat_id":PARENT},"work_scope":{"chat_id":CHILD},"parent_chat_id":PARENT});
    cell.namespace = spoof.clone();
    let receipt = receipts(root)?;
    let before = snapshot(root)?;
    assert!(host
        .tools
        .select_worker(CHILD, "build", "child", CHILD)
        .is_err());
    assert!(host
        .tools
        .prepare_worker(&mut cell, "build", "child", CHILD)
        .is_err());
    assert_eq!(cell.namespace, spoof);
    assert_eq!(host.tools.worker_status("child", CHILD)?, None);
    for table in [
        "kernel_worker_binding",
        "kernel_worker_profile",
        "kernel_tool_admission",
        "kernel_tool_outcome",
    ] {
        assert_eq!(records(&receipt, table)?, 0);
    }
    assert_eq!(snapshot(root)?, before);
    assert!(host.manager.live_inventory()?.is_empty());
    host.close().await
}

#[tokio::test]
async fn native_assignment_is_pin_only_and_parent_retirement_blocks_reuse() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let host = Host::open(root)?;
    assert_eq!(worker_runtime_id("automation", KEY)?, TASK);
    let status = host.automation()?;
    assert_eq!(status["selected_category_id"], "");
    assert_eq!(status["mount_revision"], 0);
    assert!(host
        .tools
        .select_worker("worker:automation:bad", "base", "automation", "bad")
        .is_err());
    let assigned = host.tools.worker_assignment("child", CHILD, Some(PARENT))?;
    assert_eq!(assigned["parent_chat_id"], PARENT);
    host.close().await?;
    let resumed = Host::open(root)?;
    assert!(resumed
        .tools
        .worker_assignment("child", CHILD, Some("other"))
        .is_err());
    assert_eq!(
        resumed
            .tools
            .worker_assignment("child", CHILD, Some(PARENT))?,
        assigned
    );
    resumed.manager.tombstone_chat(PARENT).await?;
    assert!(resumed
        .tools
        .worker_assignment("child", CHILD, Some(PARENT))
        .is_err());
    assert!(resumed
        .tools
        .select_worker(CHILD, "build", "child", CHILD)
        .is_err());
    resumed.manager.tombstone_chat(TASK).await?;
    assert!(resumed.automation().is_err());
    assert!(!root.join("data/astb/astb.sqlite3").exists());
    resumed.close().await
}

#[tokio::test]
async fn a_missing_assignment_release_cannot_skip_catalog_history() -> Result<()> {
    for statement in [
        "CREATE TABLE astb_mount_history(chat_id TEXT)",
        "CREATE TABLE session_catalog_release(release_id TEXT)",
    ] {
        let tmp = tempfile::tempdir()?;
        let db = legacy(tmp.path())?;
        db.execute_batch(statement)?;
        drop(db);
        let host = Host::open(tmp.path())?;
        assert!(host.automation().is_err());
        assert!(host
            .tools
            .worker_assignment("child", CHILD, Some(PARENT))
            .is_err());
        host.close().await?;
    }
    Ok(())
}

const PYTHON: &str = r#"
import pathlib,sys,json
from types import SimpleNamespace
sys.path.insert(0,sys.argv[1])
from artifacts.store import ContentAddressedArtifactStore
from capability_broker import CapabilityBroker
from runtime_profiles import identity_for_profile
from session_catalog.catalog import COVERED_BROKER_HANDLER_NAMES
from session_catalog.mutation import MUTATION_HANDLER
from session_catalog.profiles import ACTION_SURFACE
from session_catalog.service import CatalogService
from session_catalog.worker_surface import prepare_worker_surface
from session_runtime import SessionRuntimeRegistry, SessionRuntimeRepository
from tools import Tool, ToolRegistry
base = pathlib.Path.cwd() / 'data' / 'astb'
base.mkdir(parents=True,exist_ok=True)
repo = SessionRuntimeRepository(str(base/'astb.sqlite3'))
store = ContentAddressedArtifactStore(str(base/'artifacts'))
tools = ToolRegistry()
for row in json.loads(pathlib.Path('contracts.json').read_text()):
    item=row["binding"]
    methods=[dict(method, name=method["alias"]) for method in row["methods"]]
    tools.register(Tool(item["alias"],"Synthetic fixture",lambda:None,params=item["params"],
        handler_revision="worker.v1",schema_revision=item["schema_revision"],
        effect_class=item["effect_class"],object_methods=methods))
host = SimpleNamespace(version='0.1.0')
registry = SessionRuntimeRegistry(repo,identity_factory=lambda chat,new: identity_for_profile(host,catalog,ACTION_SURFACE))
broker = CapabilityBroker(registry=tools,runtime_registry=registry,
    enabled_resolver=lambda: {'read_file',MUTATION_HANDLER,'remote_handle_dispatch',*COVERED_BROKER_HANDLER_NAMES},
    artifact_store=store)
catalog = CatalogService(database_path=str(base/'astb.sqlite3'),artifact_store=store,registry=tools,
    broker=broker,runtime_registry=registry,enabled_resolver=broker.enabled_resolver)
host.require_runtime=lambda:SimpleNamespace(session_runtimes=registry,catalog=catalog)
assignment=prepare_worker_surface(host,source='automation',key='daily digest')
assert assignment['runtime_id']=='worker:automation:daily-digest'
assert [item['name'] for item in assignment['provider_specs']]==['ipython']
catalog.select(assignment['runtime_id'],'build')
registry.advance_kernel_generation(assignment['runtime_id'],generation_floor=8)
"#;

#[tokio::test]
async fn real_python_worker_profile_is_adopted_with_its_generation_and_restricted_catalog(
) -> Result<()> {
    let backend = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../backend")
        .canonicalize()?;
    let python = backend.join(if cfg!(windows) {
        ".venv/Scripts/python.exe"
    } else {
        ".venv/bin/python"
    });
    if !python.is_file() {
        eprintln!("Skipping Python worker handoff without the checkout Python environment");
        return Ok(());
    }
    let native = tempfile::tempdir()?;
    let seed = Host::open(native.path())?;
    let release = seed.automation()?["catalog_release_id"]
        .as_str()
        .unwrap()
        .to_owned();
    seed.close().await?;
    let bytes: Vec<u8> = Connection::open(native.path().join("data/astb/kernel-mounts.sqlite3"))?
        .query_row(
        "SELECT source FROM catalog_layouts WHERE release_id=?1",
        [release],
        |r| r.get(0),
    )?;
    let layout: Value = serde_json::from_slice(&bytes)?;
    for enabled in [false, true] {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let contracts = if enabled {
            layout["bindings"].clone()
        } else {
            json!([])
        };
        fs::write(root.join("contracts.json"), serde_json::to_vec(&contracts)?)?;
        let mut cmd = Command::new(&python);
        cmd.current_dir(root)
            .env_clear()
            .args(["-I", "-B", "-c", PYTHON])
            .arg(&backend);
        for name in ["PATH", "SYSTEMROOT", "WINDIR", "TMPDIR", "TEMP", "TMP"] {
            if let Some(value) = std::env::var_os(name) {
                cmd.env(name, value);
            }
        }
        let output = cmd
            .env("HOME", root)
            .env("USERPROFILE", root)
            .env("VARIANT1_DATA_DIR", root)
            .env("VARIANT1_CONFIG", root.join("config"))
            .env("VARIANT1_SECRETSTORE_KEY", root.join("test.key"))
            .env("VARIANT1_TEST_RUNTIME_ROOT", root)
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let profile = root.join("data/astb/astb.sqlite3");
        let before = fs::read(&profile)?;
        let host = Host::open(root)?;
        if !enabled {
            assert!(host.automation().is_err());
            assert!(host
                .tools
                .select_worker(TASK, "build", "automation", KEY)
                .is_err());
            host.close().await?;
            assert_eq!(fs::read(profile)?, before);
            continue;
        }
        let receipt = host.automation()?;
        assert_eq!(receipt["selected_category_id"], "build");
        assert_eq!(receipt["mount_revision"], 1);
        let mut req = host.cell(root, TASK, "after-migration")?;
        assert_eq!(req.generation, 10);
        host.tools.prepare_worker(&mut req, "", "automation", KEY)?;
        assert_eq!(req.namespace["worker"]["restricted"], true);
        assert_eq!(
            req.namespace["catalog_release_id"],
            receipt["catalog_release_id"]
        );
        assert_eq!(req.namespace["selected_category_id"], "build");
        host.close().await?;
        assert_eq!(fs::read(profile)?, before);
    }
    Ok(())
}

#[path = "worker_assignment/review.rs"]
mod review;
