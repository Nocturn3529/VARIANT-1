use crate::artifacts::files::{Directory, Stage};
use anyhow::{ensure, Result};
use std::io::Write;
use std::path::Path;
use std::sync::Arc;

#[cfg(test)]
mod tests;

pub(crate) struct Scratch {
    dir: Directory,
    #[cfg(windows)]
    handle: std::fs::File,
}

#[cfg(windows)]
fn identity(file: &std::fs::File) -> Result<(u32, u32, u32)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_REPARSE_POINT,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    ensure!(
        unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } != 0
            && info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)
                == FILE_ATTRIBUTE_DIRECTORY,
        "invalid kernel scratch directory"
    );
    Ok((
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
    ))
}

impl Scratch {
    pub(crate) fn pin(dir: Directory) -> Result<Self> {
        #[cfg(windows)]
        let handle = {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            };
            let file = std::fs::File::options()
                .access_mode(0)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(&dir.path)?;
            identity(&file)?;
            file
        };
        Ok(Self {
            dir,
            #[cfg(windows)]
            handle,
        })
    }

    pub(in crate::kernel) fn check(&self) -> Result<()> {
        let current = Directory::open(&self.dir.path, false)?;
        #[cfg(unix)]
        let same = {
            use std::os::unix::fs::MetadataExt;
            let held = self.dir.fd.metadata()?;
            let found = current.fd.metadata()?;
            held.dev() == found.dev() && held.ino() == found.ino()
        };
        #[cfg(windows)]
        let same = identity(&self.handle)? == identity(&Self::pin(current)?.handle)?;
        ensure!(same, "kernel scratch directory changed");
        Ok(())
    }

    pub(in crate::kernel) fn generation(self: &Arc<Self>) -> Result<Generation> {
        self.allocate("worker")
    }

    pub(crate) fn mutation(self: &Arc<Self>) -> Result<Generation> {
        self.allocate("mutation")
    }

    fn allocate(self: &Arc<Self>, purpose: &str) -> Result<Generation> {
        self.check()?;
        let id = u128::from_ne_bytes(super::random::<16>()?);
        let name = format!("{purpose}-{id:032x}");
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let child = std::ffi::CString::new(name.as_bytes())?;
            if unsafe { libc::mkdirat(self.dir.fd.as_raw_fd(), child.as_ptr(), 0o700) } != 0 {
                return Err(std::io::Error::last_os_error().into());
            }
        }
        #[cfg(windows)]
        std::fs::create_dir(self.dir.path.join(&name))?;
        let private = Self::pin(self.dir.child(&name, false)?)?;
        let generation = Generation {
            root: self.clone(),
            private,
        };
        generation.check()?;
        Ok(generation)
    }
}

pub(crate) struct Generation {
    root: Arc<Scratch>,
    private: Scratch,
}

impl Generation {
    pub(crate) fn remove(&self) -> std::io::Result<()> {
        self.check().map_err(std::io::Error::other)?;
        std::fs::remove_dir_all(self.path())
    }

    pub(crate) fn path(&self) -> &Path {
        &self.private.dir.path
    }

    pub(crate) fn check(&self) -> Result<()> {
        self.root.check()?;
        self.private.check()
    }

    pub(crate) fn publish(&self, name: &str, bytes: &[u8]) -> Result<()> {
        self.check()?;
        let dir = &self.private.dir;
        let mut stage = Stage::new(dir)?;
        stage.writer().write_all(bytes)?;
        stage.publish(dir, name.as_ref(), false)
    }
}

impl Drop for Generation {
    fn drop(&mut self) {
        let _ = self.remove();
    }
}
