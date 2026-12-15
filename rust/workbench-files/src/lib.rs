use std::fs;
use std::io::{self, ErrorKind};
use std::path::Path;

pub mod activation;
pub mod profile;

#[cfg(unix)]
pub fn bundle_executable(path: &Path, info: &fs::Metadata) -> bool {
    use std::ffi::CString;
    use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};
    let mode = info.permissions().mode();
    info.is_file()
        && mode & 0o6000 == 0
        && mode & 0o111 != 0
        && CString::new(path.as_os_str().as_bytes())
            .is_ok_and(|name| unsafe { libc::access(name.as_ptr(), libc::X_OK) == 0 })
}

#[path = "windows/names.rs"]
mod windows_names;
pub use windows_names::is_windows_project_path;

#[cfg(any(windows, test))]
pub mod windows;

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod metadata;
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub use metadata::copy_metadata;

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn exclusive(source: &Path, target: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let from = CString::new(source.as_os_str().as_bytes())?;
    let to = CString::new(target.as_os_str().as_bytes())?;
    #[cfg(target_os = "macos")]
    let result = unsafe {
        libc::renameatx_np(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_EXCL,
        )
    };
    #[cfg(target_os = "linux")]
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(windows)]
fn exclusive(source: &Path, target: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
    fn wide(path: &Path) -> io::Result<Vec<u16>> {
        let mut units: Vec<_> = path.as_os_str().encode_wide().collect();
        if units.contains(&0) {
            return Err(io::Error::from(ErrorKind::InvalidInput));
        }
        units.push(0);
        Ok(units)
    }
    let (from, to) = (wide(source)?, wide(target)?);
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn exclusive(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::Error::from(ErrorKind::Unsupported))
}

#[cfg(unix)]
fn identity(path: &Path) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let info = fs::symlink_metadata(path)?;
    Ok((info.dev(), info.ino()))
}

#[cfg(windows)]
fn identity(path: &Path) -> io::Result<(u64, u64)> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT,
    };
    let file = fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let info = unsafe { info.assume_init() };
    let index = u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow);
    Ok((u64::from(info.dwVolumeSerialNumber), index))
}

#[cfg(not(any(unix, windows)))]
fn identity(_: &Path) -> io::Result<(u64, u64)> {
    Err(io::Error::from(ErrorKind::Unsupported))
}

fn spelling_change(source: &Path, target: &Path) -> io::Result<bool> {
    let (Some(parent), Some(from), Some(to)) =
        (source.parent(), source.file_name(), target.file_name())
    else {
        return Ok(false);
    };
    if target.parent() != Some(parent) || from == to || identity(source)? != identity(target)? {
        return Ok(false);
    }
    let mut found = false;
    for item in fs::read_dir(parent)? {
        let name = item?.file_name();
        if name == to {
            return Ok(false);
        }
        found |= name == from;
    }
    Ok(found)
}

fn restage(
    source: &Path,
    target: &Path,
    move_file: impl Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| io::Error::other("Rename identity unavailable"))?;
    let scratch = source.with_file_name(format!(
        ".variant1-rename-{:032x}",
        u128::from_le_bytes(bytes)
    ));
    move_file(source, &scratch)?;
    if let Err(error) = move_file(&scratch, target) {
        if move_file(&scratch, source).is_err() {
            return Err(io::Error::other(format!(
                "Could not restore the original name. Check {}.",
                scratch.display()
            )));
        }
        return Err(error);
    }
    Ok(())
}

pub fn rename(source: &Path, target: &Path) -> io::Result<()> {
    for path in [source, target] {
        if !path.is_absolute() || path.file_name().is_none() {
            return Err(io::Error::from(ErrorKind::InvalidInput));
        }
    }
    match fs::symlink_metadata(target) {
        Err(e) if e.kind() == ErrorKind::NotFound => return exclusive(source, target),
        Err(e) => return Err(e),
        Ok(_) => {}
    }
    if !spelling_change(source, target)? {
        return Err(io::Error::from(ErrorKind::AlreadyExists));
    }
    match exclusive(source, target) {
        Err(e) if e.kind() == ErrorKind::AlreadyExists => restage(source, target, exclusive),
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_spelling_change_restores_the_file_without_overwriting_a_racer() -> io::Result<()> {
        for occupied in [false, true] {
            let d = tempfile::tempdir()?;
            let source = d.path().join("document");
            let dest = d.path().join("target");
            fs::write(&source, b"original")?;
            fs::write(&dest, b"taken")?;
            let fail = restage(&source, &dest, |from, to| {
                if occupied && to == dest {
                    fs::write(&source, b"other")?;
                }
                exclusive(from, to)
            })
            .unwrap_err();
            assert_eq!(fs::read(&dest)?, b"taken");
            if occupied {
                let saved = fs::read_dir(d.path())?
                    .filter_map(Result::ok)
                    .find(|item| {
                        item.file_name()
                            .to_string_lossy()
                            .starts_with(".variant1-rename-")
                    })
                    .unwrap()
                    .path();
                assert!(fail.to_string().contains(&*saved.to_string_lossy()));
                assert_eq!(fs::read(saved)?, b"original");
                assert_eq!(fs::read(source)?, b"other");
            } else {
                assert_eq!(fail.kind(), ErrorKind::AlreadyExists);
                assert_eq!(fs::read(source)?, b"original");
                assert_eq!(fs::read_dir(d.path())?.count(), 2);
            }
        }
        Ok(())
    }
}
