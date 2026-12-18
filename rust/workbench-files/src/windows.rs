use std::path::PathBuf;

#[cfg(windows)]
mod disk;
mod launcher;
use crate::windows_names as names;
mod records;
mod version;
#[cfg(windows)]
pub use disk::{attachment, list, load, load_versioned, pin_project, save, selected_attachment};
#[cfg(windows)]
pub use launcher::{venv_child, VenvChild};
#[cfg(windows)]
pub use version::Version;
#[cfg(test)]
mod tests;

const ROW_LIMIT: usize = 4096;
const BYTE_LIMIT: u64 = 512 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Node {
    volume: u64,
    id: [u8; 16],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Location {
    pub root: Node,
    pub parent: Node,
}

#[derive(Debug)]
pub struct Entry {
    pub name: String,
    pub folder: bool,
    pub node: Node,
}

#[derive(Debug)]
pub struct Listing {
    pub path: PathBuf,
    pub entries: Vec<Entry>,
    pub omitted: bool,
    pub location: Location,
}
