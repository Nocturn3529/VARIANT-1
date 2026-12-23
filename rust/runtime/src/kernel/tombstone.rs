use super::{resources::now, KernelManager, Ledger};
use anyhow::{ensure, Result};
use rusqlite::{params, Connection, TransactionBehavior};
use serde_json::{json, Value};
use tokio::task::spawn_blocking;

fn validate(chat: &str) -> Result<()> {
    ensure!(
        !chat.is_empty() && chat == chat.trim() && !chat.chars().any(char::is_control),
        "invalid kernel chat"
    );
    Ok(())
}

fn marked(db: &Connection, chat: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM kernel_chat_tombstone WHERE chat_id=?)",
        [chat],
        |row| row.get(0),
    )?)
}

pub(super) fn require_open(db: &Connection, chat: &str) -> Result<()> {
    ensure!(!marked(db, chat)?, "kernel chat tombstoned");
    Ok(())
}

pub(super) fn guard_capsule(db: &Connection, chat: &str) -> Result<()> {
    let present: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='kernel_chat_tombstone')",
        [],
        |row| row.get(0),
    )?;
    if present {
        require_open(db, chat)?;
    }
    Ok(())
}

impl Ledger {
    pub(super) fn check_open(&self, chat: &str) -> Result<()> {
        require_open(&*self.connection()?, chat)
    }

    fn begin_tombstone(&self, chat: &str, generation: u64) -> Result<()> {
        let mut db = self.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !marked(&tx, chat)? {
            let generation = generation.max(Self::durable_generation(&tx, chat)?.0);
            tx.execute(
                "INSERT INTO kernel_chat_tombstone(chat_id,generation,requested_at) VALUES (?,?,?)",
                params![chat, generation, now()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    fn complete_tombstone(&self, chat: &str) -> Result<Value> {
        let mut db = self.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let pending: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM kernel_cell_admission a
                WHERE json_extract(a.payload_json,'$.chat_id')=?1 AND NOT EXISTS(
                    SELECT 1 FROM kernel_cell_ledger l WHERE l.execution_id=a.execution_id AND l.chat_id=?1))",
            [chat],
            |row| row.get(0),
        )?;
        ensure!(!pending, "kernel chat still has unsettled admissions");
        tx.execute(
            "UPDATE kernel_chat_tombstone SET completed_at=? WHERE chat_id=? AND completed_at IS NULL",
            params![now(),chat],
        )?;
        let generation: u64 = tx.query_row(
            "SELECT generation FROM kernel_chat_tombstone WHERE chat_id=? AND completed_at IS NOT NULL",
            [chat],
            |row| row.get(0),
        )?;
        tx.commit()?;
        Ok(
            json!({"schema":"variant1.kernel-control.v1","operation":"tombstone",
            "status":"tombstoned","runtime_chat_id":chat,"generation":generation,
            "runtime_preserved":true}),
        )
    }
}

impl KernelManager {
    pub fn is_tombstoned(&self, chat: &str) -> Result<bool> {
        validate(chat)?;
        marked(&*self.ledger()?.connection()?, chat)
    }

    pub(crate) fn tombstone_complete(&self, chat: &str) -> Result<bool> {
        validate(chat)?;
        Ok(self.ledger()?.connection()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM kernel_chat_tombstone WHERE chat_id=? AND completed_at IS NOT NULL)",
            [chat], |row| row.get(0),
        )?)
    }

    pub async fn tombstone_chat(&self, chat: &str) -> Result<Value> {
        validate(chat)?;
        let manager = self.clone();
        let chat = chat.to_owned();
        tokio::spawn(async move {
            let _active = manager.0.active.read().await;
            ensure!(!*manager.0.stop.borrow(), "kernel manager is closing");
            let host = manager.clone();
            let (chat, ledger, worker) = spawn_blocking(move || {
                let ledger = host.ledger()?;
                let registry = host.registry()?;
                let session = registry.sessions.get(&chat);
                ledger.begin_tombstone(&chat, session.map_or(0, |s| s.generation))?;
                let worker = session.map(|s| {
                    s.tombstone.cancel();
                    s.worker.clone()
                });
                Ok::<_, anyhow::Error>((chat, ledger, worker))
            })
            .await??;
            let mut slot = match worker {
                Some(worker) => Some(worker.lock_owned().await),
                None => None,
            };
            if let Some(slot) = slot.as_mut() {
                if let Some(worker) = slot.as_mut() {
                    worker.quiesce().await?;
                    slot.take();
                }
            }
            let host = manager.clone();
            spawn_blocking(move || {
                let result = ledger.complete_tombstone(&chat)?;
                host.registry()?.sessions.remove(&chat);
                Ok(result)
            })
            .await?
        })
        .await?
    }
}
