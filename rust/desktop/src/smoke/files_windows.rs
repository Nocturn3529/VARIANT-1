use crate::workbench::Workspace;
use std::path::{Path, PathBuf};

pub(super) fn local_project(expected: PathBuf) -> PathBuf {
    let absolute = expected.canonicalize().unwrap();
    assert_eq!(absolute, expected);
    let raw = absolute.to_str().unwrap();
    let drive = raw.strip_prefix(r"\\?\").unwrap_or(raw);
    assert!(matches!(drive.as_bytes(),[letter,b':',b'\\',..] if letter.is_ascii_alphabetic()));
    let project = PathBuf::from(drive);
    assert_eq!(project.canonicalize().unwrap(), absolute);
    project
}

pub(super) fn verify_saved_listing(root: &Path, view: &Workspace) {
    let listing = view.listing.as_ref().unwrap();
    assert_eq!(listing.path, Path::new(""));
    let fresh =
        variant1_workbench_files::windows::list(root, &listing.path, Some(listing.location.root))
            .unwrap();
    assert_eq!(fresh.location, listing.location);
    assert_eq!(listing.entries.len(), 1);
    assert_eq!(fresh.entries.len(), 1);
    assert_eq!(fresh.entries[0].name, "Notes 東京.md");
    assert_eq!(listing.entries[0].name, fresh.entries[0].name);
    assert_eq!(listing.entries[0].node, fresh.entries[0].node);
}
