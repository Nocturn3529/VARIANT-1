use super::*;
use crate::workbench::{Done, Location};
use std::{
    io,
    path::PathBuf,
    time::{Duration, Instant},
};

pub(crate) struct Jump {
    pub(in crate::workbench) path: PathBuf,
    line: u32,
    expected: String,
    root: disk::Node,
}

impl Jump {
    pub(in crate::workbench) fn open(self, root: &Path) -> io::Result<Done> {
        let stale = || io::Error::other("This line changed. Refresh Review and choose it again.");
        let path = self.path;
        let parent = path.parent().ok_or_else(stale)?;
        let directory = disk::list(root, parent, Some(self.root))?;
        let file = directory
            .entries
            .iter()
            .find(|e| !e.folder && directory.path.join(&e.name) == path)
            .ok_or_else(stale)?;
        #[cfg(windows)]
        let at = Location::new(directory.location, file.node);
        #[cfg(not(windows))]
        let at: Location = {
            let _ = file;
            directory.location
        };
        let loaded = disk::load(root, &path, at)?;
        if loaded
            .text
            .body
            .lines()
            .nth(self.line.saturating_sub(1) as usize)
            != Some(self.expected.as_str())
        {
            return Err(stale());
        }
        Ok(Done::Jump(path, loaded, self.line, Box::new(directory)))
    }
}

impl List {
    pub fn jump(&self, patch: &Patch, index: usize) -> Option<Jump> {
        if patch.file.side != Side::Working
            || !valid_path(&patch.file.path)
            || !self.rows.contains(&patch.file)
        {
            return None;
        }
        let line = patch.numbers.get(index)?[1].filter(|n| *n > 0)?;
        let expected = patch
            .lines
            .get(index)?
            .strip_prefix(['+', ' '])?
            .trim_start_matches('\u{feff}')
            .to_owned();
        Some(Jump {
            path: PathBuf::from(&patch.file.path),
            line,
            expected,
            root: self.stamp.root,
        })
    }
}

pub(super) type Update = (List, Option<Patch>, Option<Patch>);
struct Scan {
    rx: Receiver<Check<Update>>,
    cancel: Arc<AtomicBool>,
}
impl Drop for Scan {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

#[derive(Default)]
pub(crate) struct Live {
    pub held: Option<Patch>,
    pub jump: Option<Jump>,
    context: usize,
    scan: Option<Scan>,
    last: Option<Instant>,
}

impl Live {
    pub(crate) fn cancel(&mut self, clear: bool) {
        self.scan = None;
        self.last = Some(Instant::now());
        self.jump = None;
        if clear {
            self.context = 3;
            self.held = None;
        }
    }
    pub fn context(&self) -> usize {
        self.context.max(3)
    }
    pub fn hold(&mut self, patch: Option<Patch>) {
        self.cancel(false);
        self.held = patch;
    }
}

fn update(
    root: &Path,
    node: disk::Node,
    first: Option<Change>,
    second: Option<Change>,
    context: usize,
    cancel: &AtomicBool,
) -> Check<Update> {
    let source = Source::read(root)?;
    if node != source.stamp.root {
        return Err(CHANGED);
    }
    let git = Git::new(root, &source, cancel)?;
    if Source::read(root)?.stamp != source.stamp {
        return Err(CHANGED);
    }
    let rows = parse(&git.status()?)?;
    let preview = |change: Option<Change>| {
        change
            .filter(|item| rows.contains(item))
            .map(|item| Patch::read(root, &git, item, context))
            .transpose()
    };
    let first = preview(first)?;
    let second = preview(second)?;
    if cancel.load(Ordering::Acquire) || Source::read(root)?.stamp != source.stamp {
        return Err(CHANGED);
    }
    Ok((
        List {
            stamp: source.stamp.clone(),
            rows,
        },
        first,
        second,
    ))
}

impl Changes {
    // A manual refresh revalidates both sides of a pinned comparison, keeping
    // the exact path AND side. A disappeared or newly staged file drops out.
    pub fn refresh(&mut self, owner: &Owner, epoch: u64, context: usize) {
        if !self.active(owner, epoch) || self.busy() || self.history.is_some() {
            return;
        }
        #[cfg(target_os = "macos")]
        if self.reviewing_change() {
            return;
        }
        let Some(list) = self.list.as_ref().filter(|_| self.error.is_none()) else {
            self.request(owner, epoch, None);
            return;
        };
        let node = list.stamp.root;
        let first = self.patch.as_ref().map(|p| p.file.clone());
        let second = self.live.held.as_ref().map(|p| p.file.clone());
        let root = owner.root.clone();
        let context = context.clamp(3, 1000);
        self.live.cancel(false);
        self.spawn(move |stop| {
            let data = update(&root, node, first, second, context, stop)?;
            Ok(View::Refreshed(Box::new(data), context))
        });
    }

    pub(super) fn accept_update(&mut self, (list, patch, held): Update, context: usize) {
        self.list = Some(list);
        self.patch = patch;
        self.live.held = held;
        self.live.context = context;
    }

    // Run only for visible, previously opened, read-only working comparisons.
    // The existing display remains usable while a bounded status check is running.
    pub fn observe(&mut self, owner: &Owner, epoch: u64) {
        #[cfg(target_os = "macos")]
        if self.reviewing_change() {
            return;
        }
        if !self.active(owner, epoch)
            || self.busy()
            || self.history.is_some()
            || self.error.is_some()
        {
            return;
        }
        let Some(list) = &self.list else {
            return;
        };
        if let Some(scan) = &self.live.scan {
            match scan.rx.try_recv() {
                Err(TryRecvError::Empty) => return,
                Ok(Ok(data)) => self.accept_update(data, self.live.context()),
                _ => {
                    self.error = Some("Review could not refresh. Check the project and refresh.");
                    self.live.held = None;
                    self.patch = None;
                }
            }
            self.live.scan = None;
            return;
        }
        if self
            .live
            .last
            .is_some_and(|t| t.elapsed() < Duration::from_secs(5))
        {
            return;
        }
        let node = list.stamp.root;
        let first = self.patch.as_ref().map(|p| p.file.clone());
        let second = self.live.held.as_ref().map(|p| p.file.clone());
        let context = self.live.context();
        let root = owner.root.clone();
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        self.live.last = Some(Instant::now());
        if std::thread::Builder::new()
            .name("visible-changes".into())
            .spawn(move || {
                let _ = tx.send(update(&root, node, first, second, context, &stop));
            })
            .is_ok()
        {
            self.live.scan = Some(Scan { rx, cancel });
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::workbench::{Action, Workspace};
    use std::fs;

    fn comparison() -> (tempfile::TempDir, PathBuf, List, Patch) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir_all(root.join(".git/objects")).unwrap();
        fs::write(root.join(".git/HEAD"), "ref: refs/heads/test\n").unwrap();
        fs::create_dir(root.join("src")).unwrap();
        fs::write(root.join("src/data"), "one\ntwo\n").unwrap();
        let list = List {
            stamp: Source::read(&root).unwrap().stamp,
            rows: parse(b"MM src/data\0").unwrap(),
        };
        let patch = Patch::parse(
            list.rows[0].clone(),
            b"diff --git a/src/data b/src/data\n@@ -1,2 +1,2 @@\n one\n-before\n+two\n",
            false,
        )
        .unwrap();
        (dir, root, list, patch)
    }

    #[test]
    fn line_jump_requires_a_current_working_line_and_keeps_an_existing_draft() {
        let (_temp, root, list, mut patch) = comparison();
        assert!(list.jump(&patch, 0).is_none());
        assert!(list.jump(&patch, 2).is_none());
        let jump = || Action::Jump(list.jump(&patch, 3).unwrap());
        let mut state = Workspace::default();
        let task = state.request(jump()).unwrap();
        state.complete(task.run(&root));
        assert_eq!(state.current().unwrap().jump, Some(2));
        assert_eq!(state.listing.as_ref().unwrap().path, Path::new("src"));
        state.tabs[0].draft = "keep me".into();
        assert!(state.request(jump()).is_none());
        assert_eq!(state.current().unwrap().draft, "keep me");
        fs::write(root.join("src/data"), "one\nchanged\n").unwrap();
        assert!(list.jump(&patch, 3).unwrap().open(&root).is_err());
        patch.file = list.rows[1].clone();
        assert!(list.jump(&patch, 3).is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn review_locks_tabs_across_chats_and_dirty_unrelated_files() {
        use crate::workbench::Files;
        let (_temp, root, list, mut patch) = comparison();
        let owner = Owner {
            chat: "a".into(),
            root: root.clone(),
        };
        let other = Owner {
            chat: "b".into(),
            root: root.clone(),
        };
        let mut files = Files::default();
        let source = Source::read(&root).unwrap();
        let stop = AtomicBool::new(false);
        let git = Git::new(&root, &source, &stop).unwrap();
        patch.intent = actions::Intent::read(&root, &git, &patch.file, 3);
        assert!(patch.intent.is_some());
        let jump = list.jump(&patch, 3).unwrap();
        files.changes.patch = Some(patch);
        assert!(!files.locks_review(&owner));
        files.visit(&other).complete(jump.open(&root));
        assert!(files.locks_review(&owner));
        files.visit(&other).tabs[0].path = "alias".into();
        assert!(files.locks_review(&owner));
        files.changes.patch.as_mut().unwrap().intent = None;
        assert!(!files.locks_review(&owner));
        files.visit(&other).tabs[0].draft = "mine".into();
        assert!(files.locks_review(&owner));
    }
}
