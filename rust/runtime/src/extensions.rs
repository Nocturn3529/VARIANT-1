pub(crate) mod catalog;
mod install;
mod launch;
mod legacy;
mod library;
mod manifest;
mod publication;
mod review;
mod scan;
mod source;
mod store;
mod worker;
pub use review::PluginInventory;
pub use scan::PluginSources;
pub use worker::PluginWorkers;

use crate::artifacts::{canonical, files::Directory};
use crate::skills::Skills;
use anyhow::Result;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const MAX_SOURCE: u64 = 64 * 1024 * 1024;

pub(crate) fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn digest(value: &Value) -> Result<String> {
    Ok(sha(&canonical(value.clone())?))
}

#[derive(Clone)]
pub struct Extensions {
    root: PathBuf,
    version: semver::Version,
    python: Option<PathBuf>,
    packaged: bool,
    plugin_sources: Vec<PathBuf>,
    scan_errors: Arc<Mutex<BTreeMap<PathBuf, String>>>,
    reviewed_revision: Option<Arc<Mutex<String>>>,
}

impl Extensions {
    pub fn open(
        data_root: impl AsRef<Path>,
        variant1_version: &str,
        plugin_sources: Vec<PathBuf>,
    ) -> Result<Self> {
        let version = semver::Version::parse(variant1_version)?;
        let root = Directory::open(&data_root.as_ref().join("extensions"), true)?.path;
        let mut db = catalog::connect(&root, true)?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;")?;
        Self::migrate_schema(&mut db)?;
        Ok(Self {
            root,
            version,
            python: None,
            packaged: false,
            plugin_sources,
            scan_errors: Arc::default(),
            reviewed_revision: None,
        })
    }

    pub fn migrate_schema(db: &mut rusqlite::Connection) -> Result<()> {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute_batch(include_str!("extensions/schema.sql"))?;
        legacy::retire(&tx)?;
        tx.commit()?;
        Ok(())
    }

    pub fn has_legacy_sources(db: &rusqlite::Connection) -> Result<bool> {
        legacy::has_sources(db)
    }

    pub fn skills(&self) -> Skills {
        Skills::from_root(self.root.clone())
    }

    pub fn resolved_contributions(&self, kind: &str, chat_id: &str) -> Result<Vec<Value>> {
        let mut rows = catalog::resolved(&self.root, kind, chat_id)?;
        manifest::project(&mut rows);
        Ok(rows)
    }

    pub fn resolved_mcp_servers(&self, chat_id: &str) -> Result<Vec<Value>> {
        let mut rows = catalog::resolved(&self.root, "mcp_server", chat_id)?;
        let mut verified = BTreeMap::new();
        for row in &mut rows {
            row.as_object_mut().unwrap().remove("manifest");
            let digest = row["package_digest"].as_str().unwrap();
            if !verified.contains_key(digest) {
                let root = catalog::source(&self.root, digest)?;
                let snapshot = source::Snapshot::read(&root, &|| false)?;
                anyhow::ensure!(
                    snapshot.digest == digest,
                    "immutable extension source digest changed"
                );
                verified.insert(digest.to_owned(), root);
            }
            row["package_root"] = json!(verified[digest]);
        }
        Ok(rows)
    }

    pub fn resolved_plugins(&self, chat_id: &str) -> Result<Vec<Value>> {
        let mut rows = BTreeMap::new();
        for item in self.resolved_contributions("capabilities", chat_id)? {
            let key = (
                item["package_name"].as_str().unwrap().to_owned(),
                item["package_id"].as_str().unwrap().to_owned(),
            );
            let (row, search) = rows.entry(key).or_insert_with(|| {
                (json!({
                    "package_id":item["package_id"], "package_digest":item["package_digest"],
                    "name":item["package_name"], "version":item["version"],"contribution_count":0,
                    "description":item["manifest"]["description"].as_str().unwrap_or_default(),
                }), String::new())
            });
            for value in [
                &item["id"],
                &item["descriptor"]["name"],
                &item["descriptor"]["description"],
            ] {
                if let Some(text) = value.as_str().filter(|s| !s.is_empty()) {
                    search.push(' ');
                    search.push_str(text);
                }
            }
            row["contribution_count"] = json!(row["contribution_count"].as_u64().unwrap() + 1);
        }
        Ok(rows
            .into_values()
            .map(|(mut row, text)| {
                row["capability_search"] = text.into();
                row
            })
            .collect())
    }
}
