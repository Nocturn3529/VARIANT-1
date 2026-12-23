use super::{failure, field, invalid, number, object, text, Snapshot};
use anyhow::Result;
use rusqlite::{params, OptionalExtension, Row};
use serde_json::{json, Value};

pub(super) fn message(row: &Row<'_>) -> rusqlite::Result<Value> {
    let legacy = |name: &str, default: &str| {
        if row.as_ref().column_index(name).is_err() {
            Ok(default.to_string())
        } else {
            row.get::<_, String>(name)
        }
    };
    Ok(json!({
        "sequence": row.get::<_,i64>("sequence")?,
        "message_id": row.get::<_,String>("message_id")?,
        "exchange_id": row.get::<_,String>("exchange_id")?,
        "sender_peer_id": row.get::<_,String>("sender_peer_id")?,
        "target_peer_id": row.get::<_,String>("target_peer_id")?,
        "in_reply_to": row.get::<_,String>("in_reply_to")?,
        "content": row.get::<_,String>("content")?,
        "message_kind": legacy("message_kind","request")?,
        "delivery": row.get::<_,String>("delivery")?,
        "state": row.get::<_,String>("state")?,
        "delivery_ticket_id": row.get::<_,String>("delivery_ticket_id")?,
        "target_run_id": row.get::<_,String>("target_run_id")?,
        "request_id": row.get::<_,String>("request_id")?,
        "claim_adapter": row.get::<_,String>("claim_adapter")?,
        "claim_connection_id": legacy("claim_connection_id","")?,
        "claim_connection_epoch": row.get::<_,i64>("claim_connection_epoch")?,
        "claim_at": row.get::<_,Option<f64>>("claim_at")?.unwrap_or_default(),
        "evidence": object(&row.get::<_,String>("evidence_json")?),
        "error": row.get::<_,String>("error")?,
        "revision": row.get::<_,i64>("revision")?,
        "created_at": row.get::<_,f64>("created_at")?,
        "updated_at": row.get::<_,f64>("updated_at")?,
        "replied_at": row.get::<_,Option<f64>>("replied_at")?.unwrap_or_default(),
    }))
}

impl Snapshot<'_> {
    pub(super) fn for_peer(&self, peer: &str, id: &str) -> Result<Value> {
        let row = self
            .table("peer_message")
            .map(|db| {
                db.query_row(
                    "SELECT * FROM peer_message WHERE message_id=?",
                    [id],
                    message,
                )
                .optional()
            })
            .transpose()?
            .flatten()
            .ok_or_else(|| failure("peer_message_not_found", "peer message was not found"))?;
        if row["sender_peer_id"] != peer && row["target_peer_id"] != peer {
            return Err(failure(
                "peer_message_forbidden",
                "message does not belong to this peer",
            ));
        }
        Ok(row)
    }

    pub(super) fn by_request(&self, peer: &str, request: &str) -> Result<Option<Value>> {
        let Some(db) = self.table("peer_message") else {
            return Ok(None);
        };
        Ok(db
            .query_row(
                "SELECT * FROM peer_message WHERE sender_peer_id=? AND request_id=?",
                (peer, request),
                message,
            )
            .optional()?)
    }

    pub(super) fn inspect(&self, peer: &str, msg: &Value) -> Result<Value> {
        if !field(&msg["lookup_request_id"]).is_empty() {
            let mut row = self
                .by_request(peer, text(msg, "lookup_request_id")?)?
                .ok_or_else(|| failure("peer_request_not_found", "peer request was not found"))?;
            self.project(&mut row, false)?;
            return Ok(row);
        }
        let mut row = self.for_peer(peer, text(msg, "message_id")?)?;
        row["native_completion"] = self.project(&mut row, true)?;
        Ok(row)
    }

    pub(super) fn messages(&self, peer: &str, msg: &Value, other: Option<&str>) -> Result<Value> {
        let direction = field(&msg["direction"]);
        let direction = if direction.is_empty() {
            "incoming"
        } else {
            &direction
        };
        let scope = match (other, direction) {
            (Some(_), _) => "((sender_peer_id=?3 AND target_peer_id=?4) OR (sender_peer_id=?4 AND target_peer_id=?3))",
            (_, "incoming") => "target_peer_id=?3",
            (_, "outgoing") => "sender_peer_id=?3",
            (_, "all") => "(target_peer_id=?3 OR sender_peer_id=?3)",
            _ => return Err(invalid("Unknown inbox direction")),
        };
        let newest = other.is_none() && msg["newest"] == true;
        let after = number(&msg["after"], 0, i64::MAX)?;
        let limit = number(&msg["limit"], 50, 100)?.max(1) as usize;
        let before = if other.is_some() {
            0
        } else {
            number(&msg["before"], 0, i64::MAX)?
        };
        let mut rows = Vec::new();
        if let Some(db) = self.table("peer_message") {
            let order = if newest { "DESC" } else { "ASC" };
            let mut stmt = db.prepare(&format!(
                "SELECT * FROM peer_message WHERE sequence>?1 AND (?2=0 OR sequence<?2)
                AND {scope} ORDER BY sequence {order} LIMIT ?5"
            ))?;
            let page = stmt.query_map(
                params![after, before, peer, other, limit + usize::from(newest)],
                message,
            )?;
            rows = page.collect::<rusqlite::Result<_>>()?;
        }
        let more = rows.len() > limit;
        rows.truncate(limit);
        for row in &mut rows {
            self.project(row, false)?;
        }
        let revision = if let Some(db) = self.table("peer_clock") {
            db.query_row(
                "SELECT revision FROM peer_clock WHERE singleton=1",
                [],
                |r| r.get::<_, i64>(0),
            )?
        } else {
            0
        };
        let cursor = if newest { rows.first() } else { rows.last() }
            .and_then(|r| r["sequence"].as_i64())
            .unwrap_or(after);
        let mut page = json!({"peer_id":peer,"cursor":cursor,"revision":revision});
        if let Some(other) = other {
            page["other_peer_id"] = other.into();
        } else {
            page["direction"] = direction.into();
            if newest {
                page["has_more"] = more.into();
                page["next_before"] = if more {
                    rows[limit - 1]["sequence"].clone()
                } else {
                    Value::Null
                };
            }
        }
        page["messages"] = Value::Array(rows);
        Ok(page)
    }

    pub(super) fn project(&self, row: &mut Value, completion: bool) -> Result<Value> {
        let ticket = field(&row["delivery_ticket_id"]);
        let recipient = field(&row["target_peer_id"]);
        let Some(chat) = recipient.strip_prefix("chat:").filter(|s| !s.is_empty()) else {
            return Ok(Value::Null);
        };
        let Some(db) = self
            .table("astb_input_ticket")
            .filter(|_| !ticket.is_empty())
        else {
            return Ok(Value::Null);
        };
        let source = format!("peer:{}", field(&row["sender_peer_id"]));
        let client = format!("peer-message:{}", field(&row["message_id"]));
        let mut stmt = db.prepare_cached(
            "SELECT state,run_id,proof_json,error FROM astb_input_ticket
             WHERE ticket_id=? AND chat_id=? AND source=? AND client_id=?",
        )?;
        let Some((state, run, proof, error)) = stmt
            .query_row((&ticket, chat, &source, &client), |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    object(&r.get::<_, String>(2)?),
                    r.get::<_, String>(3)?,
                ))
            })
            .optional()?
        else {
            return Ok(Value::Null);
        };
        let next = match state.as_str() {
            "queued" | "selected" | "preparing" | "running" => "queued",
            "parked" if error == "turn_ok_before_input_delivery" => "queued",
            "parked" | "resume_queued" | "cancelled" => "parked",
            "transcript_committing" | "completed" => "observed",
            "rejected" => "failed",
            "transcript_failed" => "unknown",
            _ => return Ok(Value::Null),
        };
        let ended = matches!(
            state.as_str(),
            "completed" | "cancelled" | "rejected" | "transcript_failed"
        ) && row["evidence"]["ticket_state"] != state;
        if (row["state"] != next || ended)
            && row["state"] != "replied"
            && field(&row["evidence"]["native_wait_failure"]).is_empty()
        {
            row["state"] = next.into();
            row["target_run_id"] = run.into();
            row["evidence"]["ticket_state"] = state.clone().into();
            row["evidence"]["ticket_proof"] = proof.clone();
            row["evidence"]["receipt_semantics"] = if next == "observed" {
                "recipient_transcript_commit_started"
            } else {
                "recipient_input_pending"
            }
            .into();
            row["error"] = error.into();
        }
        if !completion || row["message_kind"] != "request" || state != "completed" {
            return Ok(Value::Null);
        }
        let Some(db) = self.table("astb_run_settlement") else {
            return Ok(Value::Null);
        };
        let (Some(run), Some(admission)) =
            (proof["run_id"].as_str(), proof["admission_id"].as_str())
        else {
            return Ok(Value::Null);
        };
        if run.is_empty() || admission.is_empty() {
            return Ok(Value::Null);
        }
        Ok(db
            .query_row(
                "SELECT receipt_json,final_reply,reply_truncated,sequence FROM astb_run_settlement
            WHERE chat_id=? AND run_id=? AND admission_id=? ORDER BY sequence DESC LIMIT 1",
                (chat, run, admission),
                |r| {
                    let receipt = object(&r.get::<_, String>(0)?);
                    Ok(json!({
                        "request_message_id":row["message_id"],"recipient_peer_id":recipient,
                        "run_id":run, "admission_id":admission,"status":receipt["status"],
                        "final_answer":r.get::<_,String>(1)?,"truncated":r.get::<_,bool>(2)?,
                        "basis":"native_turn_settlement","settlement_sequence":r.get::<_,i64>(3)?,
                        "independently_verified":false,
                    }))
                },
            )
            .optional()?
            .unwrap_or(Value::Null))
    }
}
