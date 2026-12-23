use super::{same_file, Check, Directory};
use crate::profile_owner::{safe, Scope};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs::{self, File, Metadata},
    io::Read,
    path::{Path, PathBuf},
    time::SystemTime,
};
use zeroize::Zeroizing;

mod create;
pub(in crate::profile_owner) use create::command;

#[cfg(windows)]
type FileIdentity = (u32, u32, u32, SystemTime);

#[derive(PartialEq, Eq)]
pub(super) struct Stamp {
    directory: bool,
    size: u64,
    modified: SystemTime,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64, u32),
    #[cfg(windows)]
    identity: FileIdentity,
}

impl Stamp {
    fn read(path: &Path) -> Result<Self> {
        let meta = path.symlink_metadata()?;
        ensure!(
            safe(&meta) && (meta.is_file() || meta.is_dir()),
            "unsupported entry"
        );
        #[cfg(unix)]
        {
            Self::new(&meta)
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            };
            let file = File::options()
                .access_mode(0)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(path)?;
            Self::from_file(&file)
        }
    }

    #[cfg(unix)]
    fn new(meta: &Metadata) -> Result<Self> {
        use std::os::unix::fs::MetadataExt;
        ensure!(meta.is_dir() || meta.nlink() == 1, "linked file");
        Ok(Self {
            directory: meta.is_dir(),
            size: meta.len(),
            modified: meta.modified()?,
            identity: (
                meta.dev(),
                meta.ino(),
                meta.ctime(),
                meta.ctime_nsec(),
                meta.mode(),
            ),
        })
    }

    #[cfg(unix)]
    pub(super) fn from_file(file: &File) -> Result<Self> {
        Self::new(&file.metadata()?)
    }

    #[cfg(windows)]
    pub(super) fn from_file(file: &File) -> Result<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        };
        let meta: Metadata = file.metadata()?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        ensure!(
            safe(&meta)
                && unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } != 0
                && (meta.is_dir() || (meta.is_file() && info.nNumberOfLinks == 1)),
            "unsupported file"
        );
        Ok(Self {
            directory: meta.is_dir(),
            size: meta.len(),
            modified: meta.modified()?,
            identity: (
                info.dwVolumeSerialNumber,
                info.nFileIndexHigh,
                info.nFileIndexLow,
                meta.created()?,
            ),
        })
    }
}

type Inventory = BTreeMap<PathBuf, Stamp>;

const APPLICATION_DIRS: &[&str] = &[
    "config",
    "data",
    "models",
    "attachments",
    "artifacts",
    "terminals",
];

pub(super) fn application_dirs(root: &Directory) -> Result<Vec<&'static str>> {
    let mut names = Vec::new();
    for &name in APPLICATION_DIRS {
        if super::child(root, name)?.is_some() {
            names.push(name);
        }
    }
    Ok(names)
}

fn scan(root: &Path, scope: Scope) -> Result<Inventory> {
    let mut entries = Inventory::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        let dir = Directory::open(&root.join(&relative), false)?;
        let initial = Stamp::read(&dir.path)?;
        ensure!(initial.directory, "directory changed");
        if scope != Scope::Profile && relative.as_os_str().is_empty() {
            pending.extend(application_dirs(&dir)?.into_iter().map(PathBuf::from));
        } else {
            for entry in fs::read_dir(&dir.path)? {
                let name = entry?.file_name();
                let entry = Stamp::read(&dir.path.join(&name))?;
                if entry.directory {
                    pending.push(relative.join(name));
                } else {
                    entries.insert(relative.join(name), entry);
                }
            }
        }
        ensure!(Stamp::read(&dir.path)? == initial, "directory changed");
        entries.insert(relative, initial);
    }
    Ok(entries)
}

struct Reader<'a> {
    root: &'a Path,
    #[cfg(windows)]
    locked: BTreeMap<FileIdentity, &'a File>,
}

impl<'a> Reader<'a> {
    fn new(root: &'a Path, _check: &'a Check) -> Result<Self> {
        #[cfg(windows)]
        let mut locked = BTreeMap::new();
        #[cfg(windows)]
        for handle in &_check.locks {
            locked.insert(Stamp::from_file(handle)?.identity, &**handle);
        }
        Ok(Self {
            root,
            #[cfg(windows)]
            locked,
        })
    }

    fn open(&self, name: &Path, stamp: &Stamp) -> Result<File> {
        let dir = Directory::open(
            &self.root.join(name.parent().context("file parent")?),
            false,
        )?;
        let file = dir.read(name.file_name().context("file name")?)?;
        ensure!(
            same_file(&file, &self.root.join(name))? && Stamp::from_file(&file)? == *stamp,
            "file changed"
        );
        #[cfg(windows)]
        if let Some(handle) = self.locked.get(&stamp.identity) {
            use std::io::Seek;
            let mut reader = handle.try_clone()?;
            reader.rewind()?;
            return Ok(reader);
        }
        Ok(file)
    }
}

pub(super) fn separate(original: &Path, backup: &Path) -> Result<(PathBuf, PathBuf)> {
    let source = Directory::open(original, false)?.path.canonicalize()?;
    let target = Directory::open(backup, false)?.path.canonicalize()?;
    ensure!(
        !source.starts_with(&target) && !target.starts_with(&source),
        "overlapping roots"
    );
    Ok((source, target))
}

pub(super) fn verify(
    original: &Path,
    backup: &Path,
    owner: &Check,
    other: &Check,
) -> Result<Value> {
    let (source, target) = separate(original, backup)?;
    let first = scan(&source, owner.scope)?;
    let second = scan(&target, Scope::Profile)?;
    ensure!(first.keys().eq(second.keys()), "different inventory");
    let source_reader = Reader::new(&source, owner)?;
    let target_reader = Reader::new(&target, other)?;
    let mut a = Zeroizing::new(vec![0u8; 128 * 1024]);
    let mut b = Zeroizing::new(vec![0u8; a.len()]);
    let mut bytes = 0u64;
    let mut files = 0usize;
    for (name, left) in &first {
        let right = &second[name];
        ensure!(left.directory == right.directory, "different entry kind");
        if left.directory {
            continue;
        }
        ensure!(left.size == right.size, "different length");
        let mut original = source_reader.open(name, left)?;
        let mut copy = target_reader.open(name, right)?;
        let mut remaining = left.size;
        while remaining > 0 {
            let n = remaining.min(a.len() as u64) as usize;
            original.read_exact(&mut a[..n])?;
            copy.read_exact(&mut b[..n])?;
            ensure!(a[..n] == b[..n], "different contents");
            remaining -= n as u64;
        }
        ensure!(
            Stamp::from_file(&original)? == *left && Stamp::from_file(&copy)? == *right,
            "file changed during comparison"
        );
        bytes = bytes.checked_add(left.size).context("profile too large")?;
        files += 1;
    }
    ensure!(
        scan(&source, owner.scope)? == first && scan(&target, Scope::Profile)? == second,
        "profile changed"
    );
    Ok(json!({"files":files, "directories":first.len() - files, "bytes":bytes}))
}
