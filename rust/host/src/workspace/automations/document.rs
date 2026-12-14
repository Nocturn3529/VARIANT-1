use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;
use tempfile::NamedTempFile;
use variant1_kernel_supervisor::bridge::parse_payload;
use variant1_runtime::broker::worker_runtime_id;

const LIMIT: u64 = 64 * 1024 * 1024;

fn directory(root: &Path, path: &Path, create: bool) -> Result<bool> {
    ensure!(
        fs::symlink_metadata(root)?.is_dir() && root.canonicalize()? == root,
        "automation profile changed"
    );
    let mut checked = root.to_owned();
    let parent = path.parent().context("missing document parent")?;
    for part in parent.strip_prefix(root)?.components() {
        ensure!(
            matches!(part, Component::Normal(_)),
            "invalid document directory"
        );
        checked.push(part);
        match fs::symlink_metadata(&checked) {
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::NotFound && !create => return Ok(false),
            Err(e) if e.kind() == ErrorKind::NotFound => fs::create_dir(&checked)?,
            Err(e) => return Err(e.into()),
        }
        ensure!(
            fs::symlink_metadata(&checked)?.is_dir() && checked.canonicalize()?.starts_with(root),
            "invalid document directory"
        );
    }
    Ok(true)
}

fn read(root: &Path, path: &Path) -> Result<Option<Vec<u8>>> {
    if !directory(root, path, false)? {
        return Ok(None);
    }
    match fs::symlink_metadata(path) {
        Ok(meta) => ensure!(meta.is_file(), "invalid document target"),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let f = options.open(path)?;
    let meta = f.metadata()?;
    ensure!(meta.is_file() && meta.len() <= LIMIT, "invalid document");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(meta.nlink() == 1, "shared document inode");
    }
    let mut raw = Vec::new();
    f.take(LIMIT + 1).read_to_end(&mut raw)?;
    ensure!(raw.len() as u64 <= LIMIT, "document too large");
    Ok(Some(raw))
}

fn digest(bytes: Option<&[u8]>) -> Option<[u8; 32]> {
    bytes.map(|s| Sha256::digest(s).into())
}

pub(super) struct Document {
    path: PathBuf,
    root: PathBuf,
    key: &'static str,
    data: Value,
    revision: Option<[u8; 32]>,
}

impl Document {
    pub(super) fn tasks(root: &Path) -> Result<Self> {
        let config = std::env::var_os("VARIANT1_CONFIG")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join("config"));
        let path = std::env::var_os("VARIANT1_AUTOMATIONS")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| config.join("automations.json"));
        let path = if path.starts_with(root) {
            path
        } else {
            let base = path
                .ancestors()
                .find(|p| p.canonicalize().is_ok_and(|p| p == root))
                .context("automation path outside native profile")?;
            root.join(path.strip_prefix(base)?)
        };
        let doc = Self::load(root, path, "tasks")?;
        Self::validate_tasks(doc.rows())?;
        Ok(doc)
    }

    fn validate_tasks(tasks: &[Value]) -> Result<()> {
        let mut ids = HashSet::new();
        let mut receipts = HashSet::new();
        for task in tasks {
            let id = task["id"].as_str().context("missing automation ID")?;
            ensure!(
                id.trim() == id && ids.insert(worker_runtime_id("automation", id)?),
                "invalid or duplicate automation ID"
            );
            if let Some(key) = task["create_request_id"].as_str().filter(|s| !s.is_empty()) {
                ensure!(receipts.insert(key), "duplicate automation receipt");
            }
            ensure!(
                task["scheduled_claim"].is_null() || task["scheduled_claim"].is_object(),
                "invalid scheduled claim"
            );
            ensure!(
                task["trigger_claims"].is_null()
                    || task["trigger_claims"]
                        .as_array()
                        .is_some_and(|claims| claims.iter().all(Value::is_object)),
                "invalid trigger claims"
            );
        }
        Ok(())
    }

    pub(super) fn enabled_tasks(data: &Value) -> Result<usize> {
        let tasks = Self::validated_rows(data, "tasks")?;
        Self::validate_tasks(tasks)?;
        Ok(tasks
            .iter()
            .filter(|task| !super::empty(&task["enabled"]))
            .count())
    }

    pub(super) fn history(root: &Path) -> Result<Self> {
        Self::load(root, root.join("data/automation_history/runs.json"), "runs")
    }

    fn validated_rows<'a>(data: &'a Value, key: &str) -> Result<&'a [Value]> {
        let rows = data[key].as_array().context("missing automation rows")?;
        ensure!(
            rows.iter().all(Value::is_object)
                && data.get("version").is_none()
                && data.get("schema").is_none(),
            "unsupported automation document"
        );
        Ok(rows)
    }

    fn load(root: &Path, path: PathBuf, key: &'static str) -> Result<Self> {
        let bytes = read(root, &path)?;
        let data = match &bytes {
            None => json!({(key): []}),
            Some(bytes) => parse_payload(bytes)?,
        };
        Self::validated_rows(&data, key)?;
        Ok(Self {
            path,
            root: root.to_owned(),
            key,
            data,
            revision: digest(bytes.as_deref()),
        })
    }

    pub(super) fn rows(&self) -> &[Value] {
        self.data[self.key].as_array().unwrap()
    }

    pub(super) fn rows_mut(&mut self) -> &mut Vec<Value> {
        self.data[self.key].as_array_mut().unwrap()
    }

    pub(super) fn find(&self, id: &str) -> Option<&Value> {
        self.rows().iter().find(|task| task["id"] == id)
    }

    pub(super) fn save(&self) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(&self.data)?;
        ensure!(bytes.len() as u64 <= LIMIT, "document too large");
        directory(&self.root, &self.path, true)?;
        let parent = self.path.parent().context("missing document parent")?;
        let mut file = NamedTempFile::new_in(parent)?;
        file.write_all(&bytes)?;
        file.as_file().sync_all()?;
        for attempt in 0..4 {
            let raw = read(&self.root, &self.path)?;
            ensure!(
                digest(raw.as_deref()) == self.revision,
                "automation document changed"
            );
            match file.persist(&self.path) {
                Ok(_) => break,
                Err(e) if e.error.kind() == ErrorKind::PermissionDenied && attempt < 3 => {
                    file = e.file;
                    std::thread::sleep(Duration::from_millis(20 << attempt));
                }
                Err(e) => return Err(e.into()),
            }
        }
        #[cfg(unix)]
        fs::File::open(parent)?.sync_all()?;
        Ok(())
    }
}
