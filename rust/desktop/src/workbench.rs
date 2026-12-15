#[cfg(not(windows))]
pub(crate) mod changes;
#[cfg(not(windows))]
mod disk;
#[cfg(windows)]
#[path = "workbench/windows.rs"]
mod disk;
#[cfg(all(test, not(windows)))]
mod tests;
mod text;
#[cfg(all(test, windows))]
mod windows_tests;

use crate::deck::Summary;
use disk::{Listing, Location, Node, Snapshot};
use std::{
    collections::HashMap,
    io::{self, Error},
    path::{Path, PathBuf},
    sync::mpsc::{Receiver, TryRecvError, channel},
};
use uuid::Uuid;

#[cfg(not(windows))]
pub(crate) fn attachment(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let parent = path
        .parent()
        .ok_or_else(|| Error::other("Missing parent directory"))?
        .canonicalize()?;
    let name = path
        .file_name()
        .ok_or_else(|| Error::other("Missing file name"))?;
    disk::read_regular(&parent, Path::new(name), limit)
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Owner {
    chat: String,
    root: PathBuf,
}

impl Owner {
    pub fn from_chat(item: &Summary) -> Option<Self> {
        (!item.archived && !item.id.is_empty() && Path::new(&item.root).is_absolute()).then(|| {
            Self {
                chat: item.id.clone(),
                root: PathBuf::from(&item.root),
            }
        })
    }
}

pub(crate) struct Tab {
    pub id: Uuid,
    pub path: PathBuf,
    #[cfg(not(windows))]
    pub draft: String,
    saved: Snapshot,
}

impl Tab {
    pub fn dirty(&self) -> bool {
        #[cfg(not(windows))]
        {
            self.draft != self.saved.text.body
        }
        #[cfg(windows)]
        {
            false
        }
    }

    #[cfg(windows)]
    pub fn text(&self) -> &str {
        &self.saved.body
    }
}

#[derive(Default)]
pub(crate) struct Workspace {
    pub listing: Option<Listing>,
    pub tabs: Vec<Tab>,
    pub active: Option<usize>,
    #[cfg(not(windows))]
    pub confirming: bool,
    pub error: Option<String>,
}

pub(crate) enum Action {
    Refresh,
    Up,
    Open(usize),
    Select(Option<usize>),
    Reload,
    #[cfg(not(windows))]
    Save,
    Close,
    #[cfg(not(windows))]
    Discard,
    #[cfg(not(windows))]
    Keep,
}

enum Task {
    List(PathBuf, Option<Node>),
    #[cfg(windows)]
    Enter(PathBuf, Node, Node),
    Open(PathBuf, Location),
    #[cfg(not(windows))]
    Save(PathBuf, Box<Snapshot>, String),
}

enum Done {
    List(Listing),
    File(PathBuf, Snapshot),
    #[cfg(not(windows))]
    Saved(PathBuf, Snapshot),
}

impl Task {
    fn run(self, root: &Path) -> io::Result<Done> {
        match self {
            Self::List(path, pin) => disk::list(root, &path, pin).map(Done::List),
            #[cfg(windows)]
            Self::Enter(path, project, folder) => {
                disk::enter(root, &path, project, folder).map(Done::List)
            }
            Self::Open(path, location) => {
                let snapshot = disk::load(root, &path, location)?;
                Ok(Done::File(path, snapshot))
            }
            #[cfg(not(windows))]
            Self::Save(path, snapshot, draft) => {
                let saved = disk::save(root, &path, &snapshot, &draft)?;
                Ok(Done::Saved(path, saved))
            }
        }
    }
}

impl Workspace {
    pub fn current(&self) -> Option<&Tab> {
        self.tabs.get(self.active?)
    }

    fn request(&mut self, action: Action) -> Option<Task> {
        self.error = None;
        #[cfg(not(windows))]
        let confirmed = std::mem::take(&mut self.confirming);
        match action {
            Action::Refresh => {
                #[cfg(windows)]
                if let Some(current) = &self.listing {
                    return Some(Task::Enter(
                        current.path.clone(),
                        current.location.root,
                        current.location.parent,
                    ));
                }
                let path = self
                    .listing
                    .as_ref()
                    .map(|s| s.path.clone())
                    .unwrap_or_default();
                return Some(Task::List(path, None));
            }
            Action::Up => {
                let listing = self.listing.as_ref()?;
                return Some(Task::List(
                    listing.path.parent()?.to_owned(),
                    Some(listing.location.root),
                ));
            }
            Action::Open(index) => {
                let listing = self.listing.as_ref()?;
                let entry = listing.entries.get(index)?;
                let path = listing.path.join(&entry.name);
                if entry.folder {
                    #[cfg(windows)]
                    return Some(Task::Enter(path, listing.location.root, entry.node));
                    #[cfg(not(windows))]
                    return Some(Task::List(path, Some(listing.location.root)));
                }
                #[cfg(windows)]
                let location = Location::new(listing.location, entry.node);
                #[cfg(not(windows))]
                let location = listing.location;
                if let Some(tab) = self.tabs.iter().position(|t| t.path == path) {
                    #[cfg(windows)]
                    if self.tabs[tab].saved.location != location {
                        self.error = Some(
                            "This file changed. Close its open tab before opening the replacement."
                                .into(),
                        );
                        return None;
                    }
                    self.active = Some(tab);
                } else if self.tabs.len() >= 16 {
                    self.error = Some("Close a tab before opening more files in this chat.".into());
                } else {
                    return Some(Task::Open(path, location));
                }
            }
            Action::Select(index) => self.active = index.filter(|&i| i < self.tabs.len()),
            Action::Reload => {
                let tab = self.current()?;
                if !tab.dirty() {
                    return Some(Task::Open(tab.path.clone(), tab.saved.location));
                }
            }
            #[cfg(not(windows))]
            Action::Save => {
                let tab = self.current()?;
                if tab.dirty() {
                    return Some(Task::Save(
                        tab.path.clone(),
                        Box::new(tab.saved.clone()),
                        tab.draft.clone(),
                    ));
                }
            }
            #[cfg(not(windows))]
            Action::Close if self.current()?.dirty() => self.confirming = true,
            #[cfg(not(windows))]
            Action::Discard if !confirmed && self.current()?.dirty() => self.confirming = true,
            #[cfg(not(windows))]
            Action::Discard => self.close_tab(),
            #[cfg(not(windows))]
            Action::Keep => (),
            Action::Close => self.close_tab(),
        }
        None
    }

    fn close_tab(&mut self) {
        if let Some(index) = self.active {
            self.tabs.remove(index);
            self.active = self.tabs.len().checked_sub(1).map(|last| last.min(index));
        }
    }

    fn complete(&mut self, result: io::Result<Done>) {
        match result {
            Ok(Done::List(listing)) => {
                self.listing = Some(listing);
                self.active = None;
            }
            #[cfg(not(windows))]
            Ok(Done::Saved(path, saved)) => {
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.path == path) {
                    tab.draft.clone_from(&saved.text.body);
                    tab.saved = saved;
                }
            }
            Ok(Done::File(path, saved)) => {
                let index = self
                    .tabs
                    .iter()
                    .position(|t| t.path == path)
                    .unwrap_or(self.tabs.len());
                let tab = Tab {
                    path,
                    #[cfg(not(windows))]
                    draft: saved.text.body.clone(),
                    saved,
                    id: Uuid::new_v4(),
                };
                if index < self.tabs.len() {
                    self.tabs[index] = tab;
                } else {
                    self.tabs.push(tab);
                }
                self.active = Some(index);
            }
            Err(error) => self.error = Some(error.to_string()),
        }
    }
}

struct Pending {
    owner: Owner,
    rx: Receiver<io::Result<Done>>,
}

#[derive(Default)]
pub(crate) struct Files {
    #[cfg(not(windows))]
    pub changes: changes::Changes,
    pub open: bool,
    #[cfg(not(windows))]
    pub quitting: bool,
    #[cfg(not(windows))]
    pub allow_close: bool,
    workspaces: HashMap<Owner, Workspace>,
    pending: Option<Pending>,
}

impl Files {
    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }

    #[cfg(not(windows))]
    pub fn dirty_count(&self) -> usize {
        self.workspaces
            .values()
            .flat_map(|w| &w.tabs)
            .filter(|t| t.dirty())
            .count()
    }

    pub fn locked(&self, chat: &str) -> bool {
        self.pending.as_ref().is_some_and(|p| p.owner.chat == chat)
            || self
                .workspaces
                .iter()
                .any(|(o, w)| o.chat == chat && w.tabs.iter().any(Tab::dirty))
    }

    pub(crate) fn forget_project(&mut self, chat: &str) {
        if !self.locked(chat) {
            self.workspaces.retain(|owner, _| owner.chat != chat);
        }
    }

    pub fn workspace(&mut self, owner: &Owner) -> &mut Workspace {
        if !self.busy()
            && self
                .workspaces
                .get(owner)
                .is_none_or(|w| w.listing.is_none() && w.error.is_none())
        {
            self.start(owner, Action::Refresh);
        }
        self.workspaces.entry(owner.clone()).or_default()
    }

    pub fn start(&mut self, owner: &Owner, action: Action) {
        if self.busy() {
            return;
        }
        let state = self.workspaces.entry(owner.clone()).or_default();
        let Some(task) = state.request(action) else {
            return;
        };
        let root = owner.root.clone();
        let (tx, rx) = channel();
        match std::thread::Builder::new()
            .name("project-file".into())
            .spawn(move || {
                let _ = tx.send(task.run(&root));
            }) {
            Ok(_) => {
                self.pending = Some(Pending {
                    owner: owner.clone(),
                    rx,
                })
            }
            Err(error) => state.complete(Err(error)),
        }
    }

    pub fn poll(&mut self) {
        let Some(pending) = self.pending.as_ref() else {
            return;
        };
        let done = match pending.rx.try_recv() {
            Ok(done) => done,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(Error::other(
                "The file operation stopped. Check the file on disk.",
            )),
        };
        if let Some(state) = self.workspaces.get_mut(&pending.owner) {
            state.complete(done);
        }
        self.pending = None;
    }
}
