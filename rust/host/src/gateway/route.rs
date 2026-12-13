use super::{config, identifier, ingress, text, Admission, MessageId, RouteKey, State, Transport};
use crate::sessions::now;
use anyhow::{bail, ensure, Context, Result};
use futures_util::future::BoxFuture;
use rusqlite::{params, Connection, OptionalExtension};
use std::sync::{Arc, Weak};
use tokio::sync::Mutex;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ticket {
    pub route: RouteKey,
    pub session_id: String,
    pub user_id: String,
    pub message_id: String,
    pub ticket_id: String,
}

impl Ticket {
    pub fn validate(&self) -> Result<()> {
        self.route.validate()?;
        identifier(&self.session_id)?;
        identifier(&self.user_id)?;
        identifier(&self.message_id)?;
        let id = MessageId {
            adapter: self.route.adapter.clone(),
            conversation_id: self.route.conversation_id.clone(),
            message_id: self.message_id.clone(),
        };
        ensure!(id.ticket_id() == self.ticket_id, "invalid messaging ticket");
        Ok(())
    }
}

pub struct Turn {
    pub ticket: Ticket,
    pub text: String,
}

pub type Callback<T, R> = Arc<dyn Fn(T) -> BoxFuture<'static, Result<R>> + Send + Sync>;

#[derive(Clone)]
pub struct Router {
    pub create: Callback<RouteKey, String>,
    pub dispatch: Callback<Turn, String>,
    pub lookup: Callback<Ticket, Option<String>>,
}

enum Action {
    Create(RouteKey),
    Dispatch(Turn),
    Lookup(Ticket),
    Done(Admission),
}

fn required(db: &Connection, id: &MessageId) -> Result<ingress::Record> {
    ingress::load(db, id)?.context("unknown messaging admission")
}

fn transition(
    db: &Connection,
    id: &MessageId,
    prior: &str,
    next: &str,
    error: &str,
) -> Result<Admission> {
    ensure!(db.execute("UPDATE messaging_ingress SET status=?1,attempts=attempts+CASE WHEN ?1='routing' THEN 1 ELSE 0 END,
        error=?2,updated_at=?3 WHERE adapter=?4 AND conversation_id=?5 AND message_id=?6 AND status=?7",
        params![next,error,now()?,id.adapter,id.conversation_id,id.message_id,prior])?==1,
        "messaging admission already changed");
    Ok(required(db, id)?.admission)
}

fn prepare(state: &mut State, id: &MessageId, session: Option<&str>, lane: &str) -> Result<Action> {
    let mut cfg = config::load(&state.config)?;
    let record = required(&state.writer()?.db, id)?;
    let prior = record.admission.status.as_str();
    let fresh = match prior {
        "admitted" => true,
        "routing" | "reconciling" | "unknown" => false,
        "routed" | "rejected" => return Ok(Action::Done(record.admission)),
        _ => bail!("unsupported messaging status"),
    };
    ensure!(record.route.key() == lane, "messaging route changed");
    ensure!(
        record.payload["attachments"]
            .as_array()
            .is_some_and(Vec::is_empty),
        "messaging attachments unavailable"
    );
    ensure!(
        config::enabled(&cfg, &id.adapter),
        "messaging adapter is disabled"
    );
    if !config::allowed(&cfg, &record.payload) {
        state.increment("rejected");
        let status = if fresh { "rejected" } else { "unknown" };
        return state.writer()?.write(|db| {
            Ok(Action::Done(transition(
                db,
                id,
                prior,
                status,
                "message no longer authorized",
            )?))
        });
    }
    let bound = cfg["sessions"][lane].as_str();
    if bound.is_none() && !fresh {
        return state.writer()?.write(|db| {
            Ok(Action::Done(transition(
                db,
                id,
                prior,
                "unknown",
                "original session unavailable",
            )?))
        });
    }
    if bound.is_none() && session.is_none() {
        return Ok(Action::Create(record.route));
    }
    let selected = identifier(bound.or(session).context("missing session")?)?.to_owned();
    ensure!(
        session.is_none_or(|v| selected == v)
            && cfg["sessions"]
                .as_object()
                .unwrap()
                .iter()
                .all(|(key, sid)| key == lane || sid != &selected),
        "session is bound to a different route"
    );
    if bound.is_none() {
        cfg["sessions"][lane] = selected.clone().into();
        config::save(&state.config, &cfg)?;
    }
    let ticket = Ticket {
        route: record.route,
        session_id: selected,
        user_id: text(&record.payload, "user_id").to_owned(),
        message_id: id.message_id.clone(),
        ticket_id: id.ticket_id(),
    };
    let text = text(&record.payload, "text").to_owned();
    ensure!(!text.is_empty(), "empty message");
    state.writer()?.write(|db|{
        let saved=required(db,id)?;
        ensure!(saved.fingerprint==record.fingerprint && saved.payload==record.payload,"message changed before dispatch");
        let binding:Option<(String,String,String)>=db.query_row(
            "SELECT request_fingerprint,route_key,session_id FROM messaging_native_ticket WHERE ticket_id=?",
            [&ticket.ticket_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
        if let Some((fingerprint,key,session))=binding{
            ensure!(!fresh && fingerprint==record.fingerprint && key==lane && session==ticket.session_id,
                "inconsistent prior messaging ticket");
        } else {
            db.execute("INSERT INTO messaging_native_ticket(ticket_id,request_fingerprint,route_key,session_id)
                VALUES(?,?,?,?)",params![ticket.ticket_id,record.fingerprint,lane,ticket.session_id])?;
        }
        if fresh {
            transition(db,id,prior,"routing","")?;
            Ok(Action::Dispatch(Turn{ticket,text}))
        } else {
            transition(db,id,prior,"reconciling","")?;
            Ok(Action::Lookup(ticket))
        }
    })
}

fn finish(
    state: &mut State,
    id: &MessageId,
    fresh: bool,
    reply: Option<String>,
) -> Result<Admission> {
    let prior = if fresh { "routing" } else { "reconciling" };
    if reply.is_none() {
        state.increment("errors");
    }
    state.writer()?.write(|db|{
        let current=required(db,id)?;
        let pinned:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM messaging_native_ticket WHERE ticket_id=? AND
            request_fingerprint=? AND route_key=?)",params![id.ticket_id(),current.fingerprint,current.route.key()],|r|r.get(0))?;
        ensure!(pinned,"missing ticket proof");
        let Some(reply)=reply else {return transition(db,id,prior,"unknown","route outcome requires reconciliation")};
        ensure!(reply.len()<=16<<20,"reply exceeds gateway limit");
        let at=now()?;
        ensure!(db.execute("UPDATE messaging_ingress SET status='routed',reply=?,error='',updated_at=?
            WHERE adapter=? AND conversation_id=? AND message_id=? AND status=?",
            params![reply,at,id.adapter,id.conversation_id,id.message_id,prior])?==1,
            "stale messaging reply");
        if !reply.is_empty(){
            db.execute("INSERT INTO messaging_outbox(adapter,conversation_id,message_id,reply,status,created_at,updated_at)
                VALUES(?,?,?,?,'pending',?,?)",params![id.adapter,id.conversation_id,id.message_id,reply,at,at])?;
        }
        Ok(required(db,id)?.admission)
    })
}

impl Transport {
    pub async fn route(&self, proof: &[u8], id: &MessageId, router: &Router) -> Result<Admission> {
        self.owns(proof, id)?;
        let pending = id.clone();
        let (key, lane) = self
            .run(move |state, _| {
                let key = required(&state.writer()?.db, &pending)?.route.key();
                state.lanes.retain(|_, weak| weak.strong_count() > 0);
                let lane = state
                    .lanes
                    .get(&key)
                    .and_then(Weak::upgrade)
                    .unwrap_or_else(|| Arc::new(Mutex::new(())));
                state.lanes.insert(key.clone(), Arc::downgrade(&lane));
                Ok((key, lane))
            })
            .await?;
        let _lane = lane.lock().await;
        let mut session = None;
        let (fresh, reply) = loop {
            let pending = id.clone();
            let route = key.clone();
            let action = self
                .run(move |state, _| prepare(state, &pending, session.as_deref(), &route))
                .await?;
            match action {
                Action::Create(key) => session = Some((router.create)(key).await?),
                Action::Done(admission) => return Ok(admission),
                Action::Dispatch(turn) => break (true, (router.dispatch)(turn).await.ok()),
                Action::Lookup(ticket) => {
                    break (
                        false,
                        (router.lookup)(ticket)
                            .await
                            .ok()
                            .flatten()
                            .filter(|s| !s.is_empty()),
                    )
                }
            }
        };
        let pending = id.clone();
        self.run(move |state, _| finish(state, &pending, fresh, reply))
            .await
    }
}
