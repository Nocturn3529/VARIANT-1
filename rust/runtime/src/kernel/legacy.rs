use crate::artifacts::files::{regular_or_missing, Directory};
use anyhow::{ensure, Context, Result};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

const SURFACE: &str = "trusted-local.v1";

pub(super) fn regular(path: &Path) -> Result<bool> {
    let exists = regular_or_missing(path)?;
    #[cfg(unix)]
    if exists {
        use std::os::unix::fs::MetadataExt;
        ensure!(path.metadata()?.nlink() == 1, "shared kernel storage file");
    }
    Ok(exists)
}

pub(super) fn database(root: &Path, name: &str) -> Result<Option<PathBuf>> {
    let path = root.join(name);
    let exists = regular(&path)?;
    for suffix in ["-wal", "-shm", "-journal"] {
        let sidecar = regular(&root.join(format!("{name}{suffix}")))?;
        ensure!(exists || !sidecar, "kernel storage database missing");
    }
    Ok(exists.then_some(path))
}

pub fn legacy_runtime(root: &Path, chat: &str) -> Result<Option<Value>> {
    ensure!(
        !chat.is_empty() && chat == chat.trim() && !chat.chars().any(char::is_control),
        "invalid kernel chat"
    );
    if !root.try_exists()? {
        return Ok(None);
    }
    let root = Directory::open(root, false)?;
    let Some(path) = database(&root.path, "astb.sqlite3")? else {
        return Ok(None);
    };
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON;")?;
    let tx = db.transaction()?;
    let kind = tx
        .query_row(
            "SELECT type FROM pragma_table_list WHERE schema='main' AND name='astb_chat_runtime'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    let Some(kind) = kind else { return Ok(None) };
    ensure!(kind == "table", "invalid legacy runtime table");
    let mut query =
        tx.prepare("SELECT * FROM astb_chat_runtime WHERE chat_id=?1 COLLATE BINARY LIMIT 2")?;
    let mut rows = query.query([chat])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let mut record = json!({});
    for name in [
        "chat_id",
        "lifecycle_state",
        "action_surface",
        "trust_profile",
        "provider_tool_schema_revision",
        "graph_revision",
        "catalog_release_id",
        "environment_digest",
        "disclosure_profile_id",
        "disclosure_profile_revision",
        "discovery_state_ref",
        "selected_category_id",
        "continuation_state",
        "creation_saga_state",
        "deletion_saga_state",
        "mutation_authority_actor",
    ] {
        if let Ok(index) = row.as_ref().column_index(name) {
            record[name] = Value::String(row.get(index)?);
        }
    }
    for name in [
        "kernel_generation",
        "mount_revision",
        "overlay_revision",
        "mutation_authority_revision",
        "version",
    ] {
        if let Ok(index) = row.as_ref().column_index(name) {
            let value = row.get::<_, Option<u64>>(index)?;
            ensure!(
                value.is_some() || name == "mount_revision",
                "invalid runtime revision"
            );
            record[name] = value.into();
        }
    }
    if let Ok(index) = row.as_ref().column_index("mutation_write_enabled") {
        let enabled = row.get::<_, u8>(index)?;
        ensure!(enabled <= 1, "invalid mutation authority");
        record["mutation_write_enabled"] = (enabled == 1).into();
    }
    for name in [
        "created_at",
        "updated_at",
        "tombstoned_at",
        "mutation_authority_updated_at",
    ] {
        if let Ok(index) = row.as_ref().column_index(name) {
            let stamp = row.get::<_, Option<f64>>(index)?;
            ensure!(
                stamp.is_none_or(|value| value.is_finite()),
                "invalid runtime timestamp"
            );
            record[name] = stamp.into();
        }
    }
    ensure!(
        rows.next()?.is_none() && record["chat_id"] == chat,
        "legacy runtime identity mismatch"
    );
    ensure!(
        record["lifecycle_state"] == "active"
            && record["tombstoned_at"].as_f64().unwrap_or_default() == 0.0
            && record["continuation_state"] != "owner_tombstoned"
            && record["deletion_saga_state"]
                .as_str()
                .unwrap_or_default()
                .is_empty(),
        "chat runtime is not active"
    );
    ensure!(
        record["action_surface"] == SURFACE && record["trust_profile"] == SURFACE,
        "incompatible chat runtime profile"
    );
    Ok(Some(record))
}

pub(super) fn generation(root: &Path, chat: &str) -> Result<u64> {
    let row = legacy_runtime(root, chat)?;
    let generation = row.as_ref().and_then(|r| r.get("kernel_generation"));
    generation.map_or(Ok(0), |g| g.as_u64().context("invalid legacy generation"))
}
