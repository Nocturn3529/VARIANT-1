use anyhow::{Context, Result};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{path::Path, time::Duration};
use variant1_host::workspace::WorkService;
use variant1_runtime::children::JOB_KIND;

fn running(work: &WorkService, root: &Path, run: &str) -> Result<Value> {
    let child = work.child(&json!({"action":"spawn","parent_chat_id":"parent","task":"read own history",
        "cwd":root,"workspace_root_ids":["workspace"],"model_route":{"provider":"fixture"},
        "scope":{"chat_id":"parent","conversation_id":"conversation","branch_id":"branch",
            "goal_id":"goal","workspace_id":"workspace","workspace_revision":3,"kernel_generation":12},
        "origin":{"chat_id":"parent","run_id":"outer","cell_execution_id":"cell",
            "outer_tool_call_id":"outer","nested_call_id":run}}))?;
    let lease = work
        .claim(&[JOB_KIND], Duration::from_secs(60))?
        .context("missing child lease")?;
    let job = work.start_job(&lease, false)?;
    assert_eq!(child["work_job_id"], job["job_id"]);
    let assignment = work.child(&json!({"action":"begin","job":job}))?;
    let chat = &child["child_chat_id"];
    let mut scope = assignment["work_scope"].clone();
    scope["kernel_generation"] = 7.into();
    scope["catalog_release_id"] = "child-catalog".into();
    let req = json!({"surface":"child_kernel","chat_id":chat,"run_id":run,"generation":7,
        "scope":scope,"child_id":"","view_id":"view","action":"capture","head":null,"after":0,"limit":100,
        "origin":{"chat_id":chat,"run_id":run,"kernel_generation":"7","outer_tool_call_id":"outer",
            "cell_execution_id":"cell","nested_call_id":"nested"}});
    assert!(work.authorize_child_context(&req).is_err());
    work.child(&json!({"action":"bind_run","job":job,"run_id":run}))?;
    assert_eq!(work.authorize_child_context(&req)?, "parent");
    Ok(req)
}

#[tokio::test]
async fn child_context_rechecks_live_assignment_and_lease_without_writing() -> Result<()> {
    assert!(std::env::var_os("VARIANT1_WORK_DB").is_none());
    let dir = tempfile::tempdir()?;
    let work = WorkService::open(dir.path(), "context-fixture", 2)?;
    let db = Connection::open(dir.path().join("data/work/work.sqlite3"))?;
    let mut owner = running(&work, dir.path(), "owner-run")?;
    let sibling = running(&work, dir.path(), "other-run")?;
    let version = || db.query_row("PRAGMA data_version", [], |r| r.get::<_, u64>(0));
    let before = version()?;
    owner["action"] = "authorize".into();
    owner["source_chat_id"] = owner["chat_id"].clone();
    assert_eq!(work.authorize_child_context(&owner)?, "parent");
    for (path, value) in [
        ("/surface", json!("websocket")),
        ("/chat_id", sibling["chat_id"].clone()),
        ("/origin/chat_id", sibling["chat_id"].clone()),
        ("/scope/chat_id", json!("parent")),
        ("/scope/workspace_revision", json!(4)),
        ("/scope/branch_id", json!("foreign")),
        ("/scope/catalog_release_id", json!("")),
        ("/run_id", sibling["run_id"].clone()),
        ("/origin/run_id", sibling["run_id"].clone()),
        ("/origin/nested_call_id", json!("")),
        ("/generation", json!(8)),
        ("/origin/kernel_generation", json!("8")),
        ("/child_id", json!("sibling")),
        ("/source_chat_id", sibling["chat_id"].clone()),
        ("/source_chat_id", json!("parent")),
        ("/head", json!({"conversation_id":"foreign"})),
        ("/action", json!("source")),
    ] {
        let mut forged = owner.clone();
        *forged.pointer_mut(path).unwrap() = value;
        assert!(work.authorize_child_context(&forged).is_err(), "{path}");
    }
    let mut transplanted = sibling.clone();
    transplanted["run_id"] = owner["run_id"].clone();
    transplanted["origin"]["run_id"] = owner["run_id"].clone();
    assert!(work.authorize_child_context(&transplanted).is_err());
    assert_eq!(version()?, before);
    let job_id: String = db.query_row(
        "SELECT job_id FROM runtime_child_run WHERE run_id='owner-run'",
        [],
        |row| row.get(0),
    )?;
    for change in [
        "lease_owner='other'",
        "lease_epoch=lease_epoch+1",
        "lease_expires_at=0",
        "cancel_requested=1",
        "input_manifest_json=json_set(input_manifest_json,'$.generation',2)",
        "scope_json=json_set(scope_json,'$.branch_id','stale')",
    ] {
        let prior = work.get(&job_id)?;
        db.execute(
            &format!("UPDATE work_job SET {change} WHERE job_id=?"),
            [&job_id],
        )?;
        assert!(work.authorize_child_context(&owner).is_err(), "{change}");
        assert_eq!(work.authorize_child_context(&sibling)?, "parent");
        db.execute("UPDATE work_job SET lease_owner=?1,lease_epoch=?2,lease_expires_at=?3,cancel_requested=0,
            input_manifest_json=?4,scope_json=?5 WHERE job_id=?6",
            rusqlite::params![prior["lease"]["owner"].as_str(), prior["lease"]["epoch"].as_u64(),
                prior["lease"]["expires_at"].as_f64(), prior["input_manifest"].to_string(),
                prior["scope"].to_string(), job_id])?;
        assert_eq!(work.authorize_child_context(&owner)?, "parent");
    }
    db.execute(
        "INSERT INTO work_retired_chat(chat_id,retired_at) VALUES(?,1)",
        [owner["chat_id"].as_str().unwrap()],
    )?;
    assert!(work.authorize_child_context(&owner).is_err());
    assert_eq!(work.authorize_child_context(&sibling)?, "parent");
    work.child(&json!({"action":"delete_chat","parent_chat_id":"parent"}))?;
    assert!(work.authorize_child_context(&sibling).is_err());
    work.shutdown().await
}
