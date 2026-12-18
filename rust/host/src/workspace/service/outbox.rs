use super::{now, records, scheduler::Sink, Inner, WorkService};
use anyhow::{ensure, Result};
use futures_util::FutureExt;
use rusqlite::params;
use serde_json::Value;
use std::{panic::AssertUnwindSafe, sync::Weak, time::Duration};
use tokio::{sync::watch, task::spawn_blocking};

struct Delivery {
    id: String,
    epoch: i64,
    attempt: i64,
    event: Value,
}

fn claim(work: &WorkService) -> Result<Option<Delivery>> {
    work.reserve(|db| {
        let at = now()?;
        let mut statement = db.prepare_cached(
            "SELECT e.*, o.outbox_id, o.status, o.lease_epoch, o.attempts, o.available_at,
                    o.lease_expires_at
             FROM work_outbox o JOIN work_event e ON e.sequence=o.event_sequence AND e.event_id=o.event_id
             WHERE o.status IN ('pending','leased') ORDER BY o.event_sequence LIMIT 1"
        )?;
        let mut rows = statement.query([])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let ready = match row.get_ref("status")?.as_str()? {
            "pending" => row.get::<_, f64>("available_at")? <= at,
            _ => row
                .get::<_, Option<f64>>("lease_expires_at")?
                .is_some_and(|t| t <= at),
        };
        if !ready {
            return Ok(None);
        }
        let item = Delivery {
            id: row.get("outbox_id")?,
            epoch: row.get::<_, i64>("lease_epoch")?
                .checked_add(1)
                .ok_or_else(|| anyhow::anyhow!("outbox lease overflow"))?,
            attempt: row.get::<_, i64>("attempts")?
                .checked_add(1)
                .ok_or_else(|| anyhow::anyhow!("outbox attempts overflow"))?,
            event: records::event(row, records::scope(row)?)?,
        };
        drop(rows);
        let changed = db.execute(
            "UPDATE work_outbox SET status='leased',lease_owner=?,lease_epoch=?,
                lease_expires_at=?,attempts=? WHERE outbox_id=? AND lease_epoch=?",
            params![
                work.0.worker.as_ref(), item.epoch, at + 30.0, item.attempt, item.id, item.epoch - 1
            ],
        )?;
        ensure!(changed == 1, "work event already claimed");
        Ok(Some(item))
    })
}

fn complete(work: &WorkService, item: &Delivery, delivered: bool) -> Result<()> {
    work.write(|db| {
        let at = now()?;
        let dead = item.attempt >= 20;
        let status = if delivered {
            "delivered"
        } else if dead {
            "dead"
        } else {
            "pending"
        };
        let delay = (0.5 * 2f64.powi(item.attempt.clamp(0, 7) as i32)).min(60.0);
        let reason = if delivered { "" } else { "work event delivery not confirmed" };
        let changed = db.execute(
            "UPDATE work_outbox SET status=?, lease_owner='', lease_expires_at=NULL,
                delivered_at=?, last_error=?, available_at=coalesce(?,available_at)
             WHERE outbox_id=? AND status='leased' AND lease_owner=? AND lease_epoch=? AND lease_expires_at>?",
            params![
                status, delivered.then_some(at), reason,
                (!delivered).then_some(if dead { at } else { at + delay }),
                item.id, work.0.worker.as_ref(), item.epoch, at
            ],
        )?;
        ensure!(changed == 1, "work event lease expired");
        Ok(())
    })
}

pub(super) async fn run(
    owner: Weak<Inner>,
    sink: Sink,
    mut stop: watch::Receiver<bool>,
    mut changed: watch::Receiver<u64>,
) {
    while !*stop.borrow() {
        let Some(inner) = owner.upgrade() else { break };
        if inner.dispatch.stopping() {
            break;
        }
        let work = WorkService(inner);
        let reader = work.clone();
        let result = spawn_blocking(move || claim(&reader)).await;
        match result {
            Ok(Ok(Some(item))) => {
                let callback = AssertUnwindSafe(async {
                    ensure!(!work.0.dispatch.stopping(), "work service stopping");
                    sink(item.event.clone()).await
                })
                .catch_unwind();
                let delivered = tokio::select! {
                    biased;
                    _ = stop.changed() => false,
                    result = tokio::time::timeout(Duration::from_secs(20), callback) => {
                        matches!(result, Ok(Ok(Ok(()))))
                    }
                };
                let result = spawn_blocking(move || complete(&work, &item, delivered)).await;
                if !matches!(result, Ok(Ok(()))) {
                    eprintln!("[work] outbox acknowledgement unavailable");
                }
                continue;
            }
            Ok(Ok(None)) => {}
            _ if work.0.dispatch.stopping() => break,
            _ => eprintln!("[work] outbox claim unavailable"),
        }
        drop(work);
        tokio::select! {
            _ = stop.changed() => break,
            state = changed.changed() => if state.is_err() { break },
            _ = tokio::time::sleep(Duration::from_millis(250)) => {}
        }
    }
}
