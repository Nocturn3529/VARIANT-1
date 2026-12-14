use super::{category_id, state::Store};
use crate::artifacts::files::regular_or_missing;
use crate::kernel::catalog_runtime;
use anyhow::{ensure, Context, Result};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::time::Duration;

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

impl Store {
    pub(super) fn legacy(&self) -> Result<Option<Connection>> {
        let mut main = false;
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let path = self.root.join(format!("astb.sqlite3{suffix}"));
            if regular_or_missing(&path)? {
                if suffix.is_empty() {
                    main = true;
                }
                ensure!(main, "missing legacy catalog database");
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    ensure!(
                        path.metadata()?.nlink() == 1,
                        "shared legacy catalog database"
                    );
                }
            }
        }
        if !main {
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
