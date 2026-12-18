use anyhow::{ensure, Context, Result};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io;
use std::path::{Component, Path, PathBuf};

#[cfg(windows)]
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
#[cfg(unix)]
use std::{
    ffi::CString,
    os::fd::{AsRawFd, FromRawFd},
    os::unix::ffi::OsStrExt,
};

pub struct Directory {
    pub path: PathBuf,
    #[cfg(unix)]
    pub(crate) fd: File,
}

#[cfg(unix)]
fn checked(code: libc::c_int) -> io::Result<libc::c_int> {
    if code == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(code)
    }
}

pub(crate) fn regular_or_missing(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            #[cfg(windows)]
            ensure!(
                meta.file_attributes() & 0x400 == 0,
                "artifact path is a reparse point"
            );
            ensure!(meta.is_file(), "artifact path is not a regular file");
            Ok(true)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn check_name(name: &OsStr) -> Result<()> {
    ensure!(
        Path::new(name).file_name() == Some(name) && !name.as_encoded_bytes().contains(&0),
        "expected a single artifact path component"
    );
    #[cfg(windows)]
    ensure!(
        !name.as_encoded_bytes().contains(&b':') && !name.to_string_lossy().ends_with([' ', '.']),
        "invalid Windows artifact path component"
    );
    Ok(())
}

impl Directory {
    #[cfg(unix)]
    pub fn metadata(&self) -> io::Result<fs::Metadata> {
        self.fd.metadata()
    }

    #[cfg(unix)]
    pub fn same_directory(&self, other: &Self) -> Result<bool> {
        use std::os::unix::fs::MetadataExt;
        let a = self.fd.metadata()?;
        let b = other.fd.metadata()?;
        Ok((a.dev(), a.ino()) == (b.dev(), b.ino()))
    }

    pub fn open(path: &Path, create: bool) -> Result<Self> {
        let path = std::path::absolute(path)?;
        #[cfg(target_os = "macos")]
        let path = ["/tmp", "/var", "/etc"]
            .iter()
            .find_map(|alias| {
                path.strip_prefix(alias)
                    .ok()
                    .map(|tail| Path::new("/private").join(&alias[1..]).join(tail))
            })
            .unwrap_or(path);
        let base = path
            .ancestors()
            .last()
            .context("missing artifact directory")?;
        let mut dir = Self {
            path: base.to_owned(),
            #[cfg(unix)]
            fd: File::open(base)?,
        };
        for part in path.components() {
            match part {
                Component::Normal(name) => dir = dir.child(name, create)?,
                Component::ParentDir => anyhow::bail!("parent traversal in artifact path"),
                _ => (),
            }
        }
        Ok(dir)
    }

    pub fn child(&self, name: impl AsRef<OsStr>, create: bool) -> Result<Self> {
        let name = name.as_ref();
        check_name(name)?;
        let path = self.path.join(name);
        #[cfg(unix)]
        {
            let name = CString::new(name.as_bytes())?;
            if create {
                let result =
                    checked(unsafe { libc::mkdirat(self.fd.as_raw_fd(), name.as_ptr(), 0o700) });
                if let Err(e) = result {
                    if e.kind() != io::ErrorKind::AlreadyExists {
                        return Err(e.into());
                    }
                }
            }
            let fd = self.open_at(&name, libc::O_RDONLY | libc::O_DIRECTORY)?;
            Ok(Self { path, fd })
        }
        #[cfg(windows)]
        {
            if create {
                if let Err(e) = fs::create_dir(&path) {
                    if e.kind() != io::ErrorKind::AlreadyExists {
                        return Err(e.into());
                    }
                }
            }
            let meta = fs::symlink_metadata(&path)?;
            ensure!(
                meta.is_dir() && meta.file_attributes() & 0x400 == 0,
                "unsafe artifact directory"
            );
            Ok(Self { path })
        }
    }

    #[cfg(unix)]
    fn open_at(&self, name: &CString, flags: libc::c_int) -> io::Result<File> {
        let fd = checked(unsafe {
            libc::openat(
                self.fd.as_raw_fd(),
                name.as_ptr(),
                flags | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                0o600 as libc::c_int,
            )
        })?;
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    pub fn read(&self, name: impl AsRef<OsStr>) -> Result<File> {
        let name = name.as_ref();
        check_name(name)?;
        #[cfg(unix)]
        let file = self.open_at(
            &CString::new(name.as_bytes())?,
            libc::O_RDONLY | libc::O_NONBLOCK,
        )?;
        #[cfg(windows)]
        let file = File::options()
            .read(true)
            .custom_flags(0x0020_0000)
            .open(self.path.join(name))?;
        let meta = file.metadata()?;
        #[cfg(windows)]
        ensure!(
            meta.file_attributes() & 0x400 == 0,
            "artifact path is a reparse point"
        );
        ensure!(meta.is_file(), "artifact must be a regular file");
        Ok(file)
    }
}

#[cfg(unix)]
pub struct Stage<'a> {
    source: &'a Directory,
    name: CString,
    file: File,
    remove: bool,
}

#[cfg(unix)]
impl<'a> Stage<'a> {
    pub fn new(source: &'a Directory) -> Result<Self> {
        let mut bytes = [0_u8; 16];
        getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("artifact staging failed: {e}"))?;
        let name = CString::new(format!(
            ".variant1-artifact-{:032x}",
            u128::from_ne_bytes(bytes)
        ))?;
        let file = source.open_at(&name, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL)?;
        Ok(Self {
            source,
            name,
            file,
            remove: true,
        })
    }

    pub fn writer(&mut self) -> &mut File {
        &mut self.file
    }

    pub fn publish(mut self, dir: &Directory, name: &OsStr, overwrite: bool) -> Result<()> {
        check_name(name)?;
        self.file.sync_all()?;
        let target = CString::new(name.as_bytes())?;
        let source_fd = self.source.fd.as_raw_fd();
        let dest_fd = dir.fd.as_raw_fd();
        if overwrite {
            checked(unsafe {
                libc::renameat(source_fd, self.name.as_ptr(), dest_fd, target.as_ptr())
            })?;
            self.remove = false;
        } else {
            checked(unsafe {
                libc::linkat(source_fd, self.name.as_ptr(), dest_fd, target.as_ptr(), 0)
            })?;
        }
        dir.fd.sync_all()?;
        Ok(())
    }
}

#[cfg(unix)]
impl Drop for Stage<'_> {
    fn drop(&mut self) {
        if self.remove {
            unsafe {
                libc::unlinkat(self.source.fd.as_raw_fd(), self.name.as_ptr(), 0);
            }
        }
    }
}

#[cfg(windows)]
pub struct Stage(tempfile::NamedTempFile);

#[cfg(windows)]
impl Stage {
    pub fn new(dir: &Directory) -> Result<Self> {
        Ok(Self(
            tempfile::Builder::new()
                .prefix(".variant1-artifact-")
                .tempfile_in(dir.path.canonicalize()?)?,
        ))
    }

    pub fn writer(&mut self) -> &mut File {
        self.0.as_file_mut()
    }

    pub fn publish(self, dir: &Directory, name: &OsStr, overwrite: bool) -> Result<()> {
        check_name(name)?;
        self.0.as_file().sync_all()?;
        let target = dir.path.canonicalize()?.join(name);
        if overwrite {
            self.0.persist(target)?;
        } else {
            self.0.persist_noclobber(target)?;
        }
        Ok(())
    }
}
