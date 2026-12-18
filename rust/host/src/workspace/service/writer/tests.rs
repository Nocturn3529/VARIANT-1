use super::{acquire, WorkService, WriteMode, WRITE_TIMEOUT};
use anyhow::{Error, Result};
use rusqlite::{Connection, ErrorCode};
use std::cell::Cell;
use std::sync::TryLockError;
use std::time::Duration;
use tempfile::{tempdir, TempDir};
use tokio::time::{sleep, timeout};

const WAIT: Duration = Duration::from_secs(4);

fn fixture() -> Result<(TempDir, WorkService, Connection)> {
    assert!(std::env::var_os("VARIANT1_WORK_DB").is_none());
    let root = tempdir()?;
    let work = WorkService::open(root.path(), "writer", 1)?;
    let other = Connection::open(root.path().join("data/work/work.sqlite3"))?;
    other.busy_timeout(Duration::ZERO)?;
    Ok((root, work, other))
}

fn busy(error: &Error) {
    assert_eq!(
        error
            .downcast_ref::<rusqlite::Error>()
            .and_then(rusqlite::Error::sqlite_error_code),
        Some(ErrorCode::DatabaseBusy),
        "{error:#}"
    );
}

fn normal_timeout(db: &Connection) -> Result<()> {
    let wait: u64 = db.query_row("PRAGMA busy_timeout", [], |row| row.get(0))?;
    assert_eq!(Duration::from_millis(wait), WRITE_TIMEOUT);
    Ok(())
}

#[test]
fn releases_short_contention_before_the_action_with_normal_timeout() -> Result<()> {
    let (_root, work, other) = fixture()?;
    other.execute_batch("BEGIN IMMEDIATE")?;
    work.access(|db| {
        let first = Cell::new(true);
        let tx = acquire(db, WAIT, || {
            if !first.replace(false) && !other.is_autocommit() {
                other.execute_batch("ROLLBACK").unwrap();
            }
            false
        })?;
        assert!(other.is_autocommit());
        normal_timeout(&tx)?;
        tx.commit()?;
        normal_timeout(db)
    })
}

#[test]
fn a_busy_deadline_leaves_the_writer_ready_for_an_independent_request() -> Result<()> {
    let (_root, work, other) = fixture()?;
    other.execute_batch("BEGIN IMMEDIATE")?;
    work.access(|db| {
        let result = acquire(db, Duration::from_millis(150), || false);
        busy(&result.expect_err("conflicting lock must time out"));
        assert!(db.is_autocommit());
        normal_timeout(db)
    })?;
    other.execute_batch("ROLLBACK")?;
    work.reserve(normal_timeout)
}

#[test]
fn busy_from_an_action_is_returned_without_retrying_or_committing() -> Result<()> {
    let (_root, work, other) = fixture()?;
    let attempts = Cell::new(0);
    let error = work
        .reserve(|db| {
            attempts.set(attempts.get() + 1);
            normal_timeout(db)?;
            db.execute_batch("CREATE TABLE fixture_only(value INTEGER)")?;
            other.execute_batch("BEGIN IMMEDIATE")?;
            Ok(())
        })
        .unwrap_err();
    busy(&error);
    assert_eq!(attempts.get(), 1);
    assert!(other.is_autocommit());
    assert!(!other.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='fixture_only')",
        [],
        |row| row.get::<_, bool>(0)
    )?);
    work.reserve(normal_timeout)
}

#[test]
fn work_already_paired_with_a_document_and_normal_settlement_can_finish() -> Result<()> {
    let (_root, work, other) = fixture()?;
    work.transaction(WriteMode::WhileOpen, |db| {
        db.execute_batch("CREATE TABLE fixture_only(value INTEGER)")?;
        work.begin_shutdown();
        db.execute_batch("INSERT INTO fixture_only VALUES (1)")?;
        Ok(())
    })?;
    work.write(|db| {
        normal_timeout(db)?;
        db.execute_batch("INSERT INTO fixture_only VALUES (2)")?;
        Ok(())
    })?;
    assert_eq!(
        other.query_row("SELECT sum(value) FROM fixture_only", [], |row| row
            .get::<_, i64>(0))?,
        3
    );
    assert!(work.reserve(normal_timeout).is_err());
    Ok(())
}

#[tokio::test]
async fn shutdown_does_not_wait_for_a_competing_transaction_to_finish() -> Result<()> {
    for mode in [WriteMode::Reservation, WriteMode::WhileOpen] {
        let (_root, work, other) = fixture()?;
        other.execute_batch("BEGIN IMMEDIATE")?;
        let contender = work.clone();
        let attempt = tokio::task::spawn_blocking(move || {
            contender.transaction(mode, |_| -> Result<()> {
                panic!("action started during quit")
            })
        });
        timeout(WAIT, async {
            while !matches!(work.0.writer.try_lock(), Err(TryLockError::WouldBlock)) {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await?;
        let read = serde_json::json!({"type":"work:get","request_id":"read"});
        let snapshot = timeout(WAIT, work.handle(&read, "fixture")).await?.unwrap();
        assert_eq!(snapshot["type"], "work:snapshot");
        assert_eq!(snapshot["request_id"], "read");
        assert_eq!(snapshot["jobs"], serde_json::json!([]));
        assert!(!attempt.is_finished());
        work.begin_shutdown();
        let error = timeout(WAIT, attempt).await??.unwrap_err();
        assert_eq!(error.to_string(), "work service stopping");
        work.access(|db| normal_timeout(db))?;
        timeout(WAIT, work.shutdown()).await??;
        assert!(!other.is_autocommit());
        other.execute_batch("ROLLBACK")?;
    }
    Ok(())
}
