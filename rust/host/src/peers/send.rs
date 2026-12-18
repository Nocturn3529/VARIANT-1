use super::{
    failure, field, invalid,
    messages::message,
    store::{tick, Writer},
    text, Failure, PeerService, Snapshot,
};
use crate::sessions::now;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, TransactionBehavior};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use variant1_runtime::bridge::Cancellation;

enum Dispatch {
    Saved(Value),
    New(Entry),
}

fn attributed_to(row: &Value, sender: &Value) -> bool {
    row["sender_peer_id"] == sender["peer_id"]
        && row["evidence"]["sender_kind"] == "variant_chat"
        && row["evidence"]
            .get("sender_invocation")
            .is_none_or(|origin| {
                super::agent::valid_origin(origin) && origin["chat_id"] == sender["chat_id"]
            })
}

struct Entry {
    id: String,
    sender: String,
    target: String,
    request: String,
    reply: String,
    exchange: String,
    text: String,
    kind: String,
    evidence: Value,
}

impl Entry {
    fn insert(self, db: &Connection) -> Result<Value> {
        let time = now()?;
        let revision = tick(db)?;
        db.execute("INSERT INTO peer_message(message_id,exchange_id,sender_peer_id,target_peer_id,
            in_reply_to,content,delivery,state,request_id,evidence_json,revision,created_at,updated_at,message_kind)
            VALUES(?,?,?,?,?,?,'follow_up','persisted',?,?,?,?,?,?)",
            params![self.id,self.exchange,self.sender,self.target,self.reply,self.text,self.request,
                serde_json::to_string(&self.evidence)?,revision,time,time,self.kind])?;
        if !self.reply.is_empty() {
            let revision = tick(db)?;
            let changed = db.execute("UPDATE peer_message SET state='replied',replied_at=?,
                claim_adapter='',claim_connection_id='',claim_connection_epoch=0,claim_at=NULL,
                revision=?,updated_at=? WHERE message_id=? AND sender_peer_id=? AND target_peer_id=?",
                params![time,revision,time,self.reply,self.target,self.sender])?;
            ensure!(changed == 1, "reply ownership changed");
        }
        let revision = tick(db)?;
        let changed = db.execute(
            "UPDATE peer_message SET state='queued',revision=?,updated_at=? WHERE message_id=?",
            params![revision, now()?, self.id],
        )?;
        ensure!(changed == 1, "message was not queued");
        Ok(db.query_row(
            "SELECT * FROM peer_message WHERE message_id=?",
            [&self.id],
            message,
        )?)
    }
}

impl Snapshot<'_> {
    pub(super) fn deliver_mailbox(&self, source: &str, msg: &Value) -> Result<(Value, bool)> {
        ensure!(source.starts_with("grok:"), "invalid bridge sender");
        let db = self.db.context("peer writer unavailable")?;
        ensure!(!db.is_autocommit(), "peer admission requires a transaction");
        match self.prepare(source, msg, None, true)? {
            Dispatch::Saved(row) => Ok((row, false)),
            Dispatch::New(entry) => Ok((entry.insert(db)?, true)),
        }
    }

    fn prepare(
        &self,
        source: &str,
        msg: &Value,
        author: Option<&Value>,
        bridge: bool,
    ) -> Result<Dispatch> {
        let content = text(msg, "text")?;
        let reply = msg["type"] == "peers:reply";
        let key = text(msg, if reply { "message_id" } else { "peer_id" })?;
        let delivery = field(&msg["delivery"]);
        if !matches!(delivery.as_str(), "" | "follow_up" | "steer") {
            return Err(invalid("delivery must be follow_up or steer"));
        }
        let request = text(msg, "request_id")?;
        let in_reply_to = if reply {
            key.to_owned()
        } else {
            field(&msg["in_reply_to"])
        };
        let parent = if in_reply_to.is_empty() {
            None
        } else {
            Some(self.for_peer(source, &in_reply_to)?)
        };
        let target = if let Some(original) = &parent {
            if original["target_peer_id"] != source {
                return Err(failure(
                    "peer_reply_direction_invalid",
                    if reply {
                        "only the recipient can reply"
                    } else {
                        "reply target is not the current peer"
                    },
                ));
            }
            if !reply && original["sender_peer_id"] != key {
                return Err(failure(
                    "peer_reply_target_invalid",
                    "reply target does not match the exchange sender",
                ));
            }
            field(&original["sender_peer_id"])
        } else {
            key.to_owned()
        };
        let sender = self.get(source)?;
        let recipient = self.get(&target)?;
        if author.is_some()
            && (sender["kind"] != "variant_chat"
                || sender["peer_id"] != source
                || recipient["kind"] != "variant_chat"
                || recipient["peer_id"] != target
                || !target.starts_with("chat:")
                || parent
                    .as_ref()
                    .is_some_and(|row| !attributed_to(row, &recipient)))
        {
            return Err(failure(
                "peer_delivery_unavailable",
                "Agent messages require two native chat identities",
            ));
        }
        let prior = self.by_request(source, request)?;
        let kind = match &msg["message_kind"] {
            Value::Null => prior
                .as_ref()
                .and_then(|v| v["message_kind"].as_str())
                .unwrap_or(if reply { "result" } else { "request" }),
            Value::String(s) if matches!(s.as_str(), "request" | "notice" | "result") => s,
            _ => {
                return Err(failure(
                    "peer_message_kind_invalid",
                    "message_kind must be request, notice, or result",
                ))
            }
        };
        if content.chars().count() > 80_000 {
            return Err(failure(
                "peer_message_too_large",
                "peer message exceeds 80000 characters",
            ));
        }
        let mode = if reply {
            "follow_up"
        } else if !delivery.is_empty() {
            &delivery
        } else {
            prior
                .as_ref()
                .and_then(|v| v["delivery"].as_str())
                .unwrap_or(
                    if kind == "request" && recipient["kind"] == "variant_chat" {
                        "steer"
                    } else {
                        "follow_up"
                    },
                )
        };
        if kind != "request" && mode == "steer" {
            return Err(failure(
                "peer_message_delivery_invalid",
                "Only a request can steer work",
            ));
        }
        if author.is_some() && (kind == "request" || mode != "follow_up") {
            return Err(failure(
                "peer_delivery_unavailable",
                "Agent messages are limited to inbox notices and results",
            ));
        }
        let hash = format!(
            "{:x}",
            Sha256::digest(format!("{source}\0{request}").as_bytes())
        );
        let id = format!("peer_message_{}", &hash[..32]);
        let exchange = parent
            .as_ref()
            .and_then(|v| v["exchange_id"].as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&id)
            .to_owned();
        if let Some(row) = &prior {
            let original = row["evidence"].get("sender_invocation");
            if row["target_peer_id"] != target
                || row["content"] != content
                || row["message_kind"] != kind
                || row["delivery"] != mode
                || row["in_reply_to"] != in_reply_to
                || row["message_id"] != id
                || original.is_some() != author.is_some()
                || author.is_some()
                    && (!attributed_to(row, &sender) || row["exchange_id"] != exchange)
            {
                return Err(failure(
                    "peer_request_conflict",
                    "peer message identity conflicts with prior content",
                ));
            }
            return Ok(Dispatch::Saved(row.clone()));
        }
        let bridge_mailbox = bridge
            && source.starts_with("grok:")
            && sender["kind"] == "external_harness"
            && sender["adapter"] == "mcp-peer-bridge"
            && sender["status"] == "connected"
            && target.starts_with("grok:")
            && recipient["kind"] == "external_harness"
            && recipient["adapter"] == "mcp-peer-bridge"
            && target.strip_prefix("grok:") == recipient["external_session_id"].as_str();
        if kind == "request"
            || !bridge_mailbox
                && (recipient["kind"] != "variant_chat" || !target.starts_with("chat:"))
        {
            return Err(failure(
                "peer_delivery_unavailable",
                if bridge {
                    "The native peer bridge supports inbox notices and results only."
                } else {
                    "The native host supports inbox notices and results between native chats only"
                },
            ));
        }
        let mut evidence = json!({"sender_display_name":sender["display_name"],
            "target_display_name":recipient["display_name"],"sender_kind":sender["kind"]});
        if let Some(origin) = author {
            evidence["sender_invocation"] = origin.clone();
        }
        Ok(Dispatch::New(Entry {
            id,
            sender: source.to_owned(),
            target,
            request: request.to_owned(),
            reply: in_reply_to,
            exchange,
            text: content.to_owned(),
            kind: kind.to_owned(),
            evidence,
        }))
    }
}

impl PeerService {
    pub(super) fn send(&self, source: &str, msg: &Value, busy: &[String]) -> Result<Value> {
        self.persist(source, msg, busy, None).map(|(row, _)| row)
    }

    pub(super) fn persist(
        &self,
        source: &str,
        msg: &Value,
        busy: &[String],
        agent: Option<(&Value, &Cancellation)>,
    ) -> Result<(Value, bool)> {
        let author = agent.map(|(origin, _)| origin);
        let ready = || {
            if agent.is_some_and(|(_, cancel)| cancel.is_cancelled()) {
                Err(failure("cancelled", "Peer delivery cancelled"))
            } else {
                Ok(())
            }
        };
        ready()?;
        {
            let db = self.read_db()?;
            let view = Snapshot::new(db.as_ref(), &self.sessions, busy)?;
            if let Dispatch::Saved(row) = view.prepare(source, msg, author, false)? {
                return Ok((row, false));
            }
        }
        let mut writer = self
            .writer
            .lock()
            .map_err(|_| invalid("Peer writer unavailable"))?;
        ready()?;
        if writer.is_none() {
            *writer = Some(Writer::open(&self.database)?);
        }
        let db = &mut writer.as_mut().context("peer writer unavailable")?.db;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        ready()?;
        let view = Snapshot::new(Some(&tx), &self.sessions, busy)?;
        let result = match view.prepare(source, msg, author, false)? {
            Dispatch::Saved(row) => return Ok((row, false)),
            Dispatch::New(entry) => entry.insert(&tx)?,
        };
        ready()?;
        tx.commit().map_err(|_| Failure {
            code: "peer_request_failed",
            message: "Could not confirm peer commit".into(),
            commit_state: "unknown",
        })?;
        drop(writer);
        self.changed(&result);
        Ok((result, true))
    }
}
