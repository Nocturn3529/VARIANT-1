use super::text::Text;
use std::{io, path::Path};
use variant1_workbench_files::windows;

pub(super) use windows::{Listing, Node, list};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Location {
    parent: windows::Location,
    leaf: Node,
}

impl Location {
    pub(super) fn new(parent: windows::Location, leaf: Node) -> Self {
        Self { parent, leaf }
    }
}

pub(super) struct Snapshot {
    pub body: String,
    pub location: Location,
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
    let bytes = windows::load(root, path, location.parent, location.leaf)?;
    let body = Text::decode(bytes)?.body;
    Ok(Snapshot { body, location })
}
