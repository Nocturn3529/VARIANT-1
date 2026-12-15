use super::*;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    time::{Duration, Instant},
};
use tempfile::TempDir;

fn project() -> (TempDir, PathBuf) {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().canonicalize().unwrap().join("Project Ω");
    fs::create_dir(&root).unwrap();
    (tmp, root)
}

fn snapshot(root: &Path, path: &str) -> Snapshot {
    let name = Path::new(path);
    let listing = disk::list(root, name.parent().unwrap(), None).unwrap();
    disk::load(root, name, listing.location).unwrap()
}

#[test]
fn edits_keep_bom_mixed_endings_and_permissions_without_leftover_siblings() {
    let (_tmp, root) = project();
    let path = "Résumé 東京.txt";
    let target = root.join(path);
    fs::write(&target, "\u{feff}aaa\r\nbbb\r\nccc\nddd\r").unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
    let opened = snapshot(&root, path);
    assert_eq!(opened.text.body, "aaa\nbbb\nccc\nddd\n");
    let saved = disk::save(&root, Path::new(path), &opened, "α\nbbb\nnew\nccc\nddd\n").unwrap();
    assert_eq!(
        fs::read_to_string(&target).unwrap(),
        "\u{feff}α\r\nbbb\r\nnew\r\nccc\nddd\r"
    );
    assert_eq!(
        fs::metadata(&target).unwrap().permissions().mode() & 0o777,
        0o640
    );
    assert_eq!(saved, snapshot(&root, path));
    assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
}

#[test]
fn unchanged_and_empty_lines_round_trip_without_trailing_newline_changes() {
    for sample in [
        "",
        "x",
        "a\n",
        "\n",
        "\r\r",
        "a\r\nb\n\r\nc",
        "\u{feff}\n",
        "あ\n\n",
    ] {
        let text = text::Text::decode(sample.as_bytes().to_vec()).unwrap();
        assert_eq!(text.encode(&text.body).unwrap(), sample.as_bytes());
    }
    let text = text::Text::decode(b"x\r\n".to_vec()).unwrap();
    assert!(text.encode("x\0z").is_err());
    assert!(text.encode(&"\n".repeat(text::LIMIT)).is_err());
}

#[test]
fn traversal_links_non_files_and_non_text_are_not_editable() {
    let (tmp, root) = project();
    let outside = tmp.path().join("outside");
    fs::write(&outside, "outside").unwrap();
    symlink(tmp.path(), root.join("linked")).unwrap();
    symlink(&outside, root.join("alias")).unwrap();
    fs::hard_link(&outside, root.join("hard")).unwrap();
    fs::write(root.join("binary"), [0, 1]).unwrap();
    fs::write(root.join("invalid"), [0xff, 0xfe]).unwrap();
    fs::write(root.join("huge"), vec![b'a'; text::LIMIT + 1]).unwrap();
    fs::write(root.join("bad\nname"), "hidden").unwrap();
    fs::create_dir(root.join("nested")).unwrap();
    let listing = disk::list(&root, Path::new(""), None).unwrap();
    assert!(listing.omitted);
    assert_eq!(listing.entries[0].name, "nested");
    assert_eq!(listing.entries.len(), 5);
    for relative in ["..", "nested/..", "linked", "/"] {
        assert!(disk::list(&root, Path::new(relative), None).is_err());
    }
    for file in [
        "../outside",
        "linked/outside",
        "hard",
        "alias",
        "nested",
        "binary",
        "invalid",
        "huge",
        "bad\nname",
        outside.to_str().unwrap(),
    ] {
        assert!(
            disk::load(&root, Path::new(file), listing.location).is_err(),
            "{file}"
        );
    }
    assert_eq!(fs::read_to_string(outside).unwrap(), "outside");
}

#[test]
fn replacement_link_and_changed_parent_block_publish_even_with_identical_bytes() {
    for case in 0..6 {
        let (tmp, root) = project();
        let folder = root.join("notes");
        fs::create_dir(&folder).unwrap();
        let target = folder.join("one");
        let old = tmp.path().join("old");
        fs::write(&target, "before").unwrap();
        let opened = snapshot(&root, "notes/one");
        match case {
            0 => fs::write(&target, "edited").unwrap(),
            1 => {
                fs::rename(&target, &old).unwrap();
                fs::write(&target, "before").unwrap();
            }
            2 => {
                fs::rename(&target, &old).unwrap();
                symlink(&old, &target).unwrap();
            }
            3 => {
                fs::rename(&folder, &old).unwrap();
                fs::create_dir(&folder).unwrap();
                fs::rename(old.join("one"), &target).unwrap();
            }
            4 => {
                fs::rename(&root, &old).unwrap();
                fs::create_dir(&root).unwrap();
                fs::rename(old.join("notes"), &folder).unwrap();
            }
            _ => fs::hard_link(&target, &old).unwrap(),
        }
        assert!(disk::save(&root, Path::new("notes/one"), &opened, "changed").is_err());
        assert_eq!(
            fs::read_to_string(&target).unwrap(),
            if case == 0 { "edited" } else { "before" }
        );
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
    }
}

fn wait(files: &mut Files) {
    let start = Instant::now();
    while files.busy() {
        assert!(start.elapsed() < Duration::from_secs(5));
        files.poll();
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn reassigning_one_folder_only_retires_clean_idle_tabs_in_that_chat() {
    let (_tmp, root) = project();
    fs::write(root.join("one.txt"), "saved").unwrap();
    let a = Owner {
        chat: "a".into(),
        root: root.clone(),
    };
    let b = Owner {
        chat: "b".into(),
        root,
    };
    let mut files = Files::default();
    for owner in [&a, &b] {
        files.workspace(owner);
        files.forget_project(&owner.chat);
        assert!(files.workspaces.contains_key(owner));
        wait(&mut files);
        files.start(owner, Action::Open(0));
        wait(&mut files);
    }
    files.workspace(&a).tabs[0].draft = "unsaved".into();
    files.forget_project("a");
    assert_eq!(files.workspaces[&a].tabs[0].draft, "unsaved");
    files.workspace(&a).tabs[0].draft = "saved".into();
    files.forget_project("a");
    assert!(!files.workspaces.contains_key(&a));
    assert_eq!(files.workspaces[&b].tabs[0].draft, "saved");
}

#[test]
fn chats_share_disk_not_drafts_or_async_completions_and_conflicts_do_not_replay() {
    let (_tmp, root) = project();
    let path = root.join("shared");
    fs::write(&path, "base").unwrap();
    let a = Owner {
        chat: "a".into(),
        root: root.clone(),
    };
    let b = Owner {
        chat: "b".into(),
        root,
    };
    let mut files = Files::default();
    files.workspace(&a);
    assert!(files.workspace(&b).listing.is_none());
    wait(&mut files);
    for owner in [&a, &b] {
        files.workspace(owner);
        wait(&mut files);
        files.start(owner, Action::Open(0));
        wait(&mut files);
        let tab = &mut files.workspace(owner).tabs[0];
        assert_eq!(tab.draft, "base");
        tab.draft = owner.chat.clone();
        files.start(owner, Action::Select(None));
        files.start(owner, Action::Open(0));
        assert_eq!(files.workspace(owner).tabs.len(), 1);
        assert_eq!(files.workspace(owner).current().unwrap().draft, owner.chat);
    }
    files.start(&a, Action::Save);
    files.start(&b, Action::Save);
    wait(&mut files);
    assert_eq!(fs::read_to_string(&path).unwrap(), "a");
    assert!(!files.locked("a") && files.locked("b"));
    files.start(&b, Action::Save);
    wait(&mut files);
    assert!(files.workspace(&b).error.is_some());
    files.start(&b, Action::Reload);
    assert_eq!(files.workspace(&b).current().unwrap().draft, "b");
    files.start(&b, Action::Close);
    assert!(files.workspace(&b).confirming);
    files.start(&b, Action::Keep);
    assert_eq!(files.dirty_count(), 1);
    files.start(&b, Action::Close);
    files.start(&b, Action::Discard);
    assert_eq!(files.dirty_count(), 0);
    assert_eq!(fs::read_to_string(path).unwrap(), "a");
}
