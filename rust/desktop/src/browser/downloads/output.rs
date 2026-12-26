use rustix::fs::{
    AtFlags, FileType, Mode, OFlags, RenameFlags, fchmod, mkdirat, open, openat, renameat_with,
    statat, unlinkat,
};
use std::{
    fs::File,
    io::{Error, Result},
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
};
use uuid::Uuid;

pub(super) const MAX_BYTES: u64 = 256 * 1024 * 1024;
const PART: &str = "part";

pub(super) fn valid_name(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('.')
        && value.len() <= 240
        && value.trim() == value
        && !value.chars().any(|c| {
            c.is_control()
                || matches!(c, '/' | '\\' | ':' |
           '\u{00ad}' | '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' |
           '\u{2060}'..='\u{206f}' | '\u{feff}')
        })
}

fn changed() -> Error {
    Error::other("The download or its destination changed.")
}

fn folder(path: &Path, protected: &[File]) -> Result<File> {
    let mut components = path.components();
    if components.next() != Some(Component::RootDir) {
        return Err(changed());
    }
    let flags = OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::RDONLY;
    let mut fd = File::from(open("/", flags, Mode::empty())?);
    for part in components {
        let Component::Normal(name) = part else {
            return Err(changed());
        };
        let lower = name.to_str().ok_or_else(changed)?.to_ascii_lowercase();
        if lower.ends_with(".app")
            || lower.starts_with(".variant1-save-")
            || lower.starts_with(".variant1-stage-")
        {
            return Err(changed());
        }
        fd = openat(&fd, name, flags, Mode::empty())?.into();
        for excluded in protected {
            if same(&fd, excluded)? {
                return Err(changed());
            }
        }
    }
    Ok(fd)
}

fn same(a: &File, b: &File) -> Result<bool> {
    let a = a.metadata()?;
    let b = b.metadata()?;
    Ok((a.dev(), a.ino()) == (b.dev(), b.ino()))
}

pub(super) struct Output {
    protected: [File; 2],
    published: bool,
    parent: File,
    directory: File,
    name: String,
    staging: String,
    path: PathBuf,
}

impl Output {
    pub(super) fn prepare(destination: &Path, profile: &Path) -> Result<Self> {
        let executable = std::env::current_exe()?;
        let app = executable
            .ancestors()
            .find(|p| {
                p.extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
            })
            .or_else(|| executable.parent())
            .ok_or_else(changed)?;
        Self::reserve(destination, profile, app)
    }

    pub(super) fn reserve(destination: &Path, profile: &Path, app: &Path) -> Result<Self> {
        let protected = [File::open(profile)?, File::open(app)?];
        let base = destination.parent().ok_or_else(changed)?;
        let name = destination
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| valid_name(s))
            .ok_or_else(changed)?;
        if base.join(name).as_os_str() != destination.as_os_str() {
            return Err(changed());
        }
        let parent = folder(base, &protected)?;
        if !matches!(
            statat(&parent, name, AtFlags::SYMLINK_NOFOLLOW),
            Err(rustix::io::Errno::NOENT)
        ) {
            return Err(changed());
        }
        let staging = format!(".variant1-save-{}", Uuid::new_v4());
        mkdirat(&parent, &staging, Mode::RWXU)?;
        let dir = openat(
            &parent,
            &staging,
            OFlags::DIRECTORY | OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::empty(),
        )?;
        let path = base.join(&staging).join(PART);
        let out = Self {
            protected,
            published: false,
            parent,
            directory: dir.into(),
            name: name.into(),
            staging,
            path,
        };
        if out.directory.metadata()?.mode() & 0o077 != 0 || !out.current()? {
            return Err(changed());
        }
        Ok(out)
    }

    fn current(&self) -> Result<bool> {
        let path = self.path.parent().ok_or_else(changed)?;
        let current = statat(&self.parent, &self.staging, AtFlags::SYMLINK_NOFOLLOW)?;
        let directory = self.directory.metadata()?;
        Ok(same(
            &self.parent,
            &folder(path.parent().ok_or_else(changed)?, &self.protected)?,
        )? && current.st_dev as u64 == directory.dev()
            && current.st_ino == directory.ino())
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn within_limit(&self) -> bool {
        match statat(&self.directory, PART, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(s) => {
                FileType::from_raw_mode(s.st_mode) == FileType::RegularFile
                    && s.st_nlink == 1
                    && (0..=MAX_BYTES as i64).contains(&s.st_size)
            }
            Err(rustix::io::Errno::NOENT) => true,
            Err(_) => false,
        }
    }

    pub(super) fn finish(mut self) -> Result<u64> {
        if !self.current()? || !self.within_limit() {
            return Err(changed());
        }
        let data = File::from(openat(
            &self.directory,
            PART,
            OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::RDONLY,
            Mode::empty(),
        )?);
        let info = data.metadata()?;
        if !info.is_file() || info.nlink() != 1 || info.len() > MAX_BYTES {
            return Err(changed());
        }
        fchmod(&data, Mode::RUSR | Mode::WUSR)?;
        let s = statat(&self.directory, PART, AtFlags::SYMLINK_NOFOLLOW)?;
        if s.st_dev as u64 != info.dev()
            || s.st_ino != info.ino()
            || s.st_nlink != 1
            || s.st_size as u64 != info.len()
        {
            return Err(changed());
        }
        renameat_with(
            &self.directory,
            PART,
            &self.parent,
            &self.name,
            RenameFlags::NOREPLACE,
        )?;
        self.published = true;
        Ok(info.len())
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        if !self.published {
            let _ = unlinkat(&self.directory, PART, AtFlags::empty());
        }
        if let Ok(info) = self.directory.metadata()
            && let Ok(s) = statat(&self.parent, &self.staging, AtFlags::SYMLINK_NOFOLLOW)
            && s.st_dev as u64 == info.dev()
            && s.st_ino == info.ino()
        {
            let _ = unlinkat(&self.parent, &self.staging, AtFlags::REMOVEDIR);
        }
    }
}
