use super::{now, validate};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OpenFlags, TransactionBehavior};
use std::{io::ErrorKind, path::Path, time::Duration};
use variant1_runtime::artifacts::files::Directory;

const SCHEMA: &str = include_str!("schema.sql");
const TABLES: [&str; 10] = [
    "schema_migration",
    "astb_chat_runtime",
    "astb_budget_event",
    "astb_budget_charge",
    "astb_input_ticket",
    "astb_input_queue_revision",
    "astb_outer_tool_call",
    "astb_run_settlement",
    "native_reply_checkpoint",
    "native_child_budget",
];

fn regular(path: &Path) -> Result<bool> {
    let meta = match path.symlink_metadata() {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        result => result?,
    };
    ensure!(meta.is_file(), "invalid session ledger");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(meta.nlink() == 1, "shared session ledger");
    }
    Ok(true)
}

fn layout(db: &Connection, name: &str) -> Result<Vec<String>> {
    let mut stmt = db.prepare(
        "SELECT json_array(name,type,\"notnull\",dflt_value,pk,hidden)
         FROM pragma_table_xinfo(?1) UNION ALL SELECT json_array(\"table\",\"from\",\"to\",on_update,on_delete)
         FROM pragma_foreign_key_list(?1) ORDER BY 1",
    )?;
    let rows = stmt.query_map([name], |row| row.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn triggers(db: &Connection) -> Result<Vec<String>> {
    let mut stmt = db.prepare(
        "SELECT sql FROM sqlite_schema WHERE type='trigger' AND tbl_name IN
         ('astb_chat_runtime','astb_budget_event','astb_budget_charge','astb_input_ticket','astb_input_queue_revision','astb_outer_tool_call','astb_run_settlement','native_reply_checkpoint','native_child_budget','schema_migration')
         ORDER BY name",
    )?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    let mut names = Vec::new();
    for sql in rows {
        names.push(sql?.split_whitespace().collect::<Vec<_>>().join(" "));
    }
    Ok(names)
}

pub(super) fn open(profile: &Path) -> Result<Connection> {
    ensure!(profile.is_absolute(), "absolute session profile required");
    let root = Directory::open(profile, true)?
        .child("data", true)?
        .child("astb", true)?;
    let file = root.path.join("astb.sqlite3");
    let exists = regular(&file)?;
    for suffix in ["-wal", "-shm", "-journal"] {
        ensure!(
            !regular(&root.path.join(format!("astb.sqlite3{suffix}")))? || exists,
            "orphaned session ledger"
        );
    }
    let mut db = Connection::open_with_flags(
        file,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NOFOLLOW
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(500))?;
    db.execute_batch(
        "PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL;",
    )?;
    super::Ledger::migrate_schema(&mut db).context("interactive session ledger unavailable")?;
    db.pragma_update(None, "journal_mode", "WAL")?;
    super::budget::child::recover(&mut db)?;
    Ok(db)
}

pub(super) const WRITABLE: &str = "lifecycle_state='active'
         AND COALESCE(tombstoned_at,0)=0 AND continuation_state<>'owner_tombstoned'
         AND deletion_saga_state='' AND action_surface='trusted-local.v1' AND trust_profile='trusted-local.v1'";

pub(super) fn writable(db: &Connection, chat: &str) -> Result<()> {
    validate(chat, 256)?;
    let mut query = db.prepare_cached(&format!(
        "SELECT EXISTS(SELECT 1 FROM astb_chat_runtime WHERE chat_id=? AND {WRITABLE})"
    ))?;
    let active = query.query_row([chat], |row| row.get::<_, bool>(0))?;
    ensure!(active, "chat_closing");
    Ok(())
}

pub(super) fn ensure_runtime(db: &Connection, chat: &str) -> Result<()> {
    validate(chat, 256)?;
    db.execute(
        "INSERT INTO astb_chat_runtime(chat_id,lifecycle_state,action_surface,provider_tool_schema_revision,
         graph_revision,catalog_release_id,environment_digest,trust_profile,disclosure_profile_id,
         disclosure_profile_revision,mount_revision,created_at,updated_at)
         VALUES(?1,'active','trusted-local.v1','ipython.portable.v6','chat.ipython.v2','','',
         'trusted-local.v1','disclosure.topk.v1','1',0,?2,?2) ON CONFLICT(chat_id) DO NOTHING",
        params![chat, now()?],
    )?;
    writable(db, chat)
}

impl super::Ledger {
    pub fn migrate_schema(db: &mut Connection) -> Result<()> {
        let expected = Connection::open_in_memory()?;
        expected.execute_batch(SCHEMA)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for name in TABLES {
            let existing = layout(&tx, name)?;
            if existing.is_empty() {
                continue;
            }
            ensure!(
                tx.query_row(
                    "SELECT type='table' FROM pragma_table_list WHERE schema='main' AND name=?",
                    [name],
                    |row| row.get::<_, bool>(0)
                )? && layout(&expected, name)? == existing,
                "incompatible interactive session table {name}"
            );
        }
        tx.execute_batch(SCHEMA)?;
        let version = tx.query_row(
            "SELECT COALESCE(MAX(version),0) FROM schema_migration",
            [],
            |row| row.get::<_, u64>(0),
        )?;
        ensure!(version <= 6, "newer interactive session schema");
        ensure!(
            triggers(&tx)? == triggers(&expected)?,
            "incompatible session ledger triggers"
        );
        ensure!(
        tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_index_list('astb_run_settlement') i
          WHERE i.\"unique\"=1 AND i.partial=0 AND
          (SELECT group_concat(name,',' ORDER BY seqno) FROM pragma_index_info(i.name))='chat_id,admission_id')",
            [],
            |r| r.get::<_, bool>(0)
        )?,
        "missing settlement identity constraint"
    );
        tx.execute(
        "INSERT OR IGNORE INTO astb_budget_charge(chat_id,run_id,usage_json,event_id,created_at)
         SELECT chat_id,run_id,usage_json,event_id,created_at FROM astb_budget_event
         WHERE run_id<>'' ORDER BY created_at,event_id",
        [],
    )?;
        tx.commit()?;
        Ok(())
    }
}
