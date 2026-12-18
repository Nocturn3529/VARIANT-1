use super::Record;
use sha2::{Digest, Sha256};
use std::fmt::Write;
use std::{
    fs::{self, File, Metadata},
    io::{self, Read},
    path::Path,
};

const LIMIT: u64 = 65_536;
const INVALID: &str = "Could not verify the native profile's connection record";

fn regular(meta: &Metadata, private: bool) -> bool {
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.nlink() == 1 && (!private || meta.mode() & 0o077 == 0)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        let _ = private;
        meta.file_attributes() & 0x400 == 0
    }
}

fn open(path: &Path, create: bool) -> io::Result<File> {
    match path.symlink_metadata() {
        Ok(info) if regular(&info, !create) && (create || info.len() <= LIMIT) => (),
        Ok(_) => return Err(io::Error::other(INVALID)),
        Err(e) if e.kind() == io::ErrorKind::NotFound && create => (),
        Err(e) => return Err(e),
    }
    let mut options = File::options();
    options.read(true).write(create).create(create);
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        use rustix::fs::OFlags;
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000);
    }
    let file = options.open(path)?;
    let info = file.metadata()?;
    if !regular(&info, !create) || (!create && info.len() > LIMIT) {
        return Err(io::Error::other(INVALID));
    }
    Ok(file)
}

pub(super) fn lock(root: &Path) -> Result<File, String> {
    if !fs::symlink_metadata(root).is_ok_and(|info| info.is_dir()) {
        return Err("Could not verify the native profile directory".into());
    }
    let file = open(&root.join("desktop.lock"), true)
        .map_err(|_| "Could not access the native profile")?;
    file.try_lock()
        .map_err(|_| "Another native window already owns this profile")?;
    Ok(file)
}

pub(super) fn read(path: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    open(path, false)?.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(io::Error::other(INVALID));
    }
    Ok(bytes)
}

pub(super) fn previous(path: &Path, rust: bool) -> Result<Option<String>, String> {
    let bytes = match read(path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(INVALID.into()),
        Ok(bytes) => bytes,
    };
    if !rust {
        return Err("A connection record is present. Quit the other host or reopen with the Rust host to verify it.".into());
    }
    let record: Record = serde_json::from_slice(&bytes).map_err(|_| INVALID)?;
    if record.ui_pid < 2
        || record.pid < 2
        || record.port == 0
        || record.process_started_at <= 0.0
        || !record.process_started_at.is_finite()
        || record.version.is_empty()
        || record.instance_id.is_empty()
        || !(16..=512).contains(&record.token.len())
    {
        return Err(INVALID.into());
    }
    let mut digest = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        write!(digest, "{byte:02x}").expect("write digest");
    }
    Ok(Some(digest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn fixture() -> tempfile::NamedTempFile {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(br#"{"pid":123,"ui_pid":456,"process_started_at":12.25,"port":22133,"version":"old","token":"test-private-token","instance_id":"previous"}"#).unwrap();
        file
    }

    #[test]
    fn previous_record_is_only_fingerprinted_for_a_rust_launch() {
        let file = fixture();
        let path = file.path();
        let before = fs::read(path).unwrap();
        let proof = previous(path, true).unwrap().unwrap();
        assert_eq!(proof.len(), 64);
        assert!(proof.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(previous(path, false).is_err());
        assert_eq!(before, fs::read(path).unwrap());
        let mut changed = before;
        changed.push(b' ');
        fs::write(path, changed).unwrap();
        assert_ne!(proof, previous(path, true).unwrap().unwrap());
        let missing = path.to_owned();
        file.close().unwrap();
        assert_eq!(previous(&missing, true).unwrap(), None);
    }

    #[test]
    fn invalid_records_and_large_files_are_never_reused() {
        let file = fixture();
        for contents in [br#"{"pid":4}"#.to_vec(), vec![0; LIMIT as usize + 1]] {
            fs::write(file.path(), &contents).unwrap();
            assert!(previous(file.path(), true).is_err());
            assert_eq!(contents, fs::read(file.path()).unwrap());
        }
    }

    #[cfg(unix)]
    #[test]
    fn reject_links_in_both_lock_and_record_paths() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let file = fixture();
        let record = dir.path().join("backend.json");
        symlink(file.path(), &record).unwrap();
        symlink(file.path(), dir.path().join("desktop.lock")).unwrap();
        assert!(previous(&record, true).is_err());
        assert!(lock(dir.path()).is_err());
        fs::remove_file(&record).unwrap();
        fs::hard_link(file.path(), &record).unwrap();
        assert!(previous(&record, true).is_err());
    }
}
