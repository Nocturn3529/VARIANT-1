use anyhow::{bail, ensure, Result};
use std::collections::BTreeMap;
use std::ffi::CString;
use std::fs::File;
use std::io::{self, ErrorKind};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::MetadataExt;

const ACL_ACCESS_KEY: &[u8] = b"system.posix_acl_access";
const MAX_METADATA_BYTES: usize = 8 * 1024 * 1024;
const ERANGE_RETRIES: usize = 4;

fn checked(ret: libc::c_int) -> io::Result<()> {
    if ret == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn is_xattr_unsupported(err: &io::Error) -> bool {
    err.raw_os_error().is_some_and(|code| {
        code == libc::ENOTSUP || code == libc::EOPNOTSUPP || code == libc::ENOSYS
    })
}

fn is_privileged_attribute(key: &[u8]) -> bool {
    matches!(
        key,
        b"security.capability" | b"security.ima" | b"security.evm"
    )
}

fn read_buffer(
    mut get: impl FnMut(*mut libc::c_void, usize) -> libc::ssize_t,
) -> io::Result<Vec<u8>> {
    for _ in 0..ERANGE_RETRIES {
        let needed = get(std::ptr::null_mut(), 0);
        if needed < 0 {
            return Err(io::Error::last_os_error());
        }
        if needed == 0 {
            return Ok(Vec::new());
        }
        let size = usize::try_from(needed)
            .map_err(|_| io::Error::new(ErrorKind::InvalidData, "invalid xattr size"))?;
        if size > MAX_METADATA_BYTES {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "file metadata exceeds preservation limit",
            ));
        }
        let mut data = vec![0_u8; size];
        let actual = get(data.as_mut_ptr().cast(), data.len());
        if actual < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ERANGE) {
                continue;
            }
            return Err(err);
        }
        let actual = usize::try_from(actual)
            .map_err(|_| io::Error::new(ErrorKind::InvalidData, "invalid xattr size"))?;
        data.truncate(actual);
        return Ok(data);
    }
    Err(io::Error::other(
        "file extended attributes changed during read",
    ))
}

fn read_attributes(fd: RawFd) -> io::Result<Option<BTreeMap<CString, Vec<u8>>>> {
    let names = match read_buffer(|ptr, len| unsafe { libc::flistxattr(fd, ptr.cast(), len) }) {
        Ok(names) => names,
        Err(err) if is_xattr_unsupported(&err) => return Ok(None),
        Err(err) => return Err(err),
    };
    let mut attrs = BTreeMap::new();
    let mut total_bytes = 0usize;
    for key in names.split(|b| *b == 0).filter(|name| !name.is_empty()) {
        if is_privileged_attribute(key) {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                format!(
                    "cannot preserve privileged extended attribute: {}",
                    String::from_utf8_lossy(key)
                ),
            ));
        }
        let name = CString::new(key).map_err(|_| {
            io::Error::new(ErrorKind::InvalidData, "invalid extended attribute name")
        })?;
        let value =
            read_buffer(|ptr, len| unsafe { libc::fgetxattr(fd, name.as_ptr(), ptr, len) })?;
        total_bytes = total_bytes
            .checked_add(value.len())
            .filter(|n| *n <= MAX_METADATA_BYTES)
            .ok_or_else(|| {
                io::Error::new(
                    ErrorKind::InvalidData,
                    "file metadata exceeds preservation limit",
                )
            })?;
        attrs.insert(name, value);
    }
    Ok(Some(attrs))
}

fn apply_non_acl_updates(
    dst_fd: RawFd,
    remove_keys: &[&CString],
    non_acl_updates: &[(&CString, &Vec<u8>)],
) -> io::Result<()> {
    for key in remove_keys {
        checked(unsafe { libc::fremovexattr(dst_fd, key.as_ptr()) })?;
    }
    for (key, value) in non_acl_updates {
        checked(unsafe {
            libc::fsetxattr(dst_fd, key.as_ptr(), value.as_ptr().cast(), value.len(), 0)
        })?;
    }
    Ok(())
}

/// Preserves Linux extended attributes (`user.*`, etc.) and POSIX ACLs (`system.posix_acl_access`)
/// from `source` onto `destination` using open descriptors.
///
/// Precondition: the caller has already applied `source` permissions via
/// `destination.set_permissions(...)`. Because `user.*` xattr writes fail with `EACCES` on `0o400`
/// read-only inodes and `fchmod` updates `ACL_MASK`, non-ACL writes/removals run with temporary
/// owner-write permission when needed before restoring the target mode, and `system.posix_acl_access`
/// is applied last. Unprivileged boundaries: cross-owner `uid`/`gid`, `trusted.*`, `security.*`,
/// and cross-owner setuid/setgid (`0o6000`) require system privileges and are not forged.
pub(super) fn preserve(source: &File, destination: &File) -> Result<()> {
    let src_fd = source.as_raw_fd();
    let dst_fd = destination.as_raw_fd();
    let (expected, src_supported) = match read_attributes(src_fd)? {
        Some(attrs) => (attrs, true),
        None => (BTreeMap::new(), false),
    };

    let current = match read_attributes(dst_fd)? {
        Some(attrs) => attrs,
        None => {
            if expected.is_empty() {
                return Ok(());
            }
            bail!("destination filesystem does not support preserving extended attributes or ACLs");
        }
    };

    if current == expected {
        return Ok(());
    }

    let target_mode = (destination.metadata()?.mode() & 0o7777) as libc::mode_t;
    let acl_key = CString::new(ACL_ACCESS_KEY).expect("ACL key has no interior NUL");

    let remove_keys: Vec<&CString> = current
        .keys()
        .filter(|key| !expected.contains_key(*key))
        .collect();
    let non_acl_updates: Vec<(&CString, &Vec<u8>)> = expected
        .iter()
        .filter(|(key, val)| key.as_bytes() != ACL_ACCESS_KEY && current.get(*key) != Some(*val))
        .collect();

    if !remove_keys.is_empty() || !non_acl_updates.is_empty() {
        // Linux kernel `user_xattr_permission` rejects `fsetxattr`/`fremovexattr` with `EACCES`
        // when the inode lacks owner write bits (e.g. `0o400` read-only source files).
        let need_write_bit = target_mode & 0o200 == 0;
        if need_write_bit {
            checked(unsafe { libc::fchmod(dst_fd, target_mode | 0o200) })?;
        }
        let res = apply_non_acl_updates(dst_fd, &remove_keys, &non_acl_updates);
        if need_write_bit {
            let restore = checked(unsafe { libc::fchmod(dst_fd, target_mode) });
            res?;
            restore?;
        } else {
            res?;
        }
    }

    if let Some(acl_val) = expected.get(&acl_key) {
        checked(unsafe {
            libc::fsetxattr(
                dst_fd,
                acl_key.as_ptr(),
                acl_val.as_ptr().cast(),
                acl_val.len(),
                0,
            )
        })?;
    }

    let after_dst = read_attributes(dst_fd)?;
    ensure!(
        after_dst.as_ref() == Some(&expected),
        "destination extended attributes failed verification"
    );
    if src_supported {
        let after_src = read_attributes(src_fd)?;
        ensure!(
            after_src.as_ref() == Some(&expected),
            "source extended attributes changed during patch staging"
        );
    }
    ensure!(
        (destination.metadata()?.mode() & 0o7777) as libc::mode_t == target_mode,
        "destination permissions changed during extended attribute preservation"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::FromRawFd;
    use std::os::unix::fs::PermissionsExt;

    fn posix_acl_v2(
        user_perm: u16,
        extra_uid: u32,
        extra_perm: u16,
        group_perm: u16,
        mask_perm: u16,
        other_perm: u16,
    ) -> Vec<u8> {
        let mut buf = Vec::with_capacity(4 + 5 * 8);
        buf.extend_from_slice(&2_u32.to_ne_bytes());
        for (tag, perm, id) in [
            (0x01_u16, user_perm, u32::MAX),
            (0x02_u16, extra_perm, extra_uid),
            (0x04_u16, group_perm, u32::MAX),
            (0x10_u16, mask_perm, u32::MAX),
            (0x20_u16, other_perm, u32::MAX),
        ] {
            buf.extend_from_slice(&tag.to_ne_bytes());
            buf.extend_from_slice(&perm.to_ne_bytes());
            buf.extend_from_slice(&id.to_ne_bytes());
        }
        buf
    }

    #[test]
    fn privileged_xattrs_and_unsupported_errno_helpers() {
        assert!(is_privileged_attribute(b"security.capability"));
        assert!(is_privileged_attribute(b"security.ima"));
        assert!(is_privileged_attribute(b"security.evm"));
        assert!(!is_privileged_attribute(b"user.variant1.test"));
        assert!(!is_privileged_attribute(b"system.posix_acl_access"));

        assert!(is_xattr_unsupported(&io::Error::from_raw_os_error(
            libc::ENOTSUP
        )));
        assert!(is_xattr_unsupported(&io::Error::from_raw_os_error(
            libc::EOPNOTSUPP
        )));
        assert!(is_xattr_unsupported(&io::Error::from_raw_os_error(
            libc::ENOSYS
        )));
        assert!(!is_xattr_unsupported(&io::Error::from_raw_os_error(
            libc::EACCES
        )));
    }

    #[test]
    fn readonly_0400_and_empty_xattr_preserve_on_wronly_fd() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let src_path = dir.path().join("src");
        let dst_path = dir.path().join("dst");
        std::fs::write(&src_path, b"hello")?;
        let src = File::open(&src_path)?;
        let key_empty = c"user.variant1.empty";
        let key_utf8 = c"user.variant1.utf8";
        let utf8_val = "東京".as_bytes();
        // Need write permission before setting xattrs on source, then drop to 0o400.
        checked(unsafe {
            libc::fsetxattr(src.as_raw_fd(), key_empty.as_ptr(), std::ptr::null(), 0, 0)
        })?;
        checked(unsafe {
            libc::fsetxattr(
                src.as_raw_fd(),
                key_utf8.as_ptr(),
                utf8_val.as_ptr().cast(),
                utf8_val.len(),
                0,
            )
        })?;
        src.set_permissions(std::fs::Permissions::from_mode(0o400))?;

        let dst_name = CString::new(dst_path.to_str().unwrap())?;
        let dst_fd = unsafe {
            libc::open(
                dst_name.as_ptr(),
                libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY | libc::O_CLOEXEC,
                0o600,
            )
        };
        assert!(dst_fd >= 0);
        let dst = unsafe { File::from_raw_fd(dst_fd) };
        dst.set_permissions(src.metadata()?.permissions())?;
        preserve(&src, &dst)?;

        assert_eq!(dst.metadata()?.permissions().mode() & 0o7777, 0o400);
        let attrs = read_attributes(dst.as_raw_fd())?.unwrap();
        assert_eq!(attrs.get(key_empty).map(Vec::as_slice), Some(&[][..]));
        assert_eq!(attrs.get(key_utf8).map(Vec::as_slice), Some(utf8_val));
        Ok(())
    }

    #[test]
    fn parent_default_acl_is_stripped_when_source_has_no_acl() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let plain_src = dir.path().join("plain");
        let acl_dir = dir.path().join("with_default_acl");
        std::fs::write(&plain_src, b"plain")?;
        std::fs::create_dir(&acl_dir)?;

        let default_acl = posix_acl_v2(7, 65534, 4, 5, 5, 0);
        let acl_dir_fd = File::open(&acl_dir)?;
        checked(unsafe {
            libc::fsetxattr(
                acl_dir_fd.as_raw_fd(),
                c"system.posix_acl_default".as_ptr(),
                default_acl.as_ptr().cast(),
                default_acl.len(),
                0,
            )
        })?;

        let src = File::open(&plain_src)?;
        src.set_permissions(std::fs::Permissions::from_mode(0o640))?;
        assert!(read_attributes(src.as_raw_fd())?.unwrap().is_empty());

        let dst_path = acl_dir.join("staged");
        let dst_name = CString::new(dst_path.to_str().unwrap())?;
        let dst_fd = unsafe {
            libc::open(
                dst_name.as_ptr(),
                libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY | libc::O_CLOEXEC,
                0o600,
            )
        };
        assert!(dst_fd >= 0);
        let dst = unsafe { File::from_raw_fd(dst_fd) };
        assert!(
            read_attributes(dst.as_raw_fd())?
                .unwrap()
                .contains_key(c"system.posix_acl_access"),
            "destination inside default-ACL dir should inherit access ACL at O_CREAT time"
        );
        dst.set_permissions(src.metadata()?.permissions())?;
        preserve(&src, &dst)?;

        assert_eq!(dst.metadata()?.permissions().mode() & 0o7777, 0o640);
        assert!(read_attributes(dst.as_raw_fd())?.unwrap().is_empty());
        Ok(())
    }
}
