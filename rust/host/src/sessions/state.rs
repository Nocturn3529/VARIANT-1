use super::{now, SessionHead};
use anyhow::{ensure, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde_json::{json, Value};

pub(super) fn set_model(
    tx: &Transaction<'_>,
    owner: &SessionHead,
    route: &Value,
    receipt: Option<&str>,
) -> Result<()> {
    let patch = json!({"model_route":route, "_checked_model_v1":receipt});
    let changed = tx.execute(
        "INSERT INTO conversation_session_state(runtime_chat_id,branch_id,state_json,updated_at)
         VALUES(?1,?2,json_patch('{}',?3),?4)
         ON CONFLICT(runtime_chat_id) DO UPDATE SET
           state_json=json_patch(json_remove(state_json,'$.model_route'),?3),
           version=version+1,updated_at=?4
         WHERE branch_id=?2 AND json_type(state_json)='object'
           AND NOT EXISTS (SELECT 1 FROM json_each(state_json)
             WHERE key IN ('model_route','_checked_model_v1') GROUP BY key HAVING count(*)>1)",
        params![
            owner.session_id,
            owner.branch_id,
            serde_json::to_string(&patch)?,
            now()?
        ],
    )?;
    ensure!(changed == 1, "invalid session state");
    Ok(())
}

pub(super) fn signed_model(
    db: &Connection,
    owner: &SessionHead,
) -> Result<Option<(Value, String)>> {
    let raw = db
        .query_row(
            "SELECT state_json -> '$.model_route', json_extract(state_json,'$._checked_model_v1'),
                (SELECT count(*) FROM json_each(state_json,'$.model_route'))
           FROM conversation_session_state
          WHERE runtime_chat_id=?1 AND branch_id=?2 AND json_type(state_json)='object'
            AND json_type(state_json,'$.model_route')='object'
            AND json_type(state_json,'$._checked_model_v1')='text'
            AND length(CAST(state_json -> '$.model_route' AS BLOB))<=8192
            AND length(CAST(state_json -> '$._checked_model_v1' AS BLOB))<=24576
            AND (SELECT count(*) FROM json_each(state_json)
                 WHERE key IN ('model_route','_checked_model_v1'))=2",
            params![owner.session_id, owner.branch_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, usize>(2)?,
                ))
            },
        )
        .optional()?;
    let Some((route, receipt, fields)) = raw else {
        return Ok(None);
    };
    let Ok(value) = variant1_kernel_supervisor::bridge::parse_payload(route.as_bytes()) else {
        return Ok(None);
    };
    Ok(value
        .as_object()
        .is_some_and(|row| row.len() == fields)
        .then_some((value, receipt)))
}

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
