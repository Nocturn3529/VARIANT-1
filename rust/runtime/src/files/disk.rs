#[cfg(target_os = "linux")]
mod linux_xattr;

#[cfg(unix)]
use super::name;
use super::{directory, error, missing, open, signature, Directory, Signature};
use anyhow::{ensure, Result};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Write};
#[cfg(windows)]
use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
use std::path::Path;
#[cfg(unix)]
use std::{
    ffi::CString,
    os::fd::{AsRawFd, FromRawFd},
    os::unix::ffi::OsStrExt,
};

#[cfg(unix)]
fn checked(value: libc::c_int) -> io::Result<libc::c_int> {
    if value == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(value)
    }
}

#[cfg(windows)]
pub(super) fn identity(
    file: &File,
) -> Result<windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION> {
    use windows_sys::Win32::Storage::FileSystem::GetFileInformationByHandle;
    let mut info = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(info)
}

#[cfg(windows)]
fn file_id(info: &windows_sys::Win32::Storage::FileSystem::FILE_ID_INFO) -> (u64, u128) {
    (
        info.VolumeSerialNumber,
        u128::from_le_bytes(info.FileId.Identifier),
    )
}

#[cfg(windows)]
pub(super) fn stat_identity(file: &File) -> Result<(u64, u128)> {
    use windows_sys::Win32::Storage::FileSystem::{
        FileIdInfo, GetFileInformationByHandleEx, FILE_ID_INFO,
    };
    let mut id = FILE_ID_INFO::default();
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            (&mut id as *mut FILE_ID_INFO).cast(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    } != 0
    {
        return Ok(file_id(&id));
    }
    legacy_identity(file)
}

#[cfg(windows)]
fn legacy_identity(file: &File) -> Result<(u64, u128)> {
    let info = identity(file)?;
    Ok((
        u64::from(info.dwVolumeSerialNumber),
        (u128::from(info.nFileIndexHigh) << 32) | u128::from(info.nFileIndexLow),
    ))
}

pub(super) fn publication_matches(
    path: &Path,
    published: Signature,
    current: Signature,
) -> Result<bool> {
    if current == published {
        return Ok(true);
    }
    #[cfg(windows)]
    if current.0
        && current.4 == published.4
        && current.4 <= u128::from(u64::MAX)
        && u32::try_from(published.3).is_ok()
    {
        let source = open(path)?;
        if signature(&source)? == current {
            let mut legacy = current;
            (legacy.3, legacy.4) = legacy_identity(&source)?;
            return Ok(legacy == published);
        }
    }
    #[cfg(unix)]
    let _ = path;
    Ok(false)
}

pub(super) fn inspect(path: &Path) -> Result<(Signature, String)> {
    let mut file = match open(path) {
        Ok(file) => file,
        Err(e) if missing(&e) => return Ok((Signature::default(), String::new())),
        Err(e) => return Err(e),
    };
    let before = signature(&file)?;
    let mut hash = Sha256::new();
    io::copy(&mut file, &mut hash)?;
    ensure!(
        before == signature(&file)?,
        "file changed during patch inspection: {}",
        path.display()
    );
    Ok((before, format!("{:x}", hash.finalize())))
}

pub(super) fn create(dir: &Directory, path: &Path, mode: u32, lock: bool) -> Result<File> {
    ensure!(
        path.parent() == Some(dir.path.as_path()),
        "patch stage outside target directory"
    );
    #[cfg(unix)]
    let file = {
        let name = CString::new(name(path)?.as_bytes())?;
        let access = if lock {
            libc::O_RDWR
        } else {
            libc::O_WRONLY | libc::O_EXCL
        };
        let flags = libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CREAT | access;
        let fd = checked(unsafe {
            libc::openat(
                dir.fd.as_raw_fd(),
                name.as_ptr(),
                flags,
                mode as libc::c_int,
            )
        })?;
        unsafe { File::from_raw_fd(fd) }
    };
    #[cfg(windows)]
    let file = {
        let _ = mode;
        let file = File::options()
            .read(lock)
            .write(true)
            .create(lock)
            .create_new(!lock)
            .custom_flags(0x0020_0000)
            .open(path)?;
        ensure!(
            identity(&file)?.dwFileAttributes & 0x400 == 0,
            "reparse point in patch staging"
        );
        file
    };
    ensure!(file.metadata()?.is_file(), "invalid patch staging file");
    Ok(file)
}

fn preserve(source: &File, destination: &File) -> Result<()> {
    destination.set_permissions(source.metadata()?.permissions())?;
    #[cfg(target_os = "macos")]
    checked(unsafe {
        libc::fcopyfile(
            source.as_raw_fd(),
            destination.as_raw_fd(),
            std::ptr::null_mut(),
            libc::COPYFILE_ACL | libc::COPYFILE_XATTR,
        )
    })?;
    #[cfg(target_os = "linux")]
    linux_xattr::preserve(source, destination)?;
    Ok(())
}

pub(super) fn stage(path: &Path, content: &str, original: Option<&Path>) -> Result<()> {
    let dir = directory(path, true)?;
    let mut file = create(
        &dir,
        path,
        if original.is_some() { 0o600 } else { 0o666 },
        false,
    )?;
    file.write_all(content.as_bytes())?;
    if let Some(source) = original {
        preserve(&open(source)?, &file)?;
    }
    file.sync_all()?;
    sync(&dir)
}

pub(super) fn backup(original: &Path, path: &Path) -> Result<()> {
    let dir = directory(path, false)?;
    let mut source = open(original)?;
    let mut file = create(&dir, path, 0o600, false)?;
    io::copy(&mut source, &mut file)?;
    let meta = source.metadata()?;
    file.set_times(
        fs::FileTimes::new()
            .set_modified(meta.modified()?)
            .set_accessed(meta.accessed()?),
    )?;
    preserve(&source, &file)?;
    file.sync_all()?;
    sync(&dir)
}

fn sync(_dir: &Directory) -> Result<()> {
    #[cfg(unix)]
    _dir.fd.sync_all()?;
    Ok(())
}

pub(super) fn publish(from: &Path, to: &Path, overwrite: bool) -> Result<()> {
    ensure!(
        from.parent() == to.parent(),
        "patch stage must be a sibling of its target"
    );
    let dir = directory(to, false)?;
    #[cfg(unix)]
    {
        let source = CString::new(name(from)?.as_bytes())?;
        let destination = CString::new(name(to)?.as_bytes())?;
        let fd = dir.fd.as_raw_fd();
        if overwrite {
            checked(unsafe { libc::renameat(fd, source.as_ptr(), fd, destination.as_ptr()) })?;
        } else {
            #[cfg(target_os = "macos")]
            checked(unsafe {
                libc::renameatx_np(
                    fd,
                    source.as_ptr(),
                    fd,
                    destination.as_ptr(),
                    libc::RENAME_EXCL,
                )
            })?;
            #[cfg(target_os = "linux")]
            checked(unsafe {
                libc::renameat2(
                    fd,
                    source.as_ptr(),
                    fd,
                    destination.as_ptr(),
                    libc::RENAME_NOREPLACE,
                )
            })?;
            #[cfg(not(any(target_os = "macos", target_os = "linux")))]
            {
                fs::hard_link(from, to)?;
                fs::remove_file(from)?;
            }
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
        };
        let wide = |path: &Path| {
            path.as_os_str()
                .encode_wide()
                .chain([0])
                .collect::<Vec<_>>()
        };
        let source = wide(from);
        let target = wide(to);
        let mut flags = MOVEFILE_WRITE_THROUGH;
        if overwrite {
            flags |= MOVEFILE_REPLACE_EXISTING;
        }
        if unsafe { MoveFileExW(source.as_ptr(), target.as_ptr(), flags) } == 0 {
            return Err(io::Error::last_os_error().into());
        }
    }
    sync(&dir)
}

fn unverified(path: &Path) -> anyhow::Error {
    error(
        "unverified_patch_staging",
        format!("patch staging identity changed: {}", path.display()),
    )
}

#[cfg(windows)]
fn unlink(path: &Path, expected: &str, before: Signature) -> Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{
        FileDispositionInfoEx, SetFileInformationByHandle, DELETE, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
        FILE_DISPOSITION_INFO_EX, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ,
    };
    let file = File::options()
        .access_mode(FILE_GENERIC_READ | DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let info = identity(&file)?;
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 || signature(&file)? != before {
        return Err(unverified(path));
    }
    let mut disposition = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_FLAG_DELETE,
    };
    if file.metadata()?.permissions().readonly() {
        if expected.is_empty() || info.nNumberOfLinks != 1 {
            return Err(unverified(path));
        }
        disposition.Flags |= FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE;
    }
    if unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfoEx,
            std::ptr::from_ref(&disposition).cast(),
            std::mem::size_of_val(&disposition) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

pub(super) fn remove(path: &Path, expected: &str) -> Result<()> {
    if path.as_os_str().is_empty() {
        return Ok(());
    }
    if fs::symlink_metadata(path).is_ok_and(|meta| !meta.is_file()) {
        return Err(unverified(path));
    }
    let (before, hash) = inspect(path)?;
    if !before.0 {
        return Ok(());
    }
    if !expected.is_empty() && hash != expected {
        return Err(unverified(path));
    }
    let dir = directory(path, false)?;
    #[cfg(unix)]
    {
        let name = CString::new(name(path)?.as_bytes())?;
        checked(unsafe { libc::unlinkat(dir.fd.as_raw_fd(), name.as_ptr(), 0) })?;
    }
    #[cfg(windows)]
    unlink(path, expected, before)?;
    sync(&dir)
}

#[cfg(all(windows, test))]
mod tests {
    use super::*;
    use windows_sys::Win32::Storage::FileSystem::FILE_ID_INFO;

    #[test]
    fn synthetic_file_ids_with_the_same_low_half_remain_distinct() -> Result<()> {
        let low = u128::from(u64::MAX);
        let a = low | (1 << 64);
        let b = low | (1 << 127);
        let signature = |id: u128| {
            let mut info = FILE_ID_INFO {
                VolumeSerialNumber: 42,
                ..Default::default()
            };
            info.FileId.Identifier = id.to_le_bytes();
            let (volume, number) = file_id(&info);
            assert_eq!((volume, number), (42, id));
            Signature(true, 3, 5, volume, number, 0o100666)
        };
        let unused = Path::new("not-needed-for-distinct-file-ids");
        assert!(!publication_matches(unused, signature(a), signature(b))?);
        assert!(!publication_matches(unused, signature(low), signature(b))?);
        assert!(publication_matches(unused, signature(b), signature(b))?);
        Ok(())
    }

    #[test]
    fn legacy_volume_must_be_verified_on_the_unchanged_open_file() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("file");
        fs::write(&path, b"original")?;
        let file = open(&path)?;
        let current = signature(&file)?;
        let mut legacy = current;
        (legacy.3, legacy.4) = legacy_identity(&file)?;
        assert_eq!(
            publication_matches(&path, legacy, current)?,
            current.4 == legacy.4
        );
        let mut different = legacy;
        different.3 ^= 1;
        assert!(!publication_matches(&path, different, current)?);
        drop(file);
        fs::write(&path, b"changed")?;
        assert!(!publication_matches(&path, legacy, inspect(&path)?.0)?);
        Ok(())
    }
}
