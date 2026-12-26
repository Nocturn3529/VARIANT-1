use super::text::{LIMIT, Text};
use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, open, openat, renameat, statat, unlinkat};
use std::{
    ffi::OsStr,
    fs::{File, Metadata},
    io::{self, Error, Read, Result, Seek, Write},
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
};
use uuid::Uuid;

#[cfg(target_os = "macos")]
pub(super) mod rename;

const ROW_LIMIT: usize = 4096;
const CONFLICT: &str = "The file or its folder changed on disk. Your draft is still here.";
const INVALID: &str = "Choose a regular file inside this project.";

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Node(u64, u64);

impl Node {
    pub(super) fn child(self, inode: u64) -> Self {
        Self(self.0, inode)
    }

    pub(super) fn of(file: &Metadata) -> Self {
        Self(file.dev(), file.ino())
    }

    pub(super) fn matches(self, parent: &File, name: &OsStr) -> bool {
        statat(parent, name, AtFlags::SYMLINK_NOFOLLOW).is_ok_and(|s| {
            i128::from(s.st_dev) == i128::from(self.0) && i128::from(s.st_ino) == i128::from(self.1)
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Location {
    pub root: Node,
    pub(super) parent: Node,
}

#[derive(Debug)]
pub(crate) struct Entry {
    pub name: String,
    pub folder: bool,
    pub(super) inode: u64,
}

#[derive(Debug)]
pub(crate) struct Listing {
    pub path: PathBuf,
    pub entries: Vec<Entry>,
    pub omitted: bool,
    pub(super) location: Location,
}

fn safe_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains('/') &&
        !name.chars().any(|c| c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{2028}' | '\u{2029}'))
}

fn through(mut directory: File, path: &Path) -> Result<File> {
    for component in path.components() {
        let Component::Normal(name) = component else {
            return Err(Error::other(INVALID));
        };
        if !name.to_str().is_some_and(safe_name) {
            return Err(Error::other(INVALID));
        }
        directory = File::from(openat(&directory, name, dir_flags(), Mode::empty())?);
    }
    Ok(directory)
}

fn dir_flags() -> OFlags {
    OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::RDONLY | OFlags::CLOEXEC
}

pub(super) fn folder(root: &Path, path: &Path) -> Result<(File, Location)> {
    let relative = root
        .strip_prefix("/")
        .map_err(|_| Error::other("Choose an absolute project folder."))?;
    let base = through(File::from(open("/", dir_flags(), Mode::empty())?), relative)?;
    let root = Node::of(&base.metadata()?);
    let dir = through(base, path)?;
    let parent = Node::of(&dir.metadata()?);
    Ok((dir, Location { root, parent }))
}

pub(super) fn list(root: &Path, path: &Path, expected: Option<Node>) -> Result<Listing> {
    let (dir, location) = folder(root, path)?;
    if expected.is_some_and(|id| id != location.root) {
        return Err(Error::other(
            "The project folder was replaced. Reopen the project.",
        ));
    }
    let mut entries = Vec::new();
    let mut omitted = false;
    for item in Dir::read_from(&dir)? {
        let item = item?;
        let name = item.file_name();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        let Ok(name) = name.to_str() else {
            omitted = true;
            continue;
        };
        if !safe_name(name) || entries.len() >= ROW_LIMIT {
            omitted = true;
            if entries.len() >= ROW_LIMIT {
                break;
            }
            continue;
        }
        let folder = match item.file_type() {
            FileType::RegularFile => false,
            FileType::Directory => true,
            _ => {
                omitted = true;
                continue;
            }
        };
        entries.push(Entry {
            name: name.to_owned(),
            folder,
            inode: item.ino(),
        });
    }
    entries.sort_by_cached_key(|v| (!v.folder, v.name.to_lowercase()));
    if folder(root, path)?.1 != location {
        return Err(Error::other("The folder changed. Refresh the file list."));
    }
    Ok(Listing {
        path: path.to_owned(),
        entries,
        omitted,
        location,
    })
}

#[derive(Clone, Debug, PartialEq)]
struct Version {
    node: Node,
    bytes: u64,
    changed: (i64, i64),
    modified: (i64, i64),
    permissions: (u32, u32, u32),
}

impl Version {
    fn check(file: &File) -> Result<Self> {
        let stat = file.metadata()?;
        if !stat.is_file() || stat.nlink() != 1 || stat.mode() & 0o6000 != 0 {
            return Err(Error::other(
                "Hard-linked files and files with privileged permissions cannot be edited here.",
            ));
        }
        if stat.len() > LIMIT as u64 {
            return Err(Error::other("Open a text file no larger than 512 KiB."));
        }
        Ok(Self {
            node: Node::of(&stat),
            bytes: stat.len(),
            changed: (stat.ctime(), stat.ctime_nsec()),
            modified: (stat.mtime(), stat.mtime_nsec()),
            permissions: (stat.uid(), stat.gid(), stat.mode()),
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Snapshot {
    pub text: Text,
    version: Version,
    pub location: Location,
}

impl Snapshot {
    #[cfg(target_os = "macos")]
    pub(super) fn same_file(&self, other: &Self) -> bool {
        self.version.node == other.version.node
    }
    #[cfg(target_os = "macos")]
    pub(super) fn git_mode(&self) -> &'static str {
        if self.version.permissions.2 & 0o100 != 0 {
            "100755"
        } else {
            "100644"
        }
    }
    pub(super) fn is_entry(&self, location: Location, inode: u64) -> bool {
        self.location == location && self.version.node.1 == inode
    }

    pub(super) fn update_listing(&self, listing: &mut Listing, path: &Path, prior: &Self) {
        if listing.location == prior.location
            && let Some(entry) = listing.entries.iter_mut().find(|e| {
                !e.folder && e.inode == prior.version.node.1 && listing.path.join(&e.name) == path
            })
        {
            entry.inode = self.version.node.1;
        }
    }
}

impl Location {
    pub(super) fn selected(
        self,
        root: &Path,
        path: &Path,
        limit: u64,
        inode: u64,
    ) -> Result<Vec<u8>> {
        if identity(root)? != self.root {
            return Err(Error::other(CONFLICT));
        }
        read_bound(root, path, limit, |parent, leaf| {
            parent == (self.parent.0, self.parent.1) && leaf.1 == inode
        })
    }
}

fn read(file: &mut File, location: Location) -> Result<Snapshot> {
    let version = Version::check(file)?;
    let mut bytes = Vec::with_capacity(version.bytes as usize);
    file.rewind()?;
    file.take(LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != version.bytes || Version::check(file)? != version {
        return Err(Error::other(CONFLICT));
    }
    Ok(Snapshot {
        text: Text::decode(bytes)?,
        version,
        location,
    })
}

fn leaf(path: &Path) -> Result<(&Path, &OsStr)> {
    let Some(name) = path
        .file_name()
        .filter(|v| v.to_str().is_some_and(safe_name))
    else {
        return Err(Error::other(INVALID));
    };
    Ok((path.parent().ok_or_else(|| Error::other(INVALID))?, name))
}

fn access(dir: &File, name: &OsStr, flags: OFlags) -> Result<File> {
    let stat = statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return Err(Error::other(INVALID));
    }
    let file = File::from(openat(
        dir,
        name,
        flags | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOFOLLOW,
        Mode::empty(),
    )?);
    if !Node::of(&file.metadata()?).matches(dir, name) {
        return Err(Error::other(CONFLICT));
    }
    Ok(file)
}

pub(super) fn identity(root: &Path) -> Result<Node> {
    Ok(folder(root, Path::new(""))?.1.root)
}

pub(super) fn read_regular(root: &Path, path: &Path, limit: u64) -> Result<Vec<u8>> {
    read_bound(root, path, limit, |_, _| true)
}

pub(crate) fn read_bound(
    root: &Path,
    path: &Path,
    limit: u64,
    matches: impl FnOnce((u64, u64), (u64, u64)) -> bool,
) -> Result<Vec<u8>> {
    let (parent, name) = leaf(path)?;
    let (dir, location) = folder(root, parent)?;
    let mut file = access(&dir, name, OFlags::RDONLY)?;
    let before = file.metadata()?;
    if !matches(
        (location.parent.0, location.parent.1),
        (before.dev(), before.ino()),
    ) {
        return Err(Error::other(CONFLICT));
    }
    if before.len() > limit || before.nlink() != 1 || !before.is_file() {
        return Err(Error::other(INVALID));
    }
    let mut buf = Vec::with_capacity(before.len() as usize);
    Read::by_ref(&mut file)
        .take(limit + 1)
        .read_to_end(&mut buf)?;
    let after = file.metadata()?;
    if buf.len() as u64 != before.len()
        || before.len() != after.len()
        || (before.ctime(), before.ctime_nsec()) != (after.ctime(), after.ctime_nsec())
        || !Node::of(&after).matches(&dir, name)
        || folder(root, parent)?.1 != location
    {
        return Err(Error::other(CONFLICT));
    }
    Ok(buf)
}

pub(super) fn load(root: &Path, path: &Path, expected: Location) -> Result<Snapshot> {
    let (parent, name) = leaf(path)?;
    let (dir, location) = folder(root, parent)?;
    if location != expected {
        return Err(Error::other(CONFLICT));
    }
    let mut file = access(&dir, name, OFlags::RDONLY)?;
    let snapshot = read(&mut file, location)?;
    if folder(root, parent)?.1 != location || !snapshot.version.node.matches(&dir, name) {
        return Err(Error::other(CONFLICT));
    }
    Ok(snapshot)
}

struct Stage<'a> {
    dir: &'a File,
    name: String,
    node: Node,
    file: File,
}

impl<'a> Stage<'a> {
    fn create(dir: &'a File) -> Result<Self> {
        let name = format!(".variant1-{}.tmp", Uuid::new_v4());
        let file = File::from(openat(
            dir,
            name.as_str(),
            OFlags::CREATE | OFlags::EXCL | OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?);
        let node = Node::of(&file.metadata()?);
        Ok(Self {
            dir,
            name,
            node,
            file,
        })
    }
}

impl Drop for Stage<'_> {
    fn drop(&mut self) {
        if self.node.matches(self.dir, self.name.as_ref()) {
            let _ = unlinkat(self.dir, self.name.as_str(), AtFlags::empty());
        }
    }
}

pub(super) fn save(root: &Path, path: &Path, before: &Snapshot, draft: &str) -> Result<Snapshot> {
    let (parent, name) = leaf(path)?;
    let (dir, location) = folder(root, parent)?;
    if location != before.location {
        return Err(Error::other(CONFLICT));
    }
    let mut original = access(&dir, name, OFlags::RDWR)?;
    if &read(&mut original, location)? != before {
        return Err(Error::other(CONFLICT));
    }
    let bytes = before.text.encode(draft)?;
    let mut stage = Stage::create(&dir)?;
    #[cfg(target_os = "macos")]
    variant1_workbench_files::copy_metadata(&original, &stage.file)?;
    stage.file.write_all(&bytes)?;
    #[cfg(target_os = "linux")]
    variant1_workbench_files::copy_metadata(&original, &stage.file)?;
    stage.file.sync_all()?;
    let staged = read(&mut stage.file, location)?;
    if staged.version.permissions != before.version.permissions
        || staged.text != Text::decode(bytes)?
    {
        return Err(Error::other(
            "Could not verify the staged contents or permissions.",
        ));
    }
    stage.publish(root, path, before, &mut original, &staged)
}

impl Stage<'_> {
    fn publish(
        self,
        root: &Path,
        path: &Path,
        before: &Snapshot,
        original: &mut File,
        staged: &Snapshot,
    ) -> Result<Snapshot> {
        let (parent, name) = leaf(path)?;
        let location = before.location;
        if &read(original, location)? != before
            || folder(root, parent)?.1 != location
            || Version::check(&self.file)? != staged.version
            || Version::check(original)? != before.version
            || !self.node.matches(self.dir, self.name.as_ref())
            || !before.version.node.matches(self.dir, name)
        {
            return Err(Error::other(CONFLICT));
        }
        renameat(self.dir, self.name.as_str(), self.dir, name)?;
        let after = load(root, path, location);
        match after {
            Ok(snapshot)
                if snapshot.version.node == self.node
                    && snapshot.text == staged.text
                    && snapshot.version.permissions == before.version.permissions =>
            {
                Ok(snapshot)
            }
            _ => Err(io::Error::other(
                "Could not confirm the save. Check the file on disk before editing further.",
            )),
        }
    }
}

#[cfg(test)]
#[path = "disk_tests.rs"]
mod tests;
