use super::*;
use std::{
    fs,
    time::{Duration, Instant},
};

fn open(state: &mut Workspace, root: &Path, action: Action) {
    if let Some(task) = state.request(action) {
        state.complete(task.run(root));
    }
}

fn index(state: &Workspace, name: &str) -> usize {
    state
        .listing
        .as_ref()
        .unwrap()
        .entries
        .iter()
        .position(|e| e.name == name)
        .unwrap()
}

#[test]
fn read_only_tabs_follow_the_original_file_and_keep_the_last_verified_text() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path = root.join("notes Ω.txt");
    let original = "\u{feff}First\r\nSecond\rThird\n";
    fs::write(&path, original).unwrap();
    let mut ws = Workspace::default();
    open(&mut ws, root, Action::Refresh);
    open(&mut ws, root, Action::Open(0));
    let tab = ws.current().unwrap();
    assert!(!tab.dirty());
    assert_eq!(tab.text(), "First\nSecond\nThird\n");
    assert_eq!(fs::read_to_string(&path).unwrap(), original);

    fs::write(&path, "Updated").unwrap();
    open(&mut ws, root, Action::Reload);
    assert_eq!(ws.current().unwrap().text(), "Updated");
    fs::rename(&path, root.join("old.txt")).unwrap();
    fs::write(&path, "Replacement").unwrap();
    open(&mut ws, root, Action::Reload);
    assert!(ws.error.is_some());
    assert_eq!(ws.current().unwrap().text(), "Updated");
    open(&mut ws, root, Action::Select(None));
    open(&mut ws, root, Action::Refresh);
    let id = index(&ws, "notes Ω.txt");
    open(&mut ws, root, Action::Open(id));
    assert!(ws.error.is_some() && ws.current().is_none());
    open(&mut ws, root, Action::Select(Some(0)));
    open(&mut ws, root, Action::Close);
    assert!(ws.tabs.is_empty());
    open(&mut ws, root, Action::Open(id));
    assert_eq!(ws.current().unwrap().text(), "Replacement");
}

#[test]
fn replaced_folders_cannot_be_entered_from_an_old_listing() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let child = root.join("project");
    fs::create_dir(&child).unwrap();
    let mut ws = Workspace::default();
    open(&mut ws, root, Action::Refresh);
    fs::rename(&child, root.join("old")).unwrap();
    fs::create_dir(&child).unwrap();
    fs::write(child.join("hidden.txt"), "secret").unwrap();
    open(&mut ws, root, Action::Open(0));
    assert!(ws.error.is_some());
    let listing = ws.listing.as_ref().unwrap();
    assert_eq!(listing.path, Path::new(""));
    assert_eq!(listing.entries.len(), 1);
    open(&mut ws, root, Action::Refresh);
    let id = index(&ws, "project");
    open(&mut ws, root, Action::Open(id));
    assert_eq!(ws.listing.as_ref().unwrap().path, Path::new("project"));
    fs::rename(&child, root.join("moved")).unwrap();
    fs::create_dir(&child).unwrap();
    open(&mut ws, root, Action::Refresh);
    assert!(ws.error.is_some());
    open(&mut ws, root, Action::Open(0));
    assert!(ws.error.is_some() && ws.tabs.is_empty());
    open(&mut ws, root, Action::Up);
    assert_eq!(ws.listing.as_ref().unwrap().path, Path::new(""));
}

#[test]
fn opening_a_file_does_not_cross_chat_or_folder_owners() {
    let dir = tempfile::tempdir().unwrap();
    let a = Owner {
        chat: "a".into(),
        root: dir.path().to_owned(),
    };
    let b = Owner {
        chat: "b".into(),
        ..a.clone()
    };
    let c = Owner {
        root: a.root.join("other"),
        ..a.clone()
    };
    fs::write(a.root.join("only.txt"), "one").unwrap();
    let mut files = Files::default();
    for action in [Action::Refresh, Action::Open(0)] {
        files.start(&a, action);
        assert!(files.locked("a") && !files.locked("b"));
        let deadline = Instant::now() + Duration::from_secs(5);
        while files.busy() {
            files.poll();
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    assert!(!files.locked("a"));
    assert_eq!(files.workspaces[&a].current().unwrap().text(), "one");
    assert!(!files.workspaces.contains_key(&b));
    assert!(!files.workspaces.contains_key(&c));
}

#[test]
fn binary_invalid_and_excess_files_never_open_or_evict_existing_tabs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for i in 0..17 {
        fs::write(root.join(format!("{i:02}.txt")), "ok").unwrap();
    }
    fs::write(root.join("bad.txt"), [0xff]).unwrap();
    fs::write(root.join("binary.txt"), b"a\0b").unwrap();
    fs::write(root.join("huge.txt"), vec![b'!'; text::LIMIT + 1]).unwrap();
    let mut ws = Workspace::default();
    open(&mut ws, root, Action::Refresh);
    for name in ["bad.txt", "binary.txt", "huge.txt"] {
        let id = index(&ws, name);
        open(&mut ws, root, Action::Open(id));
        assert!(ws.error.is_some() && ws.tabs.is_empty());
    }
    for i in 0..16 {
        open(&mut ws, root, Action::Open(i));
    }
    assert_eq!(ws.tabs.len(), 16);
    open(&mut ws, root, Action::Open(16));
    assert!(ws.error.is_some() && ws.tabs.len() == 16);
    open(&mut ws, root, Action::Open(0));
    assert_eq!(ws.active, Some(0));
    assert_eq!(ws.tabs.len(), 16);
}
