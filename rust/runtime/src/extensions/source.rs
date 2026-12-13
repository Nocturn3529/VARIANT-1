use super::{catalog, digest, sha, MAX_SOURCE};
use crate::artifacts::files::Directory;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

const IGNORED: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    ".venv",
    "venv",
    "__pycache__",
    "node_modules",
    "dist",
    "build",
];

pub(super) fn check(cancelled: &dyn Fn() -> bool) -> Result<()> {
    ensure!(!cancelled(), "extension operation cancelled");
    Ok(())
}

pub(super) struct Snapshot {
    pub digest: String,
    pub rows: Vec<Value>,
}

impl Snapshot {
    pub fn read(path: &Path, cancelled: &dyn Fn() -> bool) -> Result<Self> {
        check(cancelled)?;
        let base = Directory::open(path, false)?.path;
        let mut todo = vec![base.clone()];
        let mut paths = Vec::new();
        while let Some(folder) = todo.pop() {
            let dir = Directory::open(&folder, false)?;
            for entry in fs::read_dir(dir.path)? {
                check(cancelled)?;
                let entry = entry?;
                let name = entry.file_name();
                let name = name.to_str().context("extension requires UTF-8 paths")?;
                if IGNORED.contains(&name) {
                    continue;
                }
                ensure!(!name.contains('\\'), "unsupported extension path");
                let kind = entry.file_type()?;
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    ensure!(
                        entry.metadata()?.file_attributes() & 0x400 == 0,
                        "extension source contains a reparse point"
                    );
                }
                ensure!(
                    kind.is_file() || kind.is_dir(),
                    "extension source contains a link or special file: {name}"
                );
                if kind.is_dir() {
                    todo.push(entry.path());
                } else {
                    let path = entry.path();
                    let relative = path
                        .strip_prefix(&base)?
                        .to_str()
                        .context("invalid extension path")?
                        .replace('\\', "/");
                    paths.push(relative);
                }
            }
        }
        ensure!(!paths.is_empty(), "extension source is empty");
        paths.sort();
        let mut remaining = MAX_SOURCE;
        let mut rows = Vec::new();
        for path in paths {
            check(cancelled)?;
            let data = catalog::read(&base.join(&path), remaining)?;
            remaining -= data.len() as u64;
            rows.push(json!({"path":path,"sha256":sha(&data),"bytes":data.len()}));
        }
        let digest = digest(&Value::Array(rows.clone()))?;
        Ok(Self { digest, rows })
    }

    pub fn bytes(&self, base: &Path, path: &str) -> Result<Vec<u8>> {
        let position = self
            .rows
            .binary_search_by(|item| item["path"].as_str().unwrap().cmp(path))
            .map_err(|_| anyhow::anyhow!("missing contribution file: {path}"))?;
        let item = &self.rows[position];
        let bytes = catalog::read(&base.join(path), item["bytes"].as_u64().unwrap())?;
        ensure!(
            item["sha256"] == sha(&bytes),
            "extension source changed during staging"
        );
        Ok(bytes)
    }

    pub fn copy_to(
        &self,
        base: &Path,
        destination: &Path,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<()> {
        use crate::artifacts::files::Stage;
        use std::io::Write;
        for row in &self.rows {
            check(cancelled)?;
            let path = row["path"].as_str().unwrap();
            let bytes = self.bytes(base, path)?;
            let target = destination.join(path);
            let dir = Directory::open(target.parent().unwrap(), true)?;
            let mut staged = Stage::new(&dir)?;
            staged.writer().write_all(&bytes)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = fs::symlink_metadata(base.join(path))?.permissions().mode() & 0o777;
                staged
                    .writer()
                    .set_permissions(fs::Permissions::from_mode(mode))?;
            }
            staged.publish(&dir, target.file_name().unwrap(), false)?;
        }
        Ok(())
    }
}
