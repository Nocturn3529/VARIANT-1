use super::{id, store, Cancellation, MAX_SOURCE};
use crate::artifacts::files::{regular_or_missing, Directory};
use anyhow::{ensure, Context, Result};
use flate2::{Decompress, FlushDecompress, Status};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, Row};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

#[cfg(test)]
mod tests;

const NAME: &str = "snapshots.sqlite3";
const COVERAGE: &str =
    "retained committed native projection; may repeat earlier records; metadata search only";
const METADATA: &str = "s.thread_id,s.seq,s.snapshot_id,s.parent_snapshot_id,s.run_id,t.source,
    s.completed_node,s.next_node,s.created_at,s.updated_at,s.payload_sha256,s.codec_version,
    s.privacy_revision,t.head_seq,t.head_snapshot_id,length(s.state_blob),
    EXISTS(SELECT 1 FROM agent_snapshots h WHERE h.thread_id=t.thread_id AND h.seq=t.head_seq
            AND h.snapshot_id=t.head_snapshot_id)
    AND (s.seq=1 OR EXISTS(SELECT 1 FROM agent_snapshots p WHERE p.thread_id=s.thread_id
            AND p.seq=s.seq-1 AND p.snapshot_id=s.parent_snapshot_id))";
const LIVE: &str = "FROM agent_threads t JOIN agent_snapshots s ON s.thread_id=t.thread_id
    WHERE t.chat_id=?1 AND t.tombstoned_at IS NULL";

struct Source {
    db: Connection,
    path: PathBuf,
    closed: Option<(u64, SystemTime)>,
    indexed: bool,
    version: u64,
}

fn table(db: &Connection, name: &str) -> Result<bool> {
    let kind: Option<String> = db
        .query_row(
            "SELECT type FROM pragma_table_list WHERE schema='main' AND name=?",
            [name],
            |r| r.get(0),
        )
        .optional()?;
    ensure!(
        kind.as_deref().is_none_or(|v| v == "table"),
        "invalid snapshot schema"
    );
    Ok(kind.is_some())
}

fn file(path: &Path) -> Result<Option<(u64, SystemTime)>> {
    if !regular_or_missing(path)? {
        return Ok(None);
    }
    let meta = path.symlink_metadata()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(meta.nlink() == 1, "shared snapshot file");
    }
    Ok(Some((meta.len(), meta.modified()?)))
}

impl Source {
    fn open(root: &Path) -> Result<Option<Self>> {
        let base = Directory::open(root, false)?;
        let dir = match base.child("agent", false) {
            Err(e)
                if e.downcast_ref::<io::Error>()
                    .is_some_and(|err| err.kind() == io::ErrorKind::NotFound) =>
            {
                return Ok(None)
            }
            other => other?,
        };
        let path = dir.path.join(NAME);
        let state = file(&path)?;
        let wal = file(&dir.path.join("snapshots.sqlite3-wal"))?;
        let shm = file(&dir.path.join("snapshots.sqlite3-shm"))?;
        let journal = file(&dir.path.join("snapshots.sqlite3-journal"))?;
        ensure!(
            journal.is_none_or(|v| v.0 == 0),
            "snapshot recovery required"
        );
        let Some(stamp) = state else {
            ensure!(
                wal.is_none() && shm.is_none() && journal.is_none(),
                "missing snapshot database"
            );
            return Ok(None);
        };
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        let closed = wal.is_none_or(|v| v.0 == 0).then_some(stamp);
        let db = if closed.is_some() {
            let mut url = reqwest::Url::from_file_path(&path)
                .map_err(|_| anyhow::anyhow!("invalid snapshot path"))?;
            url.set_query(Some("immutable=1&mode=ro"));
            Connection::open_with_flags(url.as_str(), flags | OpenFlags::SQLITE_OPEN_URI)?
        } else {
            ensure!(
                shm.is_some(),
                "snapshot WAL requires an existing shared index"
            );
            Connection::open_with_flags(&path, flags)?
        };
        db.busy_timeout(Duration::from_secs(2))?;
        db.execute_batch(
            "PRAGMA query_only=ON; PRAGMA trusted_schema=OFF; PRAGMA temp_store=MEMORY; BEGIN",
        )?;
        let threads = table(&db, "agent_threads")?;
        let entries = table(&db, "agent_snapshots")?;
        ensure!(threads == entries, "incomplete snapshot database");
        if !entries {
            return Ok(None);
        }
        let indexed = table(&db, "context_snapshot_order")?;
        ensure!(
            indexed == table(&db, "context_snapshot_scope")?
                && indexed == table(&db, "context_snapshot_meta")?,
            "incomplete snapshot index"
        );
        if indexed {
            ensure!(
                db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM context_snapshot_meta WHERE name='backfilled')",
                    [],
                    |r| r.get::<_, bool>(0)
                )?,
                "snapshot index unavailable"
            );
        }
        let version = db.query_row("PRAGMA data_version", [], |r| r.get(0))?;
        Ok(Some(Self {
            db,
            path,
            closed,
            indexed,
            version,
        }))
    }

    fn finish(&self) -> Result<()> {
        self.db.execute_batch("COMMIT")?;
        if let Some(stamp) = self.closed {
            ensure!(
                file(&self.path)? == Some(stamp)
                    && file(&self.path.with_file_name("snapshots.sqlite3-wal"))?
                        .is_none_or(|v| v.0 == 0)
                    && file(&self.path.with_file_name("snapshots.sqlite3-journal"))?
                        .is_none_or(|v| v.0 == 0),
                "snapshot store changed during access"
            );
        } else if !self.indexed {
            ensure!(
                self.db
                    .query_row("PRAGMA data_version", [], |r| r.get::<_, u64>(0))?
                    == self.version,
                "snapshot store changed during access"
            );
        }
        Ok(())
    }

    fn epoch(&self, owner: &str) -> Result<u64> {
        if !self.indexed {
            return Ok(0);
        }
        Ok(self
            .db
            .query_row(
                "SELECT epoch FROM context_snapshot_scope WHERE chat_id=?",
                [owner],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0))
    }
}

#[derive(Serialize)]
struct Metadata<'a> {
    thread_id: &'a str,
    sequence: u64,
    snapshot_id: &'a str,
    parent_snapshot_id: &'a str,
    run_id: &'a str,
    source: &'a str,
    completed_node: &'a str,
    next_node: &'a str,
    created_at: f64,
    updated_at: f64,
}

fn transition(source: &str, from: &str, to: &str) -> bool {
    match source {
        "chat" => matches!(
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
        "subagent" | "automation" => matches!(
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

fn metadata<'a>(row: &'a Row<'_>) -> Result<(Metadata<'a>, &'a str)> {
    let text = |i: usize| -> Result<&str> { Ok(row.get_ref(i)?.as_str()?) };
    let record = Metadata {
        thread_id: text(0)?,
        sequence: row.get(1)?,
        snapshot_id: text(2)?,
        parent_snapshot_id: text(3)?,
        run_id: text(4)?,
        source: text(5)?,
        completed_node: text(6)?,
        next_node: text(7)?,
        created_at: row.get(8)?,
        updated_at: row.get(9)?,
    };
    let sha = text(10)?;
    let head = row.get::<_, u64>(13)?;
    ensure!(
        record.sequence > 0
            && record.sequence <= head
            && (record.sequence != head || text(14)? == record.snapshot_id)
            && (record.parent_snapshot_id.is_empty() == (record.sequence == 1))
            && !record.thread_id.is_empty()
            && !record.snapshot_id.is_empty()
            && [
                record.thread_id,
                record.snapshot_id,
                record.parent_snapshot_id,
                record.run_id
            ]
            .iter()
            .all(|s| s.chars().count() <= 512
                && !s.chars().any(char::is_control)
                && s.trim() == *s)
            && record.created_at.is_finite()
            && record.updated_at.is_finite()
            && transition(record.source, record.completed_node, record.next_node)
            && sha.len() == 64
            && sha
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            && text(11)? == "json.zlib.v1"
            && row.get::<_, i64>(12)? == 1
            && (1..=MAX_SOURCE + 65536).contains(&row.get::<_, u64>(15)?)
            && row.get::<_, bool>(16)?,
        "invalid snapshot metadata"
    );
    Ok((record, sha))
}

struct Spaced;

impl serde_json::ser::Formatter for Spaced {
    fn begin_array_value<W: Write + ?Sized>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        if first {
            Ok(())
        } else {
            w.write_all(b", ")
        }
    }
    fn begin_object_key<W: Write + ?Sized>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        self.begin_array_value(w, first)
    }
    fn begin_object_value<W: Write + ?Sized>(&mut self, w: &mut W) -> io::Result<()> {
        w.write_all(b": ")
    }
}

fn spaced(value: &impl Serialize) -> Result<String> {
    let mut bytes = Vec::new();
    value.serialize(&mut serde_json::Serializer::with_formatter(
        &mut bytes, Spaced,
    ))?;
    Ok(String::from_utf8(bytes)?)
}

pub(super) fn capture(
    root: &Path,
    owner: &str,
    staged: &Connection,
    cancel: &Cancellation,
) -> Result<Value> {
    ensure!(
        !owner.trim().is_empty() && !cancel.is_cancelled(),
        "snapshot capture unavailable"
    );
    let Some(source) = Source::open(root)? else {
        return Ok(json!({
            "snapshot_heads":{},"snapshot_head_count":0,"snapshot_heads_complete":true,"native_commits":null
        }));
    };
    let db = &source.db;
    let epoch = source.epoch(owner)?;
    let (count, threads): (usize, usize) = db.query_row(
        &format!("SELECT COUNT(*),COUNT(DISTINCT t.thread_id) {LIVE}"),
        [owner],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let upper = if source.indexed {
        db.query_row(
            "SELECT COALESCE(MAX(ordinal),0) FROM context_snapshot_order WHERE chat_id=?",
            [owner],
            |r| r.get::<_, usize>(0),
        )?
    } else {
        count
    };
    let sql = if source.indexed {
        format!("SELECT {METADATA} FROM context_snapshot_order o
            JOIN agent_threads t ON t.thread_id=o.thread_id AND t.chat_id=o.chat_id
            JOIN agent_snapshots s ON s.thread_id=t.thread_id AND s.seq=o.sequence AND s.snapshot_id=o.snapshot_id
            WHERE o.chat_id=?1 AND t.tombstoned_at IS NULL AND o.ordinal>0 ORDER BY o.ordinal")
    } else {
        format!("SELECT {METADATA} {LIVE} ORDER BY t.created_at,t.thread_id,s.seq")
    };
    let mut query = db.prepare(&sql)?;
    let mut rows = query.query([owner])?;
    let mut heads = json!({});
    let mut ordinal = 0;
    while let Some(row) = rows.next()? {
        ensure!(!cancel.is_cancelled(), "snapshot capture cancelled");
        let (meta, sha) = metadata(row)?;
        let mut descriptor = serde_json::to_value(&meta)?;
        descriptor["source_chat_id"] = owner.into();
        descriptor["source_id"] = format!("snapshot:{}", meta.snapshot_id).into();
        descriptor["kind"] = "snapshot".into();
        descriptor["coverage"] = COVERAGE.into();
        descriptor["sha256"] = sha.into();
        store::insert(staged, ordinal, &descriptor, &spaced(&meta)?)?;
        if heads.get(meta.thread_id).is_some() || heads.as_object().unwrap().len() < 200 {
            heads[meta.thread_id] =
                json!({"sequence":meta.sequence,"snapshot_id":meta.snapshot_id});
        }
        ordinal += 1;
    }
    ensure!(
        ordinal == count && !cancel.is_cancelled(),
        "incomplete snapshot capture"
    );
    source.finish()?;
    ensure!(
        source.epoch(owner)? == epoch,
        "snapshot ownership changed during capture"
    );
    Ok(
        json!({"snapshot_heads":heads,"snapshot_head_count":threads,"snapshot_heads_complete":threads<=200,
        "native_commits":{"through_ordinal":upper,"epoch":epoch}}),
    )
}

fn inflate(blob: &[u8]) -> Result<Vec<u8>> {
    let mut dc = Decompress::new(true);
    let mut out = Vec::new();
    let mut buf = [0; 32 * 1024];
    loop {
        let start = dc.total_in() as usize;
        let status = dc.decompress(&blob[start..], &mut buf, FlushDecompress::None)?;
        ensure!(dc.total_out() <= MAX_SOURCE, "oversized snapshot state");
        let len = dc.total_out() as usize - out.len();
        out.extend_from_slice(&buf[..len]);
        if status == Status::StreamEnd {
            ensure!(
                dc.total_in() as usize == blob.len(),
                "trailing snapshot data"
            );
            return Ok(out);
        }
        ensure!(
            len > 0 || dc.total_in() as usize > start,
            "truncated snapshot data"
        );
    }
}

fn scrubbed(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.iter().all(scrubbed),
        Value::Object(fields) => {
            let image = value["type"]
                .as_str()
                .is_some_and(|ty| ty.eq_ignore_ascii_case("base64"))
                && value["media_type"]
                    .as_str()
                    .is_some_and(|m| m.to_ascii_lowercase().starts_with("image/"));
            fields.iter().all(|(key, v)| {
                if let Some(s) = v.as_str().filter(|s| !s.is_empty()) {
                    if matches!(
                        key.as_str(),
                        "initial_image_b64" | "pending_image_b64" | "image_b64" | "data_b64"
                    ) || (image && key == "data")
                        || (matches!(key.as_str(), "url" | "image_url")
                            && s.starts_with("data:image/"))
                    {
                        return false;
                    }
                }
                scrubbed(v)
            })
        }
        Value::String(s) => {
            !(s.starts_with("data:image/")
                && s.chars().take(100).collect::<String>().contains(";base64,"))
        }
        Value::Number(n) => n.as_f64().is_some_and(f64::is_finite),
        _ => true,
    }
}

fn valid_scope(value: &Value, owner: &str) -> bool {
    value.is_null()
        || value.as_object().is_some_and(|scope| {
            scope.iter().all(|(k, v)| match k.as_str() {
                "chat_id" => v == owner || v == "",
                "conversation_id" | "branch_id" | "workspace_id" | "goal_id" | "goal_run_id"
                | "step_id" | "worktree_id" | "catalog_release_id" => v
                    .as_str()
                    .is_some_and(|s| s.chars().count() <= 512 && !s.contains('\0')),
                "workspace_revision" | "attempt" | "kernel_generation" => v.as_u64().is_some(),
                _ => false,
            })
        })
}

fn decode(blob: &[u8], meta: &Metadata<'_>, sha: &str, owner: &str) -> Result<Value> {
    let raw = inflate(blob)?;
    let prefix = format!(
        r#"{{"codec_version":"json.zlib.v1","completed_node":{},"next_node":{},"privacy_revision":1,"state":"#,
        json!(meta.completed_node),
        json!(meta.next_node)
    );
    let digest = Sha256::new()
        .chain_update(prefix)
        .chain_update(&raw)
        .chain_update(b"}")
        .finalize();
    ensure!(
        format!("{digest:x}") == sha,
        "snapshot integrity check failed"
    );
    let state: Value = serde_json::from_slice(&raw).context("invalid snapshot state")?;
    let revision = if meta.source == "chat" {
        "chat.ipython.v2"
    } else {
        "worker.ipython.v2"
    };
    let thread = state["thread_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| state["run_id"].as_str());
    let run = state["run_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| state["task"]["task_id"].as_str())
        .unwrap_or_default();
    ensure!(
        thread == Some(meta.thread_id)
            && run == meta.run_id
            && state["source"] == meta.source
            && state["chat_id"] == owner
            && state["graph_revision"] == revision
            && state["state_schema_version"] == 1
            && state["provider_tool_schema_revision"] == "ipython.portable.v6"
            && state["action_surface"] == "trusted-local.v1"
            && state["status"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty())
            && valid_scope(&state["work_scope"], owner)
            && scrubbed(&state),
        "unsupported or untrusted snapshot state"
    );
    Ok(state)
}

#[derive(Serialize)]
struct Call<'a> {
    id: Option<&'a str>,
    name: Option<&'a str>,
    arguments: Option<&'a Value>,
}

#[derive(Serialize)]
struct Message<'a> {
    role: &'a str,
    content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    is_error: Option<bool>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tool_calls: Vec<Call<'a>>,
}

fn media(text: &str) -> bool {
    let lower = text
        .trim_start()
        .chars()
        .take(12)
        .collect::<String>()
        .to_ascii_lowercase();
    ["data:image/", "data:audio/", "data:video/"]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
}

fn text_part(value: &Value) -> Option<&str> {
    if matches!(
        value["type"].as_str(),
        Some("text" | "input_text" | "output_text")
    ) {
        Some(
            value["text"]
                .as_str()
                .filter(|s| !media(s))
                .unwrap_or_default(),
        )
    } else {
        None
    }
}

fn public_argument(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.iter().all(public_argument),
        Value::Object(fields) => {
            !matches!(
                value["type"].as_str(),
                Some(
                    "reasoning"
                        | "thinking"
                        | "redacted_thinking"
                        | "image"
                        | "input_image"
                        | "image_url"
                        | "audio"
                        | "input_audio"
                        | "video"
                )
            ) && fields.iter().all(|(key, v)| {
                !matches!(
                    key.as_str(),
                    "reasoning_content"
                        | "reasoning"
                        | "encrypted_content"
                        | "thinking"
                        | "image_url"
                        | "image_b64"
                        | "data_b64"
                ) && public_argument(v)
            })
        }
        Value::String(s) => !media(s),
        _ => true,
    }
}

fn arguments(value: &&Value) -> bool {
    if let Some(text) = value
        .as_str()
        .filter(|s| s.trim_start().starts_with(['{', '[']))
    {
        return serde_json::from_str::<Value>(text).is_ok_and(|v| public_argument(&v));
    }
    public_argument(value)
}

fn visible(messages: &Value) -> Result<String> {
    if messages.is_null() {
        return Ok("[]".to_string());
    }
    let mut projection = Vec::new();
    for msg in messages.as_array().context("invalid snapshot messages")? {
        let Some(role @ ("user" | "assistant" | "tool")) = msg["role"].as_str() else {
            continue;
        };
        let content = match &msg["content"] {
            Value::String(s) if !media(s) => s.clone(),
            Value::Array(parts) => parts
                .iter()
                .filter_map(text_part)
                .collect::<Vec<_>>()
                .join("\n"),
            Value::Object(_) => text_part(&msg["content"]).unwrap_or_default().to_string(),
            Value::Number(_) | Value::Bool(_) => msg["content"].to_string(),
            Value::Null if msg.get("content").is_some() => "null".to_string(),
            _ => String::new(),
        };
        let mut tool_calls = Vec::new();
        for call in msg["tool_calls"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|v| v.is_object())
        {
            let function = &call["function"];
            tool_calls.push(Call {
                id: call["id"].as_str(),
                name: function["name"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .or_else(|| call["name"].as_str()),
                arguments: function
                    .get("arguments")
                    .or_else(|| call.get("arguments"))
                    .filter(arguments),
            });
        }
        projection.push(Message {
            role,
            content,
            tool_call_id: msg["tool_call_id"].as_str(),
            is_error: msg["is_error"].as_bool(),
            tool_calls,
        });
    }
    spaced(&projection)
}

pub(super) fn expand(root: &Path, owner: &str, descriptor: &Value) -> Result<String> {
    let thread = id(descriptor, "thread_id")?;
    let snapshot = id(descriptor, "snapshot_id")?;
    let sequence = descriptor["sequence"]
        .as_u64()
        .filter(|n| *n > 0)
        .context("invalid snapshot sequence")?;
    ensure!(
        descriptor["kind"] == "snapshot"
            && descriptor["source_chat_id"] == owner
            && !owner.trim().is_empty()
            && descriptor["source_id"] == format!("snapshot:{snapshot}"),
        "snapshot owner mismatch"
    );
    let source = Source::open(root)?.context("snapshot store unavailable")?;
    let epoch = source.epoch(owner)?;
    let mut sql = format!(
        "SELECT {METADATA},CASE WHEN length(s.state_blob)<=?5 THEN s.state_blob END {LIVE}
        AND s.thread_id=?2 AND s.seq=?3 AND s.snapshot_id=?4"
    );
    if source.indexed {
        sql.push_str(
            " AND EXISTS(SELECT 1 FROM context_snapshot_order
            WHERE chat_id=?1 AND thread_id=?2 AND sequence=?3 AND snapshot_id=?4)",
        );
    }
    let state = {
        let mut query = source.db.prepare(&sql)?;
        let mut rows = query.query(params![
            owner,
            thread,
            sequence,
            snapshot,
            MAX_SOURCE + 65536
        ])?;
        let row = rows
            .next()?
            .context("snapshot unavailable or outside the current session")?;
        let (meta, sha) = metadata(row)?;
        let current = serde_json::to_value(&meta)?;
        ensure!(
            current
                .as_object()
                .unwrap()
                .iter()
                .all(|(key, val)| descriptor.get(key) == Some(val))
                && descriptor.get("sha256").is_none_or(|v| v == sha),
            "snapshot cursor changed"
        );
        decode(row.get_ref(17)?.as_blob()?, &meta, sha, owner)?
    };
    source.finish()?;
    ensure!(
        source.epoch(owner)? == epoch,
        "snapshot ownership changed during expansion"
    );
    visible(&state["messages"])
}
