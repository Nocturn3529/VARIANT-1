use super::*;
use std::fs;
use std::thread;

fn primary(root: &Path, mode: Mode) -> Owner {
    match acquire(root, mode).unwrap() {
        Entry::Primary(owner) => owner,
        Entry::Forwarded => panic!("unexpected request"),
    }
}

fn drain(owner: &Owner, mut done: impl FnMut() -> bool) -> usize {
    let stop = Instant::now() + TIMEOUT;
    let mut calls = 0;
    while !done() {
        assert!(Instant::now() < stop);
        owner.poll(|| calls += 1).unwrap();
        thread::sleep(Duration::from_millis(2));
    }
    calls
}

#[test]
fn only_the_matching_live_owner_can_acknowledge() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_owned();
    let modes = [Mode::Native, Mode::Trial, Mode::Adapter, Mode::Python];
    for mode in modes {
        drop(primary(&root, mode));
    }
    for (index, mode) in modes.into_iter().enumerate() {
        let owner = primary(&root, mode);
        let other = tempfile::tempdir().unwrap();
        let other_owner = primary(other.path(), mode);
        for (j, wrong) in modes.into_iter().enumerate() {
            if j != index {
                assert!(
                    matches!(acquire(&root, wrong), Err(e) if e.kind() == io::ErrorKind::AlreadyExists)
                );
            }
        }
        assert!(!owner.poll(|| panic!()).unwrap());
        thread::scope(|scope| {
            let sender = scope.spawn(|| acquire(&root, mode));
            assert_eq!(drain(&owner, || sender.is_finished()), 1);
            assert!(matches!(sender.join().unwrap(), Ok(Entry::Forwarded)));
        });
        assert!(!other_owner.poll(|| panic!()).unwrap());
        assert!(!owner.poll(|| panic!()).unwrap());
        for item in fs::read_dir(&root).unwrap() {
            let entry = item.unwrap();
            assert!(files().any(|file| entry.file_name() == file));
            assert_eq!(entry.metadata().unwrap().len(), 0);
        }
    }
}

#[test]
fn simultaneous_requests_have_separate_receipts() {
    let root = tempfile::tempdir().unwrap();
    let owner = primary(root.path(), Mode::Native);
    thread::scope(|scope| {
        let senders = (0..4)
            .map(|_| scope.spawn(|| acquire(root.path(), Mode::Native)))
            .collect::<Vec<_>>();
        let count = drain(&owner, || senders.iter().all(|s| s.is_finished()));
        for sender in senders {
            assert!(matches!(sender.join().unwrap(), Ok(Entry::Forwarded)));
        }
        assert_eq!(count, 4);
    });
}

#[test]
fn an_old_request_cannot_steal_focus_on_a_later_poll() {
    let root = tempfile::tempdir().unwrap();
    let owner = primary(root.path(), Mode::Trial);
    let result = enter(root.path(), Mode::Trial, Duration::from_millis(60));
    assert!(matches!(result, Err(e) if e.kind() == io::ErrorKind::TimedOut));
    assert!(!owner.poll(|| panic!()).unwrap());
    let orphan = Slot::open(root.path(), Mode::Trial.files()[1], false).unwrap();
    assert!(orphan.claim().unwrap());
    assert!(!owner.poll(|| panic!()).unwrap());
    drop(orphan);
    drop(owner);
    let next = primary(root.path(), Mode::Trial);
    assert!(!next.poll(|| panic!()).unwrap());
}

#[test]
fn losing_the_owner_never_counts_as_forwarding() {
    let root = tempfile::tempdir().unwrap();
    let owner = primary(root.path(), Mode::Native);
    thread::scope(|scope| {
        let sender = scope.spawn(|| acquire(root.path(), Mode::Native));
        wait(Instant::now(), TIMEOUT, || owner.channel.request.busy()).unwrap();
        drop(owner);
        assert!(sender.join().unwrap().is_err());
    });
    drop(primary(root.path(), Mode::Native));
}

#[test]
fn receipt_is_sent_only_after_requesting_focus() {
    let root = tempfile::tempdir().unwrap();
    let owner = primary(root.path(), Mode::Adapter);
    thread::scope(|scope| {
        let sender = scope.spawn(|| acquire(root.path(), Mode::Adapter));
        wait(Instant::now(), TIMEOUT, || {
            owner.poll(|| {
                thread::sleep(RETRY * 3);
                assert!(!sender.is_finished());
            })
        })
        .unwrap();
        assert!(matches!(sender.join().unwrap(), Ok(Entry::Forwarded)));
    });
}

#[test]
fn invalid_existing_files_are_untouched() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let file = root.join(WINDOW_LOCK);
    fs::write(&file, "unrelated content").unwrap();
    assert!(acquire(root, Mode::Native).is_err());
    assert_eq!(fs::read_to_string(&file).unwrap(), "unrelated content");
    fs::remove_file(&file).unwrap();
    let other = tempfile::NamedTempFile::new().unwrap();
    fs::hard_link(other.path(), &file).unwrap();
    assert!(acquire(root, Mode::Native).is_err());
    assert!(file.exists());
    assert_eq!(other.as_file().metadata().unwrap().len(), 0);
}

#[cfg(unix)]
#[test]
fn linked_and_substituted_roots_are_not_signalled() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("profile");
    fs::create_dir(&root).unwrap();
    let other = tempfile::tempdir().unwrap();
    symlink(other.path(), root.join(CLIENT)).unwrap();
    assert!(acquire(&root, Mode::Native).is_err());
    assert!(fs::read_dir(other.path()).unwrap().next().is_none());
    fs::remove_file(root.join(CLIENT)).unwrap();
    let owner = primary(&root, Mode::Native);
    thread::scope(|scope| {
        let sender = scope.spawn(|| enter(&root, Mode::Native, Duration::from_millis(300)));
        wait(Instant::now(), TIMEOUT, || owner.channel.request.busy()).unwrap();
        fs::rename(&root, temp.path().join("first")).unwrap();
        fs::create_dir(&root).unwrap();
        drop(primary(&root, Mode::Native));
        assert!(owner.poll(|| panic!()).is_err());
        assert!(sender.join().unwrap().is_err());
    });
}
