use anyhow::{ensure, Result};
use rusqlite::{
    backup::{Backup, StepResult},
    Connection, OpenFlags,
};
use variant1_host::{
    sessions::{interactive::Ledger, SessionStore},
    workspace::WorkService,
};
use variant1_runtime::kernel::KernelManager;

pub(super) fn failure(key: &str) -> &'static str {
    match key {
        "conversations" => "conversation_upgrade_failed",
        "astb" => "session_upgrade_failed",
        "work" => "work_upgrade_failed",
        "snapshots" => "snapshot_upgrade_failed",
        _ => "cell_upgrade_failed",
    }
}

fn unchanged(source: &Connection, upgraded: &Connection, query: &str) -> Result<()> {
    let mut before = source.prepare(query)?;
    let mut after = upgraded.prepare(query)?;
    let count = before.column_count();
    ensure!(count == after.column_count(), "changed record layout");
    let mut a = before.query([])?;
    let mut b = after.query([])?;
    while let Some(row) = a.next()? {
        let copy = b.next()?.ok_or_else(|| anyhow::anyhow!("missing record"))?;
        for i in 0..count {
            ensure!(row.get_ref(i)? == copy.get_ref(i)?, "changed record");
        }
    }
    ensure!(b.next()?.is_none(), "extra record");
    Ok(())
}

pub(super) fn verify(source: &Connection, key: &str) -> Result<()> {
    let mut copy = Connection::open_with_flags(
        "",
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_PRIVATE_CACHE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    copy.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON;")?;
    ensure!(
        matches!(Backup::new(source, &mut copy)?.step(-1)?, StepResult::Done),
        "could not snapshot the stopped store"
    );
    let queries: &[(&str, &str)] = match key {
        "conversations" => {
            SessionStore::migrate_schema(&mut copy)?;
            &[
                ("conversation", "* FROM conversation ORDER BY conversation_id"),
                ("conversation_branch", "branch_id,conversation_id,head_node_id,base_node_id FROM conversation_branch ORDER BY branch_id"),
                ("conversation_node", "* FROM conversation_node ORDER BY node_id"),
                ("conversation_turn", "* FROM conversation_turn ORDER BY turn_id"),
                ("conversation_edge", "* FROM conversation_edge ORDER BY edge_id"),
            ]
        }
        "astb" => {
            Ledger::migrate_schema(&mut copy)?;
            &[
                (
                    "astb_chat_runtime",
                    "* FROM astb_chat_runtime ORDER BY chat_id",
                ),
                (
                    "astb_input_ticket",
                    "* FROM astb_input_ticket ORDER BY ticket_id",
                ),
                (
                    "astb_outer_tool_call",
                    "* FROM astb_outer_tool_call ORDER BY chat_id,run_id,call_id",
                ),
                (
                    "astb_budget_event",
                    "* FROM astb_budget_event ORDER BY event_id",
                ),
                (
                    "astb_run_settlement",
                    "* FROM astb_run_settlement ORDER BY sequence",
                ),
                (
                    "native_reply_checkpoint",
                    "* FROM native_reply_checkpoint ORDER BY chat_id",
                ),
                (
                    "native_child_budget",
                    "* FROM native_child_budget ORDER BY child_id,generation",
                ),
            ]
        }
        "work" => {
            WorkService::migrate_schema(&mut copy)?;
            &[
                ("work_job", "job_id,owner_kind,owner_id,kind,status,scope_json,input_manifest_json FROM work_job ORDER BY job_id"),
                ("work_operation", "operation_id,kind,status,scope_json,request_json FROM work_operation ORDER BY operation_id"),
                ("work_event", "sequence,payload_json FROM work_event ORDER BY sequence"),
                ("work_outbox", "* FROM work_outbox ORDER BY outbox_id"),
            ]
        }
        "snapshots" => {
            SessionStore::rehearse_snapshot_write(&mut copy)?;
            &[
                (
                    "snapshot_migrations",
                    "* FROM snapshot_migrations ORDER BY name",
                ),
                ("agent_threads", "* FROM agent_threads ORDER BY thread_id"),
                (
                    "agent_snapshots",
                    "* FROM agent_snapshots ORDER BY thread_id,seq",
                ),
            ]
        }
        "cells" => {
            KernelManager::migrate_schema(&copy)?;
            &[
                (
                    "kernel_cell_admission",
                    "* FROM kernel_cell_admission ORDER BY execution_id",
                ),
                (
                    "kernel_cell_ledger",
                    "* FROM kernel_cell_ledger ORDER BY sequence",
                ),
                (
                    "kernel_generation_watermark",
                    "* FROM kernel_generation_watermark ORDER BY chat_id",
                ),
                (
                    "kernel_chat_tombstone",
                    "* FROM kernel_chat_tombstone ORDER BY chat_id",
                ),
            ]
        }
        _ => anyhow::bail!("unknown store"),
    };
    for &(table, query) in queries {
        if source.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name=? COLLATE NOCASE)",
            [table],
            |r| r.get::<_, bool>(0),
        )? {
            unchanged(source, &copy, &format!("SELECT {query}"))?;
        }
    }
    let valid: String = copy.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
    ensure!(valid == "ok", "upgraded database is invalid");
    ensure!(
        !copy.prepare("PRAGMA foreign_key_check")?.exists([])?,
        "broken references"
    );
    Ok(())
}
