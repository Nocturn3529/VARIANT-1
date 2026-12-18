use std::{fs::File, io, ops::Deref};

#[must_use]
#[derive(Debug)]
pub struct FileLock(File);

impl FileLock {
    pub fn acquire(file: File) -> io::Result<Self> {
        file.try_lock()?;
        Ok(Self(file))
    }
}

impl Deref for FileLock {
    type Target = File;

    fn deref(&self) -> &File {
        &self.0
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_does_not_depend_on_inherited_descriptors_closing() -> io::Result<()> {
        let path = tempfile::NamedTempFile::new()?;
        let owner = FileLock::acquire(path.reopen()?)?;
        let duplicate = owner.try_clone()?;
        assert_eq!(
            FileLock::acquire(path.reopen()?).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        drop(owner);
        let successor = FileLock::acquire(path.reopen()?)?;
        drop(duplicate);
        assert_eq!(
            FileLock::acquire(path.reopen()?).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        drop(successor);
        let _replacement = FileLock::acquire(path.reopen()?)?;
        Ok(())
    }
}
