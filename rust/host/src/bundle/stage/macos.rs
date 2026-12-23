use anyhow::{ensure, Context, Result};
use std::{
    ffi::CString,
    fs::{File, Metadata, Permissions},
    io,
    os::{
        fd::AsRawFd,
        macos::fs::MetadataExt as MacMetadata,
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, PermissionsExt},
        },
    },
    path::Path,
};
use variant1_runtime::artifacts::files::Directory;

const MIN_CLONE_BYTES: u64 = 256 * 1024;
const CLONE_NOOWNERCOPY: u32 = 0x0002;
const CLONE_NOFOLLOW_ANY: u32 = 0x0008;

fn plain(file: &File, info: &Metadata) -> bool {
    if !info.is_file()
        || info.nlink() != 1
        || info.mode() & 0o7000 != 0
        || info.mode() & 0o400 == 0
        || info.st_flags() & !libc::UF_COMPRESSED != 0
    {
        return false;
    }
    let mut names = [0u8; 64];
    let size =
        unsafe { libc::flistxattr(file.as_raw_fd(), names.as_mut_ptr().cast(), names.len(), 0) };
    size == 0
        || (size > 0 && names.get(..size as usize) == Some(b"com.apple.provenance\0".as_slice()))
}

pub(super) fn try_clone(
    input: &File,
    source: &Metadata,
    to: &Path,
    executable: bool,
) -> Result<bool> {
    if source.len() < MIN_CLONE_BYTES || !plain(input, source) {
        return Ok(false);
    }
    let parent = Directory::open(to.parent().context("missing destination directory")?, false)?;
    let name = to.file_name().context("missing destination name")?;
    let destination = CString::new(parent.path.join(name).as_os_str().as_bytes())?;
    let status = unsafe {
        libc::fclonefileat(
            input.as_raw_fd(),
            libc::AT_FDCWD,
            destination.as_ptr(),
            CLONE_NOOWNERCOPY | CLONE_NOFOLLOW_ANY,
        )
    };
    if status != 0 {
        let error = io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(
                libc::EXDEV
                | libc::ENOTSUP
                | libc::EOPNOTSUPP
                | libc::ENOSYS
                | libc::EINVAL
                | libc::EPERM
                | libc::EACCES,
            ) => Ok(false),
            _ => Err(error.into()),
        };
    }

    let output = parent.read(name)?;
    let copy = output.metadata()?;
    ensure!(
        plain(&output, &copy)
            && copy.len() == source.len()
            && copy.uid() == unsafe { libc::geteuid() }
            && copy.dev() == source.dev()
            && copy.ino() != source.ino(),
        "invalid staged component"
    );
    output.set_permissions(Permissions::from_mode(if executable {
        0o700
    } else {
        0o600
    }))?;
    output.sync_all()?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    const MIB: usize = 1024 * 1024;

    #[test]
    fn staging_keeps_data_independent_and_permissions_private() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().canonicalize()?;
        let src = dir.join("source");
        for (mode, expected) in [(0o755, 0o700), (0o644, 0o600)] {
            let dst = dir.join(format!("output {mode} Ω"));
            fs::write(&src, vec![67; MIB])?;
            fs::set_permissions(&src, Permissions::from_mode(mode))?;
            assert_eq!(super::super::copy(&src, &dst, MIB as u64)?, MIB as u64);
            assert_eq!(fs::read(&src)?, fs::read(&dst)?);
            assert_ne!(src.metadata()?.ino(), dst.metadata()?.ino());
            assert_eq!(src.metadata()?.mode() & 0o7777, mode);
            assert_eq!(dst.metadata()?.mode() & 0o7777, expected);
            fs::write(&dst, b"private change")?;
            assert_eq!(fs::read(&src)?, vec![67; MIB]);
        }
        Ok(())
    }

    #[test]
    fn staging_preserves_limit_and_exclusive_creation() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().canonicalize()?;
        let src = dir.join("input");
        let occupied = dir.join("occupied");
        let link = dir.join("link");
        let missing = dir.join("absent");
        fs::write(&src, vec![18; MIB])?;
        fs::write(&occupied, b"occupied")?;
        symlink(&occupied, &link)?;
        let original = occupied.metadata()?.ino();
        let redirected = dir.join("via symlink");
        symlink(&dir, &redirected)?;
        assert!(super::super::copy(&src, &redirected.join("absent"), MIB as u64).is_err());
        assert!(super::super::copy(&src, &missing, MIB as u64 - 1).is_err());
        assert!(!missing.exists());
        for path in [&occupied, &link] {
            assert!(super::super::copy(&src, path, MIB as u64).is_err());
            assert_eq!(occupied.metadata()?.ino(), original);
            assert_eq!(fs::read(&occupied)?, b"occupied");
            assert!(link.is_symlink());
        }
        Ok(())
    }

    #[test]
    fn staging_copies_bytes_only_when_input_has_extra_attributes() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().canonicalize()?;
        let src = dir.join("source");
        let dst = dir.join("output");
        fs::write(&src, vec![7; MIB])?;
        let input = File::options().read(true).write(true).open(&src)?;
        let marker = b"local-only";
        let name = c"com.variant1.stage-test";
        let ret = unsafe {
            libc::fsetxattr(
                input.as_raw_fd(),
                name.as_ptr(),
                marker.as_ptr().cast(),
                marker.len(),
                0,
                0,
            )
        };
        if ret != 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ENOTSUP) {
                return Ok(());
            }
            return Err(err.into());
        }
        assert!(!try_clone(&input, &input.metadata()?, &dst, false)?);
        assert!(!dst.exists());
        super::super::copy(&src, &dst, MIB as u64)?;
        assert_eq!(fs::read(&src)?, fs::read(&dst)?);
        let output = File::open(&dst)?;
        assert!(plain(&output, &output.metadata()?));
        assert!(!plain(&input, &input.metadata()?));
        Ok(())
    }

    #[test]
    fn staging_uses_open_input_and_falls_back_for_hard_links() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().canonicalize()?;
        let path = dir.join("input");
        let saved = dir.join("saved");
        let out = dir.join("output");
        fs::write(&path, b"short")?;
        let short = File::open(&path)?;
        assert!(!try_clone(&short, &short.metadata()?, &out, false)?);
        assert!(!out.exists());
        fs::write(&path, vec![81; MIB])?;
        let input = File::open(&path)?;
        fs::rename(&path, &saved)?;
        fs::write(&path, b"replacement")?;
        if try_clone(&input, &input.metadata()?, &out, false)? {
            assert_eq!(fs::read(&out)?, vec![81; MIB]);
            fs::remove_file(&out)?;
        }
        fs::hard_link(&saved, dir.join("another name"))?;
        assert!(!try_clone(&input, &input.metadata()?, &out, false)?);
        assert!(!out.exists());
        assert_eq!(super::super::copy(&saved, &out, MIB as u64)?, MIB as u64);
        assert_eq!(fs::read(&out)?, fs::read(&saved)?);
        Ok(())
    }
}
