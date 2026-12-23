use super::{grant::bot_id, STALE};
use crate::gateway::{
    config, ingress,
    links::{identity, stored},
    MessageId,
};
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{types::ValueRef, Connection, OptionalExtension, Row};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

#[derive(PartialEq)]
pub(super) struct History {
    pub owner: Option<String>,
    pub counts: Value,
    digest: [u8; 32],
}

#[derive(Default)]
struct Queue {
    digest: Sha256,
    bytes: usize,
    rows: u64,
    model: u64,
    reconcile: u64,
    pending: u64,
    uncertain: u64,
    held: u64,
}

impl Queue {
    fn finish(self, owner: Option<String>) -> History {
        History {
            owner,
            digest: self.digest.finalize().into(),
            counts: json!({
            "model_turns":self.model,"reconcile":self.reconcile,"queued_replies":self.pending,
            "unconfirmed_sends":self.uncertain,"held":self.held}),
        }
    }

    fn record(&mut self, kind: u8, row: &Row<'_>) -> Result<()> {
        self.rows += 1;
        ensure!(self.rows <= 1_000_000, STALE);
        self.digest.update([kind]);
        for i in 0..row.as_ref().column_count() {
            match row.get_ref(i)? {
                ValueRef::Integer(n) => {
                    self.digest.update([1]);
                    self.digest.update(n.to_be_bytes());
                }
                ValueRef::Real(n) if n.is_finite() => {
                    self.digest.update([2]);
                    self.digest.update(n.to_be_bytes());
                }
                ValueRef::Text(t) => {
                    self.bytes += t.len();
                    ensure!(self.bytes <= 64 << 20, STALE);
                    self.digest.update([3]);
                    self.digest.update(t.len().to_be_bytes());
                    self.digest.update(t);
                }
                _ => bail!(STALE),
            }
        }
        Ok(())
    }

    fn identity(&mut self, db: &Connection, name: &str) -> Result<()> {
        for sql in [
            "SELECT key,value_json,updated_at FROM messaging_adapter_state WHERE adapter=? ORDER BY key",
            "SELECT cursor,updated_at FROM messaging_adapter_cursor WHERE adapter=?"
        ] {
            let mut statement=db.prepare(sql)?;
            let mut rows=statement.query([name])?;
            while let Some(row)=rows.next()? {
                self.record(0,row)?;
            }
        }
        Ok(())
    }

    fn ticket(
        &mut self,
        db: &Connection,
        id: &MessageId,
        record: &ingress::Record,
        session: Option<&str>,
    ) -> Result<bool> {
        if !db.table_exists(None, "messaging_native_ticket")? {
            return Ok(false);
        }
        let mut stmt=db.prepare_cached("SELECT ticket_id,request_fingerprint,route_key,session_id FROM messaging_native_ticket WHERE ticket_id=?")?;
        let mut rows = stmt.query([id.ticket_id()])?;
        let Some(row) = rows.next()? else {
            return Ok(false);
        };
        self.record(3, row)?;
        ensure!(
            row.get_ref(1)?.as_str()? == record.fingerprint
                && row.get_ref(2)?.as_str()? == record.route.key()
                && Some(row.get_ref(3)?.as_str()?) == session,
            STALE
        );
        ensure!(rows.next()?.is_none(), STALE);
        Ok(true)
    }

    fn receipts(
        &mut self,
        db: &Connection,
        id: &MessageId,
        reply: &str,
        offset: usize,
    ) -> Result<(u32, bool)> {
        if !db.table_exists(None, "messaging_native_delivery")? {
            ensure!(offset == 0, STALE);
            return Ok((0, false));
        }
        let mut stmt = db.prepare_cached(
            "SELECT start_char,end_char,status,digest,receipt,delivery_id,updated_at
            FROM messaging_native_delivery WHERE ticket_id=? ORDER BY start_char,status='confirmed',delivery_id",
        )?;
        let mut rows = stmt.query([id.ticket_id()])?;
        let mut position = 0;
        let mut chars = reply.chars();
        let mut unsent = 0;
        let mut retry = false;
        let limit = if id.adapter == "telegram" { 4000 } else { 1900 };
        while let Some(row) = rows.next()? {
            self.record(4, row)?;
            let start: usize = row.get(0)?;
            let end: usize = row.get(1)?;
            let receipt = row.get_ref(4)?.as_str()?;
            let status = row.get_ref(2)?.as_str()?;
            ensure!(
                start == position && start < end && end - start <= limit,
                STALE
            );
            retry = status == "not_sent";
            let text: String = if retry {
                ensure!(receipt.is_empty(), STALE);
                unsent += 1;
                chars.clone().take(end - start).collect()
            } else {
                ensure!(
                    status == "confirmed" && !receipt.is_empty() && end <= offset,
                    STALE
                );
                position = end;
                chars.by_ref().take(end - start).collect()
            };
            self.bytes += text.len();
            ensure!(self.bytes <= 64 << 20, STALE);
            ensure!(
                text.chars().count() == end - start
                    && row.get_ref(3)?.as_str()?
                        == format!("{:x}", Sha256::digest(text.as_bytes())),
                STALE
            );
        }
        ensure!(position == offset, STALE);
        Ok((unsent, retry))
    }

    fn inbound(&mut self, db: &Connection, cfg: &Value, name: &str) -> Result<()> {
        let mut stmt=db.prepare("SELECT conversation_id,message_id,status,request_fingerprint,payload_json,reply,error,attempts,created_at,updated_at
            FROM messaging_ingress WHERE adapter=? AND status NOT IN ('rejected','routed') ORDER BY conversation_id,message_id")?;
        let mut rows = stmt.query([name])?;
        while let Some(row) = rows.next()? {
            self.record(1, row)?;
            let id = MessageId {
                adapter: name.into(),
                conversation_id: row.get(0)?,
                message_id: row.get(1)?,
            };
            id.validate()?;
            let message = ingress::load(db, &id)?.context(STALE)?;
            let session = cfg["sessions"][message.route.key()].as_str();
            let ticket = self.ticket(db, &id, &message, session)?;
            let sent:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM messaging_outbox WHERE adapter=? AND conversation_id=? AND message_id=?)",
                id.parts(),|r|r.get(0))?;
            ensure!(!sent && row.get_ref(5)?.as_str()?.is_empty(), STALE);
            ensure!(self.receipts(db, &id, "", 0)? == (0, false), STALE);
            let allowed = config::allowed(cfg, &message.payload);
            match message.admission.status.as_str() {
                "admitted" => {
                    ensure!(!ticket && message.admission.attempts == 0, STALE);
                    if allowed {
                        self.model += 1
                    } else {
                        self.held += 1
                    }
                }
                "routing" | "reconciling" | "unknown" => {
                    if allowed && session.is_some() {
                        self.reconcile += 1
                    } else {
                        self.held += 1
                    }
                }
                _ => bail!(STALE),
            }
        }
        Ok(())
    }

    fn outbound(&mut self, db: &Connection, cfg: &Value, name: &str) -> Result<()> {
        let mut stmt=db.prepare("SELECT conversation_id,message_id,status,reply,confirmed_chars,last_error,available_at,attempts,created_at,updated_at
            FROM messaging_outbox WHERE adapter=? AND status!='delivered' ORDER BY conversation_id,message_id")?;
        let mut rows = stmt.query([name])?;
        while let Some(row) = rows.next()? {
            self.record(2, row)?;
            match row.get_ref(2)?.as_str()? {
                "unknown_effect" => {
                    self.uncertain += 1;
                    continue;
                }
                "pending" => (),
                _ => bail!(STALE),
            }
            let id = MessageId {
                adapter: name.into(),
                conversation_id: row.get(0)?,
                message_id: row.get(1)?,
            };
            id.validate()?;
            let message = ingress::load(db, &id)?.context(STALE)?;
            let reply = row.get_ref(3)?.as_str()?;
            let offset: usize = row.get(4)?;
            let stored_reply=db.query_row("SELECT reply FROM messaging_ingress WHERE adapter=? AND conversation_id=? AND message_id=?",
                id.parts(),|r| r.get::<_,String>(0)).optional()?;
            ensure!(
                message.admission.status == "routed"
                    && stored_reply.as_deref() == Some(reply)
                    && reply.len() <= 16 << 20
                    && offset < reply.chars().count(),
                STALE
            );
            self.digest.update(message.fingerprint.as_bytes());
            let session = cfg["sessions"][message.route.key()].as_str();
            if !self.ticket(db, &id, &message, session)?
                || !matches!(row.get_ref(5)?.as_str()?, "" | "not sent")
                || !config::allowed(cfg, &message.payload)
            {
                self.held += 1;
                continue;
            }
            let prior = (
                row.get::<_, u32>(7)?,
                row.get_ref(5)?.as_str()? == "not sent",
            );
            ensure!(self.receipts(db, &id, reply, offset)? == prior, STALE);
            self.pending += 1;
        }
        Ok(())
    }
}

impl History {
    pub fn read(db: Option<&Connection>, cfg: &Value, name: &str) -> Result<Self> {
        let mut queue = Queue::default();
        let Some(db) = db else {
            identity::unbound(cfg, name)?;
            return Ok(queue.finish(None));
        };
        let owner = stored(db, name, "bot_user_id")?;
        if owner.is_null() {
            identity::unbound(cfg, name)?;
            identity::unused(db, name, None, false)?;
            if db.table_exists(None, "messaging_native_delivery")? {
                let orphan: bool = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM messaging_native_delivery d WHERE NOT EXISTS
                    (SELECT 1 FROM messaging_native_ticket t WHERE t.ticket_id=d.ticket_id))",
                    [],
                    |row| row.get(0),
                )?;
                ensure!(!orphan, STALE);
            }
            return Ok(queue.finish(None));
        }
        let owner = owner.as_str().context(STALE)?;
        ensure!(bot_id(name, owner), STALE);
        queue.identity(db, name)?;
        queue.inbound(db, cfg, name)?;
        queue.outbound(db, cfg, name)?;
        Ok(queue.finish(Some(owner.to_owned())))
    }
}
