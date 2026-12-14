use super::*;
use variant1_runtime::catalog::Catalog;

fn catalog(root: &Path) -> Result<Catalog> {
    Catalog::open(root, vec![children::descriptor()])
}

#[test]
fn cold_child_snapshot_never_initializes_a_store_and_checks_retirement() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let catalog = catalog(dir.path())?;
    let work = Work::memory()?;
    let mut db = work.0.lock().unwrap();
    assert!(catalog.child_inspection(&db, PARENT, "", 10).is_err());
    let tx = db.transaction()?;
    let initial = catalog.child_inspection(&tx, PARENT, "", 10)?;
    assert_eq!(
        initial,
        json!({"revision":0,"active":0,"blocked":0,"total":0,"children":[],"truncated":false})
    );
    assert!(catalog.child_inspection(&tx, PARENT, "unknown", 1).is_err());
    assert_eq!(
        tx.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name LIKE 'runtime_child%'",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        0
    );
    assert!(!dir.path().join("astb.sqlite3").exists());
    tx.execute_batch(include_str!("../../src/children/schema.sql"))?;
    tx.execute(
        "INSERT INTO runtime_child_tombstone(parent_chat_id,started_at) VALUES(?,1)",
        [PARENT],
    )?;
    assert!(catalog.child_inspection(&tx, PARENT, "", 1).is_err());
    Ok(())
}

#[test]
fn child_display_projects_only_verified_current_jobs_and_bounded_reports() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let catalog = catalog(dir.path())?;
    let work = Work::memory()?;
    let mut request = submission(PARENT, "first");
    request["context"] = "private-context".into();
    request["model_route"]["endpoint"] = "private-server".into();
    request["task"] = format!("task password=private-task {}", "δ".repeat(2020)).into();
    let first = work.apply(&request)?;
    work.apply(&submission(PARENT, "next"))?;
    let prior = work.transaction(|db| children::revision(db, PARENT))?;
    let foreign = work.apply(&submission("other", "third"))?;
    assert_eq!(
        prior,
        work.transaction(|db| children::revision(db, PARENT))?
    );
    let id = first["child_id"].as_str().unwrap();
    let view = |id: &str| work.transaction(|db| catalog.child_inspection(db, PARENT, id, 1));
    assert!(view(foreign["child_id"].as_str().unwrap()).is_err());
    let before = view("")?;
    assert_eq!(before["revision"], prior);
    assert_eq!(before["active"], 2);
    assert_eq!(before["total"], 2);
    assert_eq!(before["truncated"], true);
    assert_eq!(before["children"].as_array().unwrap().len(), 1);
    let job = work.claim(&first)?;
    let assignment = work.apply(&json!({"action":"begin","job":job}))?;
    work.apply(&json!({"action":"bind_run","job":job,"run_id":"task-run"}))?;
    work.apply(&json!({"action":"report_outcome","child_chat_id":first["child_chat_id"],"run_id":"task-run",
         "kernel_generation":4,"scope":assignment["work_scope"],"status":"blocked",
         "summary":"missing input","evidence_refs":["private-evidence"]}))?;
    assert_eq!(view(id)?["children"][0]["run_id"], "task-run");
    work.complete(&job,&json!({"status":"completed","run_id":"task-run","result_text":format!("  ☀{}","😇".repeat(16030)),
        "usage":{"total_tokens":9,"other":"private-usage"}}))?;
    let after = view("")?;
    assert!(after["revision"].as_u64() > before["revision"].as_u64());
    assert_eq!(after["blocked"], 1);
    assert_eq!(after["active"], 1);
    assert!(after["children"][0].get("report").is_none());
    let detail = view(id)?;
    let item = &detail["children"][0];
    assert_eq!(item["child_id"], id);
    assert!(item["report"].as_str().unwrap().starts_with("  ☀"));
    assert_eq!(item["report"].as_str().unwrap().chars().count(), 16000);
    assert_eq!(item["report_truncated"], true);
    assert_eq!(item["outcome"]["status"], "blocked");
    assert_eq!(item["outcome"]["summary"], "missing input");
    assert_eq!(item["usage"], json!({"total_tokens":9}));
    assert_eq!(
        item["model_route"],
        submission(PARENT, "one")["model_route"]
    );
    assert!(!detail.to_string().contains("private-"));
    assert_eq!(view(id)?, detail);
    let next = work.apply(&target(&first, "restart"))?;
    let reset = view(id)?;
    assert_eq!(reset["children"][0]["run_generation"], 2);
    assert_eq!(reset["children"][0]["report"], "");
    assert!(reset["children"][0]["run_id"].is_null());
    assert_eq!(reset["blocked"], 0);
    work.transaction(|db| {
        db.execute(
            "UPDATE work_job SET owner_id='different' WHERE job_id=?",
            [next["work_job_id"].as_str()],
        )?;
        Ok(())
    })?;
    assert!(view(id).is_err());
    Ok(())
}
