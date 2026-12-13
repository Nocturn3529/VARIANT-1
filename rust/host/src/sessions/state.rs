use super::{now, SessionHead};
use anyhow::{ensure, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde_json::Value;

pub(super) fn field(db: &Connection, owner: &SessionHead, key: &str) -> Result<Option<Value>> {
    let encoded: Option<String> = db.query_row(
        "SELECT state_json -> ? FROM conversation_session_state WHERE runtime_chat_id=? AND branch_id=?",
        params![format!("$.{key}"), owner.session_id, owner.branch_id],
        |row| row.get(0),
    ).optional()?.flatten();
    encoded
        .map(|data| Ok(serde_json::from_str(&data)?))
        .transpose()
}

pub(super) fn set(
    tx: &Transaction<'_>,
    owner: &SessionHead,
    key: &str,
    value: &Value,
) -> Result<()> {
    let changed = tx.execute(
        "INSERT INTO conversation_session_state(runtime_chat_id,branch_id,state_json,updated_at)
         VALUES(?1,?2,json_set('{}',?3,json(?4)),?5)
         ON CONFLICT(runtime_chat_id) DO UPDATE SET
           state_json=json_set(state_json,?3,json(?4)),version=version+1,updated_at=?5
         WHERE branch_id=?2 AND json_type(state_json)='object'",
        params![
            owner.session_id,
            owner.branch_id,
            format!("$.{key}"),
            serde_json::to_string(value)?,
            now()?
        ],
    )?;
    ensure!(changed == 1, "invalid session state");
    Ok(())
}

pub(super) fn remove(tx: &Transaction<'_>, owner: &SessionHead, key: &str) -> Result<bool> {
    Ok(tx.execute(
        "UPDATE conversation_session_state SET state_json=json_remove(state_json,?1),
             version=version+1,updated_at=?2
         WHERE runtime_chat_id=?3 AND branch_id=?4 AND json_type(state_json,?1) IS NOT NULL",
        params![
            format!("$.{key}"),
            now()?,
            owner.session_id,
            owner.branch_id
        ],
    )? == 1)
}
