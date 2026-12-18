use super::stores::require;
use anyhow::{ensure, Result};
use rusqlite::Connection;
use serde_json::{json, Value};

fn identity(db: &Connection, table: &str, key: &str) -> Result<()> {
    require(db, &[table])?;
    let keys: String = db.query_row(
        "SELECT coalesce(group_concat(name),'') FROM pragma_table_info(?) WHERE pk>0",
        [table],
        |r| r.get(0),
    )?;
    ensure!(keys == key, "unexpected connector primary key");
    Ok(())
}

pub(super) fn has_retirements(db: &Connection) -> Result<bool> {
    Ok(db
        .prepare("SELECT 1 FROM sqlite_schema WHERE name='retired_chat' COLLATE NOCASE")?
        .exists([])?)
}

pub(super) fn inventory(db: &Connection) -> Result<Value> {
    identity(db, "sequence", "id")?;
    identity(db, "calls", "key")?;
    let valid: bool = db.query_row(
        "SELECT count(*)=1 AND count(CASE WHEN id=1 AND typeof(generation)='integer' AND generation>=0 THEN 1 END)=1
         FROM sequence",
        [],
        |r| r.get(0),
    )?;
    ensure!(valid, "invalid connector generation");
    let (calls, unknown, complete): (u64, u64, u64) = db.query_row(
        "SELECT count(*),
            count(CASE WHEN state='unknown_effect' AND result IS NULL THEN 1 END),
            count(CASE WHEN state='succeeded' AND typeof(result)='blob' THEN 1 END)
         FROM calls",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    ensure!(
        calls == unknown + complete,
        "invalid connector request state"
    );
    ensure!(!db.prepare(
        "SELECT 1 FROM calls WHERE typeof(key)!='text' OR key='' OR typeof(fingerprint)!='text' OR fingerprint=''"
    )?.exists([])?, "invalid connector request identity");
    let retired: u64 = if has_retirements(db)? {
        identity(db, "retired_chat", "chat_id")?;
        db.prepare("SELECT chat_id,retired_at FROM retired_chat")?;
        db.query_row("SELECT count(*) FROM retired_chat", [], |r| r.get(0))?
    } else {
        0
    };
    Ok(json!({"calls":calls,"unknown_effects":unknown,"retired_chats":retired}))
}
