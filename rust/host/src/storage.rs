use crate::{sessions::SessionReader, workspace::WorkReader};
use anyhow::{ensure, Context, Result};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use variant1_runtime::artifacts::files::Directory;

mod reserved;

const BAD: &str = "Check the native database locations. Use separate files inside the selected profile without links.";
const SIDECARS: [&str; 3] = ["-wal", "-shm", "-journal"];

fn regular(path: &Path) -> Result<bool> {
    let info = match path.symlink_metadata() {
        Ok(info) => info,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    ensure!(info.is_file(), BAD);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(info.nlink() == 1, BAD);
    }
    #[cfg(windows)]
    {
        use std::os::windows::{
            fs::{MetadataExt, OpenOptionsExt},
            io::AsRawHandle,
        };
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT,
            FILE_FLAG_OPEN_REPARSE_POINT,
        };
        ensure!(
            info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            BAD
        );
        let file = std::fs::File::options()
            .access_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let mut by_handle = BY_HANDLE_FILE_INFORMATION::default();
        ensure!(
            unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut by_handle) } != 0
                && by_handle.nNumberOfLinks == 1
                && by_handle.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            BAD
        );
    }
    Ok(true)
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut value = path.as_os_str().to_owned();
    value.push(suffix);
    PathBuf::from(value)
}

fn location(profile: &Path, path: &Path, create: bool) -> Result<PathBuf> {
    ensure!(profile.is_absolute() && path.is_absolute(), BAD);
    let mut dir = Directory::open(profile, create)?;
    let relative = path
        .strip_prefix(profile)
        .or_else(|_| path.strip_prefix(&dir.path))?;
    ensure!(
        relative
            .components()
            .all(|c| matches!(c, Component::Normal(_))),
        BAD
    );
    #[cfg(windows)]
    for part in relative.iter() {
        ensure!(
            !part.as_encoded_bytes().contains(&b':')
                && !part.to_string_lossy().ends_with([' ', '.']),
            BAD
        );
    }
    let file = relative.file_name().context(BAD)?;
    let absolute = dir.path.join(relative);
    for name in relative.parent().context(BAD)?.iter() {
        if !create
            && matches!(dir.path.join(name).symlink_metadata(), Err(e) if e.kind() == ErrorKind::NotFound)
        {
            return Ok(absolute);
        }
        dir = dir.child(name, create)?;
    }
    check_sqlite_files(&dir.path.join(file))?;
    Ok(absolute)
}

pub fn check_sqlite_files(path: &Path) -> Result<bool> {
    let exists = regular(path)?;
    for suffix in SIDECARS {
        ensure!(!regular(&sidecar(path, suffix))? || exists, BAD);
    }
    Ok(exists)
}

pub(crate) fn writer_path(profile: &Path, path: &Path) -> Result<PathBuf> {
    location(profile, path, true).context(BAD)
}

pub(crate) fn checkpoint_location(profile: &Path) -> Result<PathBuf> {
    location(profile, &crate::sessions::checkpoint_path(profile), false).context(BAD)
}

pub(crate) fn check_work_lock(path: &Path) -> Result<()> {
    regular(path).map(|_| ()).context(BAD)
}

pub fn check_native_databases(profile: &Path, record: &Path, packaged: bool) -> Result<()> {
    let chat = location(
        profile,
        &SessionReader::from_profile(profile).conversations,
        false,
    )
    .context(BAD)?;
    let work =
        location(profile, &WorkReader::from_profile(profile).database, false).context(BAD)?;
    let lock = work.parent().context(BAD)?.join(".native-work.lock");
    check_work_lock(&lock)?;
    let root = Directory::open(profile, false)?;
    let astb = root.path.join("data/astb");
    for name in ["kernels", "mutation-workers"] {
        let path = astb.join(name);
        match path.symlink_metadata() {
            Ok(_) => {
                Directory::open(&path, false)?;
            }
            Err(e) if e.kind() == ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
    }
    reserved::check(
        &root.path,
        record,
        packaged,
        chat,
        work,
        checkpoint_location(profile)?,
    )
}
