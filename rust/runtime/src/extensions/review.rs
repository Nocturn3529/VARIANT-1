use super::{
    catalog, digest, legacy,
    manifest::{identifier, Manifest},
    source::{check, Snapshot},
    store, Extensions,
};
use anyhow::{ensure, Context, Result};
use rusqlite::Connection;
use semver::Version;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const CHANGED: &str = "plugin catalog changed";
const MAX_PACKAGES: usize = 500;

#[derive(PartialEq)]
pub struct PluginInventory {
    items: Vec<Value>,
    revision: [u8; 32],
}

fn valid_version(version: &str, hash: &str) -> bool {
    version.len() <= 128
        && Version::parse(version).is_ok_and(|v| v.build.is_empty())
        && hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn revision(db: &Connection) -> Result<[u8; 32]> {
    let mut hash = Sha256::new();
    let sequence: i64 = db.query_row(
        "SELECT coalesce(max(sequence),0) FROM extension_event_v2",
        [],
        |r| r.get(0),
    )?;
    hash.update(sequence.to_be_bytes());
    for sql in [
        "SELECT package_id,package_digest,chat_id,catalog_revision,pinned_at FROM extension_pin_v2 ORDER BY package_id,chat_id",
        "SELECT package_id,source_digest,chat_id,source_path,mounted_at FROM extension_dev_mount_v2 ORDER BY package_id,chat_id",
        "SELECT package_id,package_digest,predecessor_digest,catalog_revision,activated_at FROM extension_activation_v2 ORDER BY package_id",
    ] {
        hash.update(sql.as_bytes());
        let mut stmt = db.prepare(sql)?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            for index in 0..4 {
                let value = row.get_ref(index)?.as_str()?.as_bytes();
                hash.update((value.len() as u64).to_be_bytes());
                hash.update(value);
            }
            hash.update(row.get::<_, f64>(4)?.to_bits().to_be_bytes());
        }
    }
    Ok(hash.finalize().into())
}

pub(super) fn current_revision(db: &Connection) -> Result<String> {
    Ok(super::sha(&revision(db)?))
}

impl PluginInventory {
    pub fn items(&self) -> &[Value] {
        &self.items
    }

    pub fn activation_revision(&self) -> String {
        super::sha(&self.revision)
    }

    pub fn allows(&self, item: &Value, enable: bool) -> bool {
        self.items.contains(item)
            && if enable {
                item["package_digest"] != item["active_digest"]
            } else {
                item["active_digest"] != "" || item["pins"] != 0
            }
    }

    pub(super) fn load(db: &Connection) -> Result<Self> {
        let mut statement = db.prepare(
            "WITH ranked AS (SELECT package_id,version,package_digest,
              row_number() OVER(PARTITION BY package_id ORDER BY installed_at DESC,version DESC) AS n
              FROM extension_package_v2 WHERE status='ready')
             SELECT p.package_id,p.version,p.package_digest,coalesce(a.package_digest,''),coalesce(active.version,''),
               (SELECT count(*) FROM extension_pin_v2 WHERE package_id=p.package_id),
               (SELECT count(*) FROM extension_dev_mount_v2 WHERE package_id=p.package_id)
             FROM ranked p LEFT JOIN extension_activation_v2 a USING(package_id)
             LEFT JOIN extension_package_v2 active ON active.package_id=p.package_id AND active.package_digest=a.package_digest
             WHERE p.n=1 ORDER BY p.package_id LIMIT ?"
        )?;
        let mut kinds = db.prepare("SELECT DISTINCT kind FROM extension_contribution_v2 WHERE package_digest=? ORDER BY kind LIMIT 19")?;
        let mut rows = statement.query([MAX_PACKAGES + 1])?;
        let mut items = Vec::new();
        while let Some(row) = rows.next()? {
            ensure!(items.len() < MAX_PACKAGES, "plugin inventory too large");
            let text = |i| row.get::<_, String>(i);
            let (id, version, hash, active, prior) =
                (text(0)?, text(1)?, text(2)?, text(3)?, text(4)?);
            identifier(&id)?;
            ensure!(
                valid_version(&version, &hash)
                    && ((active.is_empty() && prior.is_empty()) || valid_version(&prior, &active)),
                CHANGED
            );
            let kinds = kinds
                .query_map([&hash], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            ensure!(
                kinds.len() <= 18
                    && kinds.iter().all(|s| (1..=32).contains(&s.len())
                        && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')),
                CHANGED
            );
            items.push(
                json!({"package_id":id,"version":version,"package_digest":hash,
                "active_version":prior,"active_digest":active,"kinds":kinds,
                "pins":row.get::<_,u32>(5)?,"dev_mounts":row.get::<_,u32>(6)?}),
            );
        }
        Ok(Self {
            items,
            revision: revision(db)?,
        })
    }
}

impl Extensions {
    /// Scope one approved operation to its reviewed catalog, including any
    /// transactions after staging a package or building its environment.
    pub fn at_reviewed_revision(&self, expected: &str) -> Result<Self> {
        ensure!(
            self.reviewed_revision.is_none()
                && self.review_installed()?.activation_revision() == expected,
            CHANGED
        );
        let mut scoped = self.clone();
        scoped.reviewed_revision = Some(std::sync::Arc::new(std::sync::Mutex::new(
            expected.to_owned(),
        )));
        Ok(scoped)
    }

    pub fn review_installed(&self) -> Result<PluginInventory> {
        let mut db = catalog::connect(&self.root, false)?;
        let tx = db.transaction()?;
        let result = PluginInventory::load(&tx)?;
        tx.commit()?;
        Ok(result)
    }

    pub(super) fn verify_installed(
        &self,
        db: &Connection,
        id: &str,
        hash: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<()> {
        legacy::check_source(db, hash)?;
        let root = catalog::source(&self.root, hash)?;
        let snapshot = Snapshot::read(&root, cancelled)?;
        ensure!(snapshot.digest == hash, CHANGED);
        let manifest = Manifest::read(&root, &snapshot)?;
        let (version,raw):(String,String) = db.query_row(
            "SELECT version,manifest_json FROM extension_package_v2 WHERE package_id=? AND package_digest=? AND status='ready'",
            [id,hash],|r|Ok((r.get(0)?,r.get(1)?)))?;
        ensure!(
            manifest.id == id
                && manifest.version.to_string() == version
                && manifest.raw == serde_json::from_str::<Value>(&raw)?,
            CHANGED
        );
        let mut stmt = db.prepare("SELECT kind,contribution_id,descriptor_json,descriptor_digest FROM extension_contribution_v2 WHERE package_digest=? ORDER BY kind,contribution_id")?;
        let mut rows = stmt.query([hash])?;
        let mut expected = manifest.contributions;
        expected.sort_by(|a, b| {
            (a["kind"].as_str(), a["id"].as_str()).cmp(&(b["kind"].as_str(), b["id"].as_str()))
        });
        for item in expected {
            let row = rows.next()?.context(CHANGED)?;
            let stored: Value = serde_json::from_str(row.get_ref(2)?.as_str()?)?;
            ensure!(
                item["kind"] == row.get_ref(0)?.as_str()?
                    && item["id"] == row.get_ref(1)?.as_str()?
                    && item["descriptor"] == stored
                    && digest(&stored)? == row.get_ref(3)?.as_str()?,
                CHANGED
            );
        }
        ensure!(rows.next()?.is_none(), CHANGED);
        Ok(())
    }

    pub fn decide_installed(
        &self,
        inventory: &PluginInventory,
        item: &Value,
        enable: bool,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<()> {
        ensure!(inventory.allows(item, enable), CHANGED);
        let id = item["package_id"].as_str().context(CHANGED)?;
        let hash = item["package_digest"].as_str().context(CHANGED)?;
        self.transaction(|db| {
            check(cancelled)?;
            ensure!(PluginInventory::load(db)? == *inventory, CHANGED);
            if enable {
                self.verify_installed(db, id, hash, cancelled)?;
                store::activate(db, id, hash)?;
            } else {
                store::deactivate(db, id, false)?;
            }
            check(cancelled)
        })
    }
}
