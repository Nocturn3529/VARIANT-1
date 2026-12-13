use crate::FileLock;
use anyhow::{ensure, Context, Result};
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use std::fs::{self, File, OpenOptions};
use std::io::ErrorKind;
use std::path::Path;
use std::time::Duration;

pub(super) struct Writer {
    pub db: Connection,
    _lock: FileLock,
}

pub(super) fn check(path: &Path, create: bool) -> Result<bool> {
    let dir = path.parent().context("missing messaging directory")?;
    if create {
        match fs::create_dir(dir) {
            Ok(()) => (),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error.into()),
        }
    }
    match dir.symlink_metadata() {
        Ok(info) => ensure!(info.is_dir(), "invalid messaging directory"),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    }
    match path.symlink_metadata() {
        Ok(info) => {
            ensure!(info.is_file(), "invalid messaging file");
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                ensure!(info.nlink() == 1, "shared messaging file");
            }
            Ok(true)
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn private_file(path: &Path, create_new: bool) -> Result<File> {
    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(true)
        .create(true)
        .create_new(create_new);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    Ok(options.open(path)?)
}

impl Writer {
    pub fn open(path: &Path) -> Result<Self> {
        let exists = check(path, true)?;
        let lock = path.with_file_name(".native-messaging.lock");
        check(&lock, false)?;
        let lock = private_file(&lock, false)?;
        let lock = FileLock::acquire(lock).context("messaging store already owned")?;
        for suffix in ["-wal", "-shm", "-journal"] {
            let mut filename = path.as_os_str().to_owned();
            filename.push(suffix);
            check(Path::new(&filename), false)?;
        }
        if !exists {
            private_file(path, true)?;
        }
        let mut db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.pragma_update(None, "trusted_schema", false)?;
        let version: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
        ensure!(version == 0, "unsupported messaging schema");
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let invalid: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger' AND tbl_name GLOB 'messaging_*')
             OR EXISTS(SELECT 1 FROM pragma_table_list WHERE name GLOB 'messaging_*' AND type<>'table')
             OR (EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table')
                 AND NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='messaging_ingress'))",
            [], |r| r.get(0))?;
        ensure!(!invalid, "unexpected messaging database");
        tx.execute_batch(include_str!("schema.sql"))?;
        for name in ["available_at", "confirmed_chars"] {
            let has: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('messaging_outbox') WHERE name=?)",
                [name],
                |r| r.get(0),
            )?;
            if !has {
                let kind = if name == "available_at" {
                    "REAL"
                } else {
                    "INTEGER"
                };
                tx.execute_batch(&format!(
                    "ALTER TABLE messaging_outbox ADD COLUMN {name} {kind} NOT NULL DEFAULT 0"
                ))?;
            }
        }
        for (table, keys) in [
            ("messaging_ingress", "adapter,conversation_id,message_id"),
            ("messaging_outbox", "adapter,conversation_id,message_id"),
            ("messaging_adapter_cursor", "adapter"),
            ("messaging_adapter_state", "adapter,key"),
            ("messaging_native_ticket", "ticket_id"),
            ("messaging_native_delivery", "delivery_id"),
        ] {
            let columns:String=tx.query_row("SELECT group_concat(name,',') FROM (SELECT name FROM pragma_table_info(?) WHERE pk>0 ORDER BY pk)",[table],|r|r.get(0))?;
            ensure!(columns == keys, "invalid messaging table");
        }
        tx.prepare("SELECT request_fingerprint,payload_json,status,reply,error,attempts,created_at,updated_at FROM messaging_ingress LIMIT 0")?;
        tx.prepare("SELECT reply,confirmed_chars,status,attempts,last_error,available_at,created_at,updated_at FROM messaging_outbox LIMIT 0")?;
        tx.commit()?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "FULL")?;
        Ok(Self { db, _lock: lock })
    }

    pub fn write<T>(&mut self, action: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let result = action(&tx)?;
        tx.commit()?;
        Ok(result)
    }
}
