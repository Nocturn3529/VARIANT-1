use super::{
    checkpoints, history, peer, state, store::resolve, transcript::decode, trimmed, SessionHead,
    SessionStore,
};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

#[cfg(test)]
mod model_switch_tests;

pub(super) const FIELD: &str = "context_projection";

struct Record {
    role: String,
    content: String,
    origin: Option<String>,
    recipient: Option<String>,
}

impl Record {
    fn message(&self) -> Result<Value> {
        let text = decode(&self.content)?;
        let mut row = json!({"role":self.role});
        row["content"] = text.into();
        if let Some(origin) = self.origin.as_deref() {
            let raw: Value = serde_json::from_str(origin)?;
            row["origin"] = peer::origin(&raw)?;
        }
        Ok(row)
    }
}

pub(super) struct Canonical {
    records: Vec<Record>,
    pub(super) cursor: Value,
    prefix: Option<usize>,
}

fn cursor(head: &SessionHead, node: &str, count: usize, mut hash: Sha256) -> Value {
    hash.update(b"]");
    json!({
        "conversation_id": head.conversation_id, "branch_id": head.branch_id,
        "head_node_id": node, "node_count": count,
        "prefix_sha256": format!("{:x}",hash.finalize())
    })
}

impl Canonical {
    pub(super) fn read(db: &Connection, head: &SessionHead, covered: &Value) -> Result<Self> {
        let ids = history::ancestry(db, &head.conversation_id, &head.head_node_id)?;
        Self::read_ancestry(db, head, covered, &ids)
    }

    // Reuse the exact ancestry already resolved under the same store lock.
    pub(super) fn read_ancestry(
        db: &Connection,
        head: &SessionHead,
        covered: &Value,
        ids: &[String],
    ) -> Result<Self> {
        ensure!(
            ids.last().map(String::as_str).unwrap_or_default() == head.head_node_id,
            "invalid conversation head"
        );
        let cutoff = covered["node_count"].as_u64();
        let mut hash = Sha256::new();
        hash.update(b"[");
        let mut prefix = None;
        if cutoff == Some(0) && *covered == cursor(head, "", 0, hash.clone()) {
            prefix = Some(0);
        }
        let mut stmt = db.prepare_cached(
            "SELECT n.role,n.content_json,
                    CASE WHEN n.role='user' AND json_extract(n.metadata_json,'$.origin.kind')='peer'
                         THEN json_extract(n.metadata_json,'$.origin') END,
                    CASE WHEN n.role='user' AND json_extract(n.metadata_json,'$.origin.kind')='peer'
                         THEN (SELECT b.runtime_chat_id FROM conversation_turn t
                               JOIN conversation_branch b ON b.branch_id=t.branch_id
                               WHERE t.user_node_id=n.node_id AND t.turn_id=n.turn_id
                                 AND b.conversation_id=n.conversation_id AND t.conversation_id=n.conversation_id) END
             FROM json_each(?) wanted CROSS JOIN conversation_node n ON n.node_id=wanted.value
             WHERE n.conversation_id=? ORDER BY wanted.key",
        )?;
        let mut rows = stmt.query(params![serde_json::to_string(ids)?, head.conversation_id])?;
        let mut records = Vec::with_capacity(ids.len());
        for (index, id) in ids.iter().enumerate() {
            let row = rows.next()?.context("missing canonical node")?;
            let role = row.get_ref(0)?.as_str()?;
            let raw = row.get_ref(1)?.as_str()?;
            if index > 0 {
                hash.update(b",");
            }
            serde_json::to_writer(&mut hash, &(id, role, raw))?;
            if matches!(role, "user" | "assistant")
                && if raw.starts_with('"') {
                    raw != "\"\""
                } else {
                    !decode(raw)?.is_empty()
                }
            {
                records.push(Record {
                    role: role.to_owned(),
                    content: raw.to_owned(),
                    origin: row.get(2)?,
                    recipient: row.get(3)?,
                });
            }
            let n = index + 1;
            if cutoff == Some(n as u64) && *covered == cursor(head, id, n, hash.clone()) {
                prefix = Some(records.len());
            }
        }
        let cursor = cursor(head, &head.head_node_id, ids.len(), hash);
        Ok(Self {
            records,
            cursor,
            prefix,
        })
    }

    fn messages(&self, start: usize) -> Result<Vec<Value>> {
        self.records[start..].iter().map(Record::message).collect()
    }

    fn overlay(&self, messages: &mut [Value], extents: bool) -> Result<()> {
        let end = self.prefix.context("invalid context coverage")?;
        let mut users = self.records[..end].iter().filter(|r| r.role == "user");
        for projected in messages {
            ensure!(
                projected["variant1_compaction"] != true
                    || projected["variant1_compaction_revision"] == 2,
                "unsupported compaction"
            );
            if projected["role"] != "user" {
                ensure!(
                    projected.get("origin").is_none(),
                    "unexpected projected sender"
                );
                continue;
            }
            let original = users
                .next()
                .context("unexpected projected user")?
                .message()?;
            let text = projected["content"]
                .as_str()
                .context("invalid projected user")?;
            let canonical = original["content"]
                .as_str()
                .context("invalid canonical user")?;
            ensure!(
                text == canonical || (!extents && text.ends_with(canonical)),
                "user context changed"
            );
            if let Some(claim) = projected.get("origin") {
                ensure!(
                    peer::origin(claim)? == original["origin"],
                    "projected peer identity changed"
                );
            }
            *projected = original;
        }
        ensure!(users.next().is_none(), "missing user context");
        Ok(())
    }

    fn project(&self, saved: &Value, native: Option<Vec<Value>>) -> Result<Vec<Value>> {
        let mut messages = if let Some(messages) = native {
            messages
        } else {
            let items = saved["messages"].as_array().context("no text projection")?;
            text_messages(items)?
        };
        self.overlay(&mut messages, saved["host_context_extents_revision"] == 1)?;
        messages.extend(self.messages(self.prefix.context("invalid prefix")?)?);
        Ok(messages)
    }
}

fn text_messages(raw: &[Value]) -> Result<Vec<Value>> {
    let mut messages = Vec::with_capacity(raw.len());
    for item in raw {
        let role = trimmed(item["role"].as_str().unwrap_or_default()).to_lowercase();
        let content = item["content"]
            .as_str()
            .context("invalid text projection")?;
        ensure!(
            matches!(role.as_str(), "user" | "assistant" | "system")
                && item.get("tool_calls").is_none(),
            "invalid projection role"
        );
        if content.is_empty() {
            continue;
        }
        let mut row = json!({"role":role, "content":content});
        if let Some(claim) = item.get("origin") {
            ensure!(role == "user", "unexpected projected sender");
            row["origin"] = peer::origin(claim)?;
        }
        if item["variant1_compaction"] == true {
            ensure!(
                role == "assistant" && item["variant1_compaction_revision"] == 2,
                "unsupported compaction"
            );
            row["variant1_compaction"] = true.into();
            row["variant1_compaction_revision"] = 2.into();
        }
        messages.push(row);
    }
    Ok(messages)
}

pub(super) fn text_projection(
    db: &Connection,
    head: &SessionHead,
    messages: &[Value],
    source_cursor: &Value,
    context_limit_tokens: u64,
) -> Result<Option<Value>> {
    let mut clean = text_messages(messages)?;
    let canonical = Canonical::read(db, head, source_cursor)?;
    if *source_cursor != canonical.cursor || canonical.overlay(&mut clean, true).is_err() {
        return Ok(None);
    }
    let mut raw = json!({"coverage":canonical.cursor, "source_message_count":canonical.records.len(),
        "context_limit_tokens":context_limit_tokens,"updated_at":super::now()?});
    raw["messages"] = clean.into();
    Ok(Some(raw))
}

impl SessionStore {
    fn canonical(&self, head: &SessionHead) -> Result<Canonical> {
        self.read(|snapshot| {
            ensure!(
                resolve(snapshot.db, &head.session_id)? == *head,
                "session head changed"
            );
            Canonical::read(snapshot.db, head, &Value::Null)
        })
    }

    pub fn provider_history(&self, head: &SessionHead) -> Result<Vec<Value>> {
        self.canonical(head)?.messages(0)
    }

    pub fn canonical_context(&self, head: &SessionHead) -> Result<Value> {
        let canonical = self.canonical(head)?;
        let mut out = json!({"cursor":canonical.cursor});
        out["messages"] = canonical.messages(0)?.into();
        Ok(out)
    }

    pub fn get_context_projection(&self, sid: &str) -> Result<Value> {
        self.read(|snapshot| {
            let owner = resolve(snapshot.db, sid)?;
            Ok(state::field(snapshot.db, &owner, FIELD)?.unwrap_or_else(|| json!({})))
        })
    }

    pub fn clear_context_projection(&self, sid: &str, expected: &Value) -> Result<bool> {
        self.mutate(sid, |tx, owner| {
            if state::field(tx, owner, FIELD)?.as_ref() != Some(expected) {
                return Ok(false);
            }
            state::remove(tx, owner, FIELD)
        })
    }

    pub fn set_context_projection(
        &self,
        head: &SessionHead,
        messages: &[Value],
        source_cursor: &Value,
        context_limit_tokens: u64,
    ) -> Result<bool> {
        self.mutate(&head.session_id, |tx, owner| {
            if head != owner {
                return Ok(false);
            }
            let Some(raw) =
                text_projection(tx, owner, messages, source_cursor, context_limit_tokens)?
            else {
                return Ok(false);
            };
            state::set(tx, owner, FIELD, &raw)?;
            Ok(true)
        })
    }

    pub fn provider_projection(&self, head: &SessionHead, route: &Value) -> Result<Value> {
        self.projection(head, route, true)
    }

    pub fn inspect_projection(&self, head: &SessionHead, route: &Value) -> Result<Value> {
        self.projection(head, route, false)
    }

    fn projection(&self, head: &SessionHead, route: &Value, repair: bool) -> Result<Value> {
        let (canonical, saved) = self.read(|snapshot| {
            let db = snapshot.db;
            ensure!(
                resolve(db, &head.session_id)? == *head,
                "session head changed"
            );
            let saved = state::field(db, head, FIELD)?.unwrap_or_default();
            let canonical = Canonical::read(db, head, &saved["coverage"])?;
            for record in canonical.records.iter().filter(|row| row.origin.is_some()) {
                let message = record.message()?;
                snapshot.verify_peer(
                    record
                        .recipient
                        .as_deref()
                        .context("unknown peer recipient")?,
                    &message["origin"],
                    message["content"]
                        .as_str()
                        .context("invalid peer message")?,
                )?;
            }
            Ok((canonical, saved))
        })?;
        let mut kind = "canonical";
        let mut projected = None;
        let mut invalid = false;
        if saved["kind"] == "native_snapshot" {
            let native = checkpoints::load(&self.snapshots, head, &saved, route);
            match native {
                Ok(Some((name, tail))) => match canonical.project(&saved, Some(tail)) {
                    Ok(messages) => {
                        kind = name;
                        projected = Some(messages);
                    }
                    Err(_) => invalid = true,
                },
                Ok(None) => {}
                Err(error) => invalid = error.downcast_ref::<rusqlite::Error>().is_none(),
            }
        } else if saved.get("kind").is_none() && saved.get("messages").is_some() {
            match canonical.project(&saved, None) {
                Ok(messages) => {
                    projected = Some(messages);
                    kind = "text";
                }
                Err(_) => invalid = true,
            }
        }
        if invalid && repair {
            let _ = self.clear_context_projection(&head.session_id, &saved);
        }
        let messages = match projected {
            Some(view) => view,
            None => canonical.messages(0)?,
        };
        let mut out = json!({"cursor":canonical.cursor,"source_message_count":canonical.records.len(),
            "projection":kind});
        out["messages"] = messages.into();
        Ok(out)
    }
}
