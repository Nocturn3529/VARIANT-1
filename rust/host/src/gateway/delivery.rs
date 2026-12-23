use super::{config, identifier, ingress, MessageId, RouteKey, State, Transport};
use crate::sessions::{id as uuid, now};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct Delivery {
    issuer: String,
    pub id: MessageId,
    pub route: RouteKey,
    pub delivery_id: String,
    pub ticket_id: String,
    pub start: usize,
    pub end: usize,
    pub digest: String,
    pub text: String,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct Receipt {
    pub delivery_id: String,
    pub ticket_id: String,
    pub remote_id: String,
    pub confirmed_chars: usize,
    pub delivered: bool,
}

fn chunk(
    id: &MessageId,
    route: RouteKey,
    claim: String,
    issuer: String,
    reply: &str,
    start: usize,
) -> Result<Delivery> {
    let width = match id.adapter.as_str() {
        "telegram" => 4000,
        "discord" => 1900,
        _ => usize::MAX,
    };
    ensure!(
        reply.len() <= 16 << 20 && start <= reply.len(),
        "invalid outbox reply"
    );
    let text: String = reply.chars().skip(start).take(width).collect();
    ensure!(!text.is_empty(), "invalid outbox offset");
    Ok(Delivery {
        issuer,
        id: id.clone(),
        route,
        delivery_id: claim,
        ticket_id: id.ticket_id(),
        start,
        end: start + text.chars().count(),
        digest: format!("{:x}", Sha256::digest(text.as_bytes())),
        text,
    })
}

fn reserve(state: &mut State, adapter: &str, issuer: String) -> Result<Option<Delivery>> {
    let cfg = config::load(&state.config)?;
    if !config::enabled(&cfg, adapter) {
        return Ok(None);
    }
    state.writer()?.write(|db|{
        let at=now()?;
        let mut stmt=db.prepare_cached("SELECT o.conversation_id,o.message_id,o.reply,o.confirmed_chars
            FROM messaging_outbox o JOIN messaging_ingress i USING(adapter,conversation_id,message_id)
            WHERE o.adapter=? AND o.status='pending' AND o.available_at<=? AND i.status='routed' AND i.reply=o.reply
            AND o.last_error IN ('','not sent')
            ORDER BY o.created_at,o.conversation_id,o.message_id")?;
        let mut rows=stmt.query(params![adapter,at])?;
        while let Some(row)=rows.next()?{
            let id=MessageId{adapter:adapter.to_owned(),conversation_id:row.get(0)?,message_id:row.get(1)?};
            id.validate()?;
            let message=ingress::load(db,&id)?.context("outbox missing ingress")?;
            let key=message.route.key();
            let Some(session)=cfg["sessions"][&key].as_str() else {continue};
            let native:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM messaging_native_ticket WHERE ticket_id=?
                AND request_fingerprint=? AND route_key=? AND session_id=?)",
                params![id.ticket_id(),message.fingerprint,key,session],|r|r.get(0))?;
            if !native || !config::allowed(&cfg,&message.payload){continue;}
            let delivery=chunk(&id,message.route,uuid("delivery")?,issuer,row.get_ref(2)?.as_str()?,row.get(3)?)?;
            ensure!(db.execute("UPDATE messaging_outbox SET status='unknown_effect',updated_at=? WHERE
                adapter=? AND conversation_id=? AND message_id=? AND status='pending' AND confirmed_chars=?",
                params![at,id.adapter,id.conversation_id,id.message_id,delivery.start])?==1,"outbox claim changed");
            db.execute("INSERT INTO messaging_native_delivery(delivery_id,ticket_id,start_char,end_char,digest,status,updated_at)
                VALUES(?,?,?,?,?,'awaiting_proof',?)",params![delivery.delivery_id,delivery.ticket_id,delivery.start,delivery.end,delivery.digest,at])?;
            return Ok(Some(delivery));
        }
        Ok(None)
    })
}

fn verify(db: &Connection, delivery: &Delivery) -> Result<(bool, String)> {
    let id = &delivery.id;
    let record = ingress::load(db, id)?.context("outbox missing message")?;
    let (reply,status,previous):(String,String,String)=db.query_row(
        "SELECT o.reply,d.status,d.receipt FROM messaging_outbox o JOIN messaging_ingress i USING(adapter,conversation_id,message_id)
        JOIN messaging_native_delivery d ON d.ticket_id=? AND d.delivery_id=? AND d.digest=? AND d.start_char=? AND d.end_char=?
        WHERE o.adapter=? AND o.conversation_id=? AND o.message_id=? AND i.status='routed' AND i.reply=o.reply",
        params![id.ticket_id(),delivery.delivery_id,delivery.digest,delivery.start,delivery.end,id.adapter,id.conversation_id,id.message_id],
        |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
    let expected = chunk(
        id,
        record.route,
        delivery.delivery_id.clone(),
        delivery.issuer.clone(),
        &reply,
        delivery.start,
    )?;
    ensure!(
        *delivery == expected && matches!(status.as_str(), "awaiting_proof" | "confirmed"),
        "mismatched delivery receipt"
    );
    Ok((delivery.end == reply.chars().count(), previous))
}

fn confirm(state: &mut State, delivery: &Delivery, remote: &str) -> Result<Receipt> {
    let (receipt,fresh)=state.writer()?.write(|db|{
        let (done,previous)=verify(db,delivery)?;
        let id=&delivery.id;
        if previous.is_empty(){
            let at=now()?;
            ensure!(db.execute("UPDATE messaging_native_delivery SET status='confirmed',receipt=?,updated_at=?
                WHERE delivery_id=? AND status='awaiting_proof'",params![remote,at,delivery.delivery_id])?==1,"delivery not pending");
            ensure!(db.execute("UPDATE messaging_outbox SET status=?,confirmed_chars=?,last_error='',attempts=attempts+?,
                available_at=0,updated_at=? WHERE adapter=? AND conversation_id=? AND message_id=?
                AND status='unknown_effect' AND confirmed_chars=?",
                params![if done {"delivered"}else{"pending"},delivery.end,done,at,id.adapter,id.conversation_id,id.message_id,delivery.start])?==1,
                "outbox claim changed");
        }else{
            ensure!(previous==remote,"conflicting delivery proof");
        }
        Ok((Receipt{delivery_id:delivery.delivery_id.clone(),ticket_id:delivery.ticket_id.clone(),
            remote_id:remote.into(),confirmed_chars:delivery.end,delivered:done},previous.is_empty()))
    })?;
    if fresh && receipt.delivered {
        state.increment("replied");
    }
    Ok(receipt)
}

impl Transport {
    pub async fn next_delivery(&self, proof: &[u8]) -> Result<Option<Delivery>> {
        self.authenticate(proof)?;
        let issuer = self.binding.issuer.clone();
        self.run(move |state, adapter| reserve(state, adapter, issuer))
            .await
    }

    pub async fn confirm(
        &self,
        proof: &[u8],
        delivery: &Delivery,
        remote_id: &str,
    ) -> Result<Receipt> {
        self.owns(proof, &delivery.id)?;
        let remote = identifier(remote_id)?.to_owned();
        let delivery = delivery.clone();
        self.run(move |state, _| confirm(state, &delivery, &remote))
            .await
    }

    pub async fn release_unsent(&self, proof: &[u8], delivery: &Delivery) -> Result<()> {
        self.defer_unsent(proof, delivery, 0.).await
    }

    pub(super) async fn defer_unsent(
        &self,
        proof: &[u8],
        delivery: &Delivery,
        delay: f64,
    ) -> Result<()> {
        self.owns(proof, &delivery.id)?;
        ensure!(
            self.binding.issuer == delivery.issuer,
            "only the original sender can retract a claim"
        );
        let delivery = delivery.clone();
        self.run(move|state,_|state.writer()?.write(|db|{
            let (_,previous)=verify(db,&delivery)?;
            ensure!(previous.is_empty(),"confirmed delivery cannot be released");
            let id=&delivery.id;
            let attempts:u32=db.query_row("SELECT attempts FROM messaging_outbox WHERE adapter=? AND conversation_id=? AND message_id=?",
                id.parts(),|r|r.get(0))?;
            let at=now()?;
            let next=at+(0.5*(1u64<<attempts.min(7)) as f64).min(60.).max(delay);
            ensure!(db.execute("UPDATE messaging_native_delivery SET status='not_sent',updated_at=? WHERE
                delivery_id=? AND status='awaiting_proof'",params![at,delivery.delivery_id])?==1,"delivery not pending");
            ensure!(db.execute("UPDATE messaging_outbox SET status='pending',attempts=attempts+1,last_error='not sent',
                available_at=?,updated_at=? WHERE adapter=? AND conversation_id=? AND message_id=?
                AND status='unknown_effect' AND confirmed_chars=?",
                params![next,at,id.adapter,id.conversation_id,id.message_id,delivery.start])?==1,"outbox claim changed");
            Ok(())
        })).await
    }
}
