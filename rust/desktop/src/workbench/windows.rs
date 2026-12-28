use super::text::Text;
use std::{io, path::Path};
use variant1_workbench_files::windows;

pub(super) use windows::{Listing, Node, list};

pub(super) fn identity(root: &Path) -> io::Result<Node> {
    windows::pin_project(root).map(|(node, _)| node)
}

pub(super) fn read_regular(root: &Path, path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    if path.as_os_str().is_empty()
        || !path
            .components()
            .all(|item| matches!(item, std::path::Component::Normal(_)))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    windows::attachment(&root.join(path), limit)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Location {
    parent: windows::Location,
    leaf: Node,
}

impl Location {
    pub(super) fn selected(self, root: &Path, path: &Path, limit: u64) -> io::Result<Vec<u8>> {
        let changed = || io::Error::other("The project changed. Refresh the file list.");
        if identity(root)? != self.parent.root {
            return Err(changed());
        }
        windows::selected_attachment(
            &root.join(path.parent().ok_or_else(changed)?),
            self.parent.parent,
            path.file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(changed)?,
            self.leaf,
            limit,
        )
    }

    pub(super) fn new(parent: windows::Location, leaf: Node) -> Self {
        Self { parent, leaf }
    }
}

#[derive(Clone, PartialEq)]
pub(super) struct Snapshot {
    pub text: Text,
    pub location: Location,
    version: windows::Version,
}

impl Snapshot {
    pub(super) fn update_listing(&self, listing: &mut Listing, path: &Path, prior: &Self) {
        if listing.location == prior.location.parent
            && let Some(entry) = listing.entries.iter_mut().find(|e| {
                !e.folder && e.node == prior.location.leaf && listing.path.join(&e.name) == path
            })
        {
            entry.node = self.location.leaf;
        }
    }
}

pub(super) fn enter(root: &Path, path: &Path, project: Node, folder: Node) -> io::Result<Listing> {
    let listing = list(root, path, Some(project))?;
    if listing.location.parent != folder {
        return Err(io::Error::other(
            "This folder changed. Go up and refresh the file list.",
        ));
    }
    Ok(listing)
}

pub(super) fn load(root: &Path, path: &Path, location: Location) -> io::Result<Snapshot> {
    let (bytes, version) = windows::load_versioned(root, path, location.parent, location.leaf)?;
    if version.node != location.leaf {
        return Err(io::Error::other(
            "This file changed. Refresh the folder and open it again.",
        ));
    }
    Ok(Snapshot {
        text: Text::decode(bytes)?,
        location,
        version,
    })
}

pub(super) fn save(
    root: &Path,
    path: &Path,
    before: &Snapshot,
    draft: &str,
) -> io::Result<Snapshot> {
    let bytes = before.text.encode(draft)?;
    let text = Text::decode(bytes.clone())?;
    let parent = before.location.parent;
    let version = windows::save(root, path, parent, &before.version, &bytes)?;
    Ok(Snapshot {
        text,
        location: Location::new(parent, version.node),
        version,
    })
}
