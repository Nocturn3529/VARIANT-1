use super::{
    catalog,
    install::Origin,
    legacy,
    manifest::{Manifest, MANIFEST},
    source::{check, ScanBudget, Snapshot},
    Extensions, PluginInventory,
};
use crate::artifacts::files::Directory;
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

const MAX_FOLDERS: usize = 100;
const STALE: &str = "plugin sources changed";

pub struct PluginSources {
    root: PathBuf,
    installed: PluginInventory,
    items: Vec<Value>,
    skipped: usize,
    unchanged: usize,
}

impl PluginSources {
    pub fn result(&self) -> Value {
        json!({"items":self.items,"skipped":self.skipped,"unchanged":self.unchanged})
    }

    pub fn includes(&self, item: &Value) -> bool {
        self.items.contains(item)
    }
}

fn folder_name(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && !name.ends_with([' ', '.'])
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._ -".contains(&c))
        && crate::display::text(&json!(name), 128, false) == name
}

fn directories(root: &Path) -> Result<Vec<PathBuf>> {
    let dir = match Directory::open(root, false) {
        Ok(dir) => dir,
        Err(e)
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == ErrorKind::NotFound) =>
        {
            return Ok(Vec::new())
        }
        Err(e) => return Err(e),
    };
    let mut entries = Vec::new();
    for (index, entry) in fs::read_dir(&dir.path)?.enumerate() {
        ensure!(index < MAX_FOLDERS, "too many plugin folders");
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            entries.push(entry.path());
        }
    }
    entries.sort();
    Ok(entries)
}

impl Extensions {
    pub(super) fn static_source(
        &self,
        source: &Path,
        budget: &mut ScanBudget,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(Snapshot, Manifest)> {
        let dir = Directory::open(source, false)?;
        dir.read(MANIFEST)?;
        let snapshot = Snapshot::bounded(&dir.path, cancelled, budget)?;
        let manifest = Manifest::read(&dir.path, &snapshot)?;
        ensure!(manifest.version.to_string().len() <= 128, STALE);
        ensure!(
            !snapshot.rows.iter().any(|row| {
                row["path"].as_str().is_some_and(|s| {
                    matches!(
                        s.to_ascii_lowercase().as_str(),
                        "requirements.txt" | "requirements.lock" | "setup.py" | "pyproject.toml"
                    )
                })
            }),
            "plugin requires a build"
        );
        manifest.check(&self.version, || bail!("requires a Python version check"))?;
        for row in &manifest.contributions {
            if row["kind"] == "mcp_server" {
                crate::mcp_registry::installed_spec(&row["descriptor"])?;
            }
        }
        Ok((snapshot, manifest))
    }

    fn candidate(
        &self,
        db: &Connection,
        path: &Path,
        budget: &mut ScanBudget,
        installed: &PluginInventory,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<Value>> {
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| folder_name(s))
            .context(STALE)?;
        let (snapshot, manifest) = self.static_source(path, budget, cancelled)?;
        legacy::check_source(db, &snapshot.digest)?;
        let version = manifest.version.to_string();
        if let Some(hash) = db
            .query_row(
                "SELECT package_digest FROM extension_package_v2 WHERE package_id=? AND version=?",
                [&manifest.id, &version],
                |row| row.get::<_, String>(0),
            )
            .optional()?
        {
            ensure!(hash == snapshot.digest, STALE);
            return Ok(None);
        }
        let active = installed
            .items()
            .iter()
            .find(|row| row["package_id"] == manifest.id);
        let kinds = manifest
            .contributions
            .iter()
            .filter_map(|item| item["kind"].as_str())
            .collect::<BTreeSet<_>>();
        let bytes = snapshot
            .rows
            .iter()
            .filter_map(|row| row["bytes"].as_u64())
            .sum::<u64>();
        Ok(Some(
            json!({"folder":name,"package_id":manifest.id,"version":version,
            "package_digest":snapshot.digest,"files":snapshot.rows.len(),"bytes":bytes,
            "kinds":kinds,"active_digest":active.map_or(json!(""),|row|row["active_digest"].clone()),
            "active_version":active.map_or(json!(""),|row|row["active_version"].clone())}),
        ))
    }

    pub fn review_sources(&self, cancelled: &dyn Fn() -> bool) -> Result<PluginSources> {
        let [root] = self.plugin_sources.as_slice() else {
            bail!(STALE)
        };
        let mut budget = ScanBudget::folder();
        let mut db = catalog::connect(&self.root, false)?;
        let tx = db.transaction()?;
        let installed = PluginInventory::load(&tx)?;
        let folders = directories(root)?;
        let mut remaining = folders.len();
        let mut unchanged = 0;
        let mut candidates = BTreeMap::new();
        for path in folders {
            check(cancelled)?;
            match self.candidate(&tx, &path, &mut budget, &installed, cancelled) {
                Ok(Some(item)) => {
                    let id = item["package_id"].as_str().context(STALE)?.to_owned();
                    candidates
                        .entry(id)
                        .and_modify(|slot| *slot = None)
                        .or_insert(Some(item));
                }
                Ok(None) => {
                    unchanged += 1;
                    remaining -= 1;
                }
                Err(_) => check(cancelled)?,
            }
        }
        tx.commit()?;
        let items = candidates.into_values().flatten().collect::<Vec<_>>();
        Ok(PluginSources {
            root: root.clone(),
            installed,
            skipped: remaining - items.len(),
            unchanged,
            items,
        })
    }

    pub fn install_reviewed(
        &self,
        review: &PluginSources,
        item: &Value,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<()> {
        ensure!(
            review.includes(item)
                && self.plugin_sources.as_slice() == std::slice::from_ref(&review.root),
            STALE
        );
        let name = item["folder"]
            .as_str()
            .filter(|v| folder_name(v))
            .context(STALE)?;
        let hash = item["package_digest"].as_str().context(STALE)?;
        self.install_selected(
            &review.root.join(name),
            false,
            cancelled,
            Some(hash),
            false,
            Origin::Review(&review.installed),
        )?;
        Ok(())
    }
}

impl PluginSources {
    /// A batch rescan can only touch the exact static folders in its preview.
    pub fn rescan_plan(&self) -> Value {
        let mut plan = self.result();
        for item in plan["items"].as_array_mut().unwrap() {
            let current = self
                .installed
                .items()
                .iter()
                .find(|row| row["package_id"] == item["package_id"]);
            item["activate"] = json!(current.is_none_or(|row| row["active_digest"] != ""));
            item["update"] = json!(current.is_some());
        }
        plan
    }
}

impl Extensions {
    pub fn rescan_reviewed(&self, expected: &Value, cancelled: &dyn Fn() -> bool) -> Result<Value> {
        let review = self.review_sources(cancelled)?;
        ensure!(review.rescan_plan() == *expected, STALE);
        let mut updated = 0;
        for item in expected["items"].as_array().context(STALE)? {
            let folder = item["folder"]
                .as_str()
                .filter(|s| folder_name(s))
                .context(STALE)?;
            let hash = item["package_digest"].as_str().context(STALE)?;
            self.install_checked(
                &review.root.join(folder),
                item["activate"] == true,
                cancelled,
                Some(hash),
                false,
            )?;
            updated += usize::from(item["update"] == true);
        }
        Ok(
            json!({"discovered":review.items.len()+review.skipped+review.unchanged,
            "skipped":review.skipped,"unchanged":review.unchanged,"updated":updated,
            "installed":review.items.len()-updated,"errors":[]}),
        )
    }
}
