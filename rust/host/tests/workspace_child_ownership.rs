use anyhow::{Context, Result};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{path::Path, time::Duration};
use variant1_host::workspace::WorkService;
use variant1_runtime::children::JOB_KIND;

fn spawn(work: &WorkService, root: &Path, run: &str) -> Result<Value> {
    work.child(
        &json!({"action":"spawn","parent_chat_id":"parent","task":"inspect fixture",
        "cwd":root,"workspace_root_ids":["workspace"],"model_route":{"provider":"fixture"},
        "scope":{"chat_id":"parent"},
        "origin":{"chat_id":"parent","run_id":"outer","cell_execution_id":"cell",
            "outer_tool_call_id":"outer","nested_call_id":run}}),
    )
}

fn foreign(work: &WorkService, key: &str) -> Result<String> {
    let row = work.enqueue(&json!({"kind":JOB_KIND,"scope":{"chat_id":"parent"},
        "owner_kind":"child","owner_id":key,"priority":10,"max_attempts":3,
        "input_manifest":{"child_id":key,"generation":1},
        "idempotency_key":format!("child:{key}:1")}))?;
    Ok(row["job_id"].as_str().context("missing job")?.to_owned())
}

#[test]
fn a_legacy_job_cannot_take_the_last_slot_or_be_cancelled_by_native() -> Result<()> {
    assert!(std::env::var_os("VARIANT1_WORK_DB").is_none());
    let dir = tempfile::tempdir()?;
    let work = WorkService::open(dir.path(), "owner", 1)?;
    let db = Connection::open(dir.path().join("data/work/work.sqlite3"))?;
    let queued = foreign(&work, "child_python")?;
    let expired = foreign(&work, "child_legacy")?;
    db.execute(
        "UPDATE work_job SET status='running',attempt=1,lease_owner='legacy',
        lease_epoch=1,lease_expires_at=1 WHERE job_id=?",
        [&expired],
    )?;
    let version = || db.query_row("PRAGMA data_version", [], |r| r.get::<_, u64>(0));
    let before = version()?;
    assert!(work.claim(&[JOB_KIND], Duration::from_secs(30))?.is_none());
    assert!(work.cancel("parent", &queued, "", None).is_err());
    assert_eq!(work.reconcile()?["recovered_jobs"], 0);
    assert_eq!(version()?, before);
    let child = spawn(&work, dir.path(), "own")?;
    let lease = work
        .claim(&[JOB_KIND], Duration::from_secs(30))?
        .context("own child skipped")?;
    assert_eq!(child["work_job_id"], lease.job_id());
    assert_eq!(work.reconcile()?["recovered_jobs"], 0);
    assert!(work.cancel("parent", &expired, "", None).is_err());
    assert!(work.cancel("parent", &queued, "", None).is_err());
    let untouched: i64 = db.query_row(
        "SELECT count(*) FROM work_job WHERE job_id IN (?,?)
        AND revision=1 AND cancel_requested=0",
        [&queued, &expired],
        |row| row.get(0),
    )?;
    assert_eq!(untouched, 2);
    Ok(())
}

#[test]
fn changed_assignments_cannot_authorize_a_lease_or_a_transition() -> Result<()> {
    assert!(std::env::var_os("VARIANT1_WORK_DB").is_none());
    let dir = tempfile::tempdir()?;
    let work = WorkService::open(dir.path(), "owner", 1)?;
    let db = Connection::open(dir.path().join("data/work/work.sqlite3"))?;
    let child = spawn(&work, dir.path(), "first")?;
    for edit in [
        "UPDATE runtime_child SET generation=2",
        "UPDATE runtime_child SET parent_chat_id='other'",
        "UPDATE work_job SET owner_id='other'",
        "UPDATE work_job SET owner_kind='other'",
        "UPDATE work_job SET input_manifest_json='{}'",
        "UPDATE work_job SET input_manifest_json='invalid'",
    ] {
        db.execute(edit, [])?;
        assert!(
            work.claim(&[JOB_KIND], Duration::from_secs(30))?.is_none(),
            "{edit}"
        );
        db.execute(
            "UPDATE runtime_child SET generation=1,parent_chat_id='parent'",
            [],
        )?;
        db.execute(
            "UPDATE work_job SET owner_id=?,owner_kind='child', input_manifest_json=?",
            (
                child["child_id"].as_str().unwrap(),
                json!({"child_id":child["child_id"], "generation":1}).to_string(),
            ),
        )?;
    }
    let lease = work
        .claim(&[JOB_KIND], Duration::from_secs(30))?
        .context("own lease")?;
    db.execute("UPDATE runtime_child SET generation=2", [])?;
    assert!(work.start_job(&lease, false).is_err());
    let status: String = db.query_row("SELECT status FROM work_job", [], |row| row.get(0))?;
    assert_eq!(status, "leased");
    Ok(())
}

#[test]
fn handle_wait_polls_without_a_writer_and_rechecks_generation() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let work = WorkService::open(dir.path(), "owner", 1)?;
    let child = spawn(&work, dir.path(), "one")?;
    let db = Connection::open(dir.path().join("data/work/work.sqlite3"))?;
    let mut request = json!({"action":"handle_wait","parent_chat_id":"parent",
        "child_id":child["child_id"],"generation":1});
    let version = || db.query_row("PRAGMA data_version", [], |r| r.get::<_, u64>(0));
    let before = version()?;
    db.execute_batch("BEGIN IMMEDIATE")?;
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                for _ in 0..5 {
                    assert_eq!(
                        work.child(&request).unwrap()["work_job_id"],
                        child["work_job_id"]
                    );
                }
            });
        }
    });
    db.execute_batch("ROLLBACK")?;
    assert_eq!(version()?, before);
    let other = spawn(&work, dir.path(), "two")?;
    assert_ne!(child["child_id"], other["child_id"]);
    request["generation"] = 2.into();
    assert!(work
        .child(&request)
        .unwrap_err()
        .to_string()
        .contains("stale child handle"));
    request["generation"] = 1.into();
    request["parent_chat_id"] = "unrelated".into();
    assert!(work.child(&request).is_err());
    request["parent_chat_id"] = "parent".into();
    let mut cancel = request.clone();
    cancel["action"] = "cancel".into();
    work.child(&cancel)?;
    assert_eq!(work.child(&request)?["status"], "cancelled");
    Ok(())
}
