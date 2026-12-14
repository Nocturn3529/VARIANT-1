use crate::artifacts::files::{regular_or_missing, Directory};
use anyhow::{ensure, Context, Result};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

mod worker;

const SURFACE: &str = "trusted-local.v1";

enum Projection<'a> {
    Runtime,
    Catalog,
    Session,
    Worker(Option<&'a str>),
}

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
    runtime_record(root, chat, Projection::Runtime)
}

pub(crate) fn catalog_runtime(root: &Path, chat: &str) -> Result<Option<Value>> {
    runtime_record(root, chat, Projection::Catalog)
}

fn activations(db: &Connection, chat: &str) -> Result<Vec<Value>> {
    let kind=db.query_row("SELECT type FROM pragma_table_list WHERE schema='main' AND name='astb_activation' COLLATE NOCASE",
        [],|row|row.get::<_,String>(0)).optional()?;
    let Some(kind) = kind else {
        return Ok(Vec::new());
    };
    ensure!(kind == "table", "invalid legacy activation table");
    let mut query = db.prepare(
        "SELECT slot_id,version,draft_id,activation_id FROM astb_activation
        WHERE chat_id=?1 COLLATE BINARY AND active=1
        ORDER BY slot_id COLLATE BINARY,activation_id COLLATE BINARY LIMIT 4097",
    )?;
    let mut rows = query.query([chat])?;
    let mut values = Vec::new();
    while let Some(row) = rows.next()? {
        let field = |i: usize| -> Result<&str> {
            let s = row.get_ref(i)?.as_str()?;
            ensure!(
                !s.is_empty() && s.len() <= 1024,
                "invalid legacy activation identity"
            );
            Ok(s)
        };
        ensure!(values.len() < 4096, "legacy activation set too large");
        values.push(json!([
            field(0)?,
            row.get::<_, u64>(1)?,
            field(2)?,
            field(3)?
        ]));
    }
    Ok(values)
}

pub(super) fn session_runtime(root: &Path, chat: &str) -> Result<Value> {
    Ok(runtime_record(root, chat, Projection::Session)?.unwrap_or_else(|| json!({})))
}

fn budget(row: &rusqlite::Row<'_>, column: &str) -> Result<Value> {
    let Ok(index) = row.as_ref().column_index(column) else {
        return Ok(json!({}));
    };
    let text = row.get_ref(index)?.as_str()?;
    ensure!(text.len() <= 65536, "runtime budget too large");
    let budget = variant1_kernel_supervisor::bridge::parse_payload(text.as_bytes())
        .context("invalid runtime budget")?;
    let fields = budget.as_object().context("invalid runtime budget")?;
    ensure!(
        fields.len() <= 256
            && fields.iter().all(|(name, value)| {
                !name.is_empty()
                    && name.trim() == name
                    && name.len() <= 128
                    && !name.chars().any(char::is_control)
                    && value.as_f64().is_some_and(f64::is_finite)
            }),
        "invalid runtime budget"
    );
    Ok(budget)
}

fn runtime_record(root: &Path, chat: &str, projection: Projection<'_>) -> Result<Option<Value>> {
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
    if let Projection::Worker(Some(run)) = projection {
        worker::check_history(&tx, chat, Some(run))?;
    }
    let overlays = if matches!(projection, Projection::Catalog) {
        activations(&tx, chat)?
    } else {
        Vec::new()
    };
    let absent = || -> Result<Option<Value>> {
        ensure!(overlays.is_empty(), "orphaned legacy activations");
        if matches!(projection, Projection::Worker(_)) {
            worker::check_history(&tx, chat, None)?;
        }
        Ok(None)
    };
    let kind = tx
        .query_row(
            "SELECT type FROM pragma_table_list WHERE schema='main' AND name='astb_chat_runtime'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    let Some(kind) = kind else { return absent() };
    ensure!(kind == "table", "invalid legacy runtime table");
    let mut query =
        tx.prepare("SELECT * FROM astb_chat_runtime WHERE chat_id=?1 COLLATE BINARY LIMIT 2")?;
    let mut rows = query.query([chat])?;
    let Some(row) = rows.next()? else {
        return absent();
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
    if !overlays.is_empty() {
        record["active_mutation_slots"] = overlays.into();
    }
    if !matches!(projection, Projection::Runtime | Projection::Catalog) {
        if matches!(projection, Projection::Worker(_)) {
            for name in ["budget_limits_json", "budget_used_json", "mount_revision"] {
                row.as_ref()
                    .column_index(name)
                    .context("incomplete legacy worker profile")?;
            }
        }
        record["budget_limits"] = budget(row, "budget_limits_json")?;
        record["budget_used"] = budget(row, "budget_used_json")?;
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
    if let Projection::Worker(run) = projection {
        return Ok(Some(worker::identity(&tx, &record, run)?));
    }
    if matches!(projection, Projection::Session) {
        let mut result = json!({
            "budget_limits":record["budget_limits"].take(),
            "budget_used":record["budget_used"].take()
        });
        if let Some(state) = record["continuation_state"]
            .as_str()
            .filter(|v| !v.is_empty())
        {
            ensure!(
                state.len() <= 256 && !state.chars().any(char::is_control),
                "invalid continuation state"
            );
            result["continuation_state"] = state.into();
        }
        Ok(Some(result))
    } else {
        Ok(Some(record))
    }
}

pub(super) fn generation(root: &Path, chat: &str) -> Result<u64> {
    let row = legacy_runtime(root, chat)?;
    let generation = row.as_ref().and_then(|r| r.get("kernel_generation"));
    generation.map_or(Ok(0), |g| g.as_u64().context("invalid legacy generation"))
}
