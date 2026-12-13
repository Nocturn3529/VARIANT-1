use super::super::{field, messages::message, text, Snapshot};
use anyhow::{Context, Result};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};

impl Snapshot<'_> {
    fn parked_resumable(&self, row: &Value, chat: &str) -> Result<bool> {
        let Some(db) = self.table("astb_input_ticket") else {
            return Ok(false);
        };
        Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM astb_input_ticket WHERE ticket_id=?1 AND ticket_id<>''
             AND chat_id=?2 AND source='peer:'||?3 AND client_id='peer-message:'||?4
             AND state NOT IN ('completed','cancelled','rejected','transcript_failed'))",
            (
                field(&row["delivery_ticket_id"]),
                chat,
                text(row, "sender_peer_id")?,
                text(row, "message_id")?,
            ),
            |r| r.get(0),
        )?)
    }

    fn incoming(&self, peer: &str, excluding: &str) -> Result<Option<Value>> {
        let db = self
            .table("peer_message")
            .context("missing peer messages")?;
        let has_kind: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('peer_message') WHERE name='message_kind')",
            [],
            |r| r.get(0),
        )?;
        let kind = if has_kind {
            " AND m.message_kind='request'"
        } else {
            ""
        };
        let ticket = if self.table("astb_input_ticket").is_some() {
            " OR EXISTS(SELECT 1 FROM astb_input_ticket AS t WHERE t.ticket_id=m.delivery_ticket_id
            AND 'chat:'||t.chat_id=m.target_peer_id AND t.source='peer:'||m.sender_peer_id
            AND t.client_id='peer-message:'||m.message_id AND t.state='queued')"
        } else {
            ""
        };
        let query = format!(
            "SELECT m.* FROM peer_message AS m WHERE m.target_peer_id=?1 AND m.message_id<>?2
             AND m.in_reply_to='' {kind} AND m.state IN ('persisted','queued','transport_written')
             AND (m.delivery_ticket_id='' {ticket}) ORDER BY m.sequence LIMIT 1"
        );
        let mut row = db
            .query_row(&query, (peer, excluding), message)
            .optional()?;
        if let Some(item) = &mut row {
            if !field(&item["delivery_ticket_id"]).is_empty() {
                self.project(item, false)?;
                if item["state"] != "queued" {
                    return Ok(None);
                }
            }
        }
        Ok(row)
    }

    pub(super) fn wait_status(&self, peer: &str, mut row: Value) -> Result<Value> {
        let db = self
            .table("peer_message")
            .context("missing peer messages")?;
        let completion = row
            .as_object_mut()
            .and_then(|obj| obj.remove("native_completion"));
        let id = text(&row, "message_id")?;
        let recipient = text(&row, "target_peer_id")?;
        let reply = db.query_row(
            "SELECT * FROM peer_message WHERE in_reply_to=?1 AND sender_peer_id=?2 AND target_peer_id=?3
             AND exchange_id=?4 AND sequence>?5 ORDER BY sequence LIMIT 1",
            (id, recipient, text(&row,"sender_peer_id")?, text(&row,"exchange_id")?, row["sequence"].as_i64()),
            message,
        ).optional()?;
        if let Some(reply) = reply {
            return Ok(json!({"status":"replied","message":row,"reply":reply}));
        }
        if let Some(done) = completion.filter(Value::is_object) {
            return Ok(json!({"status":"settled","message":row,"completion":done}));
        }
        if row["message_kind"] == "request" {
            let error = row["error"].as_str().filter(|s| !s.is_empty());
            if let Some(chat) = recipient.strip_prefix("chat:") {
                if row["state"] == "failed"
                    || row["state"] == "parked" && !self.parked_resumable(&row, chat)?
                    || !field(&row["evidence"]["native_wait_failure"]).is_empty()
                    || row["evidence"]["ticket_state"] == "transcript_failed"
                    || self.sessions.get_session_metadata(chat)?.is_none()
                {
                    return Ok(json!({"status":"unavailable","message":row,
                        "error":error.unwrap_or("Recipient work is unavailable. Inspect before continuing.")}));
                }
            } else if row["state"] == "failed" {
                return Ok(json!({"status":"failed","message":row,
                    "error":error.unwrap_or("The external peer reported failure.")}));
            }
        }
        if let Some(incoming) = self.incoming(peer, id)? {
            return Ok(json!({"status":"attention","message":row,"incoming":incoming}));
        }
        Ok(json!({"status":"pending","message":row}))
    }
}
