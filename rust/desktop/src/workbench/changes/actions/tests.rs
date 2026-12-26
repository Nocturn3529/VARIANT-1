use super::*;
use std::os::unix::fs::symlink;
use tempfile::TempDir;

fn project() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap().join("review-local");
    fs::create_dir_all(root.join(".git/objects")).unwrap();
    fs::write(root.join(".git/HEAD"), "ref: refs/heads/topic\n").unwrap();
    fs::write(root.join("a.md"), "first\n").unwrap();
    fs::write(root.join("b.md"), "other\n").unwrap();
    (dir, root)
}

fn reviewed(root: &Path, side: Side, op: Operation) -> (Stamp, Patch) {
    let stop = AtomicBool::new(false);
    let View::List(list) = run(root, None, &stop).unwrap() else {
        panic!()
    };
    let item = list
        .rows
        .iter()
        .find(|c| c.path == "a.md" && c.side == side)
        .unwrap();
    let View::Patch(mut patch) =
        run(root, Some((list.stamp.clone(), item.clone(), 3)), &stop).unwrap()
    else {
        panic!()
    };
    patch.intent.as_mut().unwrap().choice = Some((op, Instant::now() + Duration::from_secs(40)));
    (list.stamp, patch)
}

#[test]
fn only_the_selected_index_entry_changes_and_worktree_restore_is_explicit() {
    let (_dir, root) = project();
    let stop = AtomicBool::new(false);
    let (stamp, patch) = reviewed(&root, Side::Working, Operation::Stage);
    assert!(!root.join(".git/index").exists());
    execute(&root, stamp, patch, &stop).unwrap();
    assert!(root.join(".git/index").is_file());
    fs::write(root.join("a.md"), "later\n").unwrap();
    let (stamp, patch) = reviewed(&root, Side::Working, Operation::Discard);
    execute(&root, stamp, patch, &stop).unwrap();
    assert_eq!(fs::read_to_string(root.join("a.md")).unwrap(), "first\n");
    let (stamp, patch) = reviewed(&root, Side::Staged, Operation::Unstage);
    execute(&root, stamp, patch, &stop).unwrap();
    let View::List(list) = run(&root, None, &stop).unwrap() else {
        panic!()
    };
    assert_eq!(list.rows.len(), 2);
    assert!(list.rows.iter().all(|r| r.status == "New"));
    assert!(!root.join(".git/index.lock").exists());
}

#[test]
fn changes_cancellation_and_a_foreign_index_lock_invalidate_review() {
    let (_dir, root) = project();
    let stop = AtomicBool::new(false);
    let (stamp, patch) = reviewed(&root, Side::Working, Operation::Stage);
    fs::write(root.join("a.md"), "replacement").unwrap();
    assert!(execute(&root, stamp, patch, &stop).is_err());
    let (stamp, patch) = reviewed(&root, Side::Working, Operation::Stage);
    assert!(execute(&root, stamp, patch, &AtomicBool::new(true)).is_err());
    let (stamp, patch) = reviewed(&root, Side::Working, Operation::Stage);
    fs::write(root.join(".git/index.lock"), b"busy").unwrap();
    assert!(execute(&root, stamp, patch, &stop).is_err());
    assert_eq!(fs::read(root.join(".git/index.lock")).unwrap(), b"busy");
    assert!(!root.join(".git/index").exists());
}

#[test]
fn never_discards_a_new_file_or_stages_through_a_replacement_link() {
    let (_dir, root) = project();
    let stop = AtomicBool::new(false);
    let (stamp, patch) = reviewed(&root, Side::Working, Operation::Discard);
    assert!(execute(&root, stamp, patch, &stop).is_err());
    let (stamp, patch) = reviewed(&root, Side::Working, Operation::Stage);
    fs::remove_file(root.join("a.md")).unwrap();
    symlink("b.md", root.join("a.md")).unwrap();
    assert!(execute(&root, stamp, patch, &stop).is_err());
    assert!(!root.join(".git/index").exists());
    assert_eq!(fs::read(root.join("b.md")).unwrap(), b"other\n");
}

#[test]
fn leaving_a_pending_write_keeps_the_exit_guard_until_the_worker_finishes() {
    let (_dir, root) = project();
    let owner = Owner {
        root: root.clone(),
        chat: "a".into(),
    };
    let other = Owner {
        root: root.clone(),
        chat: "b".into(),
    };
    let mut files = crate::workbench::Files::default();
    for destination in [None, Some(&other)] {
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        files.changes = Changes {
            open: true,
            owner: Some(owner.clone()),
            epoch: 7,
            job: Some(Job {
                cancel: cancel.clone(),
                rx,
                write_chat: Some("a".into()),
            }),
            ..Default::default()
        };
        assert!(files.busy() && files.locked("a"));
        files.changes.poll(destination, 7);
        assert!(cancel.load(Ordering::Acquire));
        assert!(files.busy() && files.locked("a") && !files.locked("b"));
        assert!(!files.changes.active(&owner, 7));
        files.changes.request(&other, 7, None);
        assert!(!files.changes.active(&other, 7));
        if destination.is_some() {
            assert!(tx.send(run(&root, None, &AtomicBool::new(false))).is_ok());
        }
        drop(tx);
        files.changes.poll(Some(&owner), 7);
        assert!(!files.busy() && !files.locked("a"));
        assert!(files.changes.list.is_none() && files.changes.patch.is_none());
        assert_eq!(
            files.changes.notice.take().unwrap().contains("unconfirmed"),
            destination.is_none()
        );
    }
}

#[test]
fn conversion_attributes_invalidate_review_without_writing_raw_bytes_to_the_index() {
    let (_dir, root) = project();
    let stop = AtomicBool::new(false);
    fs::write(root.join("a.md"), "first\r\n").unwrap();
    let (stamp, patch) = reviewed(&root, Side::Working, Operation::Stage);
    fs::write(root.join(".gitattributes"), "*.md text eol=crlf\n").unwrap();
    assert!(execute(&root, stamp, patch, &stop).is_err());
    assert!(!root.join(".git/index").exists());
    let View::List(list) = run(&root, None, &stop).unwrap() else {
        panic!()
    };
    let file = list.rows.iter().find(|c| c.path == "a.md").unwrap().clone();
    let View::Patch(patch) = run(&root, Some((list.stamp, file, 3)), &stop).unwrap() else {
        panic!()
    };
    assert!(patch.intent.is_none());
}

#[test]
fn changed_index_changed_file_and_expired_consent_block_partial_staging() {
    let (_dir, root) = project();
    let stop = AtomicBool::new(false);
    let text = (0..40).map(|i| format!("line {i}\n")).collect::<String>();
    fs::write(root.join("a.md"), &text).unwrap();
    let (stamp, patch) = reviewed(&root, Side::Working, Operation::Stage);
    execute(&root, stamp, patch, &stop).unwrap();
    let edited = text
        .replace("line 1\n", "first\n")
        .replace("line 35\n", "last\n");
    fs::write(root.join("a.md"), &edited).unwrap();
    let index = fs::read(root.join(".git/index")).unwrap();
    let offer = || reviewed(&root, Side::Working, Operation::StageHunk(0));
    let (stamp, mut patch) = offer();
    assert_eq!(
        patch.intent.as_ref().unwrap().hunk(0),
        Some(Operation::StageHunk(0))
    );
    patch.intent.as_mut().unwrap().choice = Some((Operation::StageHunk(0), Instant::now()));
    assert_eq!(execute(&root, stamp, patch, &stop), Err(CHANGED));
    let (stamp, patch) = offer();
    fs::write(root.join("a.md"), edited.replace("last", "elsewhere")).unwrap();
    assert_eq!(execute(&root, stamp, patch, &stop), Err(CHANGED));
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
    let (stamp, patch) = offer();
    fs::write(root.join(".git/index"), b"replacement").unwrap();
    assert_eq!(execute(&root, stamp, patch, &stop), Err(CHANGED));
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), b"replacement");
}
