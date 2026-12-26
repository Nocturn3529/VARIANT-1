use super::*;
use std::{fs, os::unix::fs::symlink};
use tempfile::TempDir;

fn project() -> (TempDir, std::path::PathBuf) {
    let temp = TempDir::new().unwrap();
    let root = temp.path().canonicalize().unwrap().join("Notes Δ");
    fs::create_dir_all(root.join(".git/objects")).unwrap();
    fs::write(root.join(".git/HEAD"), "ref: refs/heads/notes\n").unwrap();
    (temp, root)
}

#[test]
fn porcelain_keeps_both_sides_and_unicode_and_rejects_ambiguous_paths() {
    let rows =
        parse("MM :notes 東京\0 D -draft\0??   new file\0A  x\0UU merge\0".as_bytes()).unwrap();
    assert_eq!(rows.len(), 6);
    assert_eq!(rows[0].side, Side::Working);
    assert_eq!(rows[0].path, ":notes 東京");
    assert_eq!(rows[2].path, "  new file");
    assert_eq!(rows[3].status, "Conflict");
    assert_eq!(rows[4].side, Side::Staged);
    assert_eq!(rows[4].path, rows[0].path);
    for invalid in [
        "MM notes",
        "?? \0",
        "?? ../../x\0",
        "?? .Git/file\0",
        "?? /bin\0",
        "?? a//b\0",
        "?? empty\nname\0",
        " M a\u{202e}z\0",
        "R  a\0b\0",
        "xy file\0",
        " M a\0 M a\0",
        "🍵 name\0",
    ] {
        assert!(parse(invalid.as_bytes()).is_err());
    }
    assert!(parse(&[b'?', b'?', b' ', 255, 0]).is_err());
    assert!(parse(b"").unwrap().is_empty());
}

#[test]
fn isolated_git_metadata_never_executes_project_helpers() {
    let (_t, root) = project();
    fs::write(root.join(".gitattributes"), "*.md filter=no diff=no\n").unwrap();
    fs::write(root.join(".gitignore"), "hidden.txt\n").unwrap();
    fs::write(root.join(".git/config"),"[core]\nfsmonitor = false\n[filter \"no\"]\nclean = false\nrequired = true\n[include]\npath = invalid-file\n").unwrap();
    fs::write(root.join(".git/invalid-file"), "invalid [").unwrap();
    fs::write(root.join("hidden.txt"), "EXCLUDED").unwrap();
    fs::write(root.join(":literal 東京.md"), "Hello\nWorld").unwrap();
    let cancel = AtomicBool::new(false);
    let View::List(list) = run(&root, None, &cancel).unwrap() else {
        panic!()
    };
    assert_eq!(list.branch(), "notes");
    assert!(list.initial());
    assert_eq!(list.rows.len(), 3);
    let file = list
        .rows
        .iter()
        .find(|r| r.path.starts_with(':'))
        .unwrap()
        .clone();
    let View::Patch(patch) = run(&root, Some((list.stamp, file, 3)), &cancel).unwrap() else {
        panic!()
    };
    assert_eq!(patch.added, 2);
    assert_eq!(patch.lines[1], "+World");
    assert_eq!(patch.removed, 0);
    assert!(!root.join(".git/index").exists());
    assert!(!root.join(".git/index.lock").exists());
}

#[test]
fn changes_recheck_the_repository_and_never_follow_untracked_links() {
    let (temp, root) = project();
    let other = temp.path().join("outside");
    fs::write(&other, "private").unwrap();
    symlink(&other, root.join("redirect")).unwrap();
    let cancel = AtomicBool::new(false);
    let View::List(list) = run(&root, None, &cancel).unwrap() else {
        panic!()
    };
    let file = list.rows.first().unwrap().clone();
    assert!(matches!(
        run(&root, Some((list.stamp.clone(), file.clone(), 3)), &cancel),
        Err(PREVIEW)
    ));
    fs::write(root.join(".git/HEAD"), "ref: refs/heads/b\n").unwrap();
    assert!(matches!(
        run(&root, Some((list.stamp, file, 3)), &cancel),
        Err(CHANGED)
    ));
    symlink(&other, root.join(".git/index")).unwrap();
    assert!(Source::read(&root).is_err());
}

#[test]
fn review_is_explicit_never_discovers_ancestor_repositories_and_cancels_on_chat_switch() {
    let (_t, root) = project();
    fs::create_dir(root.join("child")).unwrap();
    assert!(Source::read(&root.join("child")).is_err());
    let mut view = Changes::default();
    let owner = Owner {
        chat: "alpha".into(),
        root: root.clone(),
    };
    view.poll(Some(&owner), 3);
    view.request(&owner, 3, None);
    assert!(!view.busy());
    view.open = true;
    view.request(&owner, 3, None);
    let flag = view.job.as_ref().unwrap().cancel.clone();
    let other = Owner {
        chat: "bravo".into(),
        root,
    };
    view.poll(Some(&other), 3);
    assert!(flag.load(Ordering::Acquire));
    assert!(!view.busy() && view.list.is_none() && view.patch.is_none());
    assert!(!view.active(&other, 3));
    view.request(&other, 3, None);
    view.poll(Some(&other), 4);
    assert!(!view.busy() && !view.active(&other, 4));
}

#[test]
fn line_numbers_follow_multiple_hunks_empty_context_and_missing_newline() {
    let lines = [
        "@@ -10,2 +6,2 @@ sample",
        " same",
        "-old",
        "+new",
        "\\ No newline at end of file",
        "@@ -66 +44 @@",
        "+item",
    ];
    let lines: Vec<_> = lines.into_iter().map(str::to_string).collect();
    let numbers = line_numbers(&lines, false).unwrap();
    assert_eq!(numbers[0], [None, None]);
    assert_eq!(numbers[1], [Some(10), Some(6)]);
    assert_eq!(numbers[2], [Some(11), None]);
    assert_eq!(numbers[3], [None, Some(7)]);
    assert_eq!(numbers[4], [None, None]);
    assert_eq!(numbers[6], [None, Some(44)]);
    assert_eq!(
        line_numbers(&["+added".into()], true).unwrap(),
        [[None, Some(1)]]
    );
    assert!(line_numbers(&["@@ -2 +3oops @@".into()], false).is_err());
}

#[test]
fn linked_worktrees_require_an_exact_backlink_and_use_their_own_head() {
    let (temp, root) = project();
    let linked = temp.path().canonicalize().unwrap().join("Linked 東京");
    let admin = root.join(".git/worktrees/link");
    fs::create_dir(&linked).unwrap();
    fs::create_dir_all(&admin).unwrap();
    fs::write(
        linked.join(".git"),
        format!("gitdir: {}\n", admin.display()),
    )
    .unwrap();
    fs::write(admin.join("commondir"), "../..\n").unwrap();
    fs::write(admin.join("HEAD"), "ref: refs/heads/branch2\n").unwrap();
    fs::write(admin.join("gitdir"), root.join(".git").to_str().unwrap()).unwrap();
    assert!(Source::read(&linked).is_err());
    fs::write(admin.join("gitdir"), linked.join(".git").to_str().unwrap()).unwrap();
    fs::write(linked.join("notes.txt"), "linked").unwrap();
    let View::List(list) = run(&linked, None, &AtomicBool::new(false)).unwrap() else {
        panic!()
    };
    assert_eq!(list.branch(), "branch2");
    assert_eq!(list.rows[0].path, "notes.txt");
    assert_eq!(Source::read(&root).unwrap().stamp.branch, "notes");
    fs::write(admin.join("commondir"), "../../..\n").unwrap();
    assert!(Source::read(&linked).is_err());
}

#[test]
fn review_fails_closed_on_changed_hidden_or_oversized_metadata_and_cancel() {
    let (_t, root) = project();
    assert!(run(&root, None, &AtomicBool::new(true)).is_err());
    for invalid in [
        "ref: refs/heads/../../outside\n",
        "ref: refs/heads/branch\u{202e}1\n",
        "bogus\n",
    ] {
        fs::write(root.join(".git/HEAD"), invalid).unwrap();
        assert!(Source::read(&root).is_err());
    }
    fs::write(root.join(".git/HEAD"), "01".repeat(20)).unwrap();
    assert!(
        Source::read(&root)
            .unwrap()
            .stamp
            .branch
            .starts_with("Detached")
    );
    fs::write(root.join(".git/index.lock"), "test").unwrap();
    assert!(Source::read(&root).is_err());
    fs::remove_file(root.join(".git/index.lock")).unwrap();
    fs::File::create(root.join(".git/index"))
        .unwrap()
        .set_len(16 * 1024 * 1024 + 1)
        .unwrap();
    assert!(Source::read(&root).is_err());
}

#[test]
fn untracked_binary_and_control_text_have_no_rendered_preview() {
    let (_t, root) = project();
    let cancel = AtomicBool::new(false);
    for value in ["raw\0file", "a\u{202e}b", "a\x1b[Z", "a\rb"] {
        fs::write(root.join("sample"), value).unwrap();
        let View::List(list) = run(&root, None, &cancel).unwrap() else {
            panic!()
        };
        assert!(matches!(
            run(&root, Some((list.stamp, list.rows[0].clone(), 3)), &cancel),
            Err(PREVIEW)
        ));
    }
}
