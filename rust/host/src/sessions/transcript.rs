pub(super) mod pages;

use super::project::project_fields;
use super::projection::DISPLAY;
use super::{display, history, peer};
use super::{SessionStore, Snapshot};
use anyhow::{ensure, Result};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde_json::{json, Value};
use std::collections::HashMap;

fn copy_keys(source: &Value, target: &mut Value, keys: &[&str]) {
    for key in keys {
        if let Some(value) = source.get(key) {
            target[*key] = value.clone();
        }
    }
}

fn session_base(row: &Row<'_>) -> rusqlite::Result<Value> {
    let mut entry = json!({
        "id":row.get::<_,String>("id")?, "title":row.get::<_,String>("title")?,
        "created_at":row.get::<_,f64>("created")?, "updated_at":row.get::<_,f64>("updated")?,
    });
    for flag in ["archived", "pinned"] {
        if row.get::<_, bool>(flag)? {
            entry[flag] = true.into();
        }
    }
    Ok(entry)
}

fn content(row: &Row<'_>) -> Result<String> {
    decode(row.get_ref("content_json")?.as_str()?)
}

pub(super) fn decode(encoded: &str) -> Result<String> {
    let value: Value = serde_json::from_str(encoded)?;
    if let Value::String(s) = value {
        return Ok(s);
    }
    if let Some(text) = value["text"].as_str().or_else(|| value["content"].as_str()) {
        return Ok(text.to_owned());
    }
    if let Some(parts) = value.as_array().or_else(|| value["content"].as_array()) {
        if parts.iter().any(super::attachments::transient) {
            return Ok(parts
                .iter()
                .filter_map(|part| match part["type"].as_str() {
                    Some("text" | "input_text" | "output_text") => part["text"].as_str(),
                    _ => part.as_str(),
                })
                .collect::<Vec<_>>()
                .join("\n"));
        }
    }
    if super::attachments::transient(&value) || super::attachments::transient(&value["content"]) {
        return Ok(String::new());
    }
    Ok(encoded.to_owned())
}

impl SessionStore {
    pub fn verify_transcripts(db: &Connection) -> Result<()> {
        let snapshot = Snapshot {
            db,
            peer_path: std::path::Path::new(""),
            peers: std::cell::OnceCell::from(Ok(None)),
            fts: false,
        };
        let mut branches = db.prepare(
            "SELECT b.runtime_chat_id FROM conversation_branch b
             JOIN conversation c ON c.conversation_id=b.conversation_id
             WHERE b.tombstoned_at IS NULL AND c.tombstoned_at IS NULL",
        )?;
        let mut rows = branches.query([])?;
        while let Some(row) = rows.next()? {
            let id = row.get_ref(0)?.as_str()?;
            ensure!(snapshot.session(id)?.is_some(), "unreadable conversation");
        }
        let mut nodes = db.prepare(
            "WITH RECURSIVE live(cid,node) AS (
               SELECT b.conversation_id,b.head_node_id FROM conversation_branch b
               JOIN conversation c ON c.conversation_id=b.conversation_id
               WHERE b.tombstoned_at IS NULL AND c.tombstoned_at IS NULL AND b.head_node_id<>''
               UNION
               SELECT l.cid,e.from_node_id FROM live l CROSS JOIN conversation_edge e
               WHERE e.conversation_id=l.cid AND e.to_node_id=l.node AND e.from_node_id IS NOT NULL
             )
             SELECT n.content_json,n.metadata_json FROM live l
             JOIN conversation_node n ON n.node_id=l.node AND n.conversation_id=l.cid",
        )?;
        let mut rows = nodes.query([])?;
        while let Some(row) = rows.next()? {
            for column in [0, 1] {
                serde_json::from_str::<Value>(row.get_ref(column)?.as_str()?)?;
            }
        }
        Ok(())
    }
}

impl Snapshot<'_> {
    pub(super) fn summaries(&self) -> Result<Vec<Value>> {
        let mut stmt = self.db.prepare(
            "WITH RECURSIVE targets(id,cid,head,title,created,updated,pinned,archived,branch) AS (
                SELECT b.runtime_chat_id,c.conversation_id,b.head_node_id,c.title,c.created_at,
                       max(c.updated_at,b.updated_at),c.pinned,c.archived,b.branch_id
                FROM conversation c JOIN conversation_branch b ON b.conversation_id=c.conversation_id
                WHERE c.tombstoned_at IS NULL AND b.tombstoned_at IS NULL
            ), ancestry(id,cid,node) AS (
                SELECT id,cid,head FROM targets WHERE head<>'' UNION
                SELECT a.id,a.cid,e.from_node_id FROM ancestry a CROSS JOIN conversation_edge e
                WHERE e.conversation_id=a.cid AND e.to_node_id=a.node AND e.from_node_id IS NOT NULL
            ), counts AS (
                SELECT a.id,count(*) AS total FROM ancestry a CROSS JOIN conversation_node n
                WHERE n.node_id=a.node AND n.conversation_id=a.cid AND n.role IN ('user','assistant')
                GROUP BY a.id
            )
            SELECT t.id,t.cid,t.head,t.title,t.created,t.updated,t.pinned,t.archived,coalesce(counts.total,0) AS total,
                CASE WHEN json_valid(s.state_json) THEN s.state_json -> '$.project' END AS project,
                CASE WHEN json_valid(s.state_json) THEN s.state_json -> '$.project_revision' END AS revision
            FROM targets t LEFT JOIN counts ON counts.id=t.id
            LEFT JOIN conversation_session_state s ON s.runtime_chat_id=t.id AND s.branch_id=t.branch
            ORDER BY t.pinned DESC,t.updated DESC,t.id"
        )?;
        let mut rows = stmt.query([])?;
        let mut list = Vec::new();
        while let Some(row) = rows.next()? {
            let mut summary = session_base(row)?;
            let binding = row
                .get::<_, Option<String>>("project")?
                .map(|s| serde_json::from_str(&s))
                .transpose()?;
            let revision = row
                .get::<_, Option<String>>("revision")?
                .map(|s| serde_json::from_str(&s))
                .transpose()?;
            project_fields(
                &mut summary,
                &binding.unwrap_or(Value::Null),
                revision.as_ref(),
            );
            summary["message_count"] = row.get::<_, i64>("total")?.into();
            list.push(summary);
        }
        Ok(list)
    }

    pub(super) fn session(&self, sid: &str) -> Result<Option<Value>> {
        self.displayed_session(sid, None)
    }

    pub(super) fn displayed_session(
        &self,
        sid: &str,
        span: Option<(&str, &str)>,
    ) -> Result<Option<Value>> {
        let Some(Transcript {
            mut entry,
            cid,
            head,
            state,
        }) = self.header(sid)?
        else {
            return Ok(None);
        };
        let ordered = if let Some((first, last)) = span {
            ensure!(!first.is_empty() && head == last, "stale turn view");
            let mut query = self.db.prepare(
                "WITH RECURSIVE nodes(id, depth) AS (
                  SELECT ?1, 0
                  UNION ALL
                  SELECT e.from_node_id, depth + 1 FROM nodes
                  JOIN conversation_edge e ON e.conversation_id=?2 AND e.to_node_id=nodes.id
                    AND e.kind='continuation'
                  WHERE nodes.id!=?3 LIMIT 1001
                ) SELECT id,depth FROM nodes ORDER BY depth ASC",
            )?;
            let mut rows = query.query(params![last, cid, first])?;
            let mut ids = Vec::new();
            while let Some(row) = rows.next()? {
                ensure!(
                    ids.len() < 1000 && row.get::<_, usize>(1)? == ids.len(),
                    "ambiguous turn span"
                );
                ids.push(row.get::<_, String>(0)?);
            }
            ensure!(
                ids.last().is_some_and(|value| value == first),
                "incomplete turn span"
            );
            ids.reverse();
            ids
        } else {
            history::ordered(self.db, &cid, &head)?
        };
        let ids = &ordered[ordered.len().saturating_sub(1000)..];
        let messages = self.visible_messages(&cid, &state, ids)?;
        if let Some((first, last)) = span {
            ensure!(
                messages.len() == ids.len()
                    && messages
                        .first()
                        .is_some_and(|row| row["node_id"] == first && row["role"] == "user")
                    && messages
                        .last()
                        .is_some_and(|row| row["node_id"] == last && row["role"] == "assistant"),
                "incomplete turn messages"
            );
        }
        entry["messages"] = Value::Array(messages);
        Ok(Some(entry))
    }

    fn header(&self, sid: &str) -> Result<Option<Transcript>> {
        let found = self.db.query_row(
            "SELECT b.runtime_chat_id AS id,c.title,c.created_at AS created,
                    max(c.updated_at,b.updated_at) AS updated,c.pinned,c.archived,
                    c.conversation_id,b.head_node_id,s.state_json
             FROM conversation c JOIN conversation_branch b ON b.conversation_id=c.conversation_id
             LEFT JOIN conversation_session_state s ON s.runtime_chat_id=b.runtime_chat_id AND s.branch_id=b.branch_id
             WHERE c.tombstoned_at IS NULL AND b.tombstoned_at IS NULL AND b.runtime_chat_id=?",
            [sid], |row| Ok((session_base(row)?,row.get::<_,String>("conversation_id")?,
                row.get::<_,String>("head_node_id")?,row.get::<_,Option<String>>("state_json")?)),
        ).optional()?;
        let Some((mut entry, cid, head, state)) = found else {
            return Ok(None);
        };
        let state: Value = serde_json::from_str(state.as_deref().unwrap_or("{}"))?;
        ensure!(state.is_object(), "invalid session state");
        project_fields(&mut entry, &state["project"], state.get("project_revision"));
        copy_keys(&state, &mut entry, &["model_route"]);
        if let Some(receipt) = state.get("last_run_receipt") {
            entry["last_run_receipt"] = super::receipts::sanitize(receipt);
        }
        Ok(Some(Transcript {
            entry,
            cid,
            head,
            state,
        }))
    }

    fn visible_messages(&self, cid: &str, state: &Value, ids: &[String]) -> Result<Vec<Value>> {
        let mut stmt = self.db.prepare_cached(&format!(
            "SELECT n.node_id,n.role,n.created_at,n.content_json,n.metadata_json,{DISPLAY},
            CASE WHEN n.role='assistant' AND json_extract(n.metadata_json,'$.run_id')!='' THEN
              (SELECT b.runtime_chat_id FROM conversation_turn t JOIN conversation_branch b ON t.branch_id=b.branch_id
               WHERE t.turn_id=n.turn_id AND t.assistant_node_id=n.node_id AND t.conversation_id=n.conversation_id
                 AND b.conversation_id=n.conversation_id AND t.run_id=json_extract(n.metadata_json,'$.run_id'))
            END AS run_owner
            FROM json_each(?) wanted CROSS JOIN conversation_node n ON n.node_id=wanted.value
            WHERE n.conversation_id=? ORDER BY wanted.key"
        ))?;
        let mut rows = stmt.query(params![serde_json::to_string(ids)?, cid])?;
        let mut messages = Vec::new();
        let mut runs = HashMap::new();
        while let Some(row) = rows.next()? {
            let id: String = row.get("node_id")?;
            let role: String = row.get("role")?;
            let metadata: Value = serde_json::from_str(&row.get::<_, String>("metadata_json")?)?;
            let is_peer = role == "user" && metadata["origin"]["kind"] == "peer";
            let mut display = None;
            let mut origin = None;
            let text = if is_peer {
                if let Ok(valid) = peer::origin(&metadata["origin"]) {
                    origin = Some(valid);
                    display = if metadata["peer_display"].is_object() {
                        let mut recorded = json!({});
                        for key in ["content", "display_name"] {
                            if let Some(value) = metadata["peer_display"][key].as_str() {
                                recorded[key] = value.into();
                            }
                        }
                        Some(recorded)
                    } else {
                        self.received_display(row)
                    };
                }
                display
                    .as_ref()
                    .and_then(|v| v["content"].as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Peer message")
                    .to_owned()
            } else {
                match self.display(row, &role)? {
                    Some((_, public)) => public,
                    None => content(row)?,
                }
            };
            let mut message =
                json!({"node_id":id,"role":role,"text":text,"ts":row.get::<_,f64>("created_at")?});
            copy_keys(
                &metadata,
                &mut message,
                &["ticket_id", "mood", "goal_event", "run_id"],
            );
            if role == "user" {
                super::attachments::metadata(&metadata, &mut message, true);
            }
            if let Some(valid) = origin {
                message["origin"] = valid;
                if let Some(value) = display {
                    message["peer_display"] = value;
                }
            } else if role == "user" && metadata["origin"]["kind"] == "goal" {
                copy_keys(&metadata, &mut message, &["origin"]);
            }
            let overlay = &state["message_annotations"][&id];
            if role == "assistant" {
                if let (Some(owner), Some(run)) = (
                    row.get::<_, Option<String>>("run_owner")?,
                    metadata["run_id"].as_str(),
                ) {
                    if !owner.is_empty()
                        && !run.is_empty()
                        && metadata.get("run_chat_id").is_none_or(|v| *v == owner)
                    {
                        copy_keys(&metadata, &mut message, &["run_chat_id"]);
                        runs.insert((owner, run.to_owned()), messages.len());
                    }
                }
                let effective = |key: &str| {
                    overlay.get(key).or_else(|| {
                        (overlay[format!("clear_{key}")] != true).then(|| &metadata[key])
                    })
                };
                if let Some(value) = effective("receipt")
                    .and_then(|raw| display::turn_receipt(raw, &metadata["run_id"]))
                {
                    message["receipt"] = value;
                }
                for key in ["steps", "provider_summaries", "text_segments"] {
                    let raw = if key == "steps" {
                        effective(key)
                    } else {
                        metadata.get(key)
                    };
                    if let Some(raw) = raw {
                        let entries = display::steps(raw, key);
                        if !entries.is_empty() {
                            message[key] = entries.into();
                        }
                    }
                }
                display::merge(&mut message);
            }
            messages.push(message);
        }
        ensure!(messages.len() == ids.len(), "incomplete visible history");
        self.attach_sent(&mut messages, runs);
        Ok(messages)
    }
}

struct Transcript {
    entry: Value,
    cid: String,
    head: String,
    state: Value,
}

#[test]
fn summaries_require_the_chat_and_branch_that_own_the_project() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    SessionStore::migrate_schema(&mut db)?;
    db.execute_batch(
        "INSERT INTO conversation(conversation_id,title,created_at,updated_at) VALUES('c','Test',1,1);
         INSERT INTO conversation_branch(branch_id,conversation_id,name,runtime_chat_id,created_at,updated_at)
         VALUES('a','c','First','chat-a',1,1),('b','c','Second','chat-b',1,1);",
    )?;
    let root = if cfg!(windows) { "/old" } else { r"D:\old" };
    let state = json!({"project":{"root":root}, "project_revision":7});
    for sid in ["chat-b", "chat-a"] {
        db.execute(
            "INSERT OR REPLACE INTO conversation_session_state(runtime_chat_id,branch_id,state_json,updated_at)
             VALUES(?,'b',?,1)", params![sid, state.to_string()],
        )?;
        let snapshot = Snapshot {
            db: &db,
            peer_path: std::path::Path::new(""),
            peers: Default::default(),
            fts: false,
        };
        let rows = snapshot.summaries()?;
        assert_eq!(rows.len(), 2);
        for row in rows {
            let id = row["id"].as_str().unwrap();
            let active = snapshot.header(id)?.unwrap().entry;
            let matches = sid == "chat-b" && sid == id;
            assert_eq!(row["project_rebind_required"] == true, matches);
            assert_eq!(row["project_revision"], if matches { 7 } else { 0 });
            for key in ["project", "project_revision", "project_rebind_required"] {
                assert_eq!(row.get(key), active.get(key));
            }
        }
    }
    Ok(())
}
