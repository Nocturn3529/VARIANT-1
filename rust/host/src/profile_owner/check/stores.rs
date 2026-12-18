use super::{child, Check, Directory, Entry};
use anyhow::{ensure, Result};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use variant1_runtime::{coding::CodingConfig, execution_store::ExecutionStore};

type Probe = fn(&Connection) -> Result<Value>;

fn scalar(db: &Connection, sql: &str) -> Result<i64> {
    Ok(db.query_row(sql, [], |r| r.get(0))?)
}

pub(super) fn require(db: &Connection, tables: &[&str]) -> Result<()> {
    let mut probe = db.prepare(
        "SELECT type FROM pragma_table_list WHERE schema='main' AND name=? COLLATE NOCASE",
    )?;
    for table in tables {
        let kind: String = probe.query_row([table], |row| row.get(0))?;
        ensure!(kind == "table", "unexpected schema object");
    }
    Ok(())
}

fn foreign_projects(db: &Connection) -> Result<u64> {
    if scalar(
        db,
        "SELECT count(*) FROM sqlite_schema WHERE name='conversation_session_state' COLLATE NOCASE",
    )? == 0
    {
        return Ok(0);
    }
    require(db, &["conversation_session_state"])?;
    let mut query = db.prepare(
        "SELECT s.state_json -> '$.project'
         FROM conversation_branch b JOIN conversation c ON c.conversation_id=b.conversation_id
         JOIN conversation_session_state s ON s.runtime_chat_id=b.runtime_chat_id AND s.branch_id=b.branch_id
         WHERE b.tombstoned_at IS NULL AND c.tombstoned_at IS NULL AND b.runtime_chat_id<>''
           AND CASE WHEN json_valid(s.state_json) THEN
             json_type(s.state_json,'$.project_revision') IS NULL OR
             (json_type(s.state_json,'$.project_revision')='integer'
              AND json_extract(s.state_json,'$.project_revision') BETWEEN 0 AND ?1)
           END",
    )?;
    let mut rows = query.query([i64::MAX - 1])?;
    let mut count = 0;
    while let Some(row) = rows.next()? {
        let rusqlite::types::ValueRef::Text(encoded) = row.get_ref(0)? else {
            continue;
        };
        if serde_json::from_slice::<Value>(encoded).is_ok_and(|value| {
            variant1_host::sessions::SessionStore::foreign_project_binding(&value)
        }) {
            count += 1;
        }
    }
    Ok(count)
}

fn conversations(db: &Connection) -> Result<Value> {
    require(
        db,
        &[
            "conversation_schema_migration",
            "conversation",
            "conversation_branch",
            "conversation_turn",
        ],
    )?;
    let version = scalar(db, "SELECT max(version) FROM conversation_schema_migration")?;
    ensure!(version == 2, "conversation schema");
    Ok(json!({"version":version,
        "conversations":scalar(db,"SELECT count(*) FROM conversation WHERE tombstoned_at IS NULL")?,
        "branches":scalar(db,"SELECT count(*) FROM conversation_branch WHERE tombstoned_at IS NULL")?,
        "turns":scalar(db,"SELECT count(*) FROM conversation_turn")?}))
}

fn active_goals(db: &Connection) -> Result<i64> {
    if scalar(
        db,
        "SELECT count(*) FROM sqlite_schema WHERE name='chat_goal' COLLATE NOCASE",
    )? == 0
    {
        return Ok(0);
    }
    require(db, &["chat_goal"])?;
    let query = "SELECT count(*) FROM chat_goal WHERE status='active' AND cleared_at IS NULL";
    if scalar(
        db,
        "SELECT count(*) FROM sqlite_schema WHERE name='chat_goal_tombstone' COLLATE NOCASE",
    )? == 0
    {
        return scalar(db, query);
    }
    require(db, &["chat_goal_tombstone"])?;
    scalar(
        db,
        &format!(
            "{query} AND NOT EXISTS(
              SELECT 1 FROM chat_goal_tombstone t WHERE t.chat_id=chat_goal.chat_id)"
        ),
    )
}

fn work(db: &Connection) -> Result<Value> {
    require(db, &["work_schema_migration", "work_job"])?;
    let version = scalar(db, "SELECT max(version) FROM work_schema_migration")?;
    ensure!(
        version <= 6
            && scalar(
                db,
                "SELECT count(*) FROM work_schema_migration WHERE version=5"
            )? == 1,
        "work schema"
    );
    let mut report = json!({"version":version,
        "jobs":scalar(db,"SELECT count(*) FROM work_job")?,
        "unfinished":scalar(db,"SELECT count(*) FROM work_job WHERE status IN ('queued','running','leased','waiting','paused')")?,
        "unknown_effects":scalar(db,"SELECT count(*) FROM work_job WHERE status='unknown_effect'")?});
    super::deliveries::work(db, &mut report)?;
    let goals = active_goals(db)?;
    if goals > 0 {
        report["active_goals"] = goals.into();
    }
    if scalar(
        db,
        "SELECT count(*) FROM pragma_table_info('work_job') WHERE name='kind'",
    )? > 0
    {
        let active = scalar(
            db,
            "SELECT count(*) FROM work_job WHERE kind='automation.execute.v1'
            AND status IN ('queued','leased','running')",
        )?;
        if active != 0 {
            report["active_automations"] = active.into();
        }
    }
    Ok(report)
}

fn sessions(db: &Connection) -> Result<Value> {
    require(
        db,
        &[
            "schema_migration",
            "astb_chat_runtime",
            "astb_input_ticket",
            "astb_outer_tool_call",
        ],
    )?;
    let version = scalar(db, "SELECT coalesce(max(version),0) FROM schema_migration")?;
    ensure!((0..=6).contains(&version), "interactive schema");
    crate::Native::check_session_controls(db)?;
    let pending = if scalar(
        db,
        "SELECT count(*) FROM sqlite_schema WHERE name='native_reply_checkpoint' COLLATE NOCASE",
    )? > 0
    {
        require(db, &["native_reply_checkpoint"])?;
        scalar(db, "SELECT count(*) FROM native_reply_checkpoint")?
    } else {
        0
    };
    let mut report = json!({"version":version,
        "pending_replies":pending,
        "runtimes":scalar(db,"SELECT count(*) FROM astb_chat_runtime")?,
        "unfinished":scalar(db,"SELECT count(*) FROM astb_input_ticket WHERE state IN ('queued','resume_queued','parked','selected','preparing','running')")?,
        "unknown_effects":scalar(db,"SELECT count(*) FROM astb_outer_tool_call WHERE state IN ('dispatched','unknown_effect')")?});
    if pending > 0
        && scalar(
            db,
            "SELECT count(*) FROM sqlite_schema WHERE name='astb_run_settlement' COLLATE NOCASE",
        )? > 0
    {
        require(db, &["astb_run_settlement"])?;
        let confirmations = scalar(
            db,
            "SELECT count(*) FROM native_reply_checkpoint c WHERE EXISTS (
             SELECT 1 FROM astb_run_settlement s WHERE s.chat_id=c.chat_id
             AND s.run_id=c.run_id AND s.admission_id=c.admission_id)",
        )?;
        report["pending_receipt_confirmations"] = confirmations.into();
    }
    if scalar(
        db,
        "SELECT count(*) FROM sqlite_schema WHERE name='native_child_budget' COLLATE NOCASE",
    )? > 0
    {
        require(db, &["native_child_budget"])?;
        ensure!(
            scalar(db, "SELECT NOT EXISTS(SELECT 1 FROM native_child_budget
                        WHERE state IS NULL OR state NOT IN ('running','measured','charged','unknown'))")? == 1,
            "unknown child accounting state"
        );
        report["unknown_child_usage"] = scalar(
            db,
            "SELECT count(*) FROM native_child_budget WHERE state='unknown'",
        )?
        .into();
        report["pending_child_charges"] = scalar(
            db,
            "SELECT count(*) FROM native_child_budget WHERE state='measured'",
        )?
        .into();
        report["unconfirmed_child_usage"] = scalar(
            db,
            "SELECT count(*) FROM native_child_budget WHERE state='running'",
        )?
        .into();
    }
    Ok(report)
}

fn snapshots(db: &Connection) -> Result<Value> {
    require(
        db,
        &["agent_threads", "agent_snapshots", "snapshot_migrations"],
    )?;
    Ok(json!({
        "threads":scalar(db,"SELECT count(*) FROM agent_threads")?,
        "snapshots":scalar(db,"SELECT count(*) FROM agent_snapshots")?,
        "unfinished":scalar(db,"SELECT count(*) FROM agent_threads WHERE resumable=1 AND tombstoned_at IS NULL")?
    }))
}

fn cells(db: &Connection) -> Result<Value> {
    require(db, &["kernel_cell_ledger", "kernel_cell_admission"])?;
    Ok(json!({
        "recorded":scalar(db,"SELECT count(*) FROM kernel_cell_ledger")?,
        "unfinished":scalar(db,"SELECT count(*) FROM kernel_cell_admission a WHERE NOT EXISTS
              (SELECT 1 FROM kernel_cell_ledger l WHERE l.execution_id=a.execution_id)")?,
        "unknown_effects":scalar(db,"SELECT count(*) FROM kernel_cell_ledger WHERE status='unknown_effect'")?
    }))
}

fn catalog(db: &Connection) -> Result<Value> {
    require(db, &["mounts"])?;
    let mut report = json!({
        "mounts": scalar(db, "SELECT count(*) FROM mounts")?,
        "chats": scalar(db, "SELECT count(DISTINCT chat_id) FROM mounts")?,
    });
    for (key, table) in [
        ("layouts", "catalog_layouts"),
        ("drafts", "mutation_draft"),
        ("versions", "mutation_version"),
        ("receipts", "mutation_receipt"),
    ] {
        if db.table_exists(None, table)? {
            require(db, &[table])?;
            report[key] = scalar(db, &format!("SELECT count(*) FROM {table}"))?.into();
        }
    }
    Ok(report)
}

fn tools(db: &Connection) -> Result<Value> {
    require(db, &["kernel_tool_admission", "kernel_tool_outcome"])?;
    Ok(json!({
        "admitted":scalar(db,"SELECT count(*) FROM kernel_tool_admission")?,
        "unfinished":scalar(db,"SELECT count(*) FROM kernel_tool_admission a WHERE NOT EXISTS
              (SELECT 1 FROM kernel_tool_outcome o WHERE o.id=a.id)")?,
        "unknown_effects":scalar(db,"SELECT count(*) FROM kernel_tool_outcome WHERE status='unknown_effect'")?
    }))
}

fn execution(db: &Connection) -> Result<Value> {
    require(
        db,
        &[
            "execution_terminal",
            "execution_process",
            "execution_event",
            "execution_output_chunk",
            "execution_output_segment",
        ],
    )?;
    Ok(json!({
        "terminals":scalar(db,"SELECT count(*) FROM execution_terminal")?,
        "processes":scalar(db,"SELECT count(*) FROM execution_process")?,
        "unfinished":ExecutionStore::pending_recovery(db)?,
        "unknown_effects":scalar(db,"SELECT (SELECT count(*) FROM execution_terminal WHERE state='unknown_effect')
            + (SELECT count(*) FROM execution_process WHERE state='unknown_effect')")?
    }))
}

fn coding(db: &Connection) -> Result<Value> {
    require(
        db,
        &[
            "coding_schema_migration",
            "coding_repository",
            "coding_worktree",
            "coding_operation",
            "coding_review",
            "coding_review_file",
            "coding_review_finding",
            "coding_check_run",
            "coding_event",
        ],
    )?;
    let version = scalar(db, "SELECT max(version) FROM coding_schema_migration")?;
    ensure!(version == 1, "unsupported coding store");
    Ok(json!({
        "version":version, "repositories":scalar(db,"SELECT count(*) FROM coding_repository")?,
        "bound_worktrees":scalar(db,"SELECT count(*) FROM coding_worktree WHERE state<>'retired'")?,
        "reviews":scalar(db,"SELECT count(*) FROM coding_review")?,
        "unfinished":scalar(db,"SELECT (SELECT count(*) FROM coding_check_run WHERE state IN ('running','queued'))
            + (SELECT count(*) FROM coding_operation WHERE state='running')")?,
        "unknown_effects":scalar(db,"SELECT (SELECT count(*) FROM coding_check_run WHERE state='unknown_effect')
            + (SELECT count(*) FROM coding_operation WHERE state='unknown_effect')")?
    }))
}

impl Check {
    pub(super) fn open_inventory(
        &mut self,
        dir: &Directory,
        filename: &str,
    ) -> Result<Option<Connection>> {
        let file = Entry::read(dir, filename)?;
        for suffix in ["-journal", "-wal", "-shm"] {
            let sidecar = Entry::read(dir, &format!("{filename}{suffix}"))?;
            if let Some(size) = sidecar.size() {
                ensure!(file.size().is_some(), "orphaned sqlite state");
                if suffix != "-shm" && size > 0 {
                    self.step = "pending_sqlite_journal";
                    anyhow::bail!("checkpoint required");
                }
            }
            self.entries.push(sidecar);
        }
        let Some(size) = file.size() else {
            self.entries.push(file);
            return Ok(None);
        };
        ensure!(size > 0, "empty store");
        let mut url =
            reqwest::Url::from_file_path(&file.path).map_err(|_| anyhow::anyhow!("store path"))?;
        url.set_query(Some("immutable=1"));
        let db = Connection::open_with_flags(
            url.as_str(),
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_URI
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.execute_batch(
            "PRAGMA trusted_schema=OFF; PRAGMA query_only=ON; PRAGMA temp_store=MEMORY;",
        )?;
        let valid: String = db.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
        ensure!(valid == "ok", "invalid sqlite");
        self.entries.push(file);
        Ok(Some(db))
    }

    pub(super) fn stores(&mut self, data: &Directory) -> Result<()> {
        self.artifact_inventory(data)?;
        self.context_inventory(data)?;
        self.extension_inventory(data)?;
        for (scope, key, filename, error, probe) in [
            (
                "conversations",
                "conversations",
                "conversations.sqlite3",
                "check_conversation_store",
                conversations as Probe,
            ),
            (
                "extensions",
                "mcp_requests",
                "mcp-requests.sqlite3",
                "check_mcp_request_store",
                super::mcp_requests::inventory,
            ),
            ("work", "work", "work.sqlite3", "check_work_store", work),
            (
                "astb",
                "catalog",
                "kernel-mounts.sqlite3",
                "check_catalog_store",
                catalog,
            ),
            (
                "astb",
                "tools",
                "kernel-tool-receipts.sqlite3",
                "check_tool_store",
                tools,
            ),
            (
                "execution",
                "execution",
                "execution.sqlite3",
                "check_execution_store",
                execution,
            ),
            (
                "coding",
                "coding",
                "coding.sqlite3",
                "check_coding_store",
                coding,
            ),
            (
                "agent",
                "snapshots",
                "snapshots.sqlite3",
                "check_snapshot_store",
                snapshots,
            ),
            (
                "astb",
                "astb",
                "astb.sqlite3",
                "check_session_store",
                sessions,
            ),
            (
                "astb",
                "cells",
                "kernel-cells.sqlite3",
                "check_cell_store",
                cells,
            ),
        ] {
            self.step = error;
            let Some(dir) = child(data, scope)? else {
                continue;
            };
            let Some(db) = self.open_inventory(&dir, filename)? else {
                continue;
            };
            let mut report = probe(&db)?;
            if key == "conversations" {
                let foreign = foreign_projects(&db)?;
                if foreign > 0 {
                    report["foreign_project_paths"] = foreign.into();
                    self.warnings.push("foreign_project_paths");
                }
            }
            if report["bound_worktrees"].as_i64().is_some_and(|n| n > 0) {
                self.warnings.push("managed_worktree_paths");
                if self.verify_upgrade {
                    self.step = "coding_worktree_location_conflict";
                    CodingConfig::new(&data.path).check_bindings(&db)?;
                }
            }
            if key == "catalog"
                && ["drafts", "versions", "receipts"]
                    .iter()
                    .any(|key| report[key].as_u64().is_some_and(|n| n != 0))
            {
                self.warnings.push("preserve_custom_tools");
            }
            if report.get("active_automations").is_some() {
                self.warnings.push("startup_automation_jobs");
            }
            if report.get("active_goals").is_some() {
                self.warnings.push("startup_goal_pauses");
            }
            if report.get("pending_notifications").is_some() {
                self.warnings.push("pending_work_notifications");
            }
            if report.get("failed_notifications").is_some() {
                self.warnings.push("failed_work_notifications");
            }
            let retain_history = self.compare_history && key == "conversations";
            if self.verify_upgrade || retain_history {
                self.step = super::rehearsal::failure(key);
                let (preview, copy) = super::rehearsal::verify(&db, key)?;
                if self.verify_upgrade && key == "astb" {
                    for (reason, count) in
                        variant1_host::sessions::interactive::Ledger::budget_review(&copy)?
                    {
                        report[reason] = count.into();
                        self.warnings.push(reason);
                    }
                }
                if retain_history {
                    self.history = Some(copy);
                }
                if let Some(preview) = preview {
                    if preview.get("host_review").is_some() {
                        self.warnings.push("review_job_ownership");
                    }
                    if ["unknown_effect_jobs", "recovered_operations"]
                        .iter()
                        .any(|key| preview[key].as_u64().is_some_and(|n| n != 0))
                        && !self.warnings.contains(&"uncertain_effects")
                    {
                        self.warnings.push("uncertain_effects");
                    }
                    self.work_recovery = Some(preview);
                }
            }
            if (report["unfinished"].as_i64().is_some_and(|n| n > 0)
                || report.get("unfinished_operations").is_some())
                && !self.warnings.contains(&"unfinished_work")
            {
                self.warnings.push("unfinished_work");
            }
            if (report["unknown_effects"].as_i64().is_some_and(|n| n > 0)
                || report.get("unconfirmed_operations").is_some())
                && !self.warnings.contains(&"uncertain_effects")
            {
                self.warnings.push("uncertain_effects");
            }
            let confirmations = report["pending_receipt_confirmations"]
                .as_i64()
                .unwrap_or(0);
            if confirmations > 0 {
                self.warnings.push("pending_receipt_confirmation");
            }
            for field in [
                "pending_child_charges",
                "unconfirmed_child_usage",
                "unknown_child_usage",
            ] {
                if report[field].as_i64().is_some_and(|n| n > 0) {
                    self.warnings.push(field);
                }
            }
            if report["pending_replies"]
                .as_i64()
                .is_some_and(|n| n > confirmations)
            {
                self.warnings.push("pending_reply");
            }
            self.stores.insert(key.to_owned(), report);
            if self.compare_history {
                match key {
                    "astb" => self.ledgers.sessions = Some(db),
                    "tools" => self.ledgers.tools = Some(db),
                    _ => {}
                }
            }
        }
        Ok(())
    }
}
