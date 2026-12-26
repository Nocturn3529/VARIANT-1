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

#[derive(Clone, PartialEq)]
pub(crate) struct Selection {
    folder: bool,
    pub owner: Owner,
    path: PathBuf,
    location: Location,
    #[cfg(not(windows))]
    inode: u64,
}

impl Workspace {
    pub fn locate(&self, path: &Path) -> Option<(Option<usize>, usize)> {
        let root = self.listing.as_ref()?;
        let parent = path.parent()?;
        let (branch, dir) = if parent == root.path {
            (None, root)
        } else {
            let index = self.tree.branches.iter().position(|b| b.path == parent)?;
            (Some(index), &self.tree.branches[index])
        };
        let name = path.file_name()?.to_str()?;
        let index = dir.entries.iter().position(|entry| entry.name == name)?;
        Some((branch, index))
    }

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
        Selection::in_listing(owner, listing, index)
    }
}

impl Selection {
    pub(super) fn in_listing(owner: &Owner, listing: &Listing, index: usize) -> Option<Self> {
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
    #[cfg(target_os = "macos")]
    pub fn contains_project(&self, candidate: &Path) -> bool {
        let selected = self.owner.root.join(&self.path);
        self.folder
            && candidate
                .ancestors()
                .any(|p| p.as_os_str().eq_ignore_ascii_case(selected.as_os_str()))
    }

    pub fn relative(&self) -> &Path {
        &self.path
    }

    pub fn read_text(&self) -> io::Result<String> {
        Ok(self.snapshot()?.text.body)
    }

    /// Read the selected identity under the editor's size and text constraints.
    pub(super) fn snapshot(&self) -> io::Result<Snapshot> {
        if self.folder {
            return Err(Error::other("Choose a file to preview."));
        }
        let file = disk::load(&self.owner.root, &self.path, self.location)?;
        #[cfg(not(windows))]
        if !file.is_entry(self.location, self.inode) {
            return Err(Error::other(
                "The file changed. Refresh Files and select it again.",
            ));
        }
        Ok(file)
    }

    pub fn folder_reference(&self) -> Option<String> {
        if !self.folder {
            return None;
        }
        let path = self.path.to_str()?;
        if path.is_empty()
            || path.len() > 4096
            || path.chars().any(|c| {
                c.is_control() || matches!(c, '\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
            })
        {
            return None;
        }
        Some(format!(
            "Project folder: {}",
            serde_json::to_string(path).ok()?
        ))
    }

    #[cfg(target_os = "macos")]
    pub(super) fn trash(&self, root: &Path) -> io::Result<()> {
        use objc2_foundation::{NSFileManager, NSURL};
        if self.owner.root != root {
            return Err(Error::other("Project changed. Refresh Files."));
        }
        let manager = NSFileManager::defaultManager();
        let path = self.verified_path()?;
        let url = if self.folder {
            NSURL::from_directory_path(path)
        } else {
            NSURL::from_file_path(path)
        }
        .ok_or_else(|| Error::other("This item cannot be moved to Trash."))?;
        // No unlink or permanent-delete fallback, including on unsupported volumes.
        manager
            .trashItemAtURL_resultingItemURL_error(&url, None)
            .map_err(|_| {
                Error::other(
                    "Could not confirm the move. Check Files and Trash before trying again.",
                )
            })
    }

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

#[cfg(all(test, unix))]
mod reference_tests {
    use super::*;
    #[test]
    fn folder_references_are_relative_text_only_and_never_attachment_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let owner = Owner {
            chat: "a".into(),
            root: dir.path().canonicalize().unwrap(),
        };
        let name = "folder with spaces";
        std::fs::create_dir(owner.root.join(name)).unwrap();
        std::fs::write(owner.root.join(name).join("private"), "ignored").unwrap();
        let mut ws = Workspace::default();
        let task = ws.request(Action::Refresh).unwrap();
        ws.complete(task.run(&owner.root));
        let entry = ws.entry(&owner, None, 0).unwrap();
        assert_eq!(
            entry.folder_reference().as_deref(),
            Some(r#"Project folder: "folder with spaces""#)
        );
        assert!(entry.read().is_err() && ws.selection(&owner, None, 0).is_none());
        assert!(!ws.tree.expanded());
        #[cfg(target_os = "macos")]
        {
            assert!(entry.contains_project(&owner.root.join(name).join("nested")));
            assert!(!entry.contains_project(&owner.root.join("folder with spaces2")));
        }
    }
}
