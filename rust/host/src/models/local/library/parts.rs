use super::{Selection, Stamp};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

#[cfg(windows)]
pub(super) fn windows_id(path: &Path) -> Result<((u64, u64), u64)> {
    use variant1_runtime::artifacts::files::Directory;
    let directory = Directory::open(path.parent().context("invalid file")?, false)?;
    let file = directory.read(path.file_name().context("missing file")?)?;
    file_id(&file)
}

#[cfg(windows)]
fn file_id(file: &std::fs::File) -> Result<((u64, u64), u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let index = u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow);
    Ok((
        (info.dwVolumeSerialNumber.into(), index),
        info.nNumberOfLinks.into(),
    ))
}

pub(in crate::models::local) fn staging_id(file: &std::fs::File, name: &str) -> Result<String> {
    let meta = file.metadata()?;
    ensure!(meta.is_file(), "model data requires a file");
    #[cfg(unix)]
    let ((volume, id), links) = {
        use std::os::unix::fs::MetadataExt;
        ((meta.dev(), meta.ino()), meta.nlink())
    };
    #[cfg(windows)]
    let ((volume, id), links) = file_id(file)?;
    ensure!(links == 1, "unexpected file link");
    let mut digest = Sha256::new();
    digest.update(b"variant1.incomplete-model.v1");
    digest.update(volume.to_be_bytes());
    digest.update(id.to_be_bytes());
    if let Ok(created) = meta.created() {
        digest.update(
            created
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
                .to_be_bytes(),
        );
    }
    digest.update(name.as_bytes());
    Ok(format!("{:x}", digest.finalize()))
}

pub(in crate::models::local) fn split(name: &str) -> Option<(&str, usize, usize)> {
    let base = name.get(..name.len().checked_sub(5)?)?;
    let (prefix, total) = base
        .rsplit_once("-of-")
        .or_else(|| base.rsplit_once("-OF-"))
        .or_else(|| base.rsplit_once("-Of-"))
        .or_else(|| base.rsplit_once("-oF-"))?;
    let (stem, index) = prefix.rsplit_once('-')?;
    let digits = |s: &str| s.len() == 5 && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(index) || !digits(total) {
        return None;
    }
    Some((stem, index.parse().ok()?, total.parse().ok()?))
}

fn component(path: &Path) -> Result<Stamp> {
    let stamp = Stamp::file(path)?;
    ensure!(stamp.links == 1, "model component is linked");
    Ok(stamp)
}

fn group(root: &str, files: &mut Vec<(PathBuf, Stamp)>) -> Result<()> {
    let Some((stem, index, total)) = split(root) else {
        files.push((PathBuf::from(root), component(Path::new(root))?));
        return Ok(());
    };
    ensure!(index == 1 && total > 0, "invalid initial shard");
    let suffix = &root[stem.len() + 6..];
    for part in 1..=total {
        let path = PathBuf::from(format!("{stem}-{part:05}{suffix}"));
        let stamp = component(&path)?;
        files.push((path, stamp));
    }
    Ok(())
}

impl Selection {
    pub(in crate::models::local) fn fingerprint(&self) -> Result<String> {
        let mut hash = Sha256::new();
        hash.update(b"variant1.model.selection.v1");
        for (path, stamp) in &self.files {
            include(&mut hash, path.to_str().context("invalid path")?, stamp)?;
        }
        ensure!(!self.files.is_empty(), "model has no files");
        Ok(format!("{:x}", hash.finalize()))
    }

    pub(super) fn pin(
        path: String,
        projector: String,
        managed: Option<&(PathBuf, &Value)>,
    ) -> Result<Self> {
        let mut files = Vec::new();
        group(&path, &mut files)?;
        if !projector.is_empty() {
            group(&projector, &mut files)?;
        }
        let members: BTreeSet<_> = files.iter().map(|(p, _)| p.clone()).collect();
        ensure!(members.len() == files.len(), "duplicate model component");
        if let Some((directory, source)) = managed {
            let paths = source["paths"]
                .as_array()
                .context("missing manifest paths")?;
            let declared = paths
                .iter()
                .map(|name| Ok(directory.join(name.as_str().context("invalid manifest path")?)))
                .collect::<Result<BTreeSet<_>>>()?;
            ensure!(
                paths.len() == members.len() && members == declared,
                "different model files"
            );
            let manifest = directory.join("variant1-download.json");
            let stamp = component(&manifest)?;
            let id = directory
                .file_name()
                .and_then(|s| s.to_str())
                .context("invalid model target")?;
            ensure!(
                super::download(directory, id).as_ref() == Some(*source),
                "changed manifest"
            );
            files.push((manifest, stamp));
        }
        Ok(Self {
            path,
            projector,
            files,
        })
    }
}

pub(in crate::models::local) fn file_set_id(directory: &Path, source: &Value) -> Result<String> {
    let mut hash = Sha256::new();
    hash.update(b"variant1.local-model.files.v1");
    for entry in source["paths"]
        .as_array()
        .context("invalid model manifest")?
    {
        let name = entry.as_str().context("invalid model file")?;
        ensure!(
            !name.contains(['\\', ':']) && !name.split('/').any(|s| matches!(s, "" | "." | "..")),
            "invalid model file"
        );
        let stamp = component(&directory.join(name))?;
        include(&mut hash, name, &stamp)?;
    }
    Ok(format!("{:x}", hash.finalize()))
}

impl Stamp {
    pub(in crate::models::local) fn receipt(&self, name: &str) -> Result<String> {
        let mut hash = Sha256::new();
        hash.update(b"variant1.model.file.v1");
        ensure!(self.links == 1, "linked model file");
        include(&mut hash, name, self)?;
        Ok(format!("{:x}", hash.finalize()))
    }
}

fn include(hash: &mut Sha256, name: &str, stamp: &Stamp) -> Result<()> {
    hash.update((name.len() as u64).to_be_bytes());
    hash.update(name.as_bytes());
    hash.update(stamp.length.to_be_bytes());
    hash.update(
        stamp
            .modified
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
            .to_be_bytes(),
    );
    #[cfg(any(unix, windows))]
    {
        hash.update(stamp.identity.0.to_be_bytes());
        hash.update(stamp.identity.1.to_be_bytes());
    }
    Ok(())
}
