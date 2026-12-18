mod check;

pub(super) use check::trial_storage;

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum Scope {
    #[default]
    Profile,
    Development,
    Electron,
}

pub(super) fn copy_profile(args: &[std::ffi::OsString], scope: Scope) -> i32 {
    check::copy::command(args, scope)
}

pub(super) fn inspect(args: &[std::ffi::OsString], scope: Scope) -> i32 {
    check::command(args, scope)
}

use anyhow::{ensure, Context, Result};
use std::{
    fs::{self, File, Metadata},
    io::ErrorKind,
    path::Path,
};
use variant1_host::FileLock;

const BUSY: &str = "existing backend owns this profile or the profile lock is unavailable";

fn safe(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    !meta.is_symlink()
}

pub(crate) fn same_file(held: &File, path: &Path) -> Result<bool> {
    let file = held.metadata()?;
    let entry = fs::symlink_metadata(path)?;
    if !file.is_file() || !entry.is_file() || !safe(&file) || !safe(&entry) {
        return Ok(false);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(file.nlink() == 1
            && entry.nlink() == 1
            && file.dev() == entry.dev()
            && file.ino() == entry.ino())
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        ensure!(
            unsafe { GetFileInformationByHandle(held.as_raw_handle(), &mut info) } != 0,
            BUSY
        );
        Ok(info.nNumberOfLinks == 1 && file.created()? == entry.created()?)
    }
}

fn lock(path: &Path, create: bool) -> Result<FileLock> {
    match path.symlink_metadata() {
        Ok(info) => ensure!(info.is_file() && safe(&info), BUSY),
        Err(err) if err.kind() == ErrorKind::NotFound => (),
        Err(err) => return Err(err.into()),
    }
    let mut options = File::options();
    options.create(create).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        options
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let held = FileLock::acquire(options.open(path)?)?;
    ensure!(same_file(&held, path)?, BUSY);
    Ok(held)
}

fn check_legacy_owner(data: &Path) -> Result<()> {
    let astb = data.join("astb");
    match astb.symlink_metadata() {
        Ok(info) => ensure!(info.is_dir() && safe(&info), BUSY),
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err.into()),
    }
    for name in [
        "kernel-cells.sqlite3.owner.lock",
        "kernels.owner.lock",
        "kernel-tool-receipts.sqlite3.owner.lock",
    ] {
        let path = astb.join(name);
        match path.symlink_metadata() {
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
            Ok(_) => drop(lock(&path, false)?),
        }
    }
    Ok(())
}

fn acquire_inner(profile: &Path, native: bool) -> Result<Vec<FileLock>> {
    let root = profile.symlink_metadata()?;
    ensure!(root.is_dir() && safe(&root), "invalid native profile entry");
    let data = profile.canonicalize()?.join("data");
    let builder = &mut fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    if let Err(error) = builder.create(&data) {
        if error.kind() != ErrorKind::AlreadyExists {
            return Err(error.into());
        }
    }
    let dir = data.symlink_metadata()?;
    ensure!(dir.is_dir() && safe(&dir), "invalid native profile entry");
    let mut held = vec![lock(&data.join(".host-lifecycle.lock"), true)?];
    let writer = lock(&data.join(".host-writer.lock"), true)?;
    check_legacy_owner(&data)?;
    if native {
        held.push(writer);
    }
    Ok(held)
}

pub fn acquire(profile: &Path, native: bool) -> Result<Vec<FileLock>> {
    acquire_inner(profile, native).context(BUSY)
}
