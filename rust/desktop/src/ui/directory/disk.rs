use crate::library::project::local_folder;
use std::{io, path::Path};

#[cfg(unix)]
pub(super) use unix::Node;
#[cfg(windows)]
pub(super) use variant1_workbench_files::windows::Node;

pub(super) struct Page {
    pub node: Node,
    pub folders: Vec<(String, Node)>,
    pub omitted: bool,
}

pub(super) fn valid(path: &str) -> bool {
    path.len() <= 4096 && local_folder(path, cfg!(windows))
}

fn changed() -> io::Error {
    io::Error::other("Folder changed")
}

pub(super) fn inspect(path: &str, expected: Option<Node>) -> io::Result<Page> {
    if !valid(path) {
        return Err(changed());
    }
    let root = Path::new(path);
    #[cfg(windows)]
    {
        let list = variant1_workbench_files::windows::list(root, Path::new(""), expected)?;
        let mut page = Page {
            node: list.location.parent,
            folders: Vec::new(),
            omitted: list.omitted,
        };
        for item in list.entries.into_iter().filter(|item| item.folder) {
            if root.join(&item.name).to_str().is_some_and(valid) {
                page.folders.push((item.name, item.node));
            } else {
                page.omitted = true;
            }
        }
        Ok(page)
    }
    #[cfg(unix)]
    unix::inspect(root, expected)
}

pub(super) fn verify(path: &str, expected: Node) -> io::Result<()> {
    if !valid(path) {
        return Err(changed());
    }
    #[cfg(windows)]
    let found = variant1_workbench_files::windows::pin_project(Path::new(path))?.0;
    #[cfg(unix)]
    let found = unix::open_folder(Path::new(path))?.1;
    if found == expected {
        Ok(())
    } else {
        Err(changed())
    }
}

#[cfg(unix)]
mod unix {
    use super::{Page, changed, valid};
    use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, open, openat, statat};
    use std::{fs::File, io, os::unix::fs::MetadataExt, path::Path};

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub(in crate::ui::directory) struct Node(i128, i128);

    pub(super) fn open_folder(root: &Path) -> io::Result<(File, Node)> {
        let flags = OFlags::RDONLY
            | OFlags::DIRECTORY
            | OFlags::NOFOLLOW
            | OFlags::CLOEXEC
            | OFlags::NONBLOCK;
        let mut dir = File::from(open("/", flags, Mode::empty())?);
        for name in root.strip_prefix("/").map_err(|_| changed())? {
            dir = File::from(openat(&dir, name, flags, Mode::empty())?);
        }
        let meta = dir.metadata()?;
        Ok((dir, Node(i128::from(meta.dev()), i128::from(meta.ino()))))
    }

    pub(super) fn inspect(root: &Path, expected: Option<Node>) -> io::Result<Page> {
        let (dir, node) = open_folder(root)?;
        if expected.is_some_and(|n| n != node) {
            return Err(changed());
        }
        let mut page = Page {
            node,
            folders: Vec::new(),
            omitted: false,
        };
        let flags = AtFlags::SYMLINK_NOFOLLOW;
        #[cfg(target_os = "linux")]
        let flags = flags | AtFlags::NO_AUTOMOUNT;
        let mut count = 0;
        for item in Dir::read_from(&dir)? {
            let item = item?;
            let name = item.file_name();
            if matches!(name.to_bytes(), b"." | b"..") {
                continue;
            }
            count += 1;
            if count > 4096 {
                page.omitted = true;
                break;
            }
            if item.file_type() == FileType::RegularFile {
                continue;
            }
            let Ok(text) = name.to_str() else {
                page.omitted = true;
                continue;
            };
            if !root.join(text).to_str().is_some_and(valid) {
                page.omitted = true;
                continue;
            }
            let Ok(stat) = statat(&dir, name, flags) else {
                page.omitted = true;
                continue;
            };
            if FileType::from_raw_mode(stat.st_mode) == FileType::Directory {
                page.folders.push((
                    text.into(),
                    Node(i128::from(stat.st_dev), i128::from(stat.st_ino)),
                ));
            } else if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
                page.omitted = true;
            }
        }
        if open_folder(root)?.1 != node {
            return Err(changed());
        }
        page.folders.sort_by_cached_key(|row| row.0.to_lowercase());
        Ok(page)
    }
}
