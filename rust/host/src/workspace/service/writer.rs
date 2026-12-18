use super::WorkService;
use crate::workspace::{store::WRITE_TIMEOUT, validate_schema};
use anyhow::{ensure, Result};
use rusqlite::{Connection, ErrorCode, Transaction, TransactionBehavior};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

#[cfg(test)]
mod tests;

pub(in crate::workspace) enum WriteMode {
    Normal,
    WhileOpen,
    Reservation,
}

fn acquire<'a>(
    db: &'a Connection,
    timeout: Duration,
    stopping: impl Fn() -> bool,
) -> Result<Transaction<'a>> {
    let started = Instant::now();
    let attempt = || -> Result<Transaction<'a>> {
        loop {
            ensure!(!stopping(), "work service stopping");
            let left = timeout.saturating_sub(started.elapsed());
            db.busy_timeout(left.min(Duration::from_millis(100)))?;
            match Transaction::new_unchecked(db, TransactionBehavior::Immediate) {
                Err(error)
                    if error.sqlite_error_code() == Some(ErrorCode::DatabaseBusy)
                        && db.is_autocommit()
                        && started.elapsed() < timeout =>
                {
                    continue
                }
                result => return Ok(result?),
            }
        }
    };
    let pending = attempt();
    db.busy_timeout(WRITE_TIMEOUT)?;
    let tx = pending?;
    ensure!(!stopping(), "work service stopping");
    Ok(tx)
}

impl WorkService {
    pub(in crate::workspace) fn write<T>(
        &self,
        action: impl FnOnce(&Connection) -> Result<T>,
    ) -> Result<T> {
        self.transaction(WriteMode::Normal, action)
    }

    pub(super) fn reserve<T>(&self, action: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.transaction(WriteMode::Reservation, action)
    }

    pub(in crate::workspace) fn transaction<T>(
        &self,
        mode: WriteMode,
        action: impl FnOnce(&Connection) -> Result<T>,
    ) -> Result<T> {
        self.access(|db| {
            let before = db.total_changes();
            let tx = match mode {
                WriteMode::Normal => {
                    db.transaction_with_behavior(TransactionBehavior::Immediate)?
                }
                WriteMode::WhileOpen | WriteMode::Reservation => {
                    acquire(db, WRITE_TIMEOUT, || self.0.dispatch.stopping())?
                }
            };
            validate_schema(&tx)?;
            let result = action(&tx)?;
            let active: usize = tx.query_row(
                "SELECT count(*) FROM work_job
                 WHERE status IN ('leased','running') AND lease_owner=?",
                [self.0.worker.as_ref()],
                |r| r.get(0),
            )?;
            if matches!(mode, WriteMode::Reservation) {
                ensure!(!self.0.dispatch.stopping(), "work service stopping");
            }
            tx.commit()?;
            self.0.active.store(active, Ordering::Release);
            if db.total_changes() != before {
                self.0.changed.send_modify(|rev| *rev = rev.wrapping_add(1));
            }
            Ok(result)
        })
    }
}
