use anyhow::{ensure, Result};
use rusqlite::{
    backup::{Backup, StepResult},
    Connection, OpenFlags,
};
use variant1_host::{
    sessions::{interactive::Ledger, SessionStore},
    workspace::WorkService,
};
use variant1_runtime::{
    coding::CodingRuntime, execution_store::ExecutionStore, kernel::KernelManager,
};

pub(super) fn failure(key: &str) -> &'static str {
    match key {
        "mcp_requests" => "mcp_request_upgrade_failed",
        "artifacts" => "artifact_upgrade_failed",
        "extensions" => "extension_upgrade_failed",
        "context" => "context_upgrade_failed",
        "conversations" => "conversation_upgrade_failed",
        "astb" => "session_upgrade_failed",
        "work" => "work_upgrade_failed",
        "messaging" => "messaging_upgrade_failed",
        "snapshots" => "snapshot_upgrade_failed",
        "execution" => "execution_upgrade_failed",
        "coding" => "coding_upgrade_failed",
        "catalog" => "catalog_upgrade_failed",
        "tools" => "tool_upgrade_failed",
        _ => "cell_upgrade_failed",
    }
}

pub(super) fn unchanged(source: &Connection, upgraded: &Connection, query: &str) -> Result<()> {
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

pub(super) fn verify(
    source: &Connection,
    key: &str,
) -> Result<(Option<serde_json::Value>, Connection)> {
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
    let mut recovery = None;
    let queries: &[(&str, &str)] = match key {
        "mcp_requests" => {
            variant1_runtime::connectors::Connectors::verify_request_schema(&copy)?;
            if !super::mcp_requests::has_retirements(source)? {
                ensure!(
                    !copy.prepare("SELECT 1 FROM retired_chat")?.exists([])?,
                    "unexpected connector retirement"
                );
            }
            &[
                ("sequence", "* FROM sequence ORDER BY id"),
                ("calls", "* FROM calls ORDER BY key"),
                ("retired_chat", "* FROM retired_chat ORDER BY chat_id"),
            ]
        }
        "artifacts" => {
            super::artifacts::rehearse(source, &mut copy)?;
            &[]
        }
        "extensions" => {
            super::extensions::rehearse(source, &mut copy)?;
            &[]
        }
        "context" => {
            variant1_runtime::context::migrate_schema(&mut copy)?;
            super::context::check_views(source, &copy)?;
            &[
                (
                    "context_text",
                    "text_key,search_text,search_folded FROM context_text ORDER BY text_key",
                ),
                (
                    "context_tombstone",
                    "* FROM context_tombstone ORDER BY chat_id",
                ),
            ]
        }
        "messaging" => {
            variant1_host::gateway::migrate_schema(&mut copy)?;
            super::deliveries::check_replies(source, &copy)?;
            &[
                (
                    "messaging_ingress",
                    "* FROM messaging_ingress ORDER BY adapter,conversation_id,message_id",
                ),
                (
                    "messaging_adapter_cursor",
                    "* FROM messaging_adapter_cursor ORDER BY adapter",
                ),
                (
                    "messaging_adapter_state",
                    "* FROM messaging_adapter_state ORDER BY adapter,key",
                ),
                (
                    "messaging_native_ticket",
                    "* FROM messaging_native_ticket ORDER BY ticket_id",
                ),
                (
                    "messaging_native_delivery",
                    "* FROM messaging_native_delivery ORDER BY delivery_id",
                ),
            ]
        }
        "conversations" => {
            SessionStore::migrate_schema(&mut copy)?;
            SessionStore::verify_transcripts(&copy)?;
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
            recovery = WorkService::rehearse_recovery(&mut copy)?;
            &[
                ("work_job", "job_id,owner_kind,owner_id,kind,status,scope_json,input_manifest_json FROM work_job ORDER BY job_id"),
                ("work_operation", "operation_id,kind,status,scope_json,request_json FROM work_operation ORDER BY operation_id"),
                ("work_event", "sequence,payload_json FROM work_event ORDER BY sequence"),
                ("work_outbox", "* FROM work_outbox ORDER BY outbox_id"),
            ]
        }
        "catalog" => {
            variant1_runtime::catalog::Catalog::verify_upgrade(&mut copy)?;
            &[
                ("mounts", "* FROM mounts ORDER BY chat_id,mount_revision"),
                (
                    "catalog_layouts",
                    "* FROM catalog_layouts ORDER BY release_id",
                ),
                ("catalog_peer", "* FROM catalog_peer ORDER BY chat_id"),
                (
                    "catalog_retired_chat",
                    "* FROM catalog_retired_chat ORDER BY chat_id",
                ),
                (
                    "mutation_operator",
                    "* FROM mutation_operator ORDER BY singleton",
                ),
                (
                    "mutation_authority",
                    "* FROM mutation_authority ORDER BY chat_id",
                ),
                ("mutation_draft", "* FROM mutation_draft ORDER BY draft_id"),
                (
                    "mutation_version",
                    "* FROM mutation_version ORDER BY chat_id,slot_id,version",
                ),
                (
                    "mutation_activation",
                    "* FROM mutation_activation ORDER BY chat_id,mount_revision",
                ),
                (
                    "mutation_probation",
                    "* FROM mutation_probation ORDER BY chat_id,epoch,slot_id",
                ),
                (
                    "mutation_receipt",
                    "* FROM mutation_receipt ORDER BY receipt_id",
                ),
                (
                    "mutation_invocation",
                    "* FROM mutation_invocation ORDER BY invocation_id",
                ),
                (
                    "mutation_failure",
                    "* FROM mutation_failure ORDER BY failure_id",
                ),
            ]
        }
        "tools" => {
            variant1_runtime::broker::ToolRuntime::rehearse_receipt_upgrade(&mut copy)?;
            &[
                (
                    "kernel_worker_binding",
                    "* FROM kernel_worker_binding ORDER BY chat_id",
                ),
                (
                    "kernel_worker_profile",
                    "* FROM kernel_worker_profile ORDER BY chat_id",
                ),
                (
                    "kernel_tool_admission",
                    "* FROM kernel_tool_admission ORDER BY id",
                ),
                (
                    "kernel_tool_outcome",
                    "* FROM kernel_tool_outcome ORDER BY id",
                ),
            ]
        }
        "execution" => {
            ExecutionStore::rehearse_upgrade(&mut copy)?;
            &[
                (
                    "execution_terminal",
                    "* FROM execution_terminal ORDER BY terminal_id",
                ),
                (
                    "execution_process",
                    "* FROM execution_process ORDER BY process_id",
                ),
                (
                    "execution_event",
                    "* FROM execution_event ORDER BY sequence",
                ),
                (
                    "execution_output_chunk",
                    "* FROM execution_output_chunk ORDER BY entity_kind,entity_id,start_cursor",
                ),
                (
                    "execution_output_segment",
                    "* FROM execution_output_segment ORDER BY entity_kind,entity_id,start_cursor",
                ),
                (
                    "execution_chat_tombstone",
                    "* FROM execution_chat_tombstone ORDER BY chat_id",
                ),
            ]
        }
        "coding" => {
            CodingRuntime::install_schema(&copy)?;
            &[
                (
                    "coding_schema_migration",
                    "* FROM coding_schema_migration ORDER BY version",
                ),
                (
                    "coding_repository",
                    "* FROM coding_repository ORDER BY repository_id",
                ),
                (
                    "coding_worktree",
                    "* FROM coding_worktree ORDER BY worktree_id",
                ),
                (
                    "coding_operation",
                    "* FROM coding_operation ORDER BY operation_id",
                ),
                ("coding_review", "* FROM coding_review ORDER BY review_id"),
                (
                    "coding_review_file",
                    "* FROM coding_review_file ORDER BY review_id,position",
                ),
                (
                    "coding_review_finding",
                    "* FROM coding_review_finding ORDER BY finding_id",
                ),
                (
                    "coding_check_run",
                    "* FROM coding_check_run ORDER BY check_run_id",
                ),
                ("coding_event", "* FROM coding_event ORDER BY sequence"),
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
    Ok((recovery, copy))
}
