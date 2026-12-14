mod proof;
mod reply;

use super::super::{append, state, store::resolve, trimmed};
use super::{mutation, state_limit, SessionHead, SessionStore};
use anyhow::{anyhow, ensure, Context, Result};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde_json::Value;
use std::path::Path;
use std::time::{Duration, SystemTime};

fn stamp(path: &Path, suffix: &str) -> Result<Option<(u64, SystemTime)>> {
    let mut file = path.as_os_str().to_owned();
    file.push(suffix);
    let meta = match Path::new(&file).symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    ensure!(meta.is_file(), "invalid checkpoint file");
    Ok(Some((meta.len(), meta.modified()?)))
}

fn inspect<T>(path: &Path, check: impl FnOnce(&Connection) -> Result<T>) -> Result<Option<T>> {
    let Some(before) = stamp(path, "")? else {
        return Ok(None);
    };
    let parent = path.parent().context("missing checkpoint directory")?;
    ensure!(
        parent.symlink_metadata()?.is_dir(),
        "invalid checkpoint directory"
    );
    ensure!(
        stamp(path, "-journal")?.is_none_or(|s| s.0 == 0),
        "recovery pending"
    );
    let wal = stamp(path, "-wal")?;
    let shared = stamp(path, "-shm")?;
    if wal.is_some_and(|s| s.0 != 0) {
        ensure!(shared.is_some(), "missing WAL index");
        let db = mutation::open(path)?.context("checkpoint disappeared")?;
        return check(&db).map(Some);
    }
    let file = parent
        .canonicalize()?
        .join(path.file_name().context("missing checkpoint")?);
    let mut uri =
        reqwest::Url::from_file_path(file).map_err(|_| anyhow!("invalid checkpoint path"))?;
    uri.set_query(Some("immutable=1&mode=ro"));
    let db = Connection::open_with_flags(
        uri.as_str(),
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(Duration::ZERO)?;
    db.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF; BEGIN;")?;
    let result = check(&db)?;
    ensure!(
        stamp(path, "")? == Some(before)
            && stamp(path, "-wal")? == wal
            && stamp(path, "-journal")?.is_none_or(|s| s.0 == 0),
        "checkpoint changed"
    );
    Ok(Some(result))
}

fn latest(db: &Connection, sid: &str) -> Result<Option<String>> {
    if !db.table_exists(None, "agent_threads")? {
        return Ok(None);
    }
    Ok(db.query_row(
        "SELECT t.thread_id FROM agent_threads t
         WHERE t.thread_id=(SELECT thread_id FROM agent_threads WHERE chat_id=?1 AND source='chat'
                            ORDER BY updated_at DESC,head_seq DESC LIMIT 1)
         AND t.chat_id=?1 AND t.source='chat' AND t.tombstoned_at IS NULL
         AND t.terminal_at IS NULL AND t.resumable=1 AND t.head_seq>0
         AND t.status IN ('running','in_progress','awaiting_transcript')
         AND t.state_schema_version=1 AND t.machine_revision='chat.ipython.v2'
         AND t.action_surface='trusted-local.v1' AND t.provider_tool_schema_revision='ipython.portable.v6'
         AND length(CAST(t.thread_id AS BLOB)) BETWEEN 1 AND 512
         AND length(CAST(t.run_id AS BLOB)) BETWEEN 1 AND 640
         AND length(CAST(t.model AS BLOB))<=2000
         AND NOT EXISTS(SELECT 1 FROM agent_threads other WHERE other.chat_id=?1 AND other.source='chat'
                        AND other.updated_at=t.updated_at AND other.head_seq=t.head_seq AND other.thread_id<>t.thread_id)",
        [sid], |row| row.get(0)
    ).optional()?)
}

fn terminal(graph: &Value) -> bool {
    let saved = &graph["main"]["loop"];
    let output = &graph["output"];
    if ![&graph["task"], &graph["main"], saved, output]
        .iter()
        .all(|item| item.is_null() || item.is_object())
        || !output["transcript_committed"].is_null() && output["transcript_committed"] != false
        || !saved["route"].is_null() && saved["route"] != "finalize"
        || !matches!(mutation::pending(graph), Ok(false))
    {
        return false;
    }
    let text = |v: &Value| v.as_str().is_some_and(|s| !trimmed(s).is_empty());
    if saved["route"] == "finalize"
        && (text(&saved["reply"])
            || text(&saved["terminal_reason"])
            || saved["interrupted"] == true)
    {
        return true;
    }
    graph["status"] == "awaiting_transcript"
        && (text(&output["reply"])
            || text(&output["terminal_reason"])
            || output["interrupted"] == true
            || graph["messages"]
                .as_array()
                .and_then(|rows| rows.last())
                .is_some_and(|last| last["role"] == "assistant" && text(&last["content"])))
}

struct Evidence {
    run: String,
    updated: f64,
    graph: Value,
    snapshot_id: String,
    hash: String,
    finalized: bool,
}

fn evidence(db: &Connection, owner: &SessionHead, thread: &str) -> Result<Option<Evidence>> {
    checkpoint(db, owner, thread, Boundary::Reply)
}

#[derive(Clone, Copy)]
enum Boundary {
    Reply,
    Interrupted,
}

fn checkpoint(
    db: &Connection,
    owner: &SessionHead,
    thread: &str,
    boundary: Boundary,
) -> Result<Option<Evidence>> {
    let limit = state_limit()?;
    let mut statement = db.prepare(
        "SELECT t.run_id,t.source,t.chat_id,t.status,t.model,t.updated_at,
                s.state_blob,s.payload_sha256,s.completed_node,s.next_node,
                CASE WHEN length(CAST(s.snapshot_id AS BLOB))<=256 THEN s.snapshot_id ELSE '' END AS snapshot_id
         FROM agent_threads t JOIN agent_snapshots s ON s.thread_id=t.thread_id
         AND s.seq=t.head_seq AND s.snapshot_id=t.head_snapshot_id AND s.run_id=t.run_id
         WHERE t.thread_id=? AND s.updated_at=t.updated_at AND s.snapshot_id<>''
         AND s.codec_version='json.zlib.v1' AND s.privacy_revision=1
         AND (? OR s.next_node IN ('main_finalize','finalize','end'))
         AND length(CAST(s.completed_node AS BLOB))<=64 AND length(CAST(s.payload_sha256 AS BLOB))=64
         AND typeof(s.state_blob)='blob' AND length(s.state_blob)<=?
         AND (s.seq=1 AND s.parent_snapshot_id='' OR s.seq>1 AND EXISTS(
             SELECT 1 FROM agent_snapshots p WHERE p.thread_id=s.thread_id AND p.seq=s.seq-1
             AND p.snapshot_id=s.parent_snapshot_id))
         AND NOT EXISTS(SELECT 1 FROM agent_snapshots n WHERE n.thread_id=s.thread_id AND n.seq>s.seq)"
    )?;
    let mut rows = statement.query(params![
        thread,
        matches!(boundary, Boundary::Interrupted),
        limit + limit / 1000 + 1024
    ])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let Ok(graph) = mutation::validate(row, owner, thread, limit) else {
        return Ok(None);
    };
    let run: String = row.get("run_id")?;
    let updated: f64 = row.get("updated_at")?;
    if let (Some(created), Some(saved)) = (graph.get("created_at"), graph.get("updated_at")) {
        let (Some(created), Some(saved)) = (created.as_f64(), saved.as_f64()) else {
            return Ok(None);
        };
        if (created.max(saved) - updated).abs() > 2.0 * f64::EPSILON * updated.abs() {
            return Ok(None);
        }
    }
    let model = graph["model_recovery"]["effective"]["model"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| graph["task"]["model_name"].as_str())
        .unwrap_or_default();
    if graph["thread_id"] != thread
        || graph["run_id"] != run
        || run != trimmed(&run)
        || run.contains('\0')
        || run.chars().count() > 160
        || graph["chat_id"] != owner.session_id
        || !updated.is_finite()
        || updated <= 0.0
        || !model
            .chars()
            .take(500)
            .eq(row.get_ref("model")?.as_str()?.chars())
        || match boundary {
            Boundary::Reply => !terminal(&graph),
            Boundary::Interrupted => terminal(&graph) || !mutation::incomplete(&graph),
        }
    {
        return Ok(None);
    }
    Ok(Some(Evidence {
        run,
        updated,
        graph,
        snapshot_id: row.get("snapshot_id")?,
        hash: row.get("payload_sha256")?,
        finalized: row.get_ref("completed_node")?.as_str()? == "finalize"
            && row.get_ref("next_node")?.as_str()? == "end",
    }))
}

fn live(db: &Connection, sid: &str, thread: &str) -> Result<bool> {
    if db.table_exists(None, "astb_chat_runtime")?
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM astb_chat_runtime WHERE chat_id=? AND (
           lifecycle_state IS NOT 'active' OR tombstoned_at IS NOT NULL OR deletion_saga_state<>''
           OR action_surface IS NOT 'trusted-local.v1' OR trust_profile IS NOT 'trusted-local.v1'
           OR continuation_state='owner_tombstoned' OR creation_saga_state GLOB 'child:*'
           OR creation_saga_state GLOB 'worker:*'))",
            [sid],
            |row| row.get::<_, bool>(0),
        )?
    {
        return Ok(false);
    }
    Ok(!db.table_exists(None, "chat_thread_ref")? || db.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM chat_thread_ref WHERE thread_id=? AND (chat_id<>? OR deleted_at IS NOT NULL))",
        params![thread, sid], |row| row.get(0),
    )?)
}

fn uncommitted(db: &Connection, owner: &SessionHead, run: &str, updated: f64) -> Result<bool> {
    let receipt = state::field(db, owner, "last_run_receipt")?.unwrap_or_default();
    if receipt["run_id"] == run && receipt["settled"] == true && receipt["status"] == "cancelled" {
        return Ok(false);
    }
    if !owner.head_node_id.is_empty() && !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM conversation_node WHERE node_id=? AND conversation_id=? AND created_at<=?)",
        params![owner.head_node_id, owner.conversation_id, updated], |row| row.get::<_,bool>(0)
    )? {
        return Ok(false);
    }
    Ok(!append::recorded(db, &owner.branch_id, "transcript_id", run)?
        && !append::recorded(db, &owner.branch_id, "transcript_id", &format!("turn:{run}"))?
        && !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM conversation_node n JOIN conversation_turn t ON t.turn_id=n.turn_id
             WHERE n.conversation_id=? AND n.role='assistant' AND json_extract(n.metadata_json,'$.run_id')=?
             AND t.branch_id=?)",
            params![owner.conversation_id, run, owner.branch_id], |row| row.get::<_,bool>(0)
        )?)
}

impl SessionStore {
    pub fn legacy_commit_pending(&self, sid: &str) -> Result<bool> {
        self.legacy_pending(sid, Boundary::Reply)
    }

    pub fn legacy_resume_pending(&self, sid: &str) -> Result<bool> {
        self.legacy_pending(sid, Boundary::Interrupted)
    }

    fn legacy_pending(&self, sid: &str, boundary: Boundary) -> Result<bool> {
        if sid.is_empty()
            || sid != trimmed(sid)
            || sid.starts_with("worker:")
            || sid.starts_with("childchat_")
        {
            return Ok(false);
        }
        self.read(|snapshot| {
            inspect(&self.snapshots, |db| {
                let Some(thread) = latest(db, sid)? else {
                    return Ok(false);
                };
                if thread != trimmed(&thread)
                    || thread.contains('\0')
                    || !db.table_exists(None, "agent_snapshots")?
                {
                    return Ok(false);
                }
                let Ok(owner) = resolve(snapshot.db, sid) else {
                    return Ok(false);
                };
                let Some(saved) = checkpoint(db, &owner, &thread, boundary)? else {
                    return Ok(false);
                };
                if self.gateway_owned(snapshot.db, &owner)?
                    || !uncommitted(snapshot.db, &owner, &saved.run, saved.updated)?
                {
                    return Ok(false);
                }
                Ok(
                    inspect(snapshot.peer_path, |runtime| live(runtime, sid, &thread))?
                        .unwrap_or(true),
                )
            })
        })
        .map(|value| value.unwrap_or(false))
        .map_err(|_| anyhow!("legacy checkpoint unavailable"))
    }
}
