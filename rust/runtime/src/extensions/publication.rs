use super::{
    catalog, sha,
    source::{check, Snapshot},
    Extensions,
};
use crate::artifacts::files::{Directory, Stage};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::fs;
use std::io::{self, Write};
use std::path::Path;

const MARKER: &str = ".variant1-publication";

fn present(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn reserve(
    ext: &Extensions,
    hash: &str,
    root: &Path,
    staged: &Path,
) -> Result<Option<String>> {
    let token = ext.transaction(|db| {
        if db
            .prepare("SELECT 1 FROM extension_package_v2 WHERE package_digest=?")?
            .exists([hash])?
        {
            return Ok(None);
        }
        let pending: Option<String> = db
            .query_row(
                "SELECT token FROM extension_publication_v2 WHERE package_digest=?",
                [hash],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(token) = pending {
            ensure!(
                token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()),
                "invalid extension publication token"
            );
            return Ok(Some(token));
        }
        ensure!(
            !present(root)?,
            "extension destination already exists without a catalog entry"
        );
        let mut bytes = [0_u8; 32];
        getrandom::fill(&mut bytes)
            .map_err(|_| anyhow::anyhow!("extension publication token unavailable"))?;
        let token = sha(&bytes);
        db.execute(
            "INSERT INTO extension_publication_v2(package_digest,token) VALUES(?,?)",
            params![hash, token],
        )?;
        Ok(Some(token))
    })?;
    if let Some(value) = &token {
        let dir = Directory::open(staged, false)?;
        let mut marker = Stage::new(&dir)?;
        marker.writer().write_all(value.as_bytes())?;
        marker.publish(&dir, MARKER.as_ref(), false)?;
    }
    Ok(token)
}

pub(super) fn claim(
    db: &Connection,
    hash: &str,
    token: Option<&str>,
    root: &Path,
    cancelled: &dyn Fn() -> bool,
) -> Result<()> {
    let token = token.context("extension publication reservation lost")?;
    ensure!(
        db.execute(
            "DELETE FROM extension_publication_v2 WHERE package_digest=? AND token=?",
            params![hash, token]
        )? == 1,
        "extension publication reservation changed"
    );
    if present(root)? {
        ensure!(
            catalog::read(&root.join(MARKER), 64)? == token.as_bytes()
                && Snapshot::read(&root.join("source"), cancelled)?.digest == hash,
            "unverified extension destination"
        );
        let parent = root
            .parent()
            .and_then(Path::parent)
            .context("missing extension root")?;
        let recovery = Directory::open(&parent.join("recovery"), true)?;
        let saved = tempfile::Builder::new()
            .prefix("interrupted-")
            .tempdir_in(&recovery.path)?
            .keep();
        rename(root, &saved.join(hash), cancelled)?;
        #[cfg(unix)]
        Directory::open(&saved, false)?.fd.sync_all()?;
    }
    Ok(())
}

pub(super) fn rename(from: &Path, to: &Path, cancelled: &dyn Fn() -> bool) -> Result<()> {
    check(cancelled)?;
    #[cfg(windows)]
    return retry(|| fs::rename(from, to), cancelled);
    #[cfg(not(windows))]
    Ok(fs::rename(from, to)?)
}

#[cfg(any(windows, test))]
fn retry(mut rename: impl FnMut() -> io::Result<()>, cancelled: &dyn Fn() -> bool) -> Result<()> {
    for delay in [10, 20, 40, 80, 160, 320] {
        match rename() {
            Ok(()) => return Ok(()),
            Err(e)
                if e.kind() == io::ErrorKind::PermissionDenied
                    || matches!(e.raw_os_error(), Some(32 | 33)) =>
            {
                check(cancelled)?;
                std::thread::sleep(std::time::Duration::from_millis(delay));
                check(cancelled)?;
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(rename()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sharing_failures_are_bounded_and_cancellable() -> Result<()> {
        let mut attempts = 0;
        retry(
            || {
                attempts += 1;
                if attempts == 1 {
                    Err(io::Error::from_raw_os_error(32))
                } else {
                    Ok(())
                }
            },
            &|| false,
        )?;
        assert_eq!(attempts, 2);
        for (kind, cancel, limit) in [
            (io::ErrorKind::NotFound, false, 1),
            (io::ErrorKind::PermissionDenied, true, 1),
            (io::ErrorKind::PermissionDenied, false, 7),
        ] {
            attempts = 0;
            assert!(retry(
                || {
                    attempts += 1;
                    Err(kind.into())
                },
                &|| cancel
            )
            .is_err());
            assert_eq!(attempts, limit);
        }
        Ok(())
    }
}
