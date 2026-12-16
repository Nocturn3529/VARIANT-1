use super::{Location, folder as open_folder, leaf, safe_name};
use rustix::fs::{AtFlags, Dir, FileType, RenameFlags, renameat_with, statat};
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, Error, ErrorKind},
    path::{Path, PathBuf},
};

fn changed() -> Error {
    Error::other("This item or its folder changed. Refresh Files and choose it again.")
}

fn valid_name(name: &str) -> bool {
    safe_name(name)
        && name.len() <= 255
        && name.trim() == name
        && !name.chars().any(|c| {
            matches!(c, '\\' | ':' | '\u{00ad}' | '\u{061c}' | '\u{200b}'..='\u{200f}'
                | '\u{2060}'..='\u{206f}' | '\u{feff}')
        })
}

fn listed(dir: &File, name: &OsStr, inode: u64) -> io::Result<bool> {
    for row in Dir::read_from(dir)? {
        let row = row?;
        if row.ino() == inode && row.file_name().to_bytes() == name.as_encoded_bytes() {
            return Ok(true);
        }
    }
    Ok(false)
}

fn checked<'a>(
    root: &Path,
    path: &'a Path,
    location: Location,
    inode: u64,
    folder: bool,
    destination: Option<&str>,
) -> io::Result<(File, &'a OsStr)> {
    if inode == 0
        || !path
            .to_str()
            .is_some_and(|raw| raw.split('/').all(safe_name))
    {
        return Err(changed());
    }
    let (parent, name) = leaf(path)?;
    let (dir, current) = open_folder(root, parent)?;
    if current != location || !listed(&dir, name, inode)? {
        return Err(changed());
    }
    if let Some(target) = destination {
        match statat(&dir, target, AtFlags::SYMLINK_NOFOLLOW) {
            Err(rustix::io::Errno::NOENT) => {}
            Err(err) => return Err(err.into()),
            Ok(_) => {
                return Err(Error::new(
                    ErrorKind::AlreadyExists,
                    "That name is already in use. Choose another name.",
                ));
            }
        }
    }
    if open_folder(root, parent)?.1 != location {
        return Err(changed());
    }
    let stat = statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
    let kind = FileType::from_raw_mode(stat.st_mode);
    let matches = if folder {
        kind == FileType::Directory
    } else {
        kind == FileType::RegularFile && stat.st_nlink == 1
    };
    if !matches || stat.st_ino != inode || i128::from(stat.st_dev) != i128::from(location.parent.0)
    {
        return Err(changed());
    }
    Ok((dir, name))
}

pub(in crate::workbench) fn verified_path(
    root: &Path,
    path: &Path,
    location: Location,
    inode: u64,
    folder: bool,
) -> io::Result<PathBuf> {
    checked(root, path, location, inode, folder, None)?;
    Ok(root.join(path))
}

pub(in crate::workbench) fn rename(
    root: &Path,
    path: &Path,
    location: Location,
    inode: u64,
    folder: bool,
    new_name: &str,
) -> io::Result<()> {
    if !valid_name(new_name) {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "Enter a single file or folder name without path separators or surrounding spaces.",
        ));
    }
    let (dir, name) = checked(root, path, location, inode, folder, Some(new_name))?;
    renameat_with(&dir, name, &dir, new_name, RenameFlags::NOREPLACE)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::disk::list;
    use std::{
        fs,
        os::unix::fs::{MetadataExt, symlink},
        sync::Barrier,
        thread,
    };
    use tempfile::TempDir;

    fn project() -> (TempDir, PathBuf) {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().canonicalize().unwrap().join("project");
        fs::create_dir_all(root.join("notes")).unwrap();
        fs::write(root.join("notes/file"), b"saved").unwrap();
        (tmp, root)
    }

    fn select(root: &Path, path: &Path) -> (Location, u64) {
        let (parent, name) = leaf(path).unwrap();
        let listing = list(root, parent, None).unwrap();
        let entry = listing
            .entries
            .iter()
            .find(|item| OsStr::new(&item.name) == name)
            .unwrap();
        (listing.location, entry.inode)
    }

    fn refused(root: &Path, path: &Path, location: Location, inode: u64, folder: bool) {
        assert!(verified_path(root, path, location, inode, folder).is_err());
        assert!(rename(root, path, location, inode, folder, "unexpected").is_err());
    }

    #[test]
    fn file_and_folder_keep_identity_and_contents_in_their_own_parent() {
        let (_tmp, root) = project();
        let path = Path::new("notes/file");
        let (location, inode) = select(&root, path);
        assert_eq!(
            verified_path(&root, path, location, inode, false).unwrap(),
            root.join(path)
        );
        rename(&root, path, location, inode, false, "東京.md").unwrap();
        assert_eq!(select(&root, Path::new("notes/東京.md")), (location, inode));
        refused(&root, path, location, inode, false);

        let parent = Path::new("notes");
        let (listing, folder) = select(&root, parent);
        assert_eq!(
            verified_path(&root, parent, listing, folder, true).unwrap(),
            root.join(parent)
        );
        rename(&root, parent, listing, folder, true, "new folder").unwrap();
        assert_eq!(select(&root, Path::new("new folder")), (listing, folder));
        assert_eq!(fs::read(root.join("new folder/東京.md")).unwrap(), b"saved");
        assert!(!root.join(parent).exists());
    }

    #[test]
    fn rejects_ambiguous_components_and_occupied_destinations() {
        let (_tmp, root) = project();
        let path = Path::new("notes/file");
        let (location, inode) = select(&root, path);
        for bad in [
            "",
            ".",
            "..",
            " ",
            " name",
            "name ",
            "../escape",
            "one/two",
            "one\\two",
            "one:two",
            "line\nbreak",
            "a\0b",
            "name\u{200b}",
            "\u{202e}note",
        ] {
            assert_eq!(
                rename(&root, path, location, inode, false, bad)
                    .unwrap_err()
                    .kind(),
                ErrorKind::InvalidInput
            );
        }
        assert!(!valid_name(&"a".repeat(256)));
        for bad in [
            "notes//file",
            "notes/./file",
            "notes/../notes/file",
            "notes/file/",
            "notes/file/.",
        ] {
            refused(&root, Path::new(bad), location, inode, false);
        }
        refused(&root, &root.join(path), location, inode, false);
        fs::write(root.join("notes/busy"), "keep").unwrap();
        symlink("absent", root.join("notes/link")).unwrap();
        for name in ["file", "busy", "link"] {
            assert_eq!(
                rename(&root, path, location, inode, false, name)
                    .unwrap_err()
                    .kind(),
                ErrorKind::AlreadyExists
            );
        }
        let folder = Path::new("notes");
        let (base, directory) = select(&root, folder);
        fs::create_dir(root.join("empty")).unwrap();
        assert!(rename(&root, folder, base, directory, true, "empty").is_err());
        assert!(root.join("notes/link").is_symlink());
        assert_eq!(fs::read(root.join("notes/busy")).unwrap(), b"keep");
        assert_eq!(fs::read(root.join(path)).unwrap(), b"saved");
        assert_eq!(fs::read_dir(root.join("empty")).unwrap().count(), 0);
    }

    #[test]
    fn rejects_changed_identity_at_each_level_even_if_the_leaf_returns() {
        for level in ["file", "parent", "root"] {
            let (tmp, root) = project();
            let path = Path::new("notes/file");
            let (location, inode) = select(&root, path);
            let moved = tmp.path().join("aside");
            match level {
                "file" => {
                    fs::rename(root.join(path), moved).unwrap();
                    fs::write(root.join(path), "other").unwrap();
                }
                "parent" => {
                    fs::rename(root.join("notes"), &moved).unwrap();
                    fs::create_dir(root.join("notes")).unwrap();
                    fs::rename(moved.join("file"), root.join(path)).unwrap();
                }
                _ => {
                    fs::rename(&root, &moved).unwrap();
                    fs::create_dir(&root).unwrap();
                    fs::rename(moved.join("notes"), root.join("notes")).unwrap();
                }
            }
            refused(&root, path, location, inode, false);
            assert!(root.join(path).is_file());
        }
    }

    #[test]
    fn rejects_links_and_mismatched_types_without_opening_the_target() {
        let (_tmp, root) = project();
        let path = Path::new("notes/file");
        let (location, inode) = select(&root, path);
        refused(&root, path, location, inode, true);
        let link = Path::new("notes/alias");
        symlink("file", root.join(link)).unwrap();
        let alias = fs::symlink_metadata(root.join(link)).unwrap().ino();
        refused(&root, link, location, alias, false);
        symlink("notes", root.join("redirected")).unwrap();
        refused(&root, Path::new("redirected/file"), location, inode, false);
        fs::hard_link(root.join(path), root.join("second")).unwrap();
        refused(&root, path, location, inode, false);
        assert_eq!(fs::read(root.join(path)).unwrap(), b"saved");
    }

    #[test]
    fn only_one_concurrent_rename_can_claim_a_new_name() {
        let (_tmp, root) = project();
        let names = [Path::new("notes/file"), Path::new("notes/other")];
        fs::write(root.join(names[1]), "other").unwrap();
        let entries = names.map(|name| (name, select(&root, name)));
        let start = Barrier::new(2);
        let results = thread::scope(|scope| {
            let jobs = entries.map(|(name, (location, inode))| {
                let start = &start;
                let root = &root;
                scope.spawn(move || {
                    start.wait();
                    rename(root, name, location, inode, false, "winner")
                })
            });
            jobs.map(|job| job.join().unwrap().is_ok())
        });
        assert_ne!(results[0], results[1]);
        let winner = usize::from(results[1]);
        assert_eq!(
            fs::read_to_string(root.join("notes/winner")).unwrap(),
            ["saved", "other"][winner]
        );
        assert!(root.join(names[1 - winner]).is_file());
    }
}
