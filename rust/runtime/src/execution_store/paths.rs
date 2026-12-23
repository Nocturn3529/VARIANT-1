use crate::{artifacts::files::Directory, coding::CodingConfig};
use anyhow::{ensure, Context, Result};
use rusqlite::{Connection, OpenFlags};
use std::{
    fs::{File, OpenOptions},
    io,
    path::{Component, Path, PathBuf},
};

pub(crate) struct Owner(File);

impl Drop for Owner {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

impl Owner {
    pub(crate) fn acquire(path: &Path) -> Result<Self> {
        identity(path)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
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
            options.custom_flags(0x0020_0000);
        }
        let file = options.open(path)?;
        let id = file_id(&file)?;
        file.try_lock()
            .context("host storage already owned or inaccessible")?;
        let owner = Self(file);
        ensure!(identity(path)? == Some(id), "host ownership file changed");
        Ok(owner)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct FileId(u64, u64);

#[cfg(unix)]
fn metadata_id(metadata: &std::fs::Metadata) -> Result<FileId> {
    use std::os::unix::fs::MetadataExt;
    ensure!(
        metadata.is_file() && metadata.nlink() == 1,
        "expected a private regular storage file"
    );
    Ok(FileId(metadata.dev(), metadata.ino()))
}

#[cfg(unix)]
fn file_id(file: &File) -> Result<FileId> {
    metadata_id(&file.metadata()?)
}

#[cfg(windows)]
fn file_id(file: &File) -> Result<FileId> {
    linked_file_id(file)?.context("expected a private regular storage file")
}

#[cfg(windows)]
fn linked_file_id(file: &File) -> Result<Option<FileId>> {
    use std::os::windows::{fs::MetadataExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::GetFileInformationByHandle;
    let metadata = file.metadata()?;
    let mut info = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    ensure!(
        metadata.is_file() && metadata.file_attributes() & 0x400 == 0 && info.nNumberOfLinks <= 1,
        "expected a private regular storage file"
    );
    Ok((info.nNumberOfLinks == 1).then_some(FileId(
        info.dwVolumeSerialNumber.into(),
        (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
    )))
}

pub(crate) fn require_private(file: &File) -> Result<()> {
    file_id(file).map(|_| ())
}

fn identity(path: &Path) -> Result<Option<FileId>> {
    let metadata = match path.symlink_metadata() {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    #[cfg(unix)]
    return Ok(Some(metadata_id(&metadata)?));
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(
            metadata.is_file() && metadata.file_attributes() & 0x400 == 0,
            "unsafe storage file"
        );
        let file = open_storage_file(path)?;
        Ok(Some(file_id(&file)?))
    }
}

#[cfg(windows)]
fn open_storage_file(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
    File::options()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

#[cfg(windows)]
fn sidecar_present(path: &Path, opened: io::Result<File>) -> Result<bool> {
    use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;
    match opened {
        Ok(file) => {
            if linked_file_id(&file)?.is_some() {
                return Ok(true);
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => (),
        Err(e) => return Err(e.into()),
    }
    // SQLite can unlink a WAL or SHM while we open it. Validate the current name,
    // including any replacement, before accepting a disappearing sidecar.
    match open_storage_file(path) {
        Ok(file) => Ok(linked_file_id(&file)?.is_some()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

const SIDECARS: [&str; 3] = ["-wal", "-shm", "-journal"];

fn check_files(path: &Path) -> Result<Option<FileId>> {
    let id = identity(path)?;
    for suffix in SIDECARS {
        let name = suffixed(path, suffix);
        #[cfg(unix)]
        let present = identity(&name)?.is_some();
        #[cfg(windows)]
        let present = sidecar_present(&name, open_storage_file(&name))?;
        ensure!(!present || id.is_some(), "orphaned SQLite sidecar");
    }
    Ok(id)
}

fn validate(path: &Path) -> Result<()> {
    ensure!(
        path.is_absolute()
            && path.to_str().is_some()
            && path.components().all(|p| p != Component::ParentDir),
        "host storage requires an absolute path without traversal"
    );
    Ok(())
}

pub(crate) fn database(path: &Path) -> Result<PathBuf> {
    let path = std::path::absolute(path)?;
    validate(&path)?;
    let name = path.file_name().context("missing database name")?;
    let text = name
        .to_str()
        .context("invalid database filename")?
        .to_ascii_lowercase();
    ensure!(
        !text.ends_with(".owner.lock") && !SIDECARS.iter().any(|s| text.ends_with(s)),
        "reserved database filename"
    );
    #[cfg(windows)]
    ensure!(
        !text.contains(':') && !text.ends_with([' ', '.']),
        "invalid Windows database filename"
    );
    let parent = Directory::open(path.parent().context("missing database directory")?, true)?;
    let path = parent.path.join(name);
    check_files(&path)?;
    Ok(path)
}

pub(super) fn current(path: &Path) -> Result<FileId> {
    Directory::open(path.parent().context("missing database directory")?, false)?;
    check_files(path)?.context("execution database disappeared")
}

pub(crate) fn connect(path: &Path, write: bool) -> Result<Connection> {
    let access = if write {
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX
    };
    let db = Connection::open_with_flags(path, access | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
    db.execute_batch("PRAGMA trusted_schema=OFF;")?;
    if !write {
        db.execute_batch("PRAGMA query_only=ON;")?;
    }
    Ok(db)
}

pub(crate) fn check_schema(db: &Connection, tables: &[&str]) -> Result<bool> {
    if !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name NOT GLOB 'sqlite_*')",
        [],
        |row| row.get::<_, bool>(0),
    )? {
        return Ok(false);
    }
    let mut statement = db.prepare("SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?")?;
    for name in tables {
        ensure!(
            statement.exists([name])?,
            "incompatible host database, missing {name}"
        );
    }
    Ok(true)
}

pub(crate) struct Selection {
    pub(super) data: PathBuf,
    pub(super) execution: PathBuf,
    pub(super) coding: Option<(PathBuf, PathBuf)>,
    _owners: Vec<Owner>,
}

fn selected(name: &str, default: PathBuf, installed: bool) -> Result<PathBuf> {
    if installed {
        return Ok(default);
    }
    let Some(path) = std::env::var_os(name).filter(|p| !p.is_empty()) else {
        return Ok(default);
    };
    let path = PathBuf::from(path);
    validate(&path).with_context(|| format!("invalid {name}"))?;
    Ok(path)
}

pub(crate) fn resolve(data: &Path, installed: bool) -> Result<(Selection, CodingConfig)> {
    validate(data)?;
    let mut config = CodingConfig::new(data);
    let execution = selected(
        "VARIANT1_EXECUTION_DB",
        data.join("execution/execution.sqlite3"),
        installed,
    )?;
    config.database = selected("VARIANT1_CODING_DB", config.database, installed)?;
    config.managed_root = selected(
        "VARIANT1_CODING_WORKTREE_ROOT",
        config.managed_root,
        installed,
    )?;
    let execution = database(&execution)?;
    config.database = database(&config.database)?;
    config.managed_root = Directory::open(&config.managed_root, true)?.path;
    ensure!(
        execution != config.database
            && !execution.starts_with(&config.managed_root)
            && !config.database.starts_with(&config.managed_root),
        "execution, coding and managed worktree storage must be separate"
    );
    let owners = vec![
        Owner::acquire(&suffixed(&execution, ".owner.lock"))
            .context("execution database unavailable")?,
        Owner::acquire(&suffixed(&config.database, ".owner.lock"))
            .context("coding database unavailable")?,
        Owner::acquire(&config.managed_root.join(".variant1.owner.lock"))
            .context("managed worktree directory unavailable")?,
    ];
    if identity(&execution)?.is_some() {
        check_schema(&connect(&execution, false)?, super::EXECUTION_TABLES)?;
    }
    if identity(&config.database)?.is_some() {
        let db = connect(&config.database, false)?;
        config.check_bindings(&db)?;
    }
    Ok((
        Selection {
            data: data.to_owned(),
            execution,
            coding: Some((config.database.clone(), config.managed_root.clone())),
            _owners: owners,
        },
        config,
    ))
}

pub(super) fn default_execution(data: &Path) -> Result<Selection> {
    let execution = database(&data.join("execution/execution.sqlite3"))?;
    let owner = Owner::acquire(&suffixed(&execution, ".owner.lock"))?;
    Ok(Selection {
        data: data.to_owned(),
        execution,
        coding: None,
        _owners: vec![owner],
    })
}

#[cfg(all(test, windows))]
#[test]
fn only_sidecars_can_disappear_while_open_for_validation() -> Result<()> {
    use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;
    let pending_delete = || Err(io::Error::from_raw_os_error(ERROR_ACCESS_DENIED as i32));
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("catalog.sqlite3-wal");
    std::fs::write(&path, b"old")?;
    assert!(sidecar_present(&path, open_storage_file(&path))?);
    let old = open_storage_file(&path)?;
    std::fs::remove_file(&path)?;
    assert!(file_id(&old).is_err());
    assert!(!sidecar_present(&path, Ok(old))?);
    assert!(!sidecar_present(&path, open_storage_file(&path))?);
    assert!(!sidecar_present(&path, pending_delete())?);
    std::fs::write(&path, b"next")?;
    let replaced = open_storage_file(&path)?;
    std::fs::remove_file(&path)?;
    let other = dir.path().join("other");
    std::fs::write(&other, b"new")?;
    std::fs::hard_link(&other, &path)?;
    assert!(sidecar_present(&path, open_storage_file(&path)).is_err());
    assert!(sidecar_present(&path, Ok(replaced)).is_err());
    assert!(sidecar_present(&path, pending_delete()).is_err());
    assert!(sidecar_present(&path, Err(io::ErrorKind::PermissionDenied.into())).is_err());
    Ok(())
}
