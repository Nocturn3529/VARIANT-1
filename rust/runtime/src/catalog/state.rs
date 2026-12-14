use super::{category_id, Layout, Storage};
use crate::artifacts::files::{regular_or_missing, Directory};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub(super) struct Store {
    db: Mutex<Connection>,
    pub(super) root: PathBuf,
    pub(super) layout: Arc<Layout>,
    pub(super) worker: bool,
    pub(super) pending: Mutex<std::collections::BTreeMap<String, String>>,
}

pub(super) struct Selection {
    pub selected: String,
    pub revision: u64,
    pub epoch: u64,
    pub grant_epoch: u64,
    pub retained: Vec<String>,
    pub history: Vec<Value>,
    pub unchanged: bool,
}

impl Store {
    pub fn open(root: &Path, layout: Arc<Layout>, worker: bool) -> Result<Self> {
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
        let mut db = Connection::open_with_flags(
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
             PRAGMA foreign_keys=ON;",
        )?;
        Self::initialize_schema(&db)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        Storage::initialize_retirement(&tx)?;
        tx.execute(
            "INSERT OR IGNORE INTO catalog_layouts(release_id,source) VALUES(?1,?2)",
            params![layout.release, layout.source],
        )?;
        ensure!(
            source(&tx, &layout.release)? == layout.source,
            "catalog release collision"
        );
        tx.commit()?;
        Ok(Self {
            db: Mutex::new(db),
            layout,
            worker,
            pending: Mutex::default(),
            root,
        })
    }

    pub(super) fn initialize_schema(db: &Connection) -> Result<()> {
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS catalog_layouts (release_id TEXT PRIMARY KEY, source BLOB NOT NULL);
             CREATE TABLE IF NOT EXISTS catalog_peer(
                chat_id TEXT PRIMARY KEY,
                stamp TEXT NOT NULL,
                cleared INTEGER NOT NULL DEFAULT 0,
                clear_nonce TEXT NOT NULL DEFAULT ''
             ) WITHOUT ROWID;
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
             CREATE INDEX IF NOT EXISTS retained ON mounts(chat_id, epoch, category_id, mount_revision);
             CREATE INDEX IF NOT EXISTS reset_grants ON mounts(chat_id, mount_revision) WHERE reason='explicit_reset';",
        )?;
        Ok(())
    }

    pub(super) fn connection(&self) -> Result<MutexGuard<'_, Connection>> {
        self.db
            .lock()
            .map_err(|_| anyhow::anyhow!("catalog database lock poisoned"))
    }

    pub(super) fn reviewed_overlays(
        &self,
        db: &Connection,
        chat: &str,
    ) -> Result<Option<Vec<Value>>> {
        let Some(rows) = Storage::checked_overlays(db, chat)? else {
            return Ok(None);
        };
        if rows
            .first()
            .is_some_and(|row| row["catalog_release_id"] == self.layout.release)
            && self.layout.validate_overlays(&rows).is_err()
        {
            return Ok(None);
        }
        Ok(Some(rows))
    }

    pub fn snapshot(
        &self,
        chat_id: &str,
        release: &str,
        requested: Option<&str>,
        expected: Option<u64>,
    ) -> Result<Selection> {
        self.change(chat_id, release, requested, expected, "model_select")
    }

    pub fn auto_select(
        &self,
        chat_id: &str,
        release: &str,
        category: &str,
        expected: u64,
    ) -> Result<Selection> {
        self.change(
            chat_id,
            release,
            Some(category),
            Some(expected),
            "host_ranked_auto_select",
        )
    }

    fn change(
        &self,
        chat_id: &str,
        release: &str,
        requested: Option<&str>,
        expected: Option<u64>,
        action: &str,
    ) -> Result<Selection> {
        ensure!(
            !chat_id.trim().is_empty() && !chat_id.contains('\0'),
            "invalid chat identifier"
        );
        let mut db = self.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        Storage::require_active(&tx, chat_id)?;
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
        if current.is_some() {
            self.reviewed_overlays(&tx, chat_id)?
                .context("stale_mutation_overlay: explicit structural rebase required")?;
            ensure!(
                !self.legacy_changed(&tx, chat_id)?,
                "stale_catalog_release: review the saved Python catalog"
            );
        }
        let (mut selected, mut revision, epoch, mut reason) = match current {
            Some((prior, selected, revision, epoch)) if prior == release => {
                (selected, revision, epoch, None)
            }
            Some((prior, selected, revision, _)) => {
                ensure!(can_follow(&tx,chat_id,&prior,release)?,
                    "stale_catalog_release: explicit structural rebase required for {prior} at mount revision {revision}");
                let next = revision + 1;
                (selected, next, next, Some("catalog_handler_follow"))
            }
            None => match self.adopt_legacy(&tx, chat_id)? {
                Some((selected, revision)) => {
                    (selected, revision, revision, Some("catalog_adoption"))
                }
                None => (String::new(), 0, 0, Some("initial")),
            },
        };
        if let Some(expected) = expected {
            ensure!(
                reason.is_none() && revision == expected,
                "stale category mount"
            );
        }
        ensure!(
            selected.is_empty() || category_id(&selected)? == selected,
            "invalid persisted category"
        );
        let mut unchanged = true;
        if let Some(category) = requested {
            if selected != category {
                selected = category.to_owned();
                revision += 1;
                reason = Some(action);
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
        let state = selection(&tx, chat_id, release, selected, revision, epoch, unchanged)?;
        tx.commit()?;
        Ok(state)
    }

    pub fn issued_category(&self, chat: &str, epoch: u64, revision: u64) -> Result<String> {
        let mut owner = self.connection()?;
        let db = owner.transaction()?;
        self.reviewed_overlays(&db, chat)?
            .context("stale_mutation_overlay: explicit structural rebase required")?;
        ensure!(
            !self.legacy_changed(&db, chat)?,
            "stale_catalog_release: review the saved Python catalog"
        );
        db.query_row(
            "SELECT category_id FROM mounts WHERE chat_id=?1 AND epoch=?2 AND mount_revision=?3
             AND epoch=(SELECT epoch FROM mounts WHERE chat_id=?1 ORDER BY mount_revision DESC LIMIT 1)
             AND NOT EXISTS(SELECT 1 FROM mounts WHERE chat_id=?1 AND mount_revision>?3 AND reason='explicit_reset')",
            params![chat, epoch, revision], |r| r.get(0),
        ).optional()?.context("stale category mount")
    }
}

pub(super) fn source(db: &Connection, release: &str) -> Result<Vec<u8>> {
    let source: Vec<u8> = db
        .query_row(
            "SELECT source FROM catalog_layouts WHERE release_id=?1 AND length(source)<=16777216",
            [release],
            |r| r.get(0),
        )
        .context(
            "stale_catalog_release: unknown catalog layout requires explicit structural rebase",
        )?;
    let hash = format!("{:x}", Sha256::digest(&source));
    ensure!(
        release == format!("astb.catalog.{}.v0", &hash[..24]),
        "catalog integrity error"
    );
    Ok(source)
}

fn shape(db: &Connection, id: &str) -> Result<Value> {
    let mut doc: Value = serde_json::from_slice(&source(db, id)?)?;
    for binding in doc["bindings"]
        .as_array_mut()
        .context("missing catalog bindings")?
    {
        binding["binding"]
            .as_object_mut()
            .context("missing binding")?
            .remove("handler_revision");
    }
    Ok(doc)
}

pub(super) fn can_follow(db: &Connection, chat: &str, prior: &str, target: &str) -> Result<bool> {
    if db.table_exists(None,"mutation_authority")? && db.query_row(
        "SELECT EXISTS(SELECT 1 FROM mutation_authority WHERE chat_id=?1 AND (write_enabled<>0 OR authority_revision<>0 OR overlay_revision<>0))
         OR EXISTS(SELECT 1 FROM mutation_draft WHERE chat_id=?1)",[chat],|r|r.get::<_,bool>(0))?{
        return Ok(false);
    }
    Ok(shape(db, prior)? == shape(db, target)?)
}

pub(super) fn selection(
    tx: &Connection,
    chat_id: &str,
    release: &str,
    selected: String,
    revision: u64,
    epoch: u64,
    unchanged: bool,
) -> Result<Selection> {
    let grant_epoch: u64 = tx.query_row(
        "SELECT COALESCE(MAX(mount_revision),?2) FROM mounts
            WHERE chat_id=?1 AND mount_revision>=?2 AND reason='explicit_reset'",
        params![chat_id, epoch],
        |r| r.get(0),
    )?;
    let retained = tx
            .prepare(
                "SELECT category_id FROM mounts
             WHERE chat_id=?1 AND epoch=?2 AND catalog_release_id=?3 AND category_id<>'' AND mount_revision>=?4
             GROUP BY category_id ORDER BY MIN(mount_revision)",
            )?
            .query_map(params![chat_id, epoch, release, grant_epoch], |row| row.get(0))?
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

    Ok(Selection {
        selected,
        revision,
        epoch,
        grant_epoch,
        retained,
        history,
        unchanged,
    })
}
