use super::*;

const MAX_ROWS: usize = 8192;
const MAX_FOLDERS: usize = 64;
const MAX_DEPTH: usize = 24;

#[derive(Default)]
pub(crate) struct Tree {
    pub(super) branches: Vec<Listing>,
    pub rows: Vec<Row>,
    pub filter: Option<String>,
}

pub(crate) struct Row {
    pub parent: Option<usize>,
    pub index: usize,
    pub depth: usize,
    pub children: Option<usize>,
}

impl Tree {
    pub fn child(&self, index: usize) -> Option<&Listing> {
        self.branches.get(index)
    }

    pub fn expanded(&self) -> bool {
        !self.branches.is_empty()
    }

    pub(super) fn reset(&mut self, root: &Listing) {
        self.branches.clear();
        self.rebuild(root);
    }

    pub(super) fn can_expand(&self, path: &Path, root: &Listing) -> bool {
        self.branches.len() < MAX_FOLDERS
            && path
                .strip_prefix(&root.path)
                .is_ok_and(|p| p.components().count() <= MAX_DEPTH)
    }

    pub(super) fn add(&mut self, root: &Listing, listing: Listing) -> bool {
        if self.rows.len() + listing.entries.len() > MAX_ROWS
            || listing.location.root != root.location.root
        {
            return false;
        }
        self.branches.push(listing);
        self.rebuild(root);
        true
    }

    pub(super) fn collapse(&mut self, root: &Listing, path: &Path) -> bool {
        let before = self.branches.len();
        self.branches.retain(|b| !b.path.starts_with(path));
        if before == self.branches.len() {
            return false;
        }
        self.rebuild(root);
        true
    }

    fn rebuild(&mut self, root: &Listing) {
        self.rows.clear();
        let lookup: HashMap<_, _> = self
            .branches
            .iter()
            .enumerate()
            .map(|(i, b)| (b.path.as_path(), i))
            .collect();
        let mut stack = vec![(root, None, 0, 0)];
        while let Some((listing, parent, index, depth)) = stack.pop() {
            let Some(entry) = listing.entries.get(index) else {
                continue;
            };
            stack.push((listing, parent, index + 1, depth));
            let children = if entry.folder {
                lookup
                    .get(listing.path.join(&entry.name).as_path())
                    .copied()
            } else {
                None
            };
            self.rows.push(Row {
                parent,
                index,
                depth,
                children,
            });
            if let Some(i) = children {
                stack.push((&self.branches[i], Some(i), 0, depth + 1));
            }
        }
    }
}

#[derive(Clone)]
pub(crate) struct Selection {
    folder: bool,
    pub owner: Owner,
    path: PathBuf,
    location: Location,
    #[cfg(not(windows))]
    inode: u64,
}

impl Workspace {
    pub fn selection(
        &self,
        owner: &Owner,
        parent: Option<usize>,
        index: usize,
    ) -> Option<Selection> {
        self.entry(owner, parent, index).filter(|e| !e.folder)
    }

    pub fn entry(&self, owner: &Owner, parent: Option<usize>, index: usize) -> Option<Selection> {
        let listing = match parent {
            Some(i) => self.tree.child(i)?,
            None => self.listing.as_ref()?,
        };
        let entry = listing.entries.get(index)?;
        Some(Selection {
            folder: entry.folder,
            owner: owner.clone(),
            path: listing.path.join(&entry.name),
            #[cfg(windows)]
            location: Location::new(listing.location, entry.node),
            #[cfg(not(windows))]
            location: listing.location,
            #[cfg(not(windows))]
            inode: entry.inode,
        })
    }
}

impl Selection {
    pub fn name(&self) -> &str {
        self.path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
    }

    #[cfg(target_os = "macos")]
    pub fn verified_path(&self) -> io::Result<PathBuf> {
        disk::rename::verified_path(
            &self.owner.root,
            &self.path,
            self.location,
            self.inode,
            self.folder,
        )
    }

    #[cfg(target_os = "macos")]
    pub(super) fn rename(&self, root: &Path, new_name: &str) -> io::Result<()> {
        if self.owner.root != root {
            return Err(Error::other("The project changed. Refresh Files."));
        }
        disk::rename::rename(
            root,
            &self.path,
            self.location,
            self.inode,
            self.folder,
            new_name,
        )
    }

    #[cfg(target_os = "macos")]
    pub(super) fn can_rename(
        &self,
        workspaces: &HashMap<Owner, Workspace>,
        new_name: &str,
    ) -> bool {
        let path = self.owner.root.join(&self.path);
        let target = path.with_file_name(new_name);
        !workspaces.iter().any(|(owner, workspace)| {
            (self.folder && owner.root.starts_with(&path))
                || workspace.tabs.iter().any(|tab| {
                    let open = owner.root.join(&tab.path);
                    open.starts_with(&path)
                        || open.starts_with(&target)
                        || tab.saved.is_entry(self.location, self.inode)
                })
        })
    }

    pub fn read(&self) -> Result<Vec<u8>, &'static str> {
        if self.folder {
            return Err("Choose a regular file.");
        }
        self.location
            .selected(
                &self.owner.root,
                &self.path,
                crate::deck::attachments::MAX_BYTES as u64,
                #[cfg(not(windows))]
                self.inode,
            )
            .map_err(
                |_| "Could not read this file. Refresh Files and choose a regular file up to 6 MB.",
            )
    }
}
