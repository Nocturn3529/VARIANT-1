use super::*;
use crate::windows::list;
use std::fs;
use tempfile::TempDir;

const REL: &str = r"notes\文書.txt";
const BEFORE: &[u8] = b"\xef\xbb\xbfhello\r\n";

fn fixture() -> io::Result<(TempDir, PathBuf, Version)> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("Repo \u{03a9}");
    fs::create_dir_all(root.join("notes"))?;
    fs::write(root.join(REL), BEFORE)?;
    let list = list(&root, Path::new("notes"), None)?;
    let (bytes, version) =
        load_versioned(&root, Path::new(REL), list.location, list.entries[0].node)?;
    assert_eq!(bytes, BEFORE);
    Ok((tmp, root, version))
}

fn write(root: &Path, before: &Version, bytes: &[u8]) -> io::Result<Version> {
    save(root, Path::new(REL), before.folder, before, bytes)
}

#[test]
fn replaces_only_the_opened_version_and_refreshes_the_file_id() -> io::Result<()> {
    let (_tmp, root, before) = fixture()?;
    let body = b"\xef\xbb\xbfhello\r\nthere\r\n";
    let after = write(&root, &before, body)?;
    assert_ne!(after.node, before.node);
    assert_eq!(fs::read(root.join(REL))?, body);
    assert_eq!(fs::read_dir(root.join("notes"))?.count(), 1);
    assert!(write(&root, &before, b"not current").is_err());
    let (actual, reloaded) = load_versioned(&root, Path::new(REL), after.folder, after.node)?;
    assert_eq!(actual, body);
    assert!(after == reloaded);
    write(&root, &after, b"")?;
    assert_eq!(fs::read(root.join(REL))?, b"");
    assert_eq!(fs::read_dir(root.join("notes"))?.count(), 1);
    Ok(())
}

#[test]
fn changed_replaced_and_multilink_targets_preserve_the_external_edit() -> io::Result<()> {
    for mode in ["inplace", "new", "linked", "parent", "root"] {
        let (tmp, root, before) = fixture()?;
        let target = root.join(REL);
        let moved = tmp.path().join("preserved");
        match mode {
            "new" => fs::rename(&target, &moved)?,
            "linked" => fs::hard_link(&target, &moved)?,
            "parent" => fs::rename(root.join("notes"), &moved)?,
            "root" => fs::rename(&root, &moved)?,
            _ => (),
        }
        fs::create_dir_all(root.join("notes"))?;
        let bytes = if mode == "inplace" {
            b"\xef\xbb\xbfworld\r\n"
        } else {
            BEFORE
        };
        fs::write(&target, bytes)?;
        assert!(write(&root, &before, b"edited").is_err(), "{mode}");
        assert_eq!(fs::read(&target)?, bytes);
        assert_eq!(fs::read_dir(root.join("notes"))?.count(), 1);
        if mode == "linked" {
            assert_eq!(fs::read(&moved)?, BEFORE);
        }
    }
    Ok(())
}

#[test]
fn occupied_reader_and_invalid_content_do_not_stage_a_save() -> io::Result<()> {
    let (_tmp, root, before) = fixture()?;
    let target = root.join(REL);
    let held = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&target)?;
    assert!(write(&root, &before, b"busy").is_err());
    drop(held);
    for bytes in [&[255u8][..], b"\0", &vec![b'X'; BYTE_LIMIT as usize + 1]] {
        assert!(write(&root, &before, bytes).is_err());
    }
    assert_eq!(fs::read(&target)?, BEFORE);
    assert_eq!(fs::read_dir(root.join("notes"))?.count(), 1);
    Ok(())
}
