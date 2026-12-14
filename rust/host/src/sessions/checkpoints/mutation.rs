use super::super::{receipts, state, store::resolve, trimmed};
use super::{decode, private_fields_scrubbed, state_limit, valid_scope, SessionHead, SessionStore};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OpenFlags, Row};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, path::Path, time::Duration};

pub(super) fn open(path: &Path) -> Result<Option<Connection>> {
    let metadata = match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        metadata => metadata?,
    };
    let parent = path.parent().context("missing checkpoint directory")?;
    ensure!(
        metadata.is_file() && parent.symlink_metadata()?.is_dir(),
        "invalid checkpoint database"
    );
    let db = Connection::open_with_flags(
        parent
            .canonicalize()?
            .join(path.file_name().context("missing checkpoint database")?),
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(Duration::ZERO)?;
    db.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF; BEGIN;")?;
    Ok(Some(db))
}

fn pick<'a>(value: &'a Value, fallback: &'a Value) -> &'a str {
    value
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| fallback.as_str())
        .unwrap_or_default()
}

pub(super) fn incomplete(graph: &Value) -> bool {
    let saved = &graph["main"]["loop"];
    let status = graph["status"].as_str().unwrap_or_default();
    if graph["output"]["transcript_committed"] != true
        && (status.eq_ignore_ascii_case("awaiting_transcript")
            || (graph["source"] == "chat"
                && saved["route"] == "finalize"
                && (saved["interrupted"] == true
                    || ["reply", "terminal_reason"]
                        .iter()
                        .any(|key| saved[key].as_str().is_some_and(|s| !trimmed(s).is_empty())))))
    {
        return true;
    }
    let task = &graph["task"];
    !trimmed(pick(&task["goal"], &graph["goal"])).is_empty()
        && !trimmed(pick(&task["task_id"], &graph["run_id"])).is_empty()
        && !matches!(
            pick(&task["status"], &graph["status"])
                .to_ascii_lowercase()
                .as_str(),
            "completed" | "failed" | "cancelled" | "error" | "truncated"
        )
}

pub(super) fn pending(graph: &Value) -> Result<bool> {
    ensure!(
        graph["messages"].is_null() || graph["messages"].is_array(),
        "invalid checkpoint messages"
    );
    let Some(last) = graph["messages"].as_array().and_then(|rows| rows.last()) else {
        return Ok(false);
    };
    if last["role"] != "assistant" || last["tool_calls"].is_null() {
        return Ok(false);
    }
    let calls = last["tool_calls"]
        .as_array()
        .context("invalid checkpoint calls")?;
    if calls.is_empty() {
        return Ok(false);
    }
    let saved = &graph["main"]["loop"];
    let actions = saved["actions"]
        .as_array()
        .context("missing checkpoint actions")?;
    ensure!(
        saved["route"] == "tools" && actions.len() == calls.len(),
        "invalid checkpoint routing"
    );
    for (index, (call, action)) in calls.iter().zip(actions).enumerate() {
        let function = &call["function"];
        let fallback = json!(format!("call_{index}"));
        let args: Value = serde_json::from_str(pick(&function["arguments"], &json!("{}")))?;
        ensure!(
            [call, action]
                .iter()
                .all(|v| v["id"].is_null() || v["id"].is_string())
                && pick(&call["id"], &fallback) == pick(&action["id"], &fallback)
                && function["name"].as_str().is_some_and(|s| !s.is_empty())
                && function["name"] == action["tool"]
                && (function["arguments"].is_null() || function["arguments"].is_string())
                && args.is_object()
                && (args == action["args"] || (action["args"].is_null() && args == json!({}))),
            "checkpoint actions do not match provider calls"
        );
    }
    Ok(true)
}

fn boundary(source: &str, graph: &Value, from: &str, to: &str) -> bool {
    match source {
        "chat" if graph["graph_revision"] == "chat.ipython.v2" => matches!(
            (from, to),
            ("init", "prepare")
                | ("prepare", "loop_init")
                | (
                    "loop_init" | "model_step",
                    "model_step" | "tool" | "main_finalize"
                )
                | ("tool", "model_step" | "main_finalize")
                | ("main_finalize", "model_step" | "finalize")
                | ("finalize", "end")
        ),
        "automation" | "subagent" if graph["graph_revision"] == "worker.ipython.v2" => matches!(
            (from, to),
            ("init", "prepare")
                | (
                    "prepare" | "worker_step",
                    "worker_step" | "worker_tool" | "worker_finalize"
                )
                | ("worker_tool", "worker_step" | "worker_finalize")
                | ("worker_finalize", "finalize")
                | ("finalize", "end")
        ),
        _ => false,
    }
}

pub(super) fn validate(
    row: &Row<'_>,
    owner: &SessionHead,
    thread: &str,
    limit: usize,
) -> Result<Value> {
    let from: String = row.get("completed_node")?;
    let to: String = row.get("next_node")?;
    let raw = decode(row.get_ref("state_blob")?.as_blob()?, limit)?;
    let prefix = format!(
        r#"{{"codec_version":"json.zlib.v1","completed_node":{},"next_node":{},"privacy_revision":1,"state":"#,
        json!(from),
        json!(to)
    );
    let checksum = Sha256::new()
        .chain_update(prefix)
        .chain_update(&raw)
        .chain_update(b"}")
        .finalize();
    ensure!(
        row.get::<_, String>("payload_sha256")? == format!("{checksum:x}"),
        "invalid checkpoint digest"
    );
    let graph: Value = serde_json::from_slice(&raw)?;
    let chat: String = row.get("chat_id")?;
    let source: String = row.get("source")?;
    let run: String = row.get("run_id")?;
    let status: String = row.get("status")?;
    ensure!(
        pick(&graph["thread_id"], &graph["run_id"]) == thread
            && pick(&graph["run_id"], &graph["task"]["task_id"]) == run
            && graph["source"] == source
            && graph["chat_id"].as_str().unwrap_or_default() == chat
            && (chat.is_empty() || chat == owner.session_id)
            && !trimmed(&status).is_empty()
            && graph["status"] == status
            && graph["state_schema_version"] == 1
            && graph["action_surface"] == "trusted-local.v1"
            && graph["provider_tool_schema_revision"] == "ipython.portable.v6"
            && boundary(&source, &graph, &from, &to)
            && valid_scope(owner, &graph["work_scope"])
            && private_fields_scrubbed(&graph),
        "invalid checkpoint contract"
    );
    Ok(graph)
}

fn gate(graph: &Value, receipt: &Value) -> Result<()> {
    ensure!(
        ["task", "main", "output"]
            .iter()
            .all(|key| graph[key].is_null() || graph[key].is_object()),
        "invalid checkpoint state"
    );
    if !incomplete(graph)
        || (receipt["status"] == "cancelled"
            && receipt["settled"] == true
            && receipt["run_id"].as_str().is_some_and(|s| !s.is_empty())
            && receipt["run_id"] == graph["run_id"])
    {
        return Ok(());
    }
    if pending(graph).context("incomplete checkpoint has an unsafe tool boundary")? {
        let caps = &graph["session_capabilities"];
        let enabled = caps["session_capabilities"]
            .get("mutation_write_enabled")
            .unwrap_or(&caps["mutation_write_enabled"]);
        ensure!(
            enabled == true,
            "pending tool call saved with mutation writes off"
        );
    }
    Ok(())
}

impl SessionStore {
    pub fn mutation_preflight(&self, chat: &str) -> Result<()> {
        let (owner, receipt, runtime) = self.read(|snapshot| {
            let owner = resolve(snapshot.db, chat)?;
            ensure!(
                owner.session_id == chat
                    && !chat.starts_with("worker:")
                    && !chat.starts_with("childchat_"),
                "unknown session"
            );
            let raw = state::field(snapshot.db, &owner, "last_run_receipt")?.unwrap_or_default();
            Ok((
                owner,
                receipts::sanitize(&raw),
                snapshot.peer_path.to_owned(),
            ))
        })?;
        let Some(runtime) = open(&runtime)? else {
            return Ok(());
        };
        if runtime.table_exists(None, "astb_chat_runtime")? {
            let restricted = runtime.query_row(
                "SELECT EXISTS(SELECT 1 FROM astb_chat_runtime WHERE chat_id=? AND
                 (action_surface IS NOT 'trusted-local.v1' OR lifecycle_state IS NOT 'active'
                  OR tombstoned_at IS NOT NULL OR creation_saga_state GLOB 'child:*'
                  OR creation_saga_state GLOB 'worker:*'))",
                [chat],
                |row| row.get::<_, bool>(0),
            )?;
            ensure!(!restricted, "mutation unavailable for this runtime");
        }
        if !runtime.table_exists(None, "chat_thread_ref")? {
            return Ok(());
        }
        let mut refs = runtime.prepare(
            "SELECT thread_id FROM chat_thread_ref WHERE chat_id=? AND deleted_at IS NULL
             ORDER BY created_at,thread_id",
        )?;
        let mut threads = refs.query([chat])?;
        let mut seen = HashSet::new();
        let mut snapshots = None;
        while let Some(row) = threads.next()? {
            let thread = trimmed(row.get_ref(0)?.as_str()?);
            if thread.is_empty() || !seen.insert(thread.to_owned()) {
                continue;
            }
            let (db, limit) = match &snapshots {
                Some(pair) => pair,
                None => snapshots.insert((
                    open(&self.snapshots)?.context("linked checkpoint database unavailable")?,
                    state_limit()?,
                )),
            };
            let mut lookup = db.prepare_cached(
                "SELECT t.run_id,t.source,t.chat_id,t.status,s.state_blob,s.payload_sha256,s.completed_node,s.next_node
                 FROM agent_threads t LEFT JOIN agent_snapshots s ON s.thread_id=t.thread_id
                 AND s.seq=t.head_seq AND s.snapshot_id=t.head_snapshot_id AND s.seq>0
                 AND s.codec_version='json.zlib.v1' AND s.privacy_revision=1
                 AND length(s.state_blob)<=? AND length(s.completed_node)<=64 AND length(s.next_node)<=64
                 WHERE t.thread_id=? AND t.tombstoned_at IS NULL"
            )?;
            let mut rows = lookup.query(params![limit + limit / 1000 + 1024, thread])?;
            if let Some(row) = rows.next()? {
                let graph = validate(row, &owner, thread, *limit)
                    .context("mutation authority snapshot preflight failed")?;
                gate(&graph, &receipt)?;
            }
        }
        Ok(())
    }
}
