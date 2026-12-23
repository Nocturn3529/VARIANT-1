mod automation;
use super::{legacy::table, state::Store};
use crate::kernel::catalog_runtime;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::Path;

const STALE: &str = "stale_catalog_release: review the current Python catalog before rebasing";
const INVALID: &str = "invalid catalog handoff";

struct Witness {
    stamp: String,
    populated: bool,
    authority: bool,
}

fn witness(chat: &str, row: &Value) -> Result<Witness> {
    let release = row["catalog_release_id"].as_str().unwrap_or_default();
    let selected = row["selected_category_id"].as_str().unwrap_or_default();
    let revision = row["mount_revision"].as_u64().unwrap_or_default();
    let overlay = row["overlay_revision"].as_u64().unwrap_or_default();
    let writable = row["mutation_write_enabled"] == true;
    let policy = row["mutation_authority_revision"]
        .as_u64()
        .unwrap_or_default();
    let mut fields = vec![
        json!("variant1.catalog-peer.v1"),
        json!(chat),
        json!(release),
        json!(selected),
        json!(revision),
        json!(overlay),
        json!(writable),
        json!(policy),
    ];
    let active = row.get("active_mutation_slots");
    if let Some(activations) = active {
        fields.push(activations.clone());
    }
    let bytes = serde_json::to_vec(&fields)?;
    let authority = !selected.is_empty()
        || revision != 0
        || overlay != 0
        || writable
        || policy != 0
        || active.is_some();
    Ok(Witness {
        stamp: format!("{:x}", Sha256::digest(bytes)),
        populated: authority || !release.is_empty(),
        authority,
    })
}

fn stored(db: &Connection, chat: &str) -> Result<Option<String>> {
    db.query_row(
        "SELECT stamp FROM catalog_peer WHERE chat_id=?1",
        [chat],
        |r| r.get(0),
    )
    .optional()
    .map_err(Into::into)
}

fn mounted(db: &Connection, chat: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM mounts WHERE chat_id=?1)",
        [chat],
        |r| r.get(0),
    )?)
}

impl Witness {
    fn differs(&self, db: &Connection, chat: &str) -> Result<bool> {
        Ok(match stored(db, chat)? {
            Some(stamp) => self.stamp != stamp,
            None => self.populated && mounted(db, chat)?,
        })
    }
}

pub(crate) fn legacy_changed(db: &Connection, chat: &str) -> Result<bool> {
    if !table(db, "catalog_peer")? {
        return Ok(false);
    }
    let root = Path::new(db.path().context(INVALID)?)
        .parent()
        .context(INVALID)?;
    let current = witness(chat, &catalog_runtime(root, chat)?.unwrap_or_default())?;
    Ok(match stored(db, chat)? {
        Some(stamp) => current.stamp != stamp,
        None => current.populated,
    })
}

impl Store {
    pub(super) fn legacy_changed(&self, db: &Connection, chat: &str) -> Result<bool> {
        let current = witness(
            chat,
            &catalog_runtime(&self.root, chat)?.unwrap_or_default(),
        )?;
        if self.worker && stored(db, chat)?.is_none() {
            self.previous_selection(chat)?;
            return Ok(false);
        }
        current.differs(db, chat)
    }

    pub(super) fn observe_legacy_change(&self, db: &Connection, chat: &str) -> Result<bool> {
        if self.worker {
            return self.legacy_changed(db, chat);
        }
        let current = witness(
            chat,
            &catalog_runtime(&self.root, chat)?.unwrap_or_default(),
        )?;
        let changed = current.differs(db, chat)?;
        self.track_peer(chat, changed.then_some(current.stamp))?;
        Ok(changed)
    }

    pub(super) fn preview_legacy(&self, chat: &str, row: &Value, stale: bool) -> Result<()> {
        if self.worker {
            return Ok(());
        }
        let stamp = stale
            .then(|| witness(chat, row))
            .transpose()?
            .map(|w| w.stamp);
        self.track_peer(chat, stamp)
    }

    fn track_peer(&self, chat: &str, stamp: Option<String>) -> Result<()> {
        let mut pending = self.pending.lock().map_err(|_| anyhow::anyhow!(INVALID))?;
        if let Some(stamp) = stamp {
            if !pending.contains_key(chat) && pending.len() >= 1024 {
                if let Some(oldest) = pending.keys().next().cloned() {
                    pending.remove(&oldest);
                }
            }
            pending.entry(chat.to_owned()).or_insert(stamp);
        } else {
            pending.remove(chat);
        }
        Ok(())
    }

    pub(super) fn acknowledge_legacy(&self, db: &Connection, chat: &str) -> Result<()> {
        let current = witness(
            chat,
            &catalog_runtime(&self.root, chat)?.unwrap_or_default(),
        )?;
        let pending = self
            .pending
            .lock()
            .map_err(|_| anyhow::anyhow!(INVALID))?
            .remove(chat);
        if current.differs(db, chat)? || pending.is_some() {
            ensure!(pending.as_ref() == Some(&current.stamp), STALE);
        }
        let nonce = if current.authority {
            let mut bytes = [0u8; 16];
            getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!(INVALID))?;
            format!("{:032x}", u128::from_le_bytes(bytes))
        } else {
            String::new()
        };
        ensure!(db.execute("INSERT INTO catalog_peer(chat_id,stamp,cleared,clear_nonce) VALUES(?1,?2,?3,?4)
            ON CONFLICT(chat_id) DO UPDATE SET stamp=excluded.stamp,cleared=excluded.cleared,clear_nonce=excluded.clear_nonce",
            params![chat,current.stamp,current.authority,nonce])? ==1, INVALID);
        Ok(())
    }

    pub(super) fn adopt_legacy(
        &self,
        db: &Connection,
        chat: &str,
    ) -> Result<Option<(String, u64)>> {
        let row = catalog_runtime(&self.root, chat)?;
        let selection = self.previous_record(row.as_ref())?;
        let current = witness(chat, &row.unwrap_or_default())?;
        ensure!(stored(db, chat)?.is_none(), STALE);
        ensure!(
            db.execute(
                "INSERT INTO catalog_peer(chat_id,stamp) VALUES(?1,?2)",
                params![chat, current.stamp],
            )? == 1,
            INVALID
        );
        Ok(selection)
    }
}
