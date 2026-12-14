use super::{
    names::{attachment_path, drive, parts, safe},
    records::{allowed, Page},
    Node, ROW_LIMIT,
};

fn row(name: &str, flags: u32, tag: u8) -> Vec<u8> {
    let label: Vec<_> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut out = vec![0u8; (88 + label.len()).next_multiple_of(8)];
    out[56..60].copy_from_slice(&flags.to_le_bytes());
    out[60..64].copy_from_slice(&(label.len() as u32).to_le_bytes());
    out[72..88].fill(tag);
    out[88..88 + label.len()].copy_from_slice(&label);
    out
}

fn chain(mut record: Vec<u8>, second: &[u8]) -> Vec<u8> {
    let next = record.len() as u32;
    record[..4].copy_from_slice(&next.to_le_bytes());
    record.extend_from_slice(second);
    record
}

#[test]
fn drive_roots_and_children_are_literal() {
    assert_eq!(
        drive(r"e:\My Repo\東京\").unwrap(),
        ('E', vec!["My Repo", "東京"])
    );
    assert_eq!(drive("C:/").unwrap(), ('C', vec![]));
    assert_eq!(parts(r"src\read me.txt").unwrap(), ["src", "read me.txt"]);
    for root in [
        r".",
        r"\root",
        r"\\server\dir",
        r"\\?\C:\src",
        r"\\.\C:\src",
        r"C:relative",
        "Z:/docs/../work",
        r"D:\foo. \bar",
    ] {
        assert!(drive(root).is_err(), "{root}");
    }
    for name in [
        ".",
        "..",
        "/tmp",
        "CON",
        "Aux.txt",
        "nul .md",
        "cOm¹.file",
        "LPT8",
        "CONOUT$",
        "file:stream",
        "note.",
        "end ",
        "a\tb",
        "data\u{202e}txt",
        "s|h",
    ] {
        assert!(!safe(name), "{name}");
    }
    for name in [
        ".gitignore",
        "auxiliary.md",
        "Résumé Ω",
        "COMPLETE.txt",
        "LPT10",
    ] {
        assert!(safe(name));
    }
    for name in [
        r"\file",
        r"Q:\file",
        r"lib\.\a",
        r"lib\\file",
        "../doc",
        "lib/./a",
        "lib/nul.txt",
    ] {
        assert!(parts(name).is_err());
    }
}

#[test]
fn listing_retains_only_regular_entries_with_an_identity() {
    let mut p = Page::default();
    let items = chain(
        row(".", 16, 1),
        &chain(row("A", 16, 2), &row("東京.txt", 32, 3)),
    );
    assert!(p.append(31, &items).unwrap());
    assert_eq!(p.entries.len(), 2);
    assert!(p.entries[0].folder);
    assert_eq!(p.entries[1].name, "東京.txt");
    assert_eq!(
        p.entries[1].node,
        Node {
            volume: 31,
            id: [3; 16]
        }
    );
    assert!(!p.omitted);
    for bit in [0x40, 0x400, 0x1000, 0x40000, 0x400000] {
        assert!(!allowed(bit, false));
        p.append(31, &row("file", bit, 4)).unwrap();
    }
    let mut bad = row("x", 0, 5);
    bad[88..90].copy_from_slice(&0xd800u16.to_le_bytes());
    p.append(31, &bad).unwrap();
    p.append(31, &row("missing-id", 0, 0)).unwrap();
    p.append(31, &row("NUL.txt", 32, 6)).unwrap();
    assert!(p.omitted);
    assert_eq!(p.entries.len(), 2);
}

#[test]
fn listing_is_bounded_across_pages_and_checks_record_offsets() {
    let item = row("file", 32, 2);
    let mut p = Page::default();
    for _ in 0..ROW_LIMIT {
        assert!(p.append(3, &item).unwrap());
    }
    assert!(!p.omitted);
    assert!(!p.append(3, &item).unwrap());
    assert!(p.omitted);
    assert_eq!(p.entries.len(), ROW_LIMIT);
    for end in 0..96 {
        assert!(Page::default().append(9, &item[..end]).is_err());
    }
    for (offset, value) in [
        (0, 1u32),
        (0, 8),
        (0, 96),
        (0, u32::MAX),
        (60, 0),
        (60, 3),
        (60, 512),
    ] {
        let mut data = item.clone();
        data[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        assert!(Page::default().append(9, &data).is_err());
    }
}

#[test]
fn attachment_paths_are_absolute_local_files() {
    assert_eq!(
        attachment_path(r"D:\Project\Notes 東京.txt").unwrap(),
        ('D', vec!["Project", "Notes 東京.txt"])
    );
    assert_eq!(attachment_path("e:/a.png").unwrap(), ('E', vec!["a.png"]));
    for path in [
        r"C:\",
        "C:/a/",
        r"C:\a\",
        r"C:\a\.",
        r"C:\a\..\b",
        r"C:\dir\\leaf",
        r"C:\a:secret",
        r"C:leaf",
        r"\\server\share\file",
        r"\\?\C:\dir\file",
        r"C:\a\LPT1.txt",
        r".\file",
        r"C:\a.\file",
    ] {
        assert!(attachment_path(path).is_err(), "{path}");
    }
}

#[cfg(windows)]
mod desktop {
    use super::super::{attachment, list, load};
    use std::{fs, io, path::Path};

    #[test]
    fn open_only_the_selected_file_in_the_listed_folder() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("Repo Ω");
        fs::create_dir(&root)?;
        let nested = root.join("src");
        fs::create_dir(&nested)?;
        fs::write(nested.join("note.txt"), b"abc")?;
        fs::write(root.join("z.txt"), b"other")?;
        let listing = list(&root, Path::new(""), None)?;
        assert_eq!(listing.entries.len(), 2);
        assert_eq!(listing.entries[0].name, "src");
        assert!(listing.entries[0].folder);
        let child = list(&root, Path::new("src"), Some(listing.location.root))?;
        assert_eq!(child.location.parent, listing.entries[0].node);
        let file = Path::new(r"src\note.txt");
        let leaf = child.entries[0].node;
        assert_eq!(load(&root, file, child.location, leaf)?, b"abc");
        assert!(load(&root, file, listing.location, leaf).is_err());
        assert!(load(&root, file, child.location, listing.entries[1].node).is_err());
        fs::rename(nested.join("note.txt"), nested.join("original.txt"))?;
        fs::write(nested.join("note.txt"), b"abc")?;
        assert!(load(&root, file, child.location, leaf).is_err());
        fs::rename(&root, temp.path().join("swapped"))?;
        fs::create_dir(&root)?;
        assert!(list(&root, Path::new(""), Some(listing.location.root)).is_err());
        Ok(())
    }

    #[test]
    fn attachment_is_independent_of_the_editor_limit_and_rejects_aliases() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let file = temp.path().join("Notes 東京.txt");
        let content = vec![b'X'; 512 * 1024 + 1];
        fs::write(&file, &content)?;
        assert_eq!(attachment(&file, content.len() as u64)?, content);
        assert!(attachment(&file, content.len() as u64 - 1).is_err());
        assert!(attachment(temp.path(), u64::MAX).is_err());
        let second = temp.path().join("alias.txt");
        fs::hard_link(&file, &second)?;
        assert!(attachment(&second, u64::MAX).is_err());
        assert!(attachment(&file, u64::MAX).is_err());
        fs::remove_file(second)?;
        assert_eq!(attachment(&file, u64::MAX)?, content);
        Ok(())
    }

    #[test]
    fn regular_file_limit_and_single_link_are_checked_on_read() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let rel = Path::new("example.txt");
        let file = root.join(rel);
        fs::write(&file, vec![b'A'; 512 * 1024])?;
        let listing = list(root, Path::new(""), None)?;
        let leaf = listing.entries[0].node;
        let read = || load(root, rel, listing.location, leaf);
        assert_eq!(read()?.len(), 512 * 1024);
        fs::hard_link(&file, root.join("other.txt"))?;
        assert!(read().is_err());
        fs::remove_file(root.join("other.txt"))?;
        fs::write(&file, vec![b'A'; 512 * 1024 + 1])?;
        assert!(read().is_err());
        for name in [r"..\example.txt", "example.txt:alternate", "example.txt."] {
            assert!(load(root, Path::new(name), listing.location, leaf).is_err());
        }
        Ok(())
    }
}
