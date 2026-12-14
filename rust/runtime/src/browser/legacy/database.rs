use super::{optional, INVALID};
use crate::artifacts::files::{regular_or_missing, Directory};
use anyhow::{ensure, Context, Result};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const RETRY: &str =
    "The previous browser store is busy or needs recovery. Close the previous host and retry.";

#[derive(PartialEq, Eq)]
struct Stamp {
    size: u64,
    modified: SystemTime,
    #[cfg(unix)]
    inode: u64,
}

fn stamp(db: &Path, suffix: &str) -> Result<Option<Stamp>> {
    let mut name = db.as_os_str().to_owned();
    name.push(suffix);
    let path = PathBuf::from(name);
    if !regular_or_missing(&path)? {
        return Ok(None);
    }
    let metadata = path.symlink_metadata()?;
    #[cfg(windows)]
    crate::execution_store::paths::require_private(&std::fs::File::open(&path)?)?;
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    #[cfg(unix)]
    ensure!(metadata.nlink() == 1, INVALID);
    Ok(Some(Stamp {
        size: metadata.len(),
        modified: metadata.modified()?,
        #[cfg(unix)]
        inode: metadata.ino(),
    }))
}

pub(super) fn table(db: &Connection, name: &str) -> Result<bool> {
    let ty: Option<String> = db
        .query_row(
            "SELECT type FROM pragma_table_list WHERE schema='main' AND name=?1",
            [name],
            |r| r.get(0),
        )
        .optional()?;
    ensure!(ty.as_deref().is_none_or(|ty| ty == "table"), INVALID);
    Ok(ty.is_some())
}

pub(super) fn inspect<T: Default>(
    path: &Path,
    lookup: impl FnOnce(&Connection) -> Result<T>,
) -> Result<T> {
    ensure!(path.is_absolute(), INVALID);
    let Some(parent) = optional(Directory::open(path.parent().context(INVALID)?, false))? else {
        return Ok(T::default());
    };
    let path = parent.path.join(path.file_name().context(INVALID)?);
    let initial = stamp(&path, "")?;
    let wal = stamp(&path, "-wal")?;
    let shm = stamp(&path, "-shm")?;
    let journal = stamp(&path, "-journal")?;
    if initial.is_none() {
        ensure!(wal.is_none() && shm.is_none() && journal.is_none(), RETRY);
        return Ok(T::default());
    }
    ensure!(journal.is_none(), RETRY);
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let db = if wal.as_ref().is_some_and(|s| s.size > 0) {
        ensure!(shm.is_some_and(|s| s.size > 0), RETRY);
        Connection::open_with_flags(&path, flags)?
    } else {
        let mut uri = reqwest::Url::from_file_path(&path).ok().context(INVALID)?;
        uri.set_query(Some("immutable=1&mode=ro"));
        Connection::open_with_flags(uri.as_str(), flags | OpenFlags::SQLITE_OPEN_URI)?
    };
    db.busy_timeout(Duration::from_secs(1))?;
    db.execute_batch(
        "PRAGMA query_only=ON; PRAGMA trusted_schema=OFF; PRAGMA temp_store=MEMORY; BEGIN",
    )?;
    let version = db.query_row("PRAGMA data_version", [], |r| r.get::<_, u64>(0))?;
    let sessions = table(&db, "browser_session")?;
    ensure!(sessions == table(&db, "browser_profile")?, INVALID);
    let value = if sessions { lookup(&db)? } else { T::default() };
    db.execute_batch("COMMIT")?;
    ensure!(
        db.query_row("PRAGMA data_version", [], |r| r.get::<_, u64>(0))? == version
            && stamp(&path, "")? == initial
            && stamp(&path, "-wal")? == wal
            && stamp(&path, "-journal")?.is_none(),
        RETRY
    );
    Ok(value)
}
