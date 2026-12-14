pub(super) mod copy;
mod stores;

use super::{lock, same_file};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    ffi::OsString,
    fs::{self, File},
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
    time::SystemTime,
};
use variant1_host::{credentials::CredentialStore, FileLock};
use variant1_runtime::artifacts::files::Directory;
use zeroize::Zeroizing;

const FORMAT: &str = "variant1.profile-check.v1";

struct Entry {
    path: PathBuf,
    observed: Option<(File, u64, SystemTime)>,
}

fn present(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn child(dir: &Directory, name: &str) -> Result<Option<Directory>> {
    present(&dir.path.join(name))?
        .then(|| dir.child(name, false))
        .transpose()
}

impl Entry {
    fn read(dir: &Directory, name: &str) -> Result<Self> {
        let path = dir.path.join(name);
        let observed = if present(&path)? {
            let file = dir.read(name)?;
            ensure!(same_file(&file, &path)?, "unsafe file");
            let meta = file.metadata()?;
            Some((file, meta.len(), meta.modified()?))
        } else {
            None
        };
        Ok(Self { path, observed })
    }

    fn unchanged(&self) -> Result<bool> {
        let Some((file, size, time)) = &self.observed else {
            return Ok(!present(&self.path)?);
        };
        let meta = file.metadata()?;
        Ok(same_file(file, &self.path)? && *size == meta.len() && *time == meta.modified()?)
    }

    fn size(&self) -> Option<u64> {
        self.observed.as_ref().map(|(_, size, _)| *size)
    }
}

#[derive(Default)]
struct Check {
    entries: Vec<Entry>,
    locks: Vec<FileLock>,
    warnings: Vec<&'static str>,
    stores: serde_json::Map<String, Value>,
    step: &'static str,
}

impl Check {
    fn retain(&mut self, dir: &Directory, name: &str) -> Result<()> {
        let entry = Entry::read(dir, name)?;
        if entry.observed.is_some() {
            self.locks.push(lock(&entry.path, false)?);
        }
        self.entries.push(entry);
        Ok(())
    }

    fn config(&mut self, dir: &Directory, name: &str) -> Result<Option<Value>> {
        let entry = Entry::read(dir, name)?;
        let value = if let Some((handle, size, _)) = &entry.observed {
            const MAX: u64 = 64 * 1024 * 1024;
            ensure!(*size <= MAX, "config too large");
            let mut bytes = Zeroizing::new(Vec::new());
            handle.take(MAX + 1).read_to_end(&mut bytes)?;
            ensure!(bytes.len() as u64 == *size, "config changed");
            let data: Value = serde_json::from_slice(&bytes)?;
            ensure!(data.is_object(), "invalid configuration");
            Some(data)
        } else {
            None
        };
        self.entries.push(entry);
        Ok(value)
    }

    fn verify_key(&mut self, key: &Path, settings: &Value) -> Result<bool> {
        self.step = "model_key_unavailable";
        #[cfg(unix)]
        {
            let dir = Directory::open(key.parent().context("missing directory")?, false)?;
            let entry = Entry::read(
                &dir,
                key.file_name()
                    .and_then(|n| n.to_str())
                    .context("invalid key name")?,
            )?;
            ensure!(
                entry.size().is_some_and(|size| (1..=4096).contains(&size)),
                "invalid key"
            );
            self.entries.push(entry);
        }
        let store = CredentialStore::open(key)?;
        let verified = store.verify_saved_model_credentials(settings)?;
        self.step = "configuration_unavailable";
        Ok(verified)
    }

    fn run(&mut self, path: &Path, key: Option<&Path>) -> Result<Value> {
        self.step = "profile_unavailable";
        let root = Directory::open(path, false)?;
        let data = child(&root, "data")?;
        let mut guarded = false;
        if let Some(data) = &data {
            self.step = "profile_busy_or_unsafe";
            self.retain(data, ".host-lifecycle.lock")?;
            self.retain(data, ".host-writer.lock")?;
            guarded = self.locks.len() == 2;
            if let Some(astb) = child(data, "astb")? {
                self.retain(&astb, "kernel-cells.sqlite3.owner.lock")?;
                self.retain(&astb, "kernels.owner.lock")?;
            }
        }
        if !guarded {
            self.warnings.push("legacy_ownership_unverified");
        }
        let record = Entry::read(&root, "backend.json")?;
        if record.observed.is_some() {
            self.warnings.push("connection_record_present");
        }
        self.entries.push(record);
        self.step = "configuration_unavailable";
        let mut configured = false;
        let mut accounts = false;
        let mut proof = None;
        if let Some(dir) = child(&root, "config")? {
            if let Some(settings) = self.config(&dir, "llm_config.json")? {
                configured = true;
                let cloud = &settings["cloud"];
                ensure!(
                    cloud.is_object() || cloud.is_null(),
                    "invalid cloud settings"
                );
                for name in ["keys", "credential_pools", "oauth"] {
                    if let Some(value) = cloud.get(name) {
                        let slots = value.as_object().context("invalid credential section")?;
                        accounts |= slots.values().any(|v| {
                            !v.is_null()
                                && v != ""
                                && !v.as_array().is_some_and(Vec::is_empty)
                                && !v.as_object().is_some_and(serde_json::Map::is_empty)
                        });
                    }
                }
                if let Some(path) = key {
                    proof = Some(self.verify_key(path, &settings)?);
                }
            }
            for name in ["tools.json", "messaging.json"] {
                self.config(&dir, name)?;
            }
        }
        if accounts {
            self.warnings.push("review_credential_access");
        }
        if key.is_some() && proof.is_none() {
            self.step = "model_settings_missing";
            anyhow::bail!("missing settings");
        }
        if let Some(dir) = &data {
            self.stores(dir)?;
        }
        self.step = "unrecognized_profile";
        ensure!(
            configured || !self.stores.is_empty(),
            "no application stores"
        );
        self.step = "profile_changed";
        self.recheck()?;
        let mut report = json!({"schema":FORMAT,"status":if self.warnings.is_empty() {"ok"}else{"review"},
            "warnings":self.warnings,"stores":self.stores,"model_settings":configured,
            "saved_model_accounts":accounts,"host_locks_verified":guarded});
        if let Some(found) = proof {
            report["model_key_check"] = if found { "verified" } else { "no_saved_tokens" }.into();
        }
        Ok(report)
    }

    fn recheck(&self) -> Result<()> {
        for file in &self.entries {
            ensure!(file.unchanged()?, "concurrent change");
        }
        Ok(())
    }

    fn inspect(&mut self, root: &Path, key: Option<&Path>, backup: Option<&Path>) -> Result<Value> {
        let mut report = self.run(root, key)?;
        if let Some(path) = backup {
            self.step = "copy_unavailable";
            let mut other = Check::default();
            other.run(path, None)?;
            self.step = "copy_unverified";
            report["verified_copy"] = copy::verify(root, path)?;
            self.step = "profile_changed";
            self.recheck()?;
            other.recheck()?;
        }
        Ok(report)
    }
}

pub(super) fn command(args: &[OsString]) -> i32 {
    let Some((path, flags)) = args.split_first() else {
        return 2;
    };
    let (mut key, mut backup) = (None, None);
    for pair in flags.chunks(2) {
        let [flag, value] = pair else { return 2 };
        let value = Path::new(value);
        if flag == "--verify-copy" && backup.is_none() && value.is_absolute() {
            backup = Some(value);
        } else if flag == "--verify-model-key" && key.is_none() {
            #[cfg(unix)]
            if !value.is_absolute() {
                return 2;
            }
            #[cfg(windows)]
            if value != Path::new("current-user") {
                return 2;
            }
            key = Some(value);
        } else {
            return 2;
        }
    }
    let root = Path::new(path);
    if !root.is_absolute() {
        return 2;
    }
    let mut check = Check::default();
    let result = check.inspect(root, key, backup);
    let status = i32::from(result.is_err());
    let frame =
        result.unwrap_or_else(|_| json!({"schema":FORMAT,"status":"blocked","reason":check.step}));
    println!("{frame}");
    status
}
