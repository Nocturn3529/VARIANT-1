#[cfg(test)]
mod tests;

use super::{catalog, library, rename, verify, write, Directory, Stamp, Store, MANIFEST};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
};

const RECEIPT: &str = "native-withdrawal.json";

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Withdrawal {
    version: u32,
    id: String,
    hold: String,
    source: Value,
    committed: bool,
    files: BTreeMap<String, String>,
}

fn present(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn snapshot(target: &Path, id: &str, source: &Value) -> Result<BTreeMap<String, String>> {
    verify(target, id, source)?
        .into_iter()
        .map(|(path, stamp)| {
            let name = path
                .to_str()
                .context("invalid model filename")?
                .replace(std::path::MAIN_SEPARATOR, "/");
            let digest = stamp.receipt(&name)?;
            Ok((name, digest))
        })
        .collect()
}

impl Withdrawal {
    fn check(&self) -> Result<()> {
        ensure!(
            self.version == 1
                && self
                    .hold
                    .strip_prefix("withdraw-")
                    .is_some_and(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())),
            "invalid withdrawal"
        );
        let paths: Vec<String> = serde_json::from_value(self.source["paths"].clone())?;
        ensure!(
            !paths.is_empty()
                && paths.len() <= 256
                && self.files.len() == paths.len() + 1
                && self.files.contains_key(MANIFEST),
            "invalid withdrawal set"
        );
        for name in &paths {
            catalog::gguf(name)?;
            ensure!(
                self.files.contains_key(name),
                "invalid withdrawal component"
            );
        }
        ensure!(
            paths.iter().collect::<BTreeSet<_>>().len() == paths.len()
                && self.id
                    == library::download_id(
                        self.source["repo"].as_str().context("missing repository")?,
                        self.source["revision"]
                            .as_str()
                            .context("missing revision")?,
                        &paths
                    ),
            "invalid withdrawal owner"
        );
        Ok(())
    }

    fn read(area: &Directory) -> Result<Self> {
        let mut raw = Vec::new();
        area.read(RECEIPT)?
            .take((2 << 20) + 1)
            .read_to_end(&mut raw)?;
        ensure!(raw.len() <= 2 << 20, "oversized withdrawal");
        let value = variant1_kernel_supervisor::bridge::parse_payload(&raw)?;
        let record: Self = serde_json::from_value(value)?;
        record.check()?;
        Ok(record)
    }

    fn publish(&self, area: &Directory) -> Result<()> {
        self.check()?;
        let bytes = serde_json::to_vec(self)?;
        ensure!(bytes.len() <= 2 << 20, "oversized withdrawal");
        write(area, RECEIPT, &bytes, self.committed)
    }

    fn compare(&self, target: &Path) -> Result<()> {
        ensure!(
            self.files == snapshot(target, &self.id, &self.source)?,
            "withdrawal changed"
        );
        Ok(())
    }

    fn cleanup(&self, pending: &Path) -> Result<()> {
        let mut folders = BTreeSet::new();
        for name in self.files.keys() {
            folders.extend(Path::new(name).ancestors().skip(1).map(PathBuf::from));
        }
        let mut scan = vec![pending.to_owned()];
        let mut known = Vec::new();
        while let Some(directory) = scan.pop() {
            Directory::open(&directory, false)?;
            for entry in fs::read_dir(&directory)? {
                let path = entry?.path();
                let rel = path.strip_prefix(pending)?;
                if folders.contains(rel) {
                    scan.push(path);
                } else {
                    let name = rel
                        .to_str()
                        .context("invalid path")?
                        .replace(std::path::MAIN_SEPARATOR, "/");
                    let stamp = Stamp::file(&path)?;
                    ensure!(
                        self.files.get(&name) == Some(&stamp.receipt(&name)?),
                        "withdrawn file changed"
                    );
                    known.push((path, stamp));
                }
            }
        }
        for (path, stamp) in known {
            Directory::open(path.parent().context("missing parent")?, false)?;
            ensure!(Stamp::file(&path)? == stamp, "changed before cleanup");
            fs::remove_file(path)?;
        }
        for folder in folders.into_iter().rev() {
            let path = pending.join(folder);
            if present(&path)? {
                Directory::open(&path, false)?;
                fs::remove_dir(path)?;
            }
        }
        Ok(())
    }

    fn finish(&self, store: &Store, area: &Directory) -> Result<()> {
        ensure!(Self::read(area)? == *self, "withdrawal replaced");
        let target = store.targets(false)?.path.join(&self.id);
        let hold = area.path.join(&self.hold);
        let pending = hold.join(&self.id);
        if present(&hold)? {
            area.child(&self.hold, false)?;
            if present(&pending)? {
                ensure!(!present(&target)?, "download replaced during withdrawal");
                Directory::open(&pending, false)?;
                if self.committed {
                    self.cleanup(&pending)?;
                } else {
                    self.compare(&pending)?;
                    rename(&pending, &target)?;
                }
            }
            fs::remove_dir(hold)?;
        }
        if !self.committed {
            self.compare(&target)?;
        }
        ensure!(Self::read(area)? == *self, "withdrawal changed");
        fs::remove_file(area.path.join(RECEIPT))?;
        Ok(())
    }
}

impl Store {
    pub(in crate::models::local::hub) fn pending_withdrawal(&self) -> bool {
        present(&self.0.join(".downloads").join(RECEIPT)).unwrap_or(true)
    }

    pub(in crate::models::local::hub) fn recover_withdrawal(&self) -> Result<()> {
        if self.pending_withdrawal() {
            let area = Directory::open(&self.0, false)?.child(".downloads", false)?;
            Withdrawal::read(&area)?.finish(self, &area)?;
        }
        Ok(())
    }
}

pub(super) fn run(
    store: &Store,
    id: &str,
    source: &Value,
    reviewed: Option<&Value>,
    commit: impl FnOnce() -> Result<()>,
) -> Result<()> {
    store.recover_withdrawal()?;
    let target = store.targets(false)?.child(id, false)?.path;
    let area = Directory::open(&store.0, false)?.child(".downloads", true)?;
    let mut nonce = [0; 16];
    getrandom::fill(&mut nonce).map_err(|_| anyhow::anyhow!("randomness unavailable"))?;
    let mut record = Withdrawal {
        version: 1,
        id: id.to_owned(),
        source: source.clone(),
        hold: format!("withdraw-{:032x}", u128::from_le_bytes(nonce)),
        committed: false,
        files: snapshot(&target, id, source)?,
    };
    if let Some(expected) = reviewed {
        ensure!(
            serde_json::to_value(&record.files)? == *expected,
            "reviewed files changed"
        );
    }
    record.publish(&area)?;
    let hold = area.path.join(&record.hold);
    fs::create_dir(&hold)?;
    let pending = area.child(&record.hold, false)?.path.join(id);
    let settle = || -> Result<()> {
        rename(&target, &pending)?;
        record.compare(&pending)?;
        commit()
    };
    if let Err(error) = settle() {
        record
            .finish(store, &area)
            .context("model recovery needs review")?;
        return Err(error);
    }
    ensure!(Withdrawal::read(&area)? == record, "withdrawal changed");
    record.committed = true;
    record.publish(&area)?;
    record.finish(store, &area)
}
