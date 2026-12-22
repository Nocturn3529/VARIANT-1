use super::super::{Changes, Owner, git};
use super::*;
use std::{fs, os::unix::fs::symlink, path::PathBuf, process::Command};
use tempfile::TempDir;

// Only disposable repos. Plumbing creates precise parent graphs without a
// working checkout, identities from disk, external remotes or hooks.
struct Repo {
    _temp: TempDir,
    root: PathBuf,
}

impl Repo {
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap().join("test Ω");
        fs::create_dir(&root).unwrap();
        let repo = Self { _temp: temp, root };
        repo.run(&["init", "-q", "--template="]);
        repo.write(".git/HEAD", "ref: refs/heads/topic\n");
        repo
    }
    fn run(&self, args: &[&str]) -> String {
        let out = Command::new(git::executable().unwrap())
            .current_dir(&self.root)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.root.parent().unwrap())
            .envs([
                ("GIT_CONFIG_NOSYSTEM", "1"),
                ("GIT_CONFIG_GLOBAL", "/dev/null"),
                ("GIT_ALLOW_PROTOCOL", ""),
                ("GIT_COMMITTER_EMAIL", "tester@example.invalid"),
                ("GIT_AUTHOR_EMAIL", "tester@example.invalid"),
                ("GIT_COMMITTER_NAME", "Local Test"),
                ("GIT_AUTHOR_NAME", "Local Test"),
            ])
            .args(["--literal-pathspecs", "-c", "core.hooksPath=/dev/null"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?} {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }
    fn write(&self, name: &str, data: &str) {
        let path = self.root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }
    fn snapshot(&self, subject: &str, parents: &[&str]) -> String {
        self.run(&["add", "-A", "--", "."]);
        let tree = self.run(&["write-tree"]);
        let mut args = vec!["commit-tree", &tree, "-m", subject];
        for parent in parents {
            args.extend(["-p", parent]);
        }
        let id = self.run(&args);
        self.write(".git/refs/heads/topic", &format!("{id}\n"));
        id
    }
    fn read(&self, h: &mut History, action: Action) {
        h.load(&self.root, action, &AtomicBool::new(false));
        assert_eq!(h.error, None);
    }
}

#[test]
fn branch_net_and_selected_edits_differ_when_a_change_is_reverted() {
    let repo = Repo::new();
    repo.write(":literal 東京", "one\n");
    let initial = repo.snapshot("Start", &[]);
    repo.write(
        ".git/refs/remotes/origin/HEAD",
        "ref: refs/remotes/origin/main\n",
    );
    repo.write(
        ".git/packed-refs",
        &format!("{initial} refs/remotes/origin/main\n{initial} refs/heads/topic\n"),
    );
    repo.write(":literal 東京", "two\n");
    let change = repo.snapshot("Edit", &[&initial]);
    repo.write(":literal 東京", "one\n");
    repo.write("-binary", "\0image\n");
    let revert = repo.snapshot("Undo and add binary", &[&change]);
    repo.write(":literal 東京", "uncommitted content\n");
    repo.write(
        ".git/config",
        "[include]\npath = invalid-file\n[diff]\nexternal = false\n",
    );
    repo.write(".git/invalid-file", "invalid [");
    let index = fs::read(repo.root.join(".git/index")).unwrap();
    let mut h = History::default();
    repo.read(&mut h, Action::Open);
    assert_eq!(h.count, Some(2));
    assert_eq!(h.scope.range, Range::Unique);
    assert_eq!(h.commits.len(), 2);
    assert_eq!(h.commits[0].oid, revert);
    assert_eq!(h.commits[1].oid, change);
    assert_eq!(
        h.commits[0].totals.unwrap(),
        Totals {
            files: 2,
            added: 1,
            removed: 1,
            binary: 1
        }
    );
    assert_eq!(h.commits[0].author, "Local Test");
    repo.read(&mut h, Action::Branch);
    let branch = h.comparison.take().unwrap();
    assert_eq!(
        branch.totals,
        Totals {
            files: 1,
            added: 0,
            removed: 0,
            binary: 1
        }
    );
    assert_eq!(branch.files[0].change.path, "-binary");
    h.toggle(0, false);
    h.toggle(1, true);
    repo.read(&mut h, Action::Selected);
    let selected = h.comparison.as_ref().unwrap();
    assert!(selected.selected);
    assert_eq!(
        selected.totals,
        Totals {
            files: 2,
            added: 2,
            removed: 2,
            binary: 1
        }
    );
    assert_eq!(selected.files[1].change.status, "Multiple");
    repo.read(&mut h, Action::Preview(1, 15));
    let patch = h.patch.as_ref().unwrap();
    assert_eq!(
        patch
            .lines
            .iter()
            .filter(|s| s.starts_with("Commit "))
            .count(),
        2
    );
    assert!(patch.lines.contains(&"+two".into()));
    assert!(patch.lines.contains(&"+one".into()));
    assert!(patch.lines.iter().all(|s| !s.contains("uncommitted")));
    assert_eq!((patch.added, patch.removed), (2, 2));
    assert_eq!(fs::read(repo.root.join(".git/index")).unwrap(), index);
    // Moving only a remote ref must retire even a previously valid preview.
    repo.write(".git/refs/remotes/origin/main", &change);
    h.load(&repo.root, Action::Preview(1, 60), &AtomicBool::new(false));
    assert_eq!(h.error, Some(CHANGED));
    assert!(h.commits.is_empty() && h.patch.is_none() && h.comparison.is_none());
}

#[test]
fn roots_merges_renames_empty_and_unrelated_branches() {
    let repo = Repo::new();
    repo.write("old", "unchanged\n");
    let first = repo.snapshot("Base", &[]);
    repo.write(".git/refs/heads/base", &first);
    let empty = repo.snapshot("Empty", &[&first]);
    fs::rename(repo.root.join("old"), repo.root.join("new file")).unwrap();
    let other = repo.snapshot("Rename", &[&first]);
    let merge = repo.snapshot("Merge", &[&empty, &other]);
    repo.write(".git/refs/heads/merged", &merge);
    let unrelated = repo.snapshot("Separate", &[]);
    repo.write(".git/refs/heads/other", &unrelated);
    repo.write(".git/refs/heads/topic", &merge);
    let mut h = History::default();
    repo.read(&mut h, Action::Open);
    assert_eq!(h.scope.base, None);
    assert_eq!(h.commits.len(), 4);
    assert!(h.commits[0].merge);
    assert_eq!(h.commits[0].parent.as_deref(), Some(empty.as_str()));
    assert_eq!(h.commits[0].totals.unwrap().files, 1);
    let index = |h: &History, id: &str| h.commits.iter().position(|c| c.oid == id).unwrap();
    assert_eq!(
        h.commits[index(&h, &empty)].totals.unwrap(),
        Totals::default()
    );
    h.toggle(0, false);
    repo.read(&mut h, Action::Selected);
    assert_eq!(
        h.comparison.as_ref().unwrap().files[0].original(),
        Some("old")
    );
    repo.read(&mut h, Action::Preview(0, 3));
    assert!(
        h.patch
            .as_ref()
            .unwrap()
            .lines
            .contains(&"rename to new file".into())
    );
    h.clear_selection();
    h.toggle(index(&h, &first), false);
    repo.read(&mut h, Action::Selected);
    repo.read(&mut h, Action::Preview(0, 3));
    assert!(
        h.patch
            .as_ref()
            .unwrap()
            .lines
            .contains(&"+unchanged".into())
    );
    let mut scope = h.scope;
    scope.range = Range::All;
    repo.read(&mut h, Action::Browse(scope));
    assert_eq!(h.commits.len(), 5);
    assert!(h.selected.is_empty());
    assert!(h.patch.is_none() && h.comparison.is_none());
    scope.base = h.catalog.branches.iter().position(|b| b.name == "base");
    scope.range = Range::Unique;
    repo.read(&mut h, Action::Browse(scope));
    assert_eq!(h.commits.len(), 3);
    repo.read(&mut h, Action::Branch);
    assert_eq!(
        h.comparison.as_ref().unwrap().files[0].change.status,
        "Renamed"
    );
    scope.base = h.catalog.branches.iter().position(|b| b.name == "other");
    h.load(&repo.root, Action::Browse(scope), &AtomicBool::new(false));
    assert_eq!(h.error, Some(BASE));
    assert!(h.common.is_none());
    assert_eq!(h.scope.range, Range::Full);
}

#[test]
fn invalid_paths_refs_and_hidden_metadata_do_not_turn_into_controls() {
    let repo = Repo::new();
    let mut h = History::default();
    repo.read(&mut h, Action::Open);
    assert!(h.catalog.branches.is_empty());
    repo.write("a\nb", "bad path\n");
    let head = repo.snapshot("Title\u{202e} spoof", &[]);
    repo.read(&mut h, Action::Open);
    assert!(h.commits[0].subject.contains('�'));
    assert!(h.commits[0].totals.is_none());
    h.toggle(0, false);
    h.load(&repo.root, Action::Selected, &AtomicBool::new(false));
    assert!(h.error.is_some());
    assert!(h.comparison.is_none());
    repo.write(".git/refs/heads/wrong", "--help\n");
    h.load(&repo.root, Action::Open, &AtomicBool::new(false));
    assert!(h.error.is_some() && h.commits.is_empty());
    fs::remove_file(repo.root.join(".git/refs/heads/wrong")).unwrap();
    symlink("topic", repo.root.join(".git/refs/heads/link")).unwrap();
    h.load(&repo.root, Action::Open, &AtomicBool::new(false));
    assert!(h.error.is_some() && h.commits.is_empty());
    assert!(log(format!("{head}\0\0A\x0012\0").as_bytes(), 40).is_err());
    assert!(log(b"--flag\0\0A\x0012\0title\0", 40).is_err());
}

#[test]
fn changes_forget_the_review_on_chat_or_epoch_changes() {
    let repo = Repo::new();
    let owner = Owner {
        chat: "a".into(),
        root: repo.root.clone(),
    };
    let other = Owner {
        chat: "b".into(),
        root: repo.root.clone(),
    };
    for (chat, epoch) in [(&other, 7), (&owner, 8)] {
        let mut model = Changes {
            owner: Some(owner.clone()),
            epoch: 7,
            history: Some(Box::default()),
            open: true,
            ..Changes::default()
        };
        model.browse(chat, epoch, Action::Open);
        assert!(!model.busy());
        model.poll(Some(chat), epoch);
        assert!(model.history.is_none());
    }
}

#[test]
fn paging_keeps_the_snapshot_and_selected_rows_and_caps_the_range() {
    let repo = Repo::new();
    repo.write("a", "first\n");
    let first = repo.snapshot("First", &[]);
    let tree = repo.run(&["write-tree"]);
    let mut head = first.clone();
    for i in 1..=MAX_SELECTED {
        head = repo.run(&[
            "commit-tree",
            &tree,
            "-p",
            &head,
            "-m",
            &format!("Number {i}"),
        ]);
    }
    repo.write(".git/refs/heads/topic", &head);
    repo.write(".git/HEAD", &head);
    let mut h = History::default();
    repo.read(&mut h, Action::Open);
    assert!(h.catalog.branches[h.scope.tip].current);
    assert_eq!(h.commits.len(), PAGE);
    assert!(h.more);
    h.toggle(0, false);
    repo.read(&mut h, Action::More);
    assert_eq!(h.selected, [0]);
    assert!(h.more);
    repo.read(&mut h, Action::More);
    assert_eq!(h.commits.len(), MAX_SELECTED + 1);
    assert!(!h.more);
    assert_eq!(h.commits[MAX_SELECTED].oid, first);
    h.toggle(MAX_SELECTED, true);
    assert!(h.error.is_some());
    assert_eq!(h.selected, [0]);
    h.toggle(MAX_SELECTED - 1, true);
    assert_eq!(h.selected.len(), MAX_SELECTED);
    h.toggle(MAX_SELECTED, false);
    assert_eq!(h.selected.len(), MAX_SELECTED);
    assert!(h.error.is_some());
    h.toggle(0, false);
    h.toggle(MAX_SELECTED, false);
    repo.read(&mut h, Action::Selected);
    assert_eq!(h.comparison.unwrap().totals.added, 1);
}
