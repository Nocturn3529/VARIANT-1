use std::fs::{self, File, Metadata, OpenOptions, TryLockError};
use std::io;
use std::path::Path;

type Id = (u64, u64);

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "Invalid desktop window lock")
}

#[cfg(unix)]
fn private(meta: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.nlink() == 1 && meta.mode() & 0o077 == 0 && meta.uid() == unsafe { libc::geteuid() }
}

#[cfg(windows)]
fn private(meta: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    meta.file_attributes() & 0x400 == 0
}

fn regular(meta: &Metadata) -> bool {
    meta.is_file() && meta.len() == 0 && private(meta)
}

#[cfg(unix)]
fn identity(file: &File) -> io::Result<Id> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata()?;
    Ok((meta.dev(), meta.ino()))
}

#[cfg(windows)]
fn identity(file: &File) -> io::Result<Id> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 || info.nNumberOfLinks != 1 {
        return Err(invalid());
    }
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Ok((u64::from(info.dwVolumeSerialNumber), index))
}

pub(super) struct Slot {
    file: File,
    id: Id,
    name: &'static str,
}

impl Slot {
    pub(super) fn open(root: &Path, name: &'static str, create: bool) -> io::Result<Self> {
        let path = root.join(name);
        match fs::symlink_metadata(&path) {
            Ok(meta) if regular(&meta) => (),
            Ok(_) => return Err(invalid()),
            Err(err) if create && err.kind() == io::ErrorKind::NotFound => (),
            Err(err) => return Err(err),
        }
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(create);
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
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
        }
        let file = options.open(&path)?;
        let id = identity(&file)?;
        let slot = Self { file, id, name };
        slot.check(root)?;
        Ok(slot)
    }

    pub(super) fn check(&self, root: &Path) -> io::Result<()> {
        if regular(&self.file.metadata()?) && crate::identity(&root.join(self.name))? == self.id {
            Ok(())
        } else {
            Err(invalid())
        }
    }

    pub(super) fn claim(&self) -> io::Result<bool> {
        match self.file.try_lock() {
            Ok(()) => Ok(true),
            Err(TryLockError::WouldBlock) => Ok(false),
            Err(TryLockError::Error(err)) => Err(err),
        }
    }

    pub(super) fn release(&self) -> io::Result<()> {
        self.file.unlock()
    }

    pub(super) fn busy(&self) -> io::Result<bool> {
        if !self.claim()? {
            return Ok(true);
        }
        self.release()?;
        Ok(false)
    }
}
