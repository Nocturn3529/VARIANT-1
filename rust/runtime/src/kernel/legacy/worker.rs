use super::{runtime_record, Projection, SURFACE};
use crate::kernel::KernelManager;
use anyhow::{ensure, Context, Result};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};

fn table(db: &Connection, name: &str) -> Result<bool> {
    let kind = db
        .query_row(
            "SELECT type FROM pragma_table_list WHERE schema='main' AND name=?1",
            [name],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    ensure!(
        kind.as_deref().is_none_or(|v| v == "table"),
        "invalid legacy worker table"
    );
    Ok(kind.is_some())
}

pub(super) fn check_history(db: &Connection, chat: &str, run: Option<&str>) -> Result<()> {
    for name in [
        "astb_outer_tool_call",
        "astb_run_settlement",
        "astb_budget_charge",
        "chat_thread_ref",
        "astb_child_handle",
        "astb_mount_history",
    ] {
        if run.is_some()
            && matches!(
                name,
                "chat_thread_ref" | "astb_child_handle" | "astb_mount_history"
            )
        {
            continue;
        }
        if !table(db, name)? {
            continue;
        }
        let column = if name == "astb_child_handle" {
            "child_chat_id"
        } else {
            "chat_id"
        };
        let prefix = format!("SELECT 1 FROM {name} WHERE {column}=?1 COLLATE BINARY");
        let admitted: bool = if let Some(run) = run {
            db.query_row(
                &format!("SELECT EXISTS({prefix} AND run_id=?2 COLLATE BINARY)"),
                (chat, run),
                |row| row.get(0),
            )?
        } else {
            db.query_row(&format!("SELECT EXISTS({prefix})"), [chat], |row| {
                row.get(0)
            })?
        };
        ensure!(
            !admitted,
            "legacy worker history conflicts with a fresh assignment, inspect its recorded effects"
        );
    }
    Ok(())
}

fn available(record: &Value) -> Result<()> {
    ensure!(
        record["continuation_state"].is_null() || record["continuation_state"] == "ready",
        "worker runtime is paused or awaiting recovery"
    );
    if let Some(limits) = record["budget_limits"].as_object() {
        for (key, limit) in limits {
            let limit = limit.as_f64().context("invalid worker budget")?;
            let used = record["budget_used"][key].as_f64().unwrap_or_default();
            ensure!(limit <= 0.0 || used < limit, "worker budget exhausted");
        }
    }
    Ok(())
}

fn child_identity(db: &Connection, chat: &str, marker: &str, run: Option<&str>) -> Result<Value> {
    let parent = marker
        .strip_prefix("child:")
        .context("missing child runtime owner")?;
    ensure!(
        !parent.is_empty() && parent != chat && table(db, "astb_child_handle")?,
        "unbound legacy child runtime"
    );
    let mut stmt = db.prepare(
        "SELECT child_id,parent_chat_id,action_surface,status,deletion_state,run_generation,
                usage_rollup_state,work_scope_json,outcome_run_id
         FROM astb_child_handle WHERE child_chat_id=?1 COLLATE BINARY LIMIT 2",
    )?;
    let mut rows = stmt.query([chat])?;
    let row = rows.next()?.context("legacy child assignment missing")?;
    let id = row.get::<_, String>(0)?;
    let generation = row.get::<_, u64>(5)?;
    let scope = row.get_ref(7)?.as_str()?;
    ensure!(scope.len() <= 65_536, "legacy child scope too large");
    let scope = variant1_kernel_supervisor::bridge::parse_payload(scope.as_bytes())?;
    let prior_run = row.get::<_, String>(8)?;
    ensure!(
        !id.is_empty()
            && id.len() <= 512
            && generation > 0
            && row.get_ref(6)?.as_str()? == "complete"
            && scope
                .as_object()
                .is_some_and(|obj| obj.is_empty() || scope["chat_id"] == chat)
            && prior_run.len() <= 512
            && run != Some(prior_run.as_str())
            && row.get_ref(1)?.as_str()? == parent
            && row.get_ref(2)?.as_str()? == SURFACE
            && matches!(
                row.get_ref(3)?.as_str()?,
                "completed" | "failed" | "cancelled"
            )
            && row.get_ref(4)?.as_str()?.is_empty()
            && rows.next()?.is_none(),
        "legacy child assignment is active, unresolved or inconsistent"
    );
    let owner: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM astb_chat_runtime WHERE chat_id=?1 COLLATE BINARY
            AND lifecycle_state='active' AND action_surface=?2 AND trust_profile=?2
            AND graph_revision='chat.ipython.v2' AND provider_tool_schema_revision='ipython.portable.v6'
            AND creation_saga_state='complete')",
        (parent, SURFACE),
        |row| row.get(0),
    )?;
    ensure!(owner, "legacy child parent is unavailable");
    Ok(
        json!({"child_id":id, "parent_chat_id":parent, "generation":generation, "prior_run":prior_run}),
    )
}

pub(super) fn identity(db: &Connection, row: &Value, run: Option<&str>) -> Result<Value> {
    available(row)?;
    let chat = row["chat_id"].as_str().context("missing worker identity")?;
    let marker = row["creation_saga_state"]
        .as_str()
        .context("worker assignment is missing")?;
    let child = if chat.starts_with("childchat_") {
        ensure!(
            matches!(
                row["graph_revision"].as_str(),
                Some("chat.ipython.v2" | "worker.ipython.v2")
            ),
            "incompatible child worker graph"
        );
        child_identity(db, chat, marker, run)?
    } else {
        ensure!(
            chat.starts_with("worker:automation:")
                && marker == "worker:automation"
                && row["graph_revision"] == "worker.ipython.v2",
            "incompatible automation owner or graph"
        );
        Value::Null
    };
    ensure!(
        row["continuation_state"] == "ready"
            && row["kernel_generation"]
                .as_u64()
                .is_some_and(|g| g < i64::MAX as u64)
            && row["provider_tool_schema_revision"] == "ipython.portable.v6"
            && row["disclosure_profile_id"] == "disclosure.topk.v1"
            && row["disclosure_profile_revision"] == "1",
        "incompatible worker schema or disclosure profile"
    );
    ensure!(
        row["overlay_revision"] == 0 && row["mutation_write_enabled"] == false,
        "worker authority requires an explicit catalog rebase"
    );
    let category = row["selected_category_id"]
        .as_str()
        .context("missing worker category")?;
    let revision = row["mount_revision"].as_u64().unwrap_or_default();
    ensure!(
        category.is_empty()
            || (matches!(category, "build" | "explore" | "operate") && revision > 0),
        "invalid legacy worker category"
    );
    let release = row["catalog_release_id"]
        .as_str()
        .context("missing worker release")?;
    let digest = row["environment_digest"]
        .as_str()
        .context("missing worker environment digest")?;
    ensure!(
        (digest.is_empty() && release.is_empty())
            || (digest.len() == 64
                && digest
                    .bytes()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())),
        "invalid worker environment digest"
    );
    Ok(json!({
        "owner":marker,"child":child,"graph_revision":row["graph_revision"],
        "catalog_release_id":release,"environment_digest":digest,
        "selected_category_id":category,"mount_revision":revision
    }))
}

impl KernelManager {
    pub(crate) fn legacy_worker(&self, chat: &str, run: Option<&str>) -> Result<Option<Value>> {
        ensure!(!*self.0.stop.borrow(), "kernel manager is closing");
        let ledger = self.ledger()?;
        ledger.check_open(chat)?;
        runtime_record(&ledger.root, chat, Projection::Worker(run))
    }

    pub(crate) fn check_worker_parent(&self, chat: &str) -> Result<()> {
        available(&self.session_runtime(chat)?)
    }
}
