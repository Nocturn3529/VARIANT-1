pub(crate) mod changes;
#[cfg(not(windows))]
mod disk;
#[cfg(windows)]
#[path = "workbench/windows.rs"]
mod disk;
mod live;
#[cfg(test)]
mod retention_tests;
pub(crate) mod search;
#[cfg(all(test, not(windows)))]
mod tests;
#[cfg(all(unix, any(test, target_os = "linux")))]
pub(crate) use disk::read_bound;
mod text;
mod tree;
pub(crate) use tree::Selection;
#[cfg(all(test, windows))]
mod windows_tests;

use crate::deck::Summary;
use disk::{Listing, Location, Node, Snapshot};
use std::{
    collections::{HashMap, VecDeque},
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
    #[cfg(target_os = "macos")]
    pub(crate) fn preview(chat: &str, root: PathBuf) -> Option<Self> {
        (!chat.is_empty() && root.is_absolute()).then(|| Self {
            chat: chat.into(),
            root,
        })
    }
    pub fn from_chat(item: &Summary) -> Option<Self> {
        (!item.archived && !item.id.is_empty() && Path::new(&item.root).is_absolute()).then(|| {
            Self {
                chat: item.id.clone(),
                root: PathBuf::from(&item.root),
            }
        })
    }
}

#[derive(Default)]
pub(crate) struct FileFind {
    pub query: String,
    pub index: usize,
}

pub(crate) struct Tab {
    pub id: Uuid,
    pub path: PathBuf,
    pub draft: String,
    pub conflict: bool,
    pub jump: Option<u32>,
    pub find: Option<FileFind>,
    saved: Snapshot,
}

impl Tab {
    pub fn dirty(&self) -> bool {
        self.draft != self.saved.text.body
    }
}

#[derive(Default)]
pub(crate) struct Workspace {
    pub listing: Option<Listing>,
    pub tree: tree::Tree,
    // Selection follows the path across a refresh, never the row number.
    pub selected: Option<PathBuf>,
    pub search: Option<search::Search>,
    pub tabs: Vec<Tab>,
    pub active: Option<usize>,
    pub confirming: bool,
    pub error: Option<String>,
}

pub(crate) enum Action {
    Refresh,
    SearchHit(Box<search::Hit>),
    Jump(changes::Jump),
    Up,
    Open(usize),
    Tree(Option<usize>, usize),
    #[cfg(target_os = "macos")]
    Rename(Box<Selection>, String),
    #[cfg(target_os = "macos")]
    Trash(Box<Selection>),
    Collapse,
    Select(Option<usize>),
    Reload,
    Save,
    Close,
    Discard,
    Keep,
}

enum Task {
    SearchHit(Box<search::Hit>),
    List(PathBuf, Option<Node>),
    Refresh(live::Scan),
    Jump(changes::Jump),
    #[cfg(windows)]
    Enter(PathBuf, Node, Node),
    Expand(PathBuf, Node, #[cfg(windows)] Node),
    Open(PathBuf, Location),
    Save(PathBuf, Box<Snapshot>, String),
    #[cfg(target_os = "macos")]
    Rename(Box<Selection>, String, PathBuf, Node),
    #[cfg(target_os = "macos")]
    Trash(Box<Selection>, PathBuf, Node),
}

enum Done {
    List(Listing),
    Refreshed(live::Update),
    Jump(PathBuf, Snapshot, u32, Box<Listing>),
    Expanded(Listing),
    #[cfg(target_os = "macos")]
    Renamed(Option<Listing>),
    File(PathBuf, Snapshot),
    Saved(PathBuf, Snapshot),
}

impl Task {
    fn run(self, root: &Path) -> io::Result<Done> {
        match self {
            #[cfg(target_os = "macos")]
            Self::Rename(selected, name, base, node) => {
                selected.rename(root, &name)?;
                Ok(Done::Renamed(disk::list(root, &base, Some(node)).ok()))
            }
            Self::Refresh(scan) => scan.run(root).map(Done::Refreshed),
            Self::Jump(jump) => jump.open(root),
            Self::SearchHit(hit) => hit.open(root),
            #[cfg(target_os = "macos")]
            Self::Trash(selected, base, node) => {
                selected.trash(root)?;
                Ok(Done::Renamed(disk::list(root, &base, Some(node)).ok()))
            }
            Self::List(path, pin) => disk::list(root, &path, pin).map(Done::List),
            #[cfg(windows)]
            Self::Enter(path, project, folder) => {
                disk::enter(root, &path, project, folder).map(Done::List)
            }
            #[cfg(windows)]
            Self::Expand(path, project, folder) => {
                disk::enter(root, &path, project, folder).map(Done::Expanded)
            }
            #[cfg(not(windows))]
            Self::Expand(path, project) => {
                disk::list(root, &path, Some(project)).map(Done::Expanded)
            }
            Self::Open(path, location) => {
                let snapshot = disk::load(root, &path, location)?;
                Ok(Done::File(path, snapshot))
            }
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
        let confirmed = std::mem::take(&mut self.confirming);
        match action {
            Action::SearchHit(hit) => {
                let existing = self
                    .tabs
                    .iter()
                    .position(|tab| tab.path == hit.file.relative());
                if let Some(i) = existing
                    && self.tabs[i].dirty()
                {
                    if hit.line.is_some() {
                        self.error = Some(
                            "Save or discard your draft before opening a line from disk.".into(),
                        );
                    } else {
                        self.active = Some(i);
                    }
                } else if self.tabs.len() >= 16 && existing.is_none() {
                    self.error = Some("Close a tab before opening more files in this chat.".into());
                } else {
                    return Some(Task::SearchHit(hit));
                }
            }
            Action::Jump(jump) => {
                if self.tabs.iter().any(|t| t.path == jump.path && t.dirty()) {
                    self.error = Some(
                        "Save or discard the open draft before jumping to the line on disk.".into(),
                    );
                } else if self.tabs.len() >= 16 && !self.tabs.iter().any(|t| t.path == jump.path) {
                    self.error = Some("Close a tab before opening more files in this chat.".into());
                } else {
                    return Some(Task::Jump(jump));
                }
            }
            Action::Refresh => {
                return Some(
                    live::Scan::capture(self)
                        .map_or_else(|| Task::List(PathBuf::new(), None), Task::Refresh),
                );
            }
            Action::Up => {
                let listing = self.listing.as_ref()?;
                return Some(Task::List(
                    listing.path.parent()?.to_owned(),
                    Some(listing.location.root),
                ));
            }
            #[cfg(target_os = "macos")]
            Action::Rename(selected, name) => {
                let listing = self.listing.as_ref()?;
                return Some(Task::Rename(
                    selected,
                    name,
                    listing.path.clone(),
                    listing.location.root,
                ));
            }
            #[cfg(target_os = "macos")]
            Action::Trash(selected) => {
                let listing = self.listing.as_ref()?;
                return Some(Task::Trash(
                    selected,
                    listing.path.clone(),
                    listing.location.root,
                ));
            }
            Action::Collapse => self.tree.reset(self.listing.as_ref()?),
            Action::Open(index) | Action::Tree(_, index) => {
                let root = self.listing.as_ref()?;
                let listing = match action {
                    Action::Tree(Some(branch), _) => self.tree.child(branch)?,
                    _ => root,
                };
                let entry = listing.entries.get(index)?;
                let path = listing.path.join(&entry.name);
                if entry.folder && matches!(action, Action::Tree(..)) {
                    #[cfg(windows)]
                    let folder_node = entry.node;
                    if self.tree.collapse(root, &path) {
                        return None;
                    }
                    if !self.tree.can_expand(&path, root) {
                        self.error = Some(
                            "Collapse a folder or open it separately to browse more files.".into(),
                        );
                        return None;
                    }
                    #[cfg(windows)]
                    return Some(Task::Expand(path, root.location.root, folder_node));
                    #[cfg(not(windows))]
                    return Some(Task::Expand(path, root.location.root));
                }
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
            Action::Close if self.current()?.dirty() => self.confirming = true,
            Action::Discard if !confirmed && self.current()?.dirty() => self.confirming = true,
            Action::Discard => self.close_tab(),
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
            Ok(Done::Refreshed(update)) => update.apply(self),
            Ok(Done::Jump(path, saved, line, directory)) => {
                if self.listing.is_none() {
                    self.complete(Ok(Done::List(*directory)));
                }
                if self.tabs.iter().any(|t| t.path == path && t.dirty()) {
                    self.error =
                        Some("Save or discard the draft before opening the line on disk.".into());
                    return;
                }
                self.complete(Ok(Done::File(path, saved)));
                if let Some(index) = self.active {
                    self.tabs[index].jump = Some(line);
                }
            }
            Ok(Done::Expanded(listing)) => {
                if let Some(root) = self.listing.as_ref()
                    && !self.tree.add(root, listing)
                {
                    self.error = Some(
                        "This tree is too large. Collapse other folders and try again.".into(),
                    );
                }
            }
            #[cfg(target_os = "macos")]
            Ok(Done::Renamed(listing)) => {
                self.tree = tree::Tree::default();
                if let Some(listing) = listing {
                    self.complete(Ok(Done::List(listing)));
                } else {
                    self.listing = None;
                    self.error =
                        Some("The change completed on disk. Refresh Files to see it.".into());
                }
            }
            Ok(Done::List(listing)) => {
                self.selected = None;
                self.tree.reset(&listing);
                self.listing = Some(listing);
                self.active = None;
            }
            Ok(Done::Saved(path, saved)) => {
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.path == path) {
                    if let Some(listing) = &mut self.listing {
                        saved.update_listing(listing, &path, &tab.saved);
                        for branch in &mut self.tree.branches {
                            saved.update_listing(branch, &path, &tab.saved);
                        }
                    }
                    tab.draft.clone_from(&saved.text.body);
                    tab.saved = saved;
                    tab.conflict = false;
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
                    draft: saved.text.body.clone(),
                    jump: None,
                    find: None,
                    conflict: false,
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

// A single workspace can retain sixteen pairs of 512 KiB editor buffers.
// Keep recent owners in addition to any drafts and outstanding file work.
const RECENT_WORKSPACES: usize = 8;

#[derive(Default)]
pub(crate) struct Files {
    pub changes: changes::Changes,
    pub open: bool,
    workspaces: HashMap<Owner, Workspace>,
    recent: VecDeque<Owner>,
    pending: Option<Pending>,
    watch: live::Watch,
}

impl Files {
    pub fn busy(&self) -> bool {
        self.pending.is_some() || self.changes.write_chat().is_some()
    }

    #[cfg(target_os = "macos")]
    pub fn locks_review(&self, owner: &Owner) -> bool {
        if self.busy() || self.dirty_count() != 0 {
            return true;
        }
        let Some(patch) = &self.changes.patch else {
            return true;
        };
        let target = owner.root.join(&patch.file.path);
        self.workspaces.iter().any(|(root, ws)| {
            ws.tabs.iter().any(|tab| {
                let open = root.root.join(&tab.path);
                open == target
                    || open.as_os_str().eq_ignore_ascii_case(target.as_os_str())
                    || patch
                        .intent
                        .as_ref()
                        .is_some_and(|intent| intent.matches_snapshot(&tab.saved))
            })
        })
    }

    pub fn dirty_count(&self) -> usize {
        self.workspaces
            .values()
            .flat_map(|w| &w.tabs)
            .filter(|t| t.dirty())
            .count()
    }

    pub fn locked(&self, chat: &str) -> bool {
        self.changes.write_chat() == Some(chat)
            || self.pending.as_ref().is_some_and(|p| p.owner.chat == chat)
            || self
                .workspaces
                .iter()
                .any(|(o, w)| o.chat == chat && w.tabs.iter().any(Tab::dirty))
    }

    pub(crate) fn forget_project(&mut self, chat: &str) {
        if !self.locked(chat) {
            self.watch.cancel();
            self.workspaces.retain(|owner, _| owner.chat != chat);
            self.recent.retain(|owner| owner.chat != chat);
        }
    }

    fn trim(&mut self) {
        if self.recent.len() <= RECENT_WORKSPACES {
            return;
        }
        let mut rank = 0;
        self.recent.retain(|owner| {
            rank += 1;
            if rank <= RECENT_WORKSPACES
                || self.pending.as_ref().is_some_and(|p| p.owner == *owner)
                || self
                    .workspaces
                    .get(owner)
                    .is_some_and(|w| w.tabs.iter().any(Tab::dirty))
            {
                return true;
            }
            self.workspaces.remove(owner);
            false
        });
    }

    fn visit(&mut self, owner: &Owner) -> &mut Workspace {
        if self.recent.front() != Some(owner) {
            self.recent.retain(|o| o != owner);
            self.recent.push_front(owner.clone());
            self.trim();
        }
        self.workspaces.entry(owner.clone()).or_default()
    }

    pub fn has_tabs(&self, owner: &Owner) -> bool {
        self.workspaces
            .get(owner)
            .is_some_and(|w| !w.tabs.is_empty())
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
        self.visit(owner)
    }

    pub fn file_view(
        &mut self,
        owner: &Owner,
        epoch: u64,
    ) -> (&mut Workspace, Option<&changes::List>) {
        self.workspace(owner);
        let changes = &self.changes;
        let list = changes
            .active(owner, epoch)
            .then_some(changes.list.as_ref())
            .flatten();
        (
            self.workspaces
                .get_mut(owner)
                .expect("workspace initialized"),
            list,
        )
    }

    pub fn start(&mut self, owner: &Owner, action: Action) {
        if self.busy() {
            return;
        }
        self.watch.cancel();
        if let Action::SearchHit(hit) = &action
            && hit.file.owner != *owner
        {
            self.visit(owner).error = Some("The search belongs to another project.".into());
            return;
        }
        #[cfg(target_os = "macos")]
        if let Action::Trash(selected) = &action
            && (selected.owner != *owner
                || self.changes.busy()
                || !selected.can_rename(&self.workspaces, selected.name()))
        {
            self.visit(owner).error=Some("Close open tabs for this item, check the project and wait for Review to finish. Project roots cannot be trashed here.".into());
            return;
        }
        #[cfg(target_os = "macos")]
        if let Action::Rename(selected, name) = &action {
            let warning = if selected.owner != *owner || self.changes.busy() {
                Some("Check the current project and wait for Review to finish.")
            } else if !selected.can_rename(&self.workspaces, name) {
                Some(
                    "Close open tabs for this item in all chats before renaming. Project roots cannot be renamed here.",
                )
            } else {
                None
            };
            if let Some(message) = warning {
                self.visit(owner).error = Some(message.into());
                return;
            }
        }
        let state = self.visit(owner);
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
        #[cfg(target_os = "macos")]
        if matches!(&done, Ok(Done::Renamed(_))) {
            self.changes.poll(None, 0);
        }
        if let Some(state) = self.workspaces.get_mut(&pending.owner) {
            state.complete(done);
        }
        self.pending = None;
        self.trim();
    }
}
