use super::*;
use rustix::fs::{AtFlags, Mode, OFlags, linkat, mkdirat, openat, renameat, unlinkat};
use std::{ffi::OsStr, fs::File, io::Write, os::unix::fs::MetadataExt};

struct Temporary {
    dir: File,
    name: String,
    file: File,
    node: disk::Node,
}

impl Temporary {
    fn new(dir: File, name: String, mode: Mode) -> Check<Self> {
        let fd = openat(
            &dir,
            name.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            mode,
        )
        .map_err(|_| "Git is busy or the project is read-only. Check and refresh.")?;
        let file = File::from(fd);
        let node = disk::Node::of(&file.metadata().map_err(|_| UNKNOWN)?);
        Ok(Self {
            dir,
            name,
            file,
            node,
        })
    }

    fn write(&mut self, bytes: &[u8]) -> Check<()> {
        self.file
            .write_all(bytes)
            .and_then(|()| self.file.sync_all())
            .map_err(|_| MANUAL)?;
        self.check()
    }

    fn check(&self) -> Check<()> {
        if !self.node.matches(&self.dir, OsStr::new(&self.name)) {
            return Err(CHANGED);
        }
        Ok(())
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        if self.check().is_ok() {
            let _ = unlinkat(&self.dir, self.name.as_str(), AtFlags::empty());
        }
    }
}

fn private(dir: &File) -> Check<()> {
    let meta = dir.metadata().map_err(|_| MANUAL)?;
    if meta.mode() & 0o022 != 0 || meta.uid() != rustix::process::geteuid().as_raw() {
        return Err(MANUAL);
    }
    Ok(())
}

// Never hand a project-controlled object directory to a Git writer. Publish
// an immutable, complete loose object without replacing an existing object.
pub(super) fn object(objects: &Path, oid: &str, data: &[u8]) -> Check<()> {
    let (store, _) = disk::folder(objects, Path::new("")).map_err(|_| MANUAL)?;
    private(&store)?;
    if let Err(e) = mkdirat(&store, &oid[..2], Mode::from_raw_mode(0o755))
        && e != rustix::io::Errno::EXIST
    {
        return Err(MANUAL);
    }
    let dir = File::from(
        openat(
            &store,
            &oid[..2],
            OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::RDONLY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|_| MANUAL)?,
    );
    private(&dir)?;
    let mut file = Temporary::new(
        dir,
        format!("tmp_obj_{}", uuid::Uuid::new_v4().simple()),
        Mode::from_raw_mode(0o444),
    )?;
    file.write(data)?;
    match linkat(
        &file.dir,
        file.name.as_str(),
        &file.dir,
        &oid[2..],
        AtFlags::empty(),
    ) {
        Ok(()) => Ok(()),
        Err(rustix::io::Errno::EXIST) => {
            let path = Path::new(&oid[..2]).join(&oid[2..]);
            disk::read_regular(objects, &path, (2 * MAX_PATCH) as u64).map_err(|_| MANUAL)?;
            Ok(())
        }
        _ => Err(MANUAL),
    }
}

pub(super) struct Lock(Temporary);
impl Lock {
    pub(super) fn acquire(root: &Path, expected: &Stamp) -> Check<Self> {
        let (admin, _) = disk::folder(root, Path::new(".git")).map_err(|_| MANUAL)?;
        private(&admin)?;
        if Source::read(root)?.stamp != *expected {
            return Err(CHANGED);
        }
        let lock = Self(Temporary::new(
            admin,
            "index.lock".into(),
            Mode::from_raw_mode(0o600),
        )?);
        lock.check(root, expected)?;
        Ok(lock)
    }
    pub(super) fn check(&self, root: &Path, expected: &Stamp) -> Check<()> {
        if Source::read_index(root, true)?.stamp != *expected
            || !self.0.node.matches(
                &disk::folder(root, Path::new(".git"))
                    .map_err(|_| CHANGED)?
                    .0,
                OsStr::new("index.lock"),
            )
        {
            return Err(CHANGED);
        }
        self.0.check()
    }
    pub(super) fn commit(
        mut self,
        root: &Path,
        expected: &Stamp,
        data: &[u8],
        verify: impl Fn() -> Check<()>,
    ) -> Check<()> {
        self.0.write(data)?;
        self.check(root, expected)?;
        verify()?;
        renameat(&self.0.dir, "index.lock", &self.0.dir, "index").map_err(|_| UNKNOWN)?;
        if !self.0.node.matches(&self.0.dir, OsStr::new("index")) {
            return Err(UNKNOWN);
        }
        Ok(())
    }
}
