mod drafts;
mod history;
mod retirement;
mod slots;

use crate::artifacts::{
    canonical,
    files::{regular_or_missing, Directory},
};
use crate::execution_store::new_execution_id;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const SCHEMA: &str = "variant1.astb.session-mutation.v2";
const RETAINED: u64 = 8;

#[derive(Clone)]
pub struct Storage(Arc<Mutex<Connection>>);

#[derive(Clone, Debug)]
pub struct Lease {
    pub chat_id: String,
    pub generation: u64,
    pub revision: u64,
    pub mount_revision: u64,
    pub epoch: u64,
    pub overlay_revision: u64,
    pub catalog_release_id: String,
    pub category_id: String,
    write: bool,
    operator_revision: u64,
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}
fn stable(value: &Value) -> Result<String> {
    Ok(String::from_utf8(canonical(value.clone())?)?)
}
fn digest(value: &Value) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(canonical(value.clone())?)))
}
fn required<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
        .with_context(|| format!("invalid mutation {key}"))
}
fn chat_id(chat: &str) -> Result<()> {
    ensure!(
        !chat.trim().is_empty() && !chat.contains('\0'),
        "invalid mutation chat identifier"
    );
    Ok(())
}

fn receipt(db: &Connection, chat: &str, draft: &str, kind: &str, mut body: Value) -> Result<Value> {
    let object = body.as_object_mut().context("invalid mutation receipt")?;
    object.remove("receipt_id");
    object.remove("receipt_digest");
    body["schema"] = SCHEMA.into();
    body["kind"] = kind.into();
    let hash = digest(&body)?;
    let id = new_execution_id("mrcpt")?;
    db.execute(
        "INSERT INTO mutation_receipt VALUES(?,?,?,?,?,?,?)",
        params![id, chat, draft, kind, stable(&body)?, hash, now()],
    )?;
    body["receipt_id"] = id.into();
    body["receipt_digest"] = hash.into();
    Ok(body)
}

fn authority(db: &Connection, chat: &str) -> Result<Value> {
    let (enabled, revision) = db
        .query_row(
            "SELECT write_enabled,authority_revision FROM mutation_authority WHERE chat_id=?",
            [chat],
            |row| Ok((row.get::<_, bool>(0)?, row.get::<_, u64>(1)?)),
        )
        .optional()?
        .unwrap_or_default();
    let allowed: bool = db.query_row(
        "SELECT allowed FROM mutation_operator WHERE singleton=1",
        [],
        |r| r.get(0),
    )?;
    Ok(
        json!({"write_enabled":enabled,"authority_revision":revision,"operator_allowed":allowed,"effective_write_enabled":enabled&&allowed}),
    )
}

fn current(db: &Connection, chat: &str, write: bool) -> Result<Lease> {
    db.query_row(
        "SELECT m.mount_revision,m.epoch,m.catalog_release_id,m.category_id,COALESCE(a.generation,0),
         COALESCE(a.authority_revision,0),COALESCE(a.overlay_revision,0),o.revision
         FROM mounts m LEFT JOIN mutation_authority a USING(chat_id)
         JOIN mutation_operator o ON o.singleton=1 WHERE m.chat_id=? ORDER BY m.mount_revision DESC LIMIT 1",
        [chat],|r|Ok(Lease{chat_id:chat.to_owned(),mount_revision:r.get(0)?,epoch:r.get(1)?,catalog_release_id:r.get(2)?,
        category_id:r.get(3)?,generation:r.get(4)?,revision:r.get(5)?,overlay_revision:r.get(6)?,operator_revision:r.get(7)?,write}))
        .context("runtime_unavailable: mutation requires a mounted catalog")
}

fn require_grant(db: &Connection, chat: &str) -> Result<()> {
    Storage::require_valid_overlays(db, chat)?;
    ensure!(
        !crate::catalog::legacy_changed(db, chat)?,
        "stale_catalog_release: review the saved Python catalog"
    );
    Ok(())
}

fn effective_authority(db: &Connection, chat: &str) -> Result<Value> {
    let mut result = authority(db, chat)?;
    if result["effective_write_enabled"] == true && require_grant(db, chat).is_err() {
        result["effective_write_enabled"] = false.into();
    }
    Ok(result)
}

fn check_write(db: &Connection, lease: &Lease) -> Result<()> {
    let auth = authority(db, &lease.chat_id)?;
    ensure!(
        lease.write && auth["write_enabled"] == true,
        "mutation_write_disabled: mutation authoring is disabled for this chat"
    );
    ensure!(
        auth["operator_allowed"] == true,
        "mutation_frozen: mutation authoring is frozen"
    );
    Ok(())
}

fn guard(db: &Connection, lease: &Lease, write: bool) -> Result<()> {
    let latest = current(db, &lease.chat_id, write)?;
    ensure!(
        lease.generation != 0 && latest.generation == lease.generation,
        "stale_kernel_generation"
    );
    ensure!(
        latest.revision == lease.revision,
        "mutation_authority_changed"
    );
    ensure!(
        latest.epoch == lease.epoch && latest.catalog_release_id == lease.catalog_release_id,
        "stale_catalog_release"
    );
    ensure!(
        latest.mount_revision == lease.mount_revision
            && latest.category_id == lease.category_id
            && latest.overlay_revision == lease.overlay_revision,
        "mount_conflict: stale category mount"
    );
    require_grant(db, &lease.chat_id)?;
    if write {
        check_write(db, lease)?;
        ensure!(
            latest.operator_revision == lease.operator_revision,
            "mutation_authority_changed: operator policy changed"
        );
    }
    Ok(())
}

impl Storage {
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        let root = Directory::open(root.as_ref(), true)?.path;
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let path = root.join(format!("kernel-mounts.sqlite3{suffix}"));
            if regular_or_missing(&path)? {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    ensure!(
                        path.metadata()?.nlink() == 1,
                        "shared mutation database file"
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
        db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON;")?;
        Self::migrate_schema(&mut db)?;
        Ok(Self(Arc::new(Mutex::new(db))))
    }

    pub(crate) fn migrate_schema(db: &mut Connection) -> Result<()> {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(include_str!("storage/schema.sql"))?;
        Self::initialize_retirement(&tx)?;
        tx.commit()?;
        Ok(())
    }

    fn transaction<T>(
        &self,
        mode: TransactionBehavior,
        run: impl FnOnce(&Connection) -> Result<T>,
    ) -> Result<T> {
        let mut db = self
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("mutation database lock poisoned"))?;
        let tx = db.transaction_with_behavior(mode)?;
        let value = run(&tx)?;
        tx.commit()?;
        Ok(value)
    }
    fn read<T>(&self, run: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.transaction(TransactionBehavior::Deferred, run)
    }
    fn write<T>(&self, run: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.transaction(TransactionBehavior::Immediate, run)
    }

    pub fn observe_generation(&self, chat: &str, generation: u64) -> Result<()> {
        chat_id(chat)?;
        ensure!(
            generation > 0 && generation < i64::MAX as u64,
            "invalid kernel generation"
        );
        self.write(|db|{
            Self::require_active(db,chat)?;
            let n=db.execute("INSERT INTO mutation_authority(chat_id,generation) VALUES(?,?)
                ON CONFLICT(chat_id) DO UPDATE SET generation=excluded.generation WHERE generation<=excluded.generation",params![chat,generation])?;
            ensure!(n==1,"stale_kernel_generation");
            Ok(())
        })
    }

    pub fn set_allowed(&self, allowed: bool) -> Result<()> {
        self.write(|db|{
            db.execute("UPDATE mutation_operator SET allowed=?1, revision=revision+1 WHERE singleton=1 AND allowed<>?1",[allowed])?;
            Ok(())
        })
    }

    pub fn authority(&self, chat: &str) -> Result<Value> {
        chat_id(chat)?;
        self.read(|db| effective_authority(db, chat))
    }

    pub fn set_authority(
        &self,
        chat: &str,
        enabled: bool,
        expected_revision: u64,
        actor: &str,
    ) -> Result<Value> {
        chat_id(chat)?;
        self.write(|db|{
            Self::require_active(db,chat)?;
            if enabled {
                require_grant(db,chat)?;
            }
            let status=authority(db,chat)?;
            ensure!(status["authority_revision"]==expected_revision,"mutation_authority_changed");
            let same=status["write_enabled"]==enabled;
            if !same {
                ensure!(!enabled||status["operator_allowed"]==true,"mutation_frozen");
                db.execute("INSERT INTO mutation_authority(chat_id,write_enabled,authority_revision) VALUES(?,?,1)
                     ON CONFLICT(chat_id) DO UPDATE SET write_enabled=excluded.write_enabled,authority_revision=authority_revision+1",params![chat,enabled])?;
            }
            let mut result=authority(db,chat)?;
            result.as_object_mut().unwrap().extend(json!({"ok":true,"already_selected":same,"chat_id":chat,"mutation_enabled":enabled,
                "identity_changed":false,"current_profile":"trusted-local.v1"}).as_object().unwrap().clone());
            if !same {
                let evidence=receipt(db,chat,"","authority",json!({"actor":actor,"enabled":enabled,"authority_revision":result["authority_revision"]}))?;
                result["receipt"]=evidence;
            }
            Ok(result)
        })
    }

    pub fn lease(&self, chat: &str, generation: u64, write: bool) -> Result<Lease> {
        chat_id(chat)?;
        self.read(|db| {
            let lease = current(db, chat, write)?;
            ensure!(
                generation > 0 && lease.generation == generation,
                "stale_kernel_generation"
            );
            require_grant(db, chat)?;
            if write {
                check_write(db, &lease)?;
            }
            Ok(lease)
        })
    }

    pub fn check(&self, lease: &Lease, write: bool) -> Result<()> {
        self.read(|db| guard(db, lease, write))
    }
}
