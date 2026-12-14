use std::{
    fs::File,
    io::{self, ErrorKind},
    os::{fd::AsRawFd, unix::fs::MetadataExt},
};

fn checked(ret: libc::c_int) -> io::Result<()> {
    if ret == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

pub fn copy_metadata(source: &File, staged: &File) -> io::Result<()> {
    let old = source.metadata()?;
    let new = staged.metadata()?;
    if !old.is_file()
        || !new.is_file()
        || old.nlink() != 1
        || new.nlink() != 1
        || (old.dev(), old.ino()) == (new.dev(), new.ino())
    {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "Expected two distinct regular files with no other links",
        ));
    }
    if old.mode() & 0o6000 != 0 {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            "Use a system editor for this file's privileged metadata.",
        ));
    }
    #[cfg(target_os = "macos")]
    checked(unsafe {
        libc::fcopyfile(
            source.as_raw_fd(),
            staged.as_raw_fd(),
            std::ptr::null_mut(),
            libc::COPYFILE_METADATA,
        )
    })?;
    #[cfg(target_os = "linux")]
    linux::preserve(&old, &new, source.as_raw_fd(), staged.as_raw_fd())?;
    let after = staged.metadata()?;
    if (old.uid(), old.gid(), old.mode(), new.len(), 1)
        != (
            after.uid(),
            after.gid(),
            after.mode(),
            after.len(),
            after.nlink(),
        )
    {
        return Err(io::Error::other("Could not verify staged file metadata"));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::{collections::BTreeMap, ffi::CString, fs::Metadata, os::fd::RawFd};

    fn read(get: impl Fn(*mut u8, usize) -> libc::ssize_t) -> io::Result<Vec<u8>> {
        let mut data = vec![0; 65536];
        let n = get(data.as_mut_ptr(), data.len());
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        data.truncate(n as usize);
        Ok(data)
    }

    fn attributes(fd: RawFd) -> io::Result<BTreeMap<CString, Vec<u8>>> {
        let names = read(|ptr, n| unsafe { libc::flistxattr(fd, ptr.cast(), n) })?;
        let mut result = BTreeMap::new();
        let mut size = 0;
        for key in names.split(|b| *b == 0).filter(|n| !n.is_empty()) {
            if matches!(
                key,
                b"security.capability" | b"security.ima" | b"security.evm"
            ) {
                return Err(io::Error::new(
                    ErrorKind::PermissionDenied,
                    "Use a system editor for this file's signed or privileged attributes.",
                ));
            }
            let name = CString::new(key)?;
            let value =
                read(|ptr, n| unsafe { libc::fgetxattr(fd, name.as_ptr(), ptr.cast(), n) })?;
            size += value.len();
            if size > 8 * 1024 * 1024 {
                return Err(io::Error::other("File metadata exceeds the editor limit"));
            }
            result.insert(name, value);
        }
        Ok(result)
    }

    pub(super) fn preserve(
        old: &Metadata,
        new: &Metadata,
        source: RawFd,
        stage: RawFd,
    ) -> io::Result<()> {
        let expected = attributes(source)?;
        if old.uid() != new.uid() || old.gid() != new.gid() {
            checked(unsafe { libc::fchown(stage, old.uid(), old.gid()) })?;
        }
        checked(unsafe { libc::fchmod(stage, (old.mode() & 0o7777) as libc::mode_t) })?;
        let current = attributes(stage)?;
        for key in current.keys().filter(|k| !expected.contains_key(*k)) {
            checked(unsafe { libc::fremovexattr(stage, key.as_ptr()) })?;
        }
        for (key, val) in &expected {
            if current.get(key) != Some(val) {
                checked(unsafe {
                    libc::fsetxattr(stage, key.as_ptr(), val.as_ptr().cast(), val.len(), 0)
                })?;
            }
        }
        if attributes(stage)? != expected || attributes(source)? != expected {
            return Err(io::Error::other("File attributes changed during save"));
        }
        Ok(())
    }
}
