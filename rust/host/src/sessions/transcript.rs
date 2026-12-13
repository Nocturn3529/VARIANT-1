use super::project::stored as project;
use super::projection::DISPLAY;
use super::Snapshot;
use super::{display, history};
use anyhow::{ensure, Result};
use rusqlite::{params, OptionalExtension, Row};
use serde_json::{json, Value};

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
    Ok(value["text"]
        .as_str()
        .or_else(|| value["content"].as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| encoded.to_owned()))
}

impl Snapshot<'_> {
    pub(super) fn summaries(&self) -> Result<Vec<Value>> {
        let mut stmt = self.db.prepare(
            "WITH RECURSIVE targets(id,cid,head,title,created,updated,pinned,archived) AS (
                SELECT b.runtime_chat_id,c.conversation_id,b.head_node_id,c.title,c.created_at,
                       max(c.updated_at,b.updated_at),c.pinned,c.archived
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
            SELECT t.*,coalesce(counts.total,0) AS total,
                CASE WHEN json_valid(s.state_json) THEN s.state_json -> '$.project' END AS project,
                CASE WHEN json_valid(s.state_json) THEN json_extract(s.state_json,'$.project_revision') END AS revision
            FROM targets t LEFT JOIN counts ON counts.id=t.id
            LEFT JOIN conversation_session_state s ON s.runtime_chat_id=t.id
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
            summary["project"] = project(&binding.unwrap_or(Value::Null));
            summary["project_revision"] =
                row.get::<_, Option<i64>>("revision")?.unwrap_or(0).into();
            summary["message_count"] = row.get::<_, i64>("total")?.into();
            list.push(summary);
        }
        Ok(list)
    }

    pub(super) fn session(&self, sid: &str) -> Result<Option<Value>> {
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
        entry["project"] = project(&state["project"]);
        entry["project_revision"] = state["project_revision"]
            .as_i64()
            .unwrap_or_default()
            .into();
        copy_keys(&state, &mut entry, &["model_route"]);
        if let Some(receipt) = state.get("last_run_receipt") {
            entry["last_run_receipt"] = super::receipts::sanitize(receipt);
        }
        let ordered = history::ordered(self.db, &cid, &head)?;
        let ids = &ordered[ordered.len().saturating_sub(1000)..];
        let mut stmt = self.db.prepare(&format!(
            "SELECT n.node_id,n.role,n.created_at,n.content_json,n.metadata_json,{DISPLAY}
            FROM json_each(?) wanted CROSS JOIN conversation_node n ON n.node_id=wanted.value
            WHERE n.conversation_id=? ORDER BY wanted.key"
        ))?;
        let mut rows = stmt.query(params![serde_json::to_string(ids)?, cid])?;
        let mut messages = Vec::new();
        while let Some(row) = rows.next()? {
            let id: String = row.get("node_id")?;
            let role: String = row.get("role")?;
            let text = match self.display(row, &role)? {
                Some((_, public)) => public,
                None => content(row)?,
            };
            let mut message =
                json!({"node_id":id,"role":role,"text":text,"ts":row.get::<_,f64>("created_at")?});
            let metadata: Value = serde_json::from_str(&row.get::<_, String>("metadata_json")?)?;
            copy_keys(
                &metadata,
                &mut message,
                &[
                    "ticket_id",
                    "attachments",
                    "references",
                    "mood",
                    "steps",
                    "receipt",
                    "origin",
                    "goal_event",
                    "run_id",
                    "run_chat_id",
                    "provider_summaries",
                    "text_segments",
                ],
            );
            if role == "user" && metadata["origin"]["kind"] == "peer" {
                copy_keys(&metadata, &mut message, &["peer_display"]);
            }
            let overlay = &state["message_annotations"][&id];
            for key in ["steps", "receipt"] {
                if let Some(value) = overlay.get(key) {
                    message[key] = value.clone();
                } else if overlay[format!("clear_{key}")] == true {
                    if let Some(object) = message.as_object_mut() {
                        object.remove(key);
                    }
                }
            }
            if role == "assistant" {
                display::merge(&mut message);
            }
            messages.push(message);
        }
        entry["messages"] = Value::Array(messages);
        Ok(Some(entry))
    }
}
