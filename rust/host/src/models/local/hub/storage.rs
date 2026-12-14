use super::super::library::{self, Stamp};
use super::catalog;
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use variant1_runtime::artifacts::files::{Directory, Stage};
use variant1_workbench_files::rename;

const HISTORY: &str = "download-jobs.json";
const MANIFEST: &str = "variant1-download.json";
const MAX_HISTORY: u64 = 16 << 20;

#[cfg(unix)]
fn free(path: &Path) -> Result<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    if unsafe { libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let stats = unsafe { stats.assume_init() };
    Ok((u128::from(stats.f_bavail) * u128::from(stats.f_frsize)).min(u64::MAX.into()) as u64)
}

#[cfg(windows)]
fn free(path: &Path) -> Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut bytes = 0;
    if unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut bytes,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(bytes)
}

fn write(dir: &Directory, name: &str, bytes: &[u8], replace: bool) -> Result<()> {
    let mut stage = Stage::new(dir)?;
    stage.writer().write_all(bytes)?;
    stage.publish(dir, name.as_ref(), replace)?;
    Ok(())
}

fn verify(dir: &Path, id: &str, source: &Value) -> Result<BTreeMap<PathBuf, Stamp>> {
    let directory = Directory::open(dir, false)?;
    let mut raw = Vec::new();
    directory
        .read(MANIFEST)?
        .take((1 << 20) + 1)
        .read_to_end(&mut raw)?;
    ensure!(raw.len() <= 1 << 20, "invalid model manifest");
    let mut parsed = variant1_kernel_supervisor::bridge::parse_payload(&raw)?;
    if parsed.is_object() && parsed.get("projector").is_none() {
        parsed["projector"] = "".into();
    }
    ensure!(
        &parsed == source && library::download(dir, id).as_ref() == Some(source),
        "model manifest changed"
    );
    let mut files = BTreeSet::from([PathBuf::from(MANIFEST)]);
    let mut folders = BTreeSet::new();
    for item in source["paths"].as_array().context("missing paths")? {
        let path = item.as_str().context("invalid path")?;
        catalog::gguf(path)?;
        let path = PathBuf::from(path);
        folders.extend(path.ancestors().skip(1).map(Path::to_owned));
        ensure!(files.insert(path), "duplicate file");
    }
    let mut pending = vec![dir.to_path_buf()];
    let mut result = BTreeMap::new();
    while let Some(folder) = pending.pop() {
        for item in fs::read_dir(&folder)? {
            let path = item?.path();
            let rel = path.strip_prefix(dir)?;
            if folders.contains(rel) {
                Directory::open(&path, false)?;
                pending.push(path);
            } else {
                ensure!(files.remove(rel), "unexpected file in download");
                result.insert(rel.to_owned(), Stamp::file(&path)?);
            }
        }
    }
    ensure!(files.is_empty(), "missing file in download");
    Ok(result)
}

#[derive(Clone)]
pub(super) struct Store(pub PathBuf);

impl Store {
    fn targets(&self, create: bool) -> Result<Directory> {
        Directory::open(&self.0, create)?
            .child("user", create)?
            .child("huggingface", create)
    }

    pub(super) fn load(&self) -> Result<Option<Value>> {
        if !self.0.join(HISTORY).try_exists()? {
            return Ok(None);
        }
        let mut bytes = Vec::new();
        Directory::open(&self.0, false)?
            .read(HISTORY)?
            .take(MAX_HISTORY + 1)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 <= MAX_HISTORY,
            "download history too large"
        );
        let data = variant1_kernel_supervisor::bridge::parse_payload(&bytes)?;
        ensure!(data["jobs"].is_array(), "invalid download history");
        Ok(Some(data))
    }

    pub(super) fn save(&self, state: &Value) -> Result<()> {
        let bytes = serde_json::to_vec(state)?;
        ensure!(
            bytes.len() as u64 <= MAX_HISTORY,
            "download history too large"
        );
        let dir = Directory::open(&self.0, true)?;
        if dir.path.join(HISTORY).symlink_metadata().is_ok() {
            dir.read(HISTORY)?;
        }
        write(&dir, HISTORY, &bytes, true)
    }

    pub(super) fn committed(&self, id: &str, source: &Value) -> bool {
        self.targets(false)
            .and_then(|d| d.child(id, false))
            .and_then(|dir| verify(&dir.path, id, source))
            .is_ok()
    }

    pub(super) fn begin(&self, id: &str, bytes: u64) -> Result<tempfile::TempDir> {
        let area = Directory::open(&self.0, true)?.child(".downloads", true)?;
        let target = self.targets(true)?.path.join(id);
        ensure!(
            target.symlink_metadata().is_err(),
            "model already installed"
        );
        ensure!(
            free(&area.path)?.saturating_sub(64 << 20) >= bytes,
            "insufficient disk space"
        );
        Ok(tempfile::Builder::new()
            .prefix("transfer-")
            .tempdir_in(area.path)?)
    }

    pub(super) fn publish(&self, stage: tempfile::TempDir, id: &str, source: &Value) -> Result<()> {
        let parent = self.targets(true)?;
        let dir = Directory::open(stage.path(), false)?;
        write(&dir, MANIFEST, &serde_json::to_vec(source)?, false)?;
        drop(dir);
        verify(stage.path(), id, source)?;
        rename(stage.path(), &parent.path.join(id))?;
        let _ = stage.keep();
        Ok(())
    }

    pub(super) fn remove(
        &self,
        id: &str,
        source: &Value,
        commit: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let target = self.targets(false)?.child(id, false)?.path;
        let stamps = verify(&target, id, source)?;
        let area = Directory::open(&self.0, false)?.child(".downloads", true)?;
        let hold = tempfile::Builder::new()
            .prefix("withdraw-")
            .tempdir_in(area.path)?
            .keep();
        let pending = hold.join(id);
        if let Err(err) = rename(&target, &pending) {
            let _ = fs::remove_dir(hold);
            return Err(err.into());
        }
        let settle = || -> Result<()> {
            ensure!(
                verify(&pending, id, source)? == stamps,
                "download changed during removal"
            );
            commit()
        };
        if let Err(error) = settle() {
            rename(&pending, &target).context("model could not be restored from withdrawal")?;
            let _ = fs::remove_dir(hold);
            return Err(error);
        }
        let mut folders = BTreeSet::new();
        for (relative, stamp) in stamps {
            let path = pending.join(&relative);
            folders.extend(relative.ancestors().skip(1).map(|p| pending.join(p)));
            Directory::open(path.parent().unwrap(), false)?;
            ensure!(Stamp::file(&path)? == stamp, "withdrawn file changed");
            fs::remove_file(path)?;
        }
        for folder in folders.into_iter().rev() {
            fs::remove_dir(folder)?;
        }
        fs::remove_dir(hold)?;
        Ok(())
    }
}
