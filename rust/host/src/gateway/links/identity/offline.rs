use super::{unbound, unused, State};
use crate::gateway::store;
use anyhow::{ensure, Result};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::{
    path::Path,
    time::{Duration, SystemTime},
};

const IN_USE: &str = "Messaging history could not be verified.";

fn stamp(path: &Path) -> Result<Option<(u64, SystemTime)>> {
    for suffix in ["-wal", "-journal", "-shm"] {
        let mut file = path.as_os_str().to_owned();
        file.push(suffix);
        let file = Path::new(&file);
        if store::check(file, false)? {
            ensure!(
                suffix == "-shm" || file.symlink_metadata()?.len() == 0,
                IN_USE
            );
        }
    }
    if !store::check(path, false)? {
        return Ok(None);
    }
    let meta = path.symlink_metadata()?;
    ensure!(meta.is_file() && meta.len() > 0, IN_USE);
    Ok(Some((meta.len(), meta.modified()?)))
}

pub(in crate::gateway) fn unassigned(state: &State, cfg: &Value, adapter: &str) -> Result<()> {
    unbound(cfg, adapter)?;
    inspect(state, |db| match db {
        Some(db) => unused(db, adapter, None, state.writer.is_some()),
        None => Ok(()),
    })
}

pub(in crate::gateway) fn inspect<T>(
    state: &State,
    read: impl FnOnce(Option<&Connection>) -> Result<T>,
) -> Result<T> {
    let path = state.config.with_extension("sqlite3");
    if let Some(writer) = state.writer.as_ref() {
        ensure!(store::check(&path, false)?, IN_USE);
        return read(Some(&writer.db));
    }
    let Some(before) = stamp(&path)? else {
        return read(None);
    };
    let mut url = reqwest::Url::from_file_path(&path).map_err(|_| anyhow::anyhow!(IN_USE))?;
    url.set_query(Some("immutable=1&mode=ro"));
    let db = Connection::open_with_flags(
        url.as_str(),
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(Duration::ZERO)?;
    db.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF; BEGIN;")?;
    let invalid:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_list WHERE name GLOB 'messaging_*' AND type<>'table')",[],|row|row.get(0))?;
    ensure!(!invalid, IN_USE);
    let result = read(Some(&db))?;
    ensure!(stamp(&path)? == Some(before), IN_USE);
    Ok(result)
}
