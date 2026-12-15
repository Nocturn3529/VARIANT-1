use super::{Location, Node, BYTE_LIMIT};
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

#[derive(Clone, PartialEq, Eq)]
pub struct Version {
    pub node: Node,
    pub(super) folder: Location,
    pub(super) path: PathBuf,
    pub(super) attributes: u32,
    pub(super) created: SystemTime,
    pub(super) modified: SystemTime,
    pub(super) security: Vec<u8>,
    pub(super) content: Arc<[u8]>,
}

impl Version {
    pub(super) fn check(&self, current: &Self, bytes: &[u8]) -> io::Result<()> {
        if self != current {
            return Err(io::Error::other(
                "The file or folder changed on disk. Copy your edits before reopening it.",
            ));
        }
        if !editable(&self.content) || !editable(bytes) {
            return Err(io::Error::other("Save UTF-8 text files up to 512 KiB."));
        }
        Ok(())
    }

    pub(super) fn published(&self, other: &Self, staged: Node, bytes: &[u8]) -> bool {
        self.folder == other.folder
            && self.path == other.path
            && self.node != staged
            && other.node == staged
            && other.content.as_ref() == bytes
            && self.security == other.security
    }
}

fn editable(bytes: &[u8]) -> bool {
    bytes.len() as u64 <= BYTE_LIMIT
        && std::str::from_utf8(bytes).is_ok()
        && !bytes
            .iter()
            .any(|b| b.is_ascii_control() && !matches!(b, b'\t' | b'\r' | b'\n'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    fn node(n: u8) -> Node {
        Node {
            volume: 5,
            id: [n; 16],
        }
    }

    fn version() -> Version {
        Version {
            node: node(3),
            folder: Location {
                root: node(1),
                parent: node(2),
            },
            path: PathBuf::from("notes.txt"),
            attributes: 32,
            created: UNIX_EPOCH,
            modified: UNIX_EPOCH,
            security: vec![2, 3],
            content: Arc::from(&b"abc"[..]),
        }
    }

    #[test]
    fn editing_requires_the_same_opened_file_directory_and_content() {
        let old = version();
        let text = b"\xef\xbb\xbfhello\r\n";
        assert!(old.check(&old, text).is_ok());
        for change in [
            |v: &mut Version| v.node = node(4),
            |v: &mut Version| v.folder.parent = node(4),
            |v: &mut Version| v.folder.root = node(4),
            |v: &mut Version| v.path = PathBuf::from("other.txt"),
            |v: &mut Version| v.created += Duration::from_secs(1),
            |v: &mut Version| v.modified += Duration::from_secs(1),
            |v: &mut Version| v.attributes += 1,
            |v: &mut Version| v.security.clear(),
            |v: &mut Version| v.content = Arc::from(&b"abd"[..]),
        ] {
            let mut current = version();
            change(&mut current);
            assert!(old.check(&current, text).is_err());
        }
        for rejected in [
            b"bad\0".as_slice(),
            b"\xff",
            b"\x1b",
            &vec![b' '; BYTE_LIMIT as usize + 1],
        ] {
            assert!(old.check(&old, rejected).is_err());
        }
    }

    #[test]
    fn save_requires_the_staged_identity_and_verified_bytes() {
        let old = version();
        let text = b"new";
        let mut current = version();
        current.node = node(4);
        assert!(!old.published(&current, node(4), text));
        current.content = Arc::from(text.as_slice());
        assert!(old.published(&current, node(4), text));
        assert!(!old.published(&current, node(5), text));
        current.security.clear();
        assert!(!old.published(&current, node(4), text));
    }
}
