use super::{category_id, PROFILE};
use crate::artifacts::files::{regular_or_missing, Directory};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub(super) struct Store {
    db: Mutex<Connection>,
    legacy: PathBuf,
}

pub(super) struct Selection {
    pub selected: String,
    pub revision: u64,
    pub epoch: u64,
    pub retained: Vec<String>,
    pub history: Vec<Value>,
    pub unchanged: bool,
}

impl Store {
    pub fn open(root: &Path) -> Result<Self> {
        let root = Directory::open(root, true)?.path;
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let file = root.join(format!("kernel-mounts.sqlite3{suffix}"));
            if regular_or_missing(&file)? {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    ensure!(
                        file.metadata()?.nlink() == 1,
                        "shared catalog database file"
                    );
                }
            }
        }
        let db = Connection::open_with_flags(
            root.join("kernel-mounts.sqlite3"),
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch(
            "PRAGMA trusted_schema=OFF;
             PRAGMA journal_mode=WAL;
             PRAGMA synchronous=FULL;
             CREATE TABLE IF NOT EXISTS mounts (
                chat_id TEXT NOT NULL,
                mount_revision INTEGER NOT NULL,
                epoch INTEGER NOT NULL,
                catalog_release_id TEXT NOT NULL,
                category_id TEXT NOT NULL,
                reason TEXT NOT NULL,
                created_at REAL NOT NULL,
                PRIMARY KEY(chat_id, mount_revision)
             ) WITHOUT ROWID;
             CREATE INDEX IF NOT EXISTS retained ON mounts(chat_id, epoch, category_id, mount_revision);",
        )?;
        Ok(Self {
            db: Mutex::new(db),
            legacy: root.join("astb.sqlite3"),
        })
    }

    fn connection(&self) -> Result<MutexGuard<'_, Connection>> {
        self.db
            .lock()
            .map_err(|_| anyhow::anyhow!("catalog database lock poisoned"))
    }

    fn previous_selection(&self, chat_id: &str) -> Result<Option<String>> {
        if !regular_or_missing(&self.legacy)? {
            return Ok(None);
        }
        let legacy = Connection::open_with_flags(
            &self.legacy,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        legacy.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON;")?;
        if !legacy.table_exists(None, "astb_chat_runtime")? {
            return Ok(None);
        }
        let row = legacy
            .query_row(
                "SELECT lifecycle_state, action_surface, trust_profile, selected_category_id
             FROM astb_chat_runtime WHERE chat_id=?1",
                [chat_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?;
        let Some((state, surface, profile, category)) = row else {
            return Ok(None);
        };
        ensure!(state == "active", "chat runtime is not active");
        ensure!(
            surface == PROFILE && profile == PROFILE,
            "incompatible chat runtime profile"
        );
        if category.is_empty() {
            return Ok(None);
        }
        Ok(Some(category_id(&category)?.into()))
    }

    pub fn snapshot(
        &self,
        chat_id: &str,
        release: &str,
        requested: Option<&str>,
        expected: Option<u64>,
    ) -> Result<Selection> {
        ensure!(
            !chat_id.trim().is_empty() && !chat_id.contains('\0'),
            "invalid chat identifier"
        );
        let mut db = self.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = tx
            .query_row(
                "SELECT catalog_release_id, category_id, mount_revision, epoch
             FROM mounts WHERE chat_id=?1 ORDER BY mount_revision DESC LIMIT 1",
                [chat_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, u64>(2)?,
                        r.get::<_, u64>(3)?,
                    ))
                },
            )
            .optional()?;
        let (mut selected, mut revision, epoch, mut reason) = match current {
            Some((prior, selected, revision, epoch)) if prior == release => {
                (selected, revision, epoch, None)
            }
            Some((_, selected, revision, _)) => {
                let next = revision + 1;
                (selected, next, next, Some("catalog_update"))
            }
            None => match self.previous_selection(chat_id)? {
                Some(selected) => (selected, 1, 1, Some("catalog_adoption")),
                None => (String::new(), 0, 0, Some("initial")),
            },
        };
        if let Some(expected) = expected {
            ensure!(
                reason.is_none() && revision == expected,
                "stale category mount"
            );
        }
        let mut unchanged = true;
        if let Some(category) = requested {
            if selected != category {
                selected = category.to_owned();
                revision += 1;
                reason = Some("model_select");
                unchanged = false;
            }
        }
        if let Some(reason) = reason {
            let time = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64();
            tx.execute(
                "INSERT INTO mounts(chat_id, mount_revision, epoch, catalog_release_id, category_id, reason, created_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7)",
                params![chat_id, revision, epoch, release, selected, reason, time],
            )?;
        }
        let retained = tx
            .prepare(
                "SELECT category_id FROM mounts
             WHERE chat_id=?1 AND epoch=?2 AND catalog_release_id=?3 AND category_id<>''
             GROUP BY category_id ORDER BY MIN(mount_revision)",
            )?
            .query_map(params![chat_id, epoch, release], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        let mut history = tx.prepare(
            "SELECT mount_revision, catalog_release_id, category_id, reason, created_at
             FROM mounts WHERE chat_id=?1 AND reason<>'initial' ORDER BY mount_revision DESC LIMIT 20",
        )?.query_map([chat_id], |row| Ok(json!({
            "mount_revision": row.get::<_, u64>(0)?,
            "catalog_release_id": row.get::<_, String>(1)?,
            "category_id": row.get::<_, String>(2)?,
            "reason": row.get::<_, String>(3)?,
            "created_at": row.get::<_, f64>(4)?,
        })))?.collect::<rusqlite::Result<Vec<_>>>()?;
        history.reverse();
        tx.commit()?;
        Ok(Selection {
            selected,
            revision,
            epoch,
            retained,
            history,
            unchanged,
        })
    }

    pub fn issued_category(&self, chat: &str, epoch: u64, revision: u64) -> Result<String> {
        self.connection()?.query_row(
            "SELECT category_id FROM mounts WHERE chat_id=?1 AND epoch=?2 AND mount_revision=?3",
            params![chat, epoch, revision], |r| r.get(0),
        ).optional()?.context("stale category mount")
    }
}
