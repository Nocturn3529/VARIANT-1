use super::Receipts;
use crate::{broker::ToolRuntime, execution_store::paths};
use anyhow::{ensure, Result};
use rusqlite::{Connection, TransactionBehavior};
use std::{path::Path, sync::Mutex, time::Duration};

fn initialize(db: &Connection) -> Result<()> {
    db.execute_batch(include_str!("storage.sql"))?;
    ensure!(
        !db.prepare("SELECT 1 FROM kernel_tool_admission a LEFT JOIN kernel_tool_outcome o USING(id) WHERE o.id IS NULL")?.exists([])?,
        "unsettled tool receipts"
    );
    Ok(())
}

impl Receipts {
    pub fn open(path: &Path) -> Result<Self> {
        let path = paths::database(path)?;
        let mut connection = paths::connect(&path, true)?;
        connection.busy_timeout(Duration::from_secs(10))?;
        connection.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;")?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        initialize(&tx)?;
        tx.commit()?;
        Ok(Self {
            db: Mutex::new(connection),
            review_gate: Mutex::new(()),
        })
    }
}

impl ToolRuntime {
    pub fn rehearse_receipt_upgrade(copy: &mut Connection) -> Result<()> {
        ensure!(
            copy.path().is_none_or(str::is_empty),
            "expected a temporary database"
        );
        let tx = copy.transaction_with_behavior(TransactionBehavior::Immediate)?;
        initialize(&tx)?;
        ensure!(
            !tx.prepare("PRAGMA foreign_key_check")?.exists([])?,
            "broken tool references"
        );
        tx.rollback()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn tool_receipts_refuse_links_and_orphaned_sidecars_before_writing() -> Result<()> {
        let root = tempfile::tempdir()?;
        let other = root.path().join("original");
        let path = root.path().join("receipts.sqlite3");
        fs::write(&other, b"")?;
        fs::hard_link(&other, &path)?;
        assert!(Receipts::open(&path).is_err());
        assert_eq!(fs::metadata(&other)?.len(), 0);
        fs::remove_file(&path)?;
        for suffix in ["-journal", "-shm", "-wal"] {
            let sidecar = root.path().join(format!("receipts.sqlite3{suffix}"));
            fs::write(&sidecar, b"retained")?;
            assert!(Receipts::open(&path).is_err());
            assert!(!path.exists());
            assert_eq!(fs::read(&sidecar)?, b"retained");
            fs::remove_file(&sidecar)?;
        }
        Ok(())
    }
}
