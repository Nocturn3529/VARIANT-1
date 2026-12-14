use super::{failure, field, invalid, number, object, Snapshot};
use crate::sessions::now;
use anyhow::Result;
use rusqlite::{OptionalExtension, Row};
use serde_json::{json, Value};
use unicode_casefold::UnicodeCaseFold;

fn endpoint(row: &Row<'_>) -> rusqlite::Result<Value> {
    Ok(json!({
        "peer_id": row.get::<_,String>("peer_id")?,
        "kind": row.get::<_,String>("kind")?,
        "display_name": row.get::<_,String>("display_name")?,
        "chat_id": row.get::<_,String>("chat_id")?,
        "adapter": row.get::<_,String>("adapter")?,
        "external_session_id": row.get::<_,String>("external_session_id")?,
        "terminal_id": row.get::<_,String>("terminal_id")?,
        "process_id": row.get::<_,String>("process_id")?,
        "process_generation": row.get::<_,i64>("process_generation")?,
        "connection_epoch": row.get::<_,i64>("connection_epoch")?,
        "status": row.get::<_,String>("status")?,
        "capabilities": object(&row.get::<_,String>("capabilities_json")?),
        "metadata": object(&row.get::<_,String>("metadata_json")?),
        "revision": row.get::<_,i64>("revision")?,
        "created_at": row.get::<_,f64>("created_at")?,
        "updated_at": row.get::<_,f64>("updated_at")?,
    }))
}

pub(super) fn connection(row: &Row<'_>) -> rusqlite::Result<Value> {
    let status: String = row.get("status")?;
    Ok(json!({
        "connection_id":row.get::<_,String>("connection_id")?,
        "harness":row.get::<_,String>("harness")?,
        "native_session_id":row.get::<_,String>("native_session_id")?,
        "peer_id":row.get::<_,String>("peer_id")?,
        "process_id":row.get::<_,String>("process_id")?,
        "process_started_at":row.get::<_,f64>("process_started_at")?,
        "runtime_id":row.get::<_,String>("runtime_id")?,
        "runtime_pid":row.get::<_,String>("runtime_pid")?,
        "runtime_started_at":row.get::<_,f64>("runtime_started_at")?,
        "epoch":row.get::<_,i64>("epoch")?,
        "status":status,
        "last_seen":row.get::<_,f64>("last_seen")?,
        "lease_seconds":row.get::<_,f64>("lease_seconds")?,
        "metadata":object(&row.get::<_,String>("metadata_json")?),
        "revision":row.get::<_,i64>("revision")?,
        "created_at":row.get::<_,f64>("created_at")?,
        "updated_at":row.get::<_,f64>("updated_at")?,
        "closed_at":row.get::<_,Option<f64>>("closed_at")?.unwrap_or_default(),
        "delivery_owner":status=="active",
    }))
}

fn folded(value: &Value) -> String {
    field(value).case_fold().collect()
}

impl Snapshot<'_> {
    fn native(&self, session: Value) -> Result<Value> {
        let id = field(&session["id"]);
        let revision = if let Some(db) = self.table("astb_chat_runtime") {
            db.prepare_cached("SELECT version FROM astb_chat_runtime WHERE chat_id=?")?
                .query_row([&id], |r| r.get::<_, i64>(0))
                .optional()?
                .unwrap_or_default()
        } else {
            0
        };
        Ok(json!({
            "peer_id":format!("chat:{id}"),"kind":"variant_chat","display_name":session["title"].as_str().filter(|s| !s.is_empty()).unwrap_or("New chat"),
            "chat_id":id,"status":if self.busy.contains(&id) {"busy"} else {"idle"},
            "capabilities":{"live_ingress":false,"busy_message_queueing":false,"structured_replies":true,"closed_view_wake":false},
            "project":session["project"],"archived":session["archived"],"revision":revision,
        }))
    }

    fn connections(&self, peer: &str) -> Result<Vec<Value>> {
        let Some(db) = self.table("peer_connection") else {
            return Ok(vec![]);
        };
        let time = now()?;
        let mut stmt = db.prepare_cached(
            "SELECT * FROM peer_connection WHERE peer_id=?
            AND status IN ('active','conflicted') AND last_seen+lease_seconds>?
            ORDER BY updated_at DESC,connection_id LIMIT 100",
        )?;
        let mut rows = stmt
            .query_map((peer, time), connection)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if !rows.is_empty() {
            let mut stmt = db.prepare_cached("SELECT DISTINCT runtime_id FROM peer_connection
                WHERE peer_id=? AND status='conflicted' AND last_seen+lease_seconds>? ORDER BY runtime_id")?;
            let conflicts = stmt
                .query_map((peer, time), |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for row in &mut rows {
                row["conflict_runtime_ids"] = json!(conflicts);
            }
        }
        Ok(rows)
    }

    fn external(&self, mut item: Value) -> Result<Value> {
        let id = field(&item["peer_id"]);
        let leases = self.connections(&id)?;
        let first = leases
            .iter()
            .find(|c| c["delivery_owner"] == true)
            .or_else(|| leases.first());
        if id.starts_with("grok:") {
            let preferred = if let Some(db) = self.table("peer_delivery_preference") {
                db.prepare_cached("SELECT mode FROM peer_delivery_preference WHERE peer_id=?")?
                    .query_row([&id], |r| r.get::<_, String>(0))
                    .optional()?
            } else {
                None
            };
            let preferred = preferred
                .filter(|s| s == "agent_context_prompt")
                .unwrap_or_else(|| "inbox".into());
            let wake = first.is_some_and(|c| !field(&c["metadata"]["leader_socket"]).is_empty());
            let mode = if wake { &preferred } else { "inbox" };
            let live =
                mode == "agent_context_prompt" && first.is_some_and(|c| c["status"] == "active");
            item["preferred_delivery_mode"] = json!(preferred);
            item["delivery_mode"] = json!(mode);
            for (key, value) in [
                ("native_agent_origin", false),
                ("live_ingress", live),
                ("automatic_wake_available", wake),
            ] {
                item[key] = value.into();
                item["capabilities"][key] = value.into();
            }
            item["capabilities"]["busy_message_queueing"] = live.into();
        }
        let (active, conflicts): (Vec<_>, Vec<_>) =
            leases.into_iter().partition(|c| c["status"] == "active");
        if !conflicts.is_empty() {
            item["status"] = "conflicted".into();
        } else if !active.is_empty() {
            item["status"] = "connected".into();
        } else if item["adapter"] == "grok-acp-mcp" {
            item["status"] = "disconnected".into();
            item["capabilities"]["live_ingress"] = false.into();
        }
        item["active_connections"] = Value::Array(active);
        item["connection_conflicts"] = Value::Array(conflicts);
        Ok(item)
    }

    pub(super) fn get(&self, peer: &str) -> Result<Value> {
        if let Some(chat) = peer.strip_prefix("chat:").filter(|s| !s.is_empty()) {
            let session = self
                .sessions
                .get_session_metadata(chat)?
                .filter(|v| v["id"] == chat)
                .ok_or_else(|| failure("peer_not_found", format!("unknown native peer: {peer}")))?;
            return self.native(session);
        }
        if let Some(db) = self.table("peer_endpoint") {
            let entry = db
                .query_row(
                    "SELECT * FROM peer_endpoint WHERE peer_id=?",
                    [peer],
                    endpoint,
                )
                .optional()?;
            if let Some(entry) = entry {
                return self.external(entry);
            }
        }
        Err(failure("peer_not_found", format!("unknown peer: {peer}")))
    }

    pub(super) fn list(&self, msg: &Value, cap: i64) -> Result<Value> {
        let limit = number(&msg["limit"], 100, cap)?.max(1) as usize;
        let offset = number(&msg["offset"], 0, i32::MAX as i64)? as usize;
        let query = match msg.get("query") {
            None => String::new(),
            Some(Value::String(q)) => q.trim().case_fold().collect::<String>(),
            _ => return Err(invalid("query must be a nonempty string")),
        };
        let kind = field(&msg["kind"]);
        let status = field(&msg["status"]);
        let matches_query = |row: &Value| {
            query.is_empty()
                || ["display_name", "peer_id", "kind", "project"]
                    .iter()
                    .any(|k| folded(&row[*k]).contains(&query))
        };
        let mut rows = Vec::new();
        if matches!(kind.trim(), "" | "variant_chat") {
            for session in self.sessions.list_session_metadata()? {
                let item = self.native(session)?;
                if matches_query(&item) {
                    rows.push(item);
                }
            }
        }
        if matches!(kind.trim(), "" | "external_harness") {
            if let Some(db) = self.table("peer_endpoint") {
                let mut statement = db.prepare("SELECT * FROM peer_endpoint")?;
                for row in statement.query_map([], endpoint)? {
                    let item = row?;
                    if matches_query(&item) {
                        rows.push(item);
                    }
                }
            }
        }
        rows.sort_by_cached_key(|v| {
            (
                field(&v["kind"]),
                folded(&v["display_name"]),
                field(&v["peer_id"]),
            )
        });
        let mut skipped = 0;
        let mut items = Vec::new();
        let mut more = false;
        for mut item in rows {
            if item["kind"] == "external_harness" {
                if status.trim().is_empty() && skipped < offset {
                    skipped += 1;
                    continue;
                }
                item = self.external(item)?;
            }
            if !status.trim().is_empty() && item["status"] != status.trim() {
                continue;
            }
            if skipped < offset {
                skipped += 1;
            } else if items.len() < limit {
                items.push(item);
            } else {
                more = true;
                break;
            }
        }
        Ok(json!({"items":items,"has_more":more,"next_offset":more.then_some(offset+limit)}))
    }
}
