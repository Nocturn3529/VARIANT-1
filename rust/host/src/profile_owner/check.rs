mod browser;
mod context;
pub(super) mod copy;
mod deliveries;
mod extensions;
mod history;
mod receipts;
mod rehearsal;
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
use variant1_host::{credentials::CredentialStore, workspace::AutomationService, FileLock};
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
    scope: super::Scope,
    verify_upgrade: bool,
    compare_history: bool,
    ledgers: receipts::Ledgers,
    history: Option<rusqlite::Connection>,
    entries: Vec<Entry>,
    locks: Vec<FileLock>,
    warnings: Vec<&'static str>,
    stores: serde_json::Map<String, Value>,
    work_recovery: Option<Value>,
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
            let data = variant1_kernel_supervisor::bridge::parse_payload(&bytes)?;
            ensure!(data.is_object(), "invalid configuration");
            Some(data)
        } else {
            None
        };
        self.entries.push(entry);
        Ok(value)
    }

    fn electron_startup(&mut self, dir: &Directory) {
        match self.config(dir, "settings.json") {
            Ok(Some(settings)) => {
                let general = &settings["general"];
                if general["autoStart"] == true {
                    self.warnings.push("electron_login_preference");
                }
                if general["startHidden"] == true {
                    self.warnings.push("electron_start_hidden");
                }
            }
            Ok(None) => {}
            Err(_) => self.warnings.push("review_electron_startup"),
        }
    }

    fn recipe_autostarts(&mut self, data: &Directory) -> Result<Option<usize>> {
        self.step = "inference_recipes_unavailable";
        let Some(dir) = child(data, "inference")? else {
            return Ok(None);
        };
        let Some(saved) = self.config(&dir, "recipes.json")? else {
            return Ok(None);
        };
        let count = saved["items"]
            .as_array()
            .filter(|_| saved["version"] == 1)
            .and_then(|rows| {
                rows.iter().try_fold(0, |n, row| {
                    let enabled = match row.as_object()?.get("autostart") {
                        Some(flag) => flag.as_bool()?,
                        None => false,
                    };
                    Some(n + usize::from(enabled))
                })
            });
        match count {
            Some(0) => return Ok(None),
            Some(_) => self.warnings.push("model_recipe_autostart"),
            None => self.warnings.push("review_inference_recipes"),
        }
        Ok(count)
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
        let source = match self.scope {
            super::Scope::Profile => None,
            super::Scope::Development => {
                if present(&root.path.join("runtime"))? {
                    self.warnings.push("development_runtime_excluded");
                }
                Some(("development", copy::application_dirs(&root)?))
            }
            super::Scope::Electron => {
                self.step = "electron_owner_unverified";
                for name in ["SingletonLock", "SingletonSocket"] {
                    let path = root.path.join(name);
                    ensure!(!present(&path)?, "desktop may be running");
                    self.entries.push(Entry {
                        path,
                        observed: None,
                    });
                }
                self.step = "profile_unavailable";
                if present(&root.path.join("runtime"))? || present(&root.path.join("runtimes"))? {
                    self.warnings.push("electron_runtime_excluded");
                }
                Some(("electron", copy::application_dirs(&root)?))
            }
        };
        for (key, name) in [
            (
                "VARIANT1_CONVERSATION_DB",
                "data/conversations/conversations.sqlite3",
            ),
            ("VARIANT1_WORK_DB", "data/work/work.sqlite3"),
            ("VARIANT1_AGENT_SNAPSHOT_DB", "data/agent/snapshots.sqlite3"),
            ("VARIANT1_AGENT_SNAPSHOT_DIR", "data/agent"),
            ("VARIANT1_EXECUTION_DB", "data/execution/execution.sqlite3"),
            ("VARIANT1_CODING_DB", "data/coding/coding.sqlite3"),
            ("VARIANT1_CODING_WORKTREE_ROOT", "data/coding/worktrees"),
            (
                "VARIANT1_BROWSER_FABRIC_DB",
                "data/browser/browser-fabric.sqlite3",
            ),
            ("VARIANT1_BROWSER_PROFILE_ROOT", "data/browser/profiles"),
        ] {
            if std::env::var_os(key).is_some_and(|value| {
                !value.is_empty()
                    && Path::new(&value) != path.join(name)
                    && Path::new(&value) != root.path.join(name)
            }) {
                self.warnings.push("custom_database_locations");
                break;
            }
        }
        self.step = "profile_busy_or_unsafe";
        self.retain(&root, variant1_workbench_files::activation::WINDOW_LOCK)?;
        self.retain(&root, "desktop.lock")?;
        let data = child(&root, "data")?;
        let mut guarded = false;
        if let Some(data) = &data {
            let prior = self.locks.len();
            self.retain(data, ".host-lifecycle.lock")?;
            self.retain(data, ".host-writer.lock")?;
            guarded = self.locks.len() == prior + 2;
            if let Some(work) = child(data, "work")? {
                self.retain(&work, ".native-work.lock")?;
            }
            if let Some(astb) = child(data, "astb")? {
                self.retain(&astb, "kernel-cells.sqlite3.owner.lock")?;
                self.retain(&astb, "kernels.owner.lock")?;
                let _ = child(&astb, "kernels")?;
                self.retain(&astb, "kernel-tool-receipts.sqlite3.owner.lock")?;
            }
            if let Some(execution) = child(data, "execution")? {
                self.retain(&execution, "execution.sqlite3.owner.lock")?;
            }
            if let Some(coding) = child(data, "coding")? {
                self.retain(&coding, "coding.sqlite3.owner.lock")?;
                if let Some(managed) = child(&coding, "worktrees")? {
                    self.retain(&managed, ".variant1.owner.lock")?;
                }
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
        let mut enabled_automations = 0;
        if let Some(dir) = child(&root, "config")? {
            self.step = "profile_busy_or_unsafe";
            for name in [
                "llm_config.json.lock",
                "tools.json.lock",
                ".native-messaging.lock",
            ] {
                self.retain(&dir, name)?;
            }
            self.messaging_inventory(&dir)?;
            self.step = "configuration_unavailable";
            self.electron_startup(&dir);
            if let Some(settings) = self.config(&dir, "llm_config.json")? {
                configured = true;
                if settings["local"]["prewarm"] == true {
                    self.warnings.push("local_model_prewarm");
                }
                if settings["local"]["autostart"] == false
                    || settings["inference"]["runtime"]
                        .as_str()
                        .is_some_and(|id| !id.is_empty() && !id.eq_ignore_ascii_case("llamacpp"))
                {
                    self.warnings.push("review_local_server");
                }
                if ["model", "mmproj"].iter().any(|field| {
                    settings["local"][field]
                        .as_str()
                        .is_some_and(|name| Path::new(name).is_absolute())
                }) {
                    self.warnings.push("absolute_local_model_path");
                }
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
            if let Some(tools) = self.config(&dir, "tools.json")? {
                let web = &tools["web_search"];
                let search = &web["searxng"];
                if web["enabled"] != false
                    && web["provider"]
                        .as_str()
                        .is_some_and(|p| p.trim().eq_ignore_ascii_case("searxng"))
                    && search["managed"] == true
                    && search["autostart"] == true
                {
                    self.warnings.push("managed_search_autostart");
                }
            }
            if self
                .config(&dir, "messaging.json")?
                .is_some_and(|settings| settings["enabled"] == true)
            {
                self.warnings.push("messaging_enabled");
            }
            self.step = "automation_settings_unavailable";
            if let Some(tasks) = self.config(&dir, "automations.json")? {
                enabled_automations = AutomationService::enabled_task_count(&tasks)?;
                if enabled_automations > 0 {
                    self.warnings.push("enabled_automations");
                }
            }
        }
        if accounts {
            self.warnings.push("review_credential_access");
        }
        if key.is_some() && proof.is_none() {
            self.step = "model_settings_missing";
            anyhow::bail!("missing settings");
        }
        let mut browser = None;
        let mut autostarts = None;
        if let Some(dir) = &data {
            autostarts = self.recipe_autostarts(dir)?;
            self.stores(dir)?;
            browser = self.browser_inventory(dir)?;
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
        if let Some((scope, names)) = source {
            report["profile_scope"] = scope.into();
            report["included_directories"] = json!(names);
        }
        if self.verify_upgrade {
            report["verified_upgrades"] = self.stores.keys().cloned().collect::<Vec<_>>().into();
            if let Some(recovery) = &self.work_recovery {
                report["work_recovery"] = recovery.clone();
            }
        }
        if let Some(browser) = browser {
            report["browser_journal"] = browser;
        }
        if enabled_automations > 0 {
            report["enabled_automations"] = enabled_automations.into();
        }
        if let Some(count) = autostarts {
            report["autostart_recipes"] = count.into();
        }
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
            self.step = if self.compare_history {
                "history_unavailable"
            } else {
                "copy_unavailable"
            };
            if self.compare_history {
                copy::separate(root, path)?;
            }
            let mut other = Check {
                verify_upgrade: self.verify_upgrade,
                compare_history: self.compare_history,
                ..Check::default()
            };
            let comparison = other.run(path, None).inspect_err(|_| {
                if !self.compare_history && other.step == "coding_worktree_location_conflict" {
                    self.step = "copy_worktree_location_conflict";
                }
            })?;
            if self.compare_history {
                let before = self.history.as_ref().context("missing original history")?;
                let after = other.history.as_ref().context("missing trial history")?;
                self.step = "history_unverified";
                report["verified_history"] = history::compare(before, after)?;
                self.step = "receipts_unverified";
                report["verified_receipts"] = receipts::compare(&self.ledgers, &other.ledgers)?;
                if !other.warnings.is_empty() {
                    self.warnings.push("trial_needs_review");
                    report["warnings"] = json!(self.warnings);
                    report["status"] = "review".into();
                }
                report["trial_profile"] = comparison;
            } else {
                self.step = "copy_unverified";
                report["verified_copy"] = copy::verify(root, path, self.scope)?;
            }
            self.step = "profile_changed";
            self.recheck()?;
            other.recheck()?;
        }
        Ok(report)
    }
}

pub(super) fn command(args: &[OsString], scope: super::Scope) -> i32 {
    let Some((path, flags)) = args.split_first() else {
        return 2;
    };
    let (mut key, mut backup) = (None, None);
    let mut check = Check {
        scope,
        ..Check::default()
    };
    let mut options = flags.iter();
    while let Some(flag) = options.next() {
        if flag == "--verify-upgrade" {
            if check.verify_upgrade {
                return 2;
            }
            check.verify_upgrade = true;
            continue;
        }
        let Some(value) = options.next() else {
            return 2;
        };
        let value = Path::new(value);
        if (flag == "--verify-copy" || flag == "--verify-history")
            && backup.is_none()
            && value.is_absolute()
        {
            check.compare_history = flag == "--verify-history";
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
    let result = check.inspect(root, key, backup);
    let status = i32::from(result.is_err());
    let frame =
        result.unwrap_or_else(|_| json!({"schema":FORMAT,"status":"blocked","reason":check.step}));
    println!("{frame}");
    status
}
