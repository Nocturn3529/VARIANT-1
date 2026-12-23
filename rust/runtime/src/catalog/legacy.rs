use super::{category_id, state::Store};
use crate::artifacts::files::{regular_or_missing, Directory};
use crate::kernel::catalog_runtime;
use anyhow::{ensure, Context, Result};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{fs::Metadata, io, path::Path, time::Duration};

pub(super) fn table(db: &Connection, name: &str) -> Result<bool> {
    let kind = db
        .query_row(
            "SELECT type FROM pragma_table_list WHERE schema='main' AND name=?1",
            [name],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    ensure!(
        kind.as_deref().is_none_or(|s| s == "table"),
        "invalid legacy table {name}"
    );
    Ok(kind.is_some())
}

fn legacy_files(root: &Path) -> Result<[Option<Metadata>; 4]> {
    let mut files = [None, None, None, None];
    for (index, suffix) in ["", "-wal", "-shm", "-journal"].iter().enumerate() {
        let path = root.join(format!("astb.sqlite3{suffix}"));
        if !regular_or_missing(&path)? {
            continue;
        }
        ensure!(
            index == 0 || files[0].is_some(),
            "missing legacy catalog database"
        );
        let meta = path.symlink_metadata()?;
        ensure!(meta.is_file(), "invalid legacy catalog database");
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ensure!(meta.nlink() == 1, "shared legacy catalog database");
        }
        files[index] = Some(meta);
    }
    Ok(files)
}

pub(super) fn read_history<T>(
    root: &Path,
    read: impl FnOnce(&Connection) -> Result<T>,
) -> Result<Option<T>> {
    let dir = match Directory::open(root, false) {
        Err(e)
            if e.downcast_ref::<io::Error>()
                .is_some_and(|err| err.kind() == io::ErrorKind::NotFound) =>
        {
            return Ok(None)
        }
        result => result?,
    };
    let [main, wal, shm, journal] = legacy_files(&dir.path)?;
    let Some(main) = main else { return Ok(None) };
    ensure!(
        journal.is_none_or(|m| m.len() == 0),
        "legacy catalog needs recovery"
    );
    let path = dir.path.join("astb.sqlite3");
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let immutable = wal.is_none_or(|m| m.len() == 0);
    let mut db = if immutable {
        let mut url = reqwest::Url::from_file_path(&path)
            .map_err(|_| anyhow::anyhow!("invalid legacy catalog path"))?;
        url.set_query(Some("mode=ro&immutable=1"));
        Connection::open_with_flags(url.as_str(), flags | OpenFlags::SQLITE_OPEN_URI)?
    } else {
        ensure!(
            shm.is_some_and(|m| m.len() > 0),
            "missing legacy catalog WAL index"
        );
        Connection::open_with_flags(path, flags)?
    };
    db.busy_timeout(Duration::from_secs(2))?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON; PRAGMA temp_store=MEMORY;")?;
    let tx = db.transaction()?;
    let result = read(&tx)?;
    if immutable {
        let [after, wal, _, journal] = legacy_files(&dir.path)?;
        let after = after.context("legacy catalog removed")?;
        ensure!(
            after.len() == main.len()
                && after.modified()? == main.modified()?
                && wal.is_none_or(|m| m.len() == 0)
                && journal.is_none_or(|m| m.len() == 0),
            "legacy catalog changed during history read"
        );
    }
    Ok(Some(result))
}

impl Store {
    pub(super) fn legacy(&self) -> Result<Option<Connection>> {
        if legacy_files(&self.root)?[0].is_none() {
            return Ok(None);
        }
        let db = Connection::open_with_flags(
            self.root.join("astb.sqlite3"),
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON;")?;
        Ok(Some(db))
    }

    pub(super) fn previous_selection(&self, chat: &str) -> Result<Option<(String, u64)>> {
        self.previous_record(catalog_runtime(&self.root, chat)?.as_ref())
    }

    pub(super) fn previous_record(&self, record: Option<&Value>) -> Result<Option<(String, u64)>> {
        let Some(row) = record else {
            return Ok(None);
        };
        let chat = row["chat_id"].as_str().context("missing legacy chat id")?;
        let release = row["catalog_release_id"].as_str().unwrap_or_default();
        let revision = row["mount_revision"].as_u64().unwrap_or_default();
        let category = row["selected_category_id"].as_str().unwrap_or_default();
        let conflict=format!("stale_catalog_release: explicit structural rebase required for {release} at mount revision {revision}");
        ensure!(
            row["overlay_revision"].as_u64().unwrap_or_default() == 0
                && row["mutation_write_enabled"] != true
                && row.get("active_mutation_slots").is_none(),
            "{conflict}"
        );
        if !release.is_empty() {
            let db = self.legacy()?.context("missing legacy catalog")?;
            ensure!(table(&db, "session_catalog_release")?, "{conflict}");
            let (source, digest, reference):(String,String,String)=db.query_row(
                "SELECT document_json,content_sha256,artifact_ref FROM session_catalog_release
                 WHERE release_id=?1 AND status='active' AND length(CAST(document_json AS BLOB))<=16777216",
                [release],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).context("legacy catalog source unavailable")?;
            let actual = format!("{:x}", Sha256::digest(source.as_bytes()));
            ensure!(
                digest == actual
                    && release == format!("astb.catalog.{}.v0", &actual[..24])
                    && reference == format!("artifact://sha256/{actual}"),
                "legacy catalog integrity error"
            );
            let doc: Value = variant1_kernel_supervisor::bridge::parse_payload(source.as_bytes())?;
            ensure!(
                self.layout.compatible_legacy(&doc, self.worker),
                "{conflict}"
            );
        } else if !category.is_empty() || revision != 0 {
            ensure!(
                self.worker
                    && !category.is_empty()
                    && revision > 0
                    && ((chat.starts_with("worker:automation:")
                        && row["creation_saga_state"] == "worker:automation"
                        && row["graph_revision"] == "worker.ipython.v2")
                        || (chat.starts_with("childchat_")
                            && row["creation_saga_state"]
                                .as_str()
                                .is_some_and(|s| s.starts_with("child:")))),
                "{conflict}"
            );
            let db = self.legacy()?.context("missing legacy worker")?;
            ensure!(
                !table(&db, "session_catalog_release")? && !table(&db, "astb_mount_history")?,
                "{conflict}"
            );
        }
        if category.is_empty() && revision == 0 {
            return Ok(None);
        }
        let category = if category.is_empty() {
            ""
        } else {
            category_id(category)?
        };
        Ok(Some((category.into(), revision.max(1))))
    }
}
