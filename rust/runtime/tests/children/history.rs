use super::*;
use std::fs;

fn legacy(root: &Path) -> Result<Connection> {
    fs::create_dir_all(root)?;
    let db = Connection::open(root.join("astb.sqlite3"))?;
    db.execute_batch(
        "PRAGMA journal_mode=WAL;
         CREATE TABLE astb_child_handle(
            child_id TEXT PRIMARY KEY,child_chat_id TEXT,parent_chat_id TEXT,name TEXT,
            status TEXT,created_at REAL,run_generation INTEGER DEFAULT 1,
            usage_json TEXT DEFAULT '{\"total_tokens\":12,\"other\":\"hidden\"}',
            deletion_state TEXT DEFAULT '',context_text TEXT DEFAULT 'hidden',
            work_job_id TEXT DEFAULT 'hidden',result_text TEXT DEFAULT 'hidden');
         INSERT INTO astb_child_handle(child_id,child_chat_id,parent_chat_id,name,status,created_at)
         VALUES ('before','childchat_one','parent','first','completed',1),
                ('sub','childchat_two','childchat_one','second','failed',2),
                ('elsewhere','childchat_three','sibling','hidden','running',3),
                ('removed','childchat_four','parent','hidden','cancelled',4),
                ('nested','childchat_five','childchat_four','hidden','completed',5);
         UPDATE astb_child_handle SET deletion_state='cleaning' WHERE child_id='removed';",
    )?;
    Ok(db)
}

fn observe(work: &Work, root: &Path, request: &Value) -> Result<Value> {
    work.transaction(|db| children::read_history(db, root, request))
}

fn request(action: &str) -> Value {
    json!({"action":action,"parent_chat_id":PARENT})
}

#[test]
fn cold_history_is_noncreating_scoped_and_exposes_no_legacy_handles() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("astb δ");
    let work = Work::memory()?;
    let tree = request("tree");
    let mut db = work.0.lock().unwrap();
    db.execute_batch("PRAGMA query_only=ON")?;
    assert!(children::read_history(&db, &root, &tree).is_err());
    let tx = db.transaction()?;
    let read = |req: Value| children::read_history(&tx, &root, &req);
    let cold = read(tree.clone())?;
    assert_eq!(cold["items"], json!([]));
    assert!(cold.get("legacy_read_only").is_none());
    assert_eq!(read(request("list"))?, json!([]));
    assert_eq!(read(request("wait"))?["settled"], true);
    assert!(!root.exists());
    let source = legacy(&root)?;
    let live = read(tree.clone())?;
    drop(source);
    let path = root.join("astb.sqlite3");
    let before = fs::read(&path)?;
    let history = read(tree)?;
    assert_eq!(live, history);
    assert_eq!(history["legacy_read_only"], 2);
    assert_eq!(history["legacy_incomplete"], false);
    assert_eq!(history["statuses"], json!({"completed":1,"failed":1}));
    assert_eq!(history["items"][0]["child_id"], "before");
    assert_eq!(history["items"][1]["depth"], 2);
    assert_eq!(history["items"][1]["usage"], json!({"total_tokens":12}));
    assert!(!history.to_string().contains("hidden"));
    for item in history["items"].as_array().unwrap() {
        assert_eq!(item["source"], "legacy");
        assert_eq!(item["read_only"], true);
        for key in [
            "handle",
            "work_job_id",
            "report",
            "task",
            "context",
            "_dispatch",
        ] {
            assert!(item.get(key).is_none());
        }
    }
    for action in ["list", "wait"] {
        assert!(read(request(action))
            .unwrap_err()
            .to_string()
            .contains("children.tree()"));
    }
    for action in ["spawn", "inspect", "restart", "cancel", "send", "refresh"] {
        let mut req = request(action);
        req["child_id"] = "before".into();
        assert!(read(req).is_err());
    }
    for target in ["before", "elsewhere"] {
        let mut req = request("wait");
        req["targets"] = json!([target]);
        assert!(read(req).is_err());
    }
    assert_eq!(
        tx.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name LIKE 'runtime_child%'",
            [],
            |r| r.get::<_, u32>(0)
        )?,
        0
    );
    assert_eq!(fs::read(path)?, before);
    assert_eq!(fs::read_dir(root)?.count(), 1);
    Ok(())
}

#[test]
fn native_rows_take_precedence_over_legacy_id_and_chat_collisions() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let db = legacy(root)?;
    let work = Work::memory()?;
    let current = work.apply(&submission(PARENT, "live"))?;
    let sibling = work.apply(&submission("sibling", "foreign"))?;
    db.execute("INSERT INTO astb_child_handle(child_id,child_chat_id,parent_chat_id,name,status,created_at)
        VALUES (?1,'childchat_conflict','parent','hidden','completed',6),
               ('forged','childchat_extra','childchat_conflict','hidden','completed',7),
               ('shadow',?2,'parent','hidden','failed',8),
               (?3,'childchat_forged','parent','hidden','interrupted',9)",
        params![current["child_id"].as_str(),current["child_chat_id"].as_str(),sibling["child_id"].as_str()])?;
    let read = |v: Value| observe(&work, root, &v);
    let mut tree = request("tree");
    let result = read(tree.clone())?;
    assert_eq!(result["legacy_read_only"], 2);
    assert_eq!(result["legacy_incomplete"], true);
    assert_eq!(result["truncated"], true);
    assert!(!result.to_string().contains("hidden"));
    assert_eq!(result["items"][0]["child_id"], current["child_id"]);
    assert!(result["items"][0].get("read_only").is_none());
    tree["limit"] = 1.into();
    let one = read(tree)?;
    assert_eq!(one["total"], 1);
    assert_eq!(one["statuses"], json!({"queued":1}));
    assert_eq!(one["items"][0]["child_id"], current["child_id"]);
    let handles = read(request("list"))?;
    assert_eq!(handles.as_array().unwrap().len(), 1);
    assert_eq!(handles[0]["child_id"], current["child_id"]);
    assert_eq!(handles[0]["legacy_read_only"], 2);
    let waiting = read(request("wait"))?;
    assert_eq!(waiting["selected_count"], 1);
    assert_eq!(waiting["settled"], false);
    assert_eq!(waiting["legacy_read_only"], 2);
    let mut explicit = request("wait");
    explicit["targets"] = json!([handle(&current)]);
    assert_eq!(read(explicit.clone())?, work.apply(&explicit)?);
    explicit["targets"] = json!([handle(&sibling)]);
    assert!(read(explicit).is_err());
    work.transaction(|db| {
        db.execute(
            "INSERT INTO runtime_child_tombstone(parent_chat_id,started_at) VALUES(?,1)",
            [PARENT],
        )?;
        Ok(())
    })?;
    assert!(read(request("tree")).is_err());
    Ok(())
}

#[test]
fn legacy_history_refuses_missing_wal_index_and_ambiguous_descendants() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let db = legacy(root)?;
    db.execute("INSERT INTO astb_child_handle(child_id,child_chat_id,parent_chat_id,name,status,created_at)
        VALUES ('foreign','childchat_one','sibling','hidden','completed',6)",[])?;
    let work = Work::memory()?;
    let response = observe(&work, root, &request("tree"))?;
    assert_eq!(response["legacy_incomplete"], true);
    assert_eq!(response["items"], json!([]));
    drop(db);
    fs::write(root.join("astb.sqlite3-wal"), b"uncheckpointed")?;
    assert!(observe(&work, root, &request("tree")).is_err());
    assert!(!root.join("astb.sqlite3-shm").exists());
    Ok(())
}

#[tokio::test]
async fn cpython_tree_discloses_history_but_only_native_children_get_handles() -> Result<()> {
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
        eprintln!("Skipping child history cells without checkout Python");
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let astb = root.join("data/astb");
    let work = Work::memory()?;
    let scope = work.clone();
    let mut registry = ToolRegistry::default();
    let history = astb.clone();
    children::register(
        &mut registry,
        Arc::new(move |req| {
            if matches!(req["action"].as_str(), Some("tree" | "list" | "wait")) {
                observe(&scope, &history, req)
            } else {
                scope.apply(req)
            }
        }),
    )?;
    let manager = KernelManager::open(KernelConfig::source(app, root, "history")?)?;
    let tools = ToolRuntime::with_registry(root, "history", &manager, registry)?;
    drop(legacy(&astb)?);
    let test = async {
        cell(
            &manager,
            &tools,
            root,
            PARENT,
            "prior",
            r#"
history = children.tree()
assert history["total"] == 2 and history["legacy_read_only"] == 2
assert all(item["read_only"] and "handle" not in item for item in history["items"])
for operation in (children.list, children.wait):
    try:
        operation()
    except Variant1CapabilityError as exc:
        assert "children.tree()" in str(exc), exc
    else:
        raise AssertionError("A history-only roster was silently reported as empty")
"#,
        )
        .await?;
        let live = work.apply(&submission(PARENT, "new"))?;
        let id = cell(
            &manager,
            &tools,
            root,
            PARENT,
            "mixed",
            r#"
handles = children.list()
assert len(handles) == 1 and handles[0].metadata["legacy_read_only"] == 2
assert handles[0].inspect()["status"] == "queued"
assert children.tree()["total"] == 3
assert children.wait()["items"][0]["handle"].id == handles[0].id
try:
    children.wait(targets=["before"])
except Variant1CapabilityError:
    pass
else:
    raise AssertionError("Legacy row minted a waiting handle")
print(handles[0].id)
"#,
        )
        .await?;
        assert_eq!(id.trim(), live["child_id"].as_str().unwrap());
        cell(
            &manager,
            &tools,
            root,
            "other",
            "isolated",
            r#"
assert children.list() == []
assert children.tree()["total"] == 0
assert "legacy_read_only" not in children.wait()
"#,
        )
        .await?;
        assert_eq!(work.apply(&request("list"))?.as_array().unwrap().len(), 1);
        Ok::<_, anyhow::Error>(())
    }
    .await;
    manager.shutdown().await?;
    tools.shutdown()?;
    test
}
