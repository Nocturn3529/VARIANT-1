mod commit;
mod legacy;
mod mutation;
mod persist;

use super::{open_read_only, SessionHead, SessionStore};
use anyhow::{ensure, Context, Result};
use flate2::{Decompress, FlushDecompress, Status};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;

const MAX_BYTES: usize = 64 * 1024 * 1024;
const SUMMARY: &str = "[Earlier steps in this task, summarized]";
const HASH_PREFIX: &[u8] = br#"{"codec_version":"json.zlib.v1","completed_node":"finalize","next_node":"end","privacy_revision":1,"state":"#;

fn state_limit() -> Result<usize> {
    let Some(raw) = std::env::var_os("VARIANT1_MAX_SNAPSHOT_STATE_BYTES").filter(|s| !s.is_empty())
    else {
        return Ok(MAX_BYTES);
    };
    let amount: i64 = raw
        .to_str()
        .context("invalid checkpoint limit")?
        .trim()
        .parse()?;
    Ok(amount.clamp(1024, MAX_BYTES as i64) as usize)
}

fn selected_route(route: &Value) -> Value {
    let mut selected = json!({});
    for key in ["mode", "provider", "model", "wire_identity"] {
        selected[key] = route[key].as_str().unwrap_or_default().into();
    }
    selected
}

fn ascii_json_string(value: &str) -> String {
    let mut encoded = String::new();
    for ch in json!(value).to_string().chars() {
        if ch <= '~' {
            encoded.push(ch);
        } else {
            for unit in ch.encode_utf16(&mut [0; 2]) {
                encoded.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    encoded
}

impl SessionStore {
    pub fn wire_identity(
        api_style: &str,
        adapter: &str,
        endpoint: &str,
        account: &str,
        wire_transport: &str,
    ) -> String {
        let mut fields = vec![("adapter", adapter), ("endpoint", endpoint)];
        if !api_style.is_empty() {
            fields.extend([("api_style", api_style), ("account", account)]);
            if !wire_transport.is_empty() {
                fields.push(("wire_transport", wire_transport));
            }
        }
        fields.sort_unstable_by_key(|(key, _)| *key);
        let body = fields
            .into_iter()
            .map(|(key, value)| format!("\"{key}\": {}", ascii_json_string(value)))
            .collect::<Vec<_>>()
            .join(", ");
        format!("{:x}", Sha256::digest(format!("{{{body}}}").as_bytes()))
    }
}

pub(crate) fn path(profile: &Path) -> PathBuf {
    let configured = |key: &str| {
        std::env::var_os(key)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    };
    configured("VARIANT1_AGENT_SNAPSHOT_DB").unwrap_or_else(|| {
        configured("VARIANT1_AGENT_SNAPSHOT_DIR")
            .unwrap_or_else(|| profile.join("data/agent"))
            .join("snapshots.sqlite3")
    })
}

fn decode(blob: &[u8], limit: usize) -> Result<Vec<u8>> {
    let mut decoder = Decompress::new(true);
    let mut out = Vec::new();
    let mut chunk = [0_u8; 32 * 1024];
    loop {
        let start = decoder.total_in() as usize;
        let status = decoder.decompress(&blob[start..], &mut chunk, FlushDecompress::None)?;
        let size = decoder.total_out() as usize;
        ensure!(size <= limit, "oversized checkpoint");
        ensure!(
            size > out.len() || decoder.total_in() as usize > start,
            "short checkpoint"
        );
        out.extend_from_slice(&chunk[..size - out.len()]);
        if status == Status::StreamEnd {
            ensure!(
                decoder.total_in() as usize == blob.len(),
                "trailing checkpoint bytes"
            );
            return Ok(out);
        }
    }
}

fn private_fields_scrubbed(value: &Value) -> bool {
    match value {
        Value::String(s) => {
            !(s.starts_with("data:image/")
                && s.chars().take(100).collect::<String>().contains(";base64,"))
        }
        Value::Array(rows) => rows.iter().all(private_fields_scrubbed),
        Value::Object(map) => {
            let local_image = value["type"]
                .as_str()
                .is_some_and(|v| v.eq_ignore_ascii_case("base64"))
                && value["media_type"]
                    .as_str()
                    .is_some_and(|v| v.to_ascii_lowercase().starts_with("image/"));
            map.iter().all(|(key, item)| {
                if let Some(text) = item.as_str().filter(|s| !s.is_empty()) {
                    if matches!(
                        key.as_str(),
                        "initial_image_b64" | "pending_image_b64" | "image_b64" | "data_b64"
                    ) || (key == "data" && local_image)
                        || (matches!(key.as_str(), "url" | "image_url")
                            && text.starts_with("data:image/"))
                    {
                        return false;
                    }
                }
                private_fields_scrubbed(item)
            })
        }
        Value::Number(n) => n.as_f64().is_some_and(f64::is_finite),
        _ => true,
    }
}

fn valid_scope(head: &SessionHead, scope: &Value) -> bool {
    if scope.is_null() {
        return true;
    }
    scope.as_object().is_some_and(|fields| {
        fields.iter().all(|(key, value)| {
            let scoped = |id: &str| value == "" || value == id;
            match key.as_str() {
                "chat_id" => scoped(&head.session_id),
                "conversation_id" => scoped(&head.conversation_id),
                "branch_id" => scoped(&head.branch_id),
                "workspace_id" | "goal_id" | "goal_run_id" | "step_id" | "worktree_id"
                | "catalog_release_id" => value
                    .as_str()
                    .is_some_and(|s| s.chars().count() <= 512 && !s.contains('\0')),
                "workspace_revision" | "attempt" | "kernel_generation" => value.as_u64().is_some(),
                _ => false,
            }
        })
    })
}

fn load_cursor(
    path: &Path,
    head: &SessionHead,
    reference: &Value,
    stopped_evidence: bool,
) -> Result<(Value, String)> {
    let key = |name: &str| {
        reference[name]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .context("invalid checkpoint reference")
    };
    let thread = key("thread_id")?;
    let run = key("run_id")?;
    let id = key("snapshot_id")?;
    let seq = reference["sequence"]
        .as_i64()
        .filter(|n| *n > 0)
        .context("invalid checkpoint sequence")?;
    let limit = state_limit()?;
    let db = open_read_only(path)?;
    db.busy_timeout(Duration::ZERO)?;
    let (blob, checksum, parent) = db
        .query_row(
            "SELECT s.state_blob, s.payload_sha256, s.parent_snapshot_id
         FROM agent_threads t JOIN agent_snapshots s ON s.thread_id=t.thread_id
         WHERE t.thread_id=? AND s.seq=? AND s.snapshot_id=? AND s.run_id=?
           AND t.tombstoned_at IS NULL AND t.chat_id=? AND t.source='chat'
           AND t.head_seq >= s.seq AND (s.seq <> t.head_seq OR t.head_snapshot_id=s.snapshot_id)
           AND ((s.seq=1 AND s.parent_snapshot_id='') OR EXISTS (
               SELECT 1 FROM agent_snapshots p WHERE p.thread_id=s.thread_id
                   AND p.seq=s.seq-1 AND p.snapshot_id=s.parent_snapshot_id
                   AND (NOT ? OR p.run_id=s.run_id)))
           AND s.codec_version='json.zlib.v1' AND s.privacy_revision=1
           AND s.completed_node='finalize' AND s.next_node='end' AND length(s.state_blob)<=?",
            params![
                thread,
                seq,
                id,
                run,
                head.session_id,
                stopped_evidence,
                limit + limit / 1000 + 1024
            ],
            |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?
        .context("terminal checkpoint unavailable")?;
    drop(db);
    let raw = decode(&blob, limit)?;
    let mut hash = Sha256::new();
    hash.update(HASH_PREFIX);
    hash.update(&raw);
    hash.update(b"}");
    ensure!(
        checksum == format!("{:x}", hash.finalize()),
        "invalid checkpoint digest"
    );
    let graph: Value = serde_json::from_slice(&raw)?;
    ensure!(
        graph["thread_id"] == thread
            && graph["run_id"] == run
            && graph["source"] == "chat"
            && graph["chat_id"] == head.session_id
            && graph["state_schema_version"] == 1
            && graph["action_surface"] == "trusted-local.v1"
            && graph["graph_revision"] == "chat.ipython.v2"
            && graph["provider_tool_schema_revision"] == "ipython.portable.v6"
            && graph["output"]["transcript_committed"] == true
            && valid_scope(head, &graph["work_scope"])
            && private_fields_scrubbed(&graph),
        "invalid checkpoint contract"
    );
    Ok((graph, parent))
}

fn strip_context(mut row: Value) -> Result<Option<Value>> {
    let fields = row.as_object_mut().context("invalid projected message")?;
    fields.remove("attachments");
    let mut extent = |key| -> Result<usize> {
        let Some(value) = fields.remove(key) else {
            return Ok(0);
        };
        Ok(usize::try_from(value.as_u64().context("invalid extent")?)?)
    };
    let prefix = extent("variant1_host_context_prefix_chars")?;
    let suffix = extent("variant1_host_context_suffix_chars")?;
    if let Some(parts) = row["content"].as_array_mut() {
        parts.retain(|p| !super::attachments::transient(p));
        if row["role"] == "user" {
            row["content"] = portable(&row)?["content"].take();
        }
    }
    if prefix > 0 || suffix > 0 {
        let content = row["content"].as_str().context("missing projected text")?;
        let len = content.chars().count();
        let keep = len
            .checked_sub(prefix)
            .and_then(|v| v.checked_sub(suffix))
            .context("invalid extent")?;
        row["content"] = content
            .chars()
            .skip(prefix)
            .take(keep)
            .collect::<String>()
            .into();
    }
    let present = row["content"].as_str().is_some_and(|s| !s.is_empty())
        || row["content"].as_array().is_some_and(|v| !v.is_empty())
        || row["tool_calls"].as_array().is_some_and(|v| !v.is_empty())
        || row["role"] == "tool";
    Ok(present.then_some(row))
}

fn stopped(saved: &Value, graph: &Value, parent: &str) -> Result<()> {
    let marker = &graph["evidence_acceptance"];
    let source = &marker["source_snapshot"];
    let reference = &saved["snapshot"];
    ensure!(
        saved["schema"] == "variant1.context-projection.native.v2"
            && marker["schema"] == "variant1.stopped-evidence.acceptance.v1"
            && graph["status"] == "cancelled"
            && source["run_id"] == reference["run_id"]
            && source["thread_id"] == reference["thread_id"]
            && !parent.is_empty()
            && parent == source["snapshot_id"]
            && source["sequence"].as_u64().and_then(|v| v.checked_add(1))
                == reference["sequence"].as_u64()
            && marker["host_context_extents_revision"] == saved["host_context_extents_revision"]
            && marker["canonical_coverage"] == saved["coverage"]
            && *marker == saved["evidence"],
        "invalid stopped projection lineage"
    );
    let rows = graph["messages"]
        .as_array()
        .context("invalid stopped projection")?;
    let mut hash = Sha256::new();
    serde_json::to_writer(&mut hash, rows)?;
    ensure!(
        marker["settlement_sha256"] == format!("{:x}", hash.finalize()),
        "invalid settlement digest"
    );
    for item in rows {
        ensure!(portable(item)? == *item, "nonportable stopped projection");
    }
    Ok(())
}

fn portable(item: &Value) -> Result<Value> {
    let role = item["role"].as_str().context("missing stopped role")?;
    ensure!(
        matches!(role, "user" | "assistant" | "tool"),
        "invalid portable message"
    );
    let content = match &item["content"] {
        Value::Null => String::new(),
        Value::String(value) => value.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter(|part| {
                matches!(
                    part["type"].as_str(),
                    Some("text" | "input_text" | "output_text")
                )
            })
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => anyhow::bail!("invalid stopped content"),
    };
    let mut portable = json!({"role":role});
    portable["content"] = content.into();
    if item["variant1_compaction"] == true {
        portable["variant1_compaction"] = true.into();
        if item["variant1_compaction_revision"] == 2 {
            portable["variant1_compaction_revision"] = 2.into();
        }
    }
    if role == "assistant" {
        if let Some(calls) = item["tool_calls"].as_array().filter(|c| !c.is_empty()) {
            portable["tool_calls"]=calls.iter().map(|call|json!({
                    "id":call["id"], "type":"function", "function":{
                        "name":call["function"]["name"], "arguments":call["function"]["arguments"]
                    }
                })).collect();
        }
    } else if role == "tool" {
        portable["tool_call_id"] = item["tool_call_id"].clone();
        if let Some(failed) = item.get("is_error") {
            ensure!(failed.is_boolean(), "invalid portable failure flag");
            portable["is_error"] = failed.clone();
        }
    }
    Ok(portable)
}

pub(super) fn load(
    path: &Path,
    head: &SessionHead,
    saved: &Value,
    route: &Value,
) -> Result<Option<(&'static str, Vec<Value>)>> {
    let stopped_evidence = saved["purpose"] == "stopped_evidence";
    if !stopped_evidence {
        let selected = selected_route(route);
        if selected != saved["model_route"] || selected["mode"] == "" || selected["model"] == "" {
            return Ok(None);
        }
    }
    let revision = &saved["host_context_extents_revision"];
    let (mut graph, parent) = load_cursor(path, head, &saved["snapshot"], stopped_evidence)?;
    ensure!(
        (revision.is_null() || *revision == 1)
            && saved["snapshot"]
                .get("host_context_extents_revision")
                .is_none_or(|v| v == revision)
            && graph["host_context_extents_revision"] == *revision,
        "unknown context extents"
    );
    ensure!(
        graph
            .get("canonical_coverage")
            .is_none_or(|v| *v == saved["coverage"]),
        "checkpoint coverage mismatch"
    );
    let kind = if stopped_evidence {
        stopped(saved, &graph, &parent)?;
        "stopped_evidence"
    } else {
        ensure!(
            saved["schema"] == "variant1.context-projection.native.v1"
                && graph
                    .get("projection_model_route")
                    .is_none_or(|v| *v == saved["model_route"])
                && graph["status"] == "completed",
            "invalid terminal context"
        );
        let rows = graph["messages"]
            .as_array()
            .context("missing projected history")?;
        ensure!(
            rows.iter().any(|r| r["role"] == "assistant"
                && r["variant1_compaction"] == true
                && r["content"]
                    .as_str()
                    .is_some_and(|s| s.starts_with(SUMMARY))),
            "missing accepted compaction"
        );
        "native_snapshot"
    };
    let Value::Array(rows) = graph["messages"].take() else {
        anyhow::bail!("missing projected history");
    };
    let mut messages = Vec::new();
    for (index, item) in rows.into_iter().enumerate() {
        if index == 0 && item["role"] == "system" {
            continue;
        }
        if let Some(row) = strip_context(item)? {
            ensure!(
                matches!(row["role"].as_str(), Some("assistant" | "user" | "tool")),
                "invalid projected role"
            );
            let identified = |value: &Value| value.as_str().is_some_and(|s| !s.trim().is_empty());
            ensure!(
                (row["role"] != "tool" || identified(&row["tool_call_id"]))
                    && row["tool_calls"]
                        .as_array()
                        .is_none_or(|calls| calls.iter().all(|c| identified(&c["id"]))),
                "missing projected tool identity"
            );
            messages.push(row);
        }
    }
    ensure!(
        crate::models::validate_messages(&messages),
        "invalid projected graph"
    );
    Ok(Some((kind, messages)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{write::ZlibEncoder, Compression};
    use std::io::Write;

    #[test]
    fn portable_tool_errors_survive_repeated_projection_without_provider_private_fields() {
        let call = json!({"role":"assistant","tool_calls":[{"id":"c1","type":"function","function":{"name":"ipython","arguments":r#"{"code":"f()"}"#},"provider_replay":{"signature":"secret"}}]});
        let result = json!({"role":"tool","tool_call_id":"c1","is_error":true,"content":"failed","provider_replay":{"signature":"secret"}});
        let mut rows = vec![call, result];
        for _ in 0..2 {
            rows = rows.iter().map(portable).collect::<Result<_>>().unwrap();
            assert!(crate::models::validate_messages(&rows));
            assert_eq!(rows[1]["is_error"], true);
            assert!(!serde_json::to_string(&rows).unwrap().contains("secret"));
        }
        rows[1]["is_error"] = "yes".into();
        assert!(portable(&rows[1]).is_err());
    }

    #[test]
    fn zlib_stream_ends_exactly_at_declared_budget_or_fails_closed() {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        let data = vec![1; 256 * 1024];
        encoder.write_all(&data).unwrap();
        let mut bytes = encoder.finish().unwrap();
        assert_eq!(decode(&bytes, data.len()).unwrap(), data);
        assert!(decode(&bytes, 1024).is_err());
        assert!(decode(&bytes, data.len() - 1).is_err());
        assert!(decode(&bytes[..bytes.len() - 1], data.len()).is_err());
        bytes.push(0);
        assert!(decode(&bytes, data.len()).is_err());
    }
}
