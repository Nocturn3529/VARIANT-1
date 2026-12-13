use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::Path;
use tempfile::NamedTempFile;
use variant1_kernel_supervisor::bridge::parse_payload;
use zeroize::Zeroizing;

const MAX_SIZE: u64 = 64 * 1024 * 1024;

#[cfg(test)]
#[path = "tests/document.rs"]
mod tests;

struct SettingsLock(File);

impl Drop for SettingsLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn regular(path: &Path, lock: bool) -> Result<Option<File>> {
    match fs::symlink_metadata(path) {
        Ok(info) => ensure!(info.is_file(), "invalid settings target"),
        Err(e) if e.kind() == ErrorKind::NotFound && !lock => return Ok(None),
        Err(e) if e.kind() == ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    let mut options = OpenOptions::new();
    options.read(true).write(lock).create(lock);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= MAX_SIZE,
        "invalid settings file"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(meta.nlink() == 1, "shared settings file");
    }
    Ok(Some(file))
}

fn directory(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
        Ok(info) => ensure!(
            info.is_dir() && path.canonicalize()? == path,
            "invalid settings directory"
        ),
    }
    Ok(true)
}

fn read(path: &Path) -> Result<Option<Zeroizing<Vec<u8>>>> {
    let Some(file) = regular(path, false)? else {
        return Ok(None);
    };
    let mut bytes = Zeroizing::new(Vec::new());
    file.take(MAX_SIZE + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= MAX_SIZE, "settings too large");
    Ok(Some(bytes))
}

pub(in crate::native) fn load(dir: &Path) -> Result<Value> {
    if directory(dir)? {
        if let Some(bytes) = read(&dir.join("llm_config.json"))? {
            let settings = parse_payload(&bytes)?;
            ensure!(settings.is_object(), "invalid model configuration");
            return Ok(settings);
        }
    }
    Ok(json!({}))
}

fn lock(dir: &Path) -> Result<SettingsLock> {
    ensure!(directory(dir)?, "missing settings directory");
    let file =
        regular(&dir.join("llm_config.json.lock"), true)?.context("missing settings lock")?;
    file.try_lock()?;
    let mut guard = SettingsLock(file);
    if guard.0.metadata()?.len() == 0 {
        guard.0.write_all(b"0")?;
    }
    Ok(guard)
}

pub(in crate::native) fn inspect<T>(
    dir: &Path,
    read_settings: impl FnOnce(&Value) -> Result<T>,
) -> Result<T> {
    let _guard = lock(dir)?;
    let path = dir.join("llm_config.json");
    let before = read(&path)?.context("missing settings")?;
    let value = read_settings(&parse_payload(&before)?)?;
    ensure!(
        directory(dir)? && read(&path)?.as_ref() == Some(&before),
        "settings changed"
    );
    Ok(value)
}

pub(in crate::native) fn update<T>(
    dir: &Path,
    apply: impl FnOnce(&mut Value) -> Result<T>,
) -> Result<T> {
    let _guard = lock(dir)?;
    let path = dir.join("llm_config.json");
    let before = read(&path)?.context("missing settings")?;
    let mut settings = parse_payload(&before)?;
    ensure!(settings.is_object(), "invalid model settings");
    let result = apply(&mut settings)?;
    let bytes = Zeroizing::new(serde_json::to_vec_pretty(&settings)?);
    ensure!(
        bytes.len() as u64 <= MAX_SIZE && directory(dir)?,
        "invalid model settings"
    );
    let mut pending = NamedTempFile::new_in(dir)?;
    pending.write_all(&bytes)?;
    pending.as_file().sync_all()?;
    ensure!(
        directory(dir)? && read(&path)?.as_ref() == Some(&before),
        "settings changed"
    );
    pending.persist(path)?;
    #[cfg(unix)]
    let _ = File::open(dir).and_then(|file| file.sync_all());
    Ok(result)
}
