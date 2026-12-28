use super::*;
use std::time::{Duration, Instant};

// Refresh only what is already being viewed. Every nested read retains
// the verified project and directory identity of its original listing.
pub(super) struct Scan {
    base: (PathBuf, Node, Node),
    expanded: Vec<(PathBuf, Node)>,
    tabs: Vec<(Uuid, PathBuf, Location)>,
}

pub(super) struct Update {
    listing: Listing,
    tree: tree::Tree,
    files: Vec<(Uuid, Option<Snapshot>)>,
}

impl Scan {
    pub(super) fn capture(ws: &Workspace) -> Option<Self> {
        let root = ws.listing.as_ref()?;
        Some(Self {
            base: (root.path.clone(), root.location.root, root.location.parent),
            expanded: ws
                .tree
                .branches
                .iter()
                .map(|d| (d.path.clone(), d.location.parent))
                .collect(),
            tabs: ws
                .tabs
                .iter()
                .enumerate()
                .filter(|(i, t)| Some(*i) == ws.active || t.dirty())
                .map(|(_, t)| (t.id, t.path.clone(), t.saved.location))
                .collect(),
        })
    }

    pub(super) fn run(self, root: &Path) -> io::Result<Update> {
        let (path, project, folder) = self.base;
        let listing = disk::list(root, &path, Some(project))?;
        if listing.location.parent != folder {
            return Err(Error::other(
                "This project folder was replaced. Open its parent to continue.",
            ));
        }
        let mut tree = tree::Tree::default();
        tree.reset(&listing);
        for (path, original) in self.expanded {
            if !path
                .parent()
                .is_some_and(|p| p == listing.path || tree.branches.iter().any(|b| b.path == p))
            {
                continue;
            }
            if let Ok(child) = disk::list(root, &path, Some(project))
                && child.location.parent == original
            {
                tree.add(&listing, child);
            }
        }
        let files = self
            .tabs
            .into_iter()
            .map(|(id, path, location)| (id, disk::load(root, &path, location).ok()))
            .collect();
        Ok(Update {
            listing,
            tree,
            files,
        })
    }
}

impl Update {
    pub(super) fn apply(mut self, ws: &mut Workspace) {
        self.tree.filter = ws.tree.filter.take();
        ws.listing = Some(self.listing);
        ws.tree = self.tree;
        for (id, saved) in self.files {
            let Some(tab) = ws.tabs.iter_mut().find(|t| t.id == id) else {
                continue;
            };
            tab.conflict = saved.as_ref() != Some(&tab.saved);
            if tab.conflict
                && !tab.dirty()
                && let Some(saved) = saved
            {
                tab.id = Uuid::new_v4();
                tab.draft.clone_from(&saved.text.body);
                tab.saved = saved;
                tab.conflict = false;
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Watch {
    last: Option<Instant>,
    job: Option<(Owner, u64, Receiver<io::Result<Update>>)>,
}
impl Watch {
    pub(super) fn cancel(&mut self) {
        self.job = None;
    }
}

impl Files {
    pub fn observe(&mut self, owner: &Owner, epoch: u64) {
        if self.busy() || epoch == 0 {
            return;
        }
        let Some(state) = self.workspaces.get_mut(owner) else {
            return;
        };
        if state.confirming {
            return;
        }
        if let Some((original, stamp, rx)) = &self.watch.job {
            if original == owner && *stamp == epoch {
                match rx.try_recv() {
                    Ok(Ok(update)) => update.apply(state),
                    Ok(Err(_)) | Err(TryRecvError::Disconnected) => {
                        for t in &mut state.tabs {
                            t.conflict = true;
                        }
                        state.error =
                            Some("Files changed or became unavailable. Refresh the folder.".into());
                    }
                    Err(TryRecvError::Empty) => return,
                }
            }
            self.watch.cancel();
        }
        if self
            .watch
            .last
            .is_some_and(|v| v.elapsed() < Duration::from_secs(2))
        {
            return;
        }
        let Some(scan) = Scan::capture(state) else {
            return;
        };
        let root = owner.root.clone();
        let (tx, rx) = channel();
        self.watch.last = Some(Instant::now());
        if std::thread::Builder::new()
            .name("visible-files".into())
            .spawn(move || {
                let _ = tx.send(scan.run(&root));
            })
            .is_ok()
        {
            self.watch.job = Some((owner.clone(), epoch, rx));
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    #[test]
    fn refresh_retains_expansion_filter_and_draft_changed_during_scan() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir(root.join("sub")).unwrap();
        let path = root.join("sub/test.txt");
        fs::write(&path, "first").unwrap();
        let mut state = Workspace::default();
        for op in [
            Action::Refresh,
            Action::Tree(None, 0),
            Action::Tree(Some(0), 0),
        ] {
            let task = state.request(op).unwrap();
            state.complete(task.run(&root));
        }
        state.tree.filter = Some("test".into());
        fs::write(&path, "second").unwrap();
        fs::write(root.join("sub/new.txt"), "new").unwrap();
        let change = Scan::capture(&state).unwrap().run(&root).unwrap();
        state.tabs[0].draft = "mine".into();
        change.apply(&mut state);
        assert!(state.tabs[0].conflict);
        assert_eq!(state.tabs[0].draft, "mine");
        assert_eq!(state.tree.filter.as_deref(), Some("test"));
        assert_eq!(state.tree.child(0).unwrap().entries.len(), 2);
        assert!(state.request(Action::Save).unwrap().run(&root).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "second");
    }
}
