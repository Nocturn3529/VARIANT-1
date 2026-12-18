use super::{now, schema, terminal, validate, Ledger};
use anyhow::{ensure, Result};
use rusqlite::{params, Connection, OptionalExtension};

fn retire(db: &Connection, owner: &str) -> Result<()> {
    validate(owner, 256)?;
    ensure!(
        !owner.starts_with("worker:") && !owner.starts_with("childchat_"),
        "invalid interactive owner"
    );
    let marker = db
        .query_row(
            "SELECT creation_saga_state FROM astb_chat_runtime WHERE chat_id=?",
            [owner],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    if let Some(kind) = marker {
        ensure!(
            !kind.starts_with("child:") && !kind.starts_with("worker:"),
            "not an interactive owner"
        );
    } else {
        schema::ensure_runtime(db, owner)?;
    }
    db.execute(
        "DELETE FROM native_reply_checkpoint WHERE chat_id=?",
        [owner],
    )?;
    let mut calls = db.prepare_cached(
        "SELECT DISTINCT run_id FROM astb_outer_tool_call WHERE chat_id=? AND state='dispatched'",
    )?;
    let pending = calls
        .query_map([owner], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for run in pending {
        terminal::uncertain(db, owner, &run)?;
    }
    let stamp = now()?;
    db.execute(
        "UPDATE astb_input_ticket SET state='cancelled',error='conversation_owner_tombstoned',
         completed_at=?1,updated_at=?1 WHERE chat_id=?2 AND state IN
         ('parked','queued','resume_queued','selected','preparing','transcript_committing','running')",
        params![stamp,owner],
    )?;
    db.execute(
        "UPDATE astb_chat_runtime SET continuation_state='owner_tombstoned',updated_at=?,version=version+1
         WHERE chat_id=? AND lifecycle_state='active' AND continuation_state<>'owner_tombstoned'",
        params![stamp,owner],
    )?;
    Ok(())
}

impl Ledger {
    pub fn tombstone(&self, owners: &[String]) -> Result<()> {
        self.transaction(true, |db| {
            for owner in owners {
                retire(db, owner)?;
            }
            Ok(())
        })
    }
}
