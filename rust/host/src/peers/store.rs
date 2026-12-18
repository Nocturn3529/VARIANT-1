use anyhow::{ensure, Context, Result};
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use std::{
    fs::{self, OpenOptions},
    path::Path,
    time::Duration,
};

pub(super) struct Writer {
    pub db: Connection,
    _lock: crate::FileLock,
}

pub(super) fn checked(path: &Path, create: bool) -> Result<bool> {
    let parent = path.parent().context("missing peer directory")?;
    for dir in [parent.parent().context("missing data directory")?, parent] {
        if create {
            match fs::create_dir(dir) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.into()),
            }
        } else if !dir.try_exists()? {
            return Ok(false);
        }
        ensure!(
            fs::symlink_metadata(dir)?.is_dir(),
            "invalid peer store directory"
        );
    }
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure!(metadata.is_file(), "invalid peer store");
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                ensure!(metadata.nlink() == 1, "shared peer store inode");
            }
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn migrate(db: &Connection) -> Result<()> {
    let indirect: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger' AND tbl_name GLOB 'peer_*')
         OR EXISTS(SELECT 1 FROM pragma_table_list WHERE name GLOB 'peer_*' AND type<>'table')",
        [],
        |r| r.get(0),
    )?;
    ensure!(!indirect, "unexpected peer schema");
    db.execute_batch(include_str!("schema.sql"))?;
    for (column, value) in [("claim_connection_id", ""), ("message_kind", "request")] {
        let exists: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('peer_message') WHERE name=?)",
            [column],
            |r| r.get(0),
        )?;
        if !exists {
            db.execute_batch(&format!(
                "ALTER TABLE peer_message ADD COLUMN {column} TEXT NOT NULL DEFAULT '{value}'"
            ))?;
        }
    }
    db.execute_batch("CREATE INDEX IF NOT EXISTS peer_message_reply ON peer_message(in_reply_to,sequence);
        CREATE INDEX IF NOT EXISTS peer_message_incoming_request ON peer_message(target_peer_id,sequence)
        WHERE message_kind='request' AND in_reply_to=''")?;
    Ok(())
}

impl Writer {
    pub fn open(path: &Path) -> Result<Self> {
        let existed = checked(path, true)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let lock = options.open(path.with_file_name(".native-peers.lock"))?;
        ensure!(lock.metadata()?.is_file(), "invalid peer lock");
        let lock = crate::FileLock::acquire(lock).context("peer store already owned")?;
        if !existed {
            options.create_new(true).open(path)?;
        }
        let mut db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch(
            "PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL",
        )?;
        if !existed {
            db.execute_batch("PRAGMA journal_mode=WAL")?;
        }
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        migrate(&tx)?;
        tx.commit()?;
        Ok(Self { db, _lock: lock })
    }
}

pub(super) fn tick(db: &Connection) -> Result<i64> {
    Ok(db.query_row(
        "UPDATE peer_clock SET revision=revision+1 WHERE singleton=1 RETURNING revision",
        [],
        |r| r.get(0),
    )?)
}
