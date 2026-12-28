mod budget;
mod calls;
mod delivery;
mod observation;
mod pause;
mod queue;
mod recovery;
mod schema;
mod terminal;
mod tombstone;

pub use calls::CallPermit;
pub(super) use delivery::Delivery;
pub use pause::Pause;

use super::{id, now, trimmed};
use anyhow::{anyhow, ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashSet, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};
use variant1_kernel_supervisor::bridge::canonicalize;

#[derive(Default)]
struct Origins {
    open: HashSet<String>,
    drained: VecDeque<String>,
}

#[derive(Clone)]
pub struct Ledger {
    db: Arc<Mutex<Connection>>,
    origins: Arc<Mutex<Origins>>,
    instance: String,
}

fn value<'a>(item: &'a Value, name: &str) -> &'a str {
    item[name].as_str().unwrap_or_default()
}

fn validate(key: &str, width: usize) -> Result<()> {
    ensure!(
        !key.is_empty()
            && key == trimmed(key)
            && key.chars().count() <= width
            && !key.chars().any(char::is_control),
        "invalid ledger identifier"
    );
    Ok(())
}

fn canonical(mut payload: Value) -> Result<String> {
    canonicalize(&mut payload)?;
    Ok(serde_json::to_string(&payload)?)
}

fn digest(payload: Value) -> Result<String> {
    Ok(format!(
        "{:x}",
        Sha256::digest(canonical(payload)?.as_bytes())
    ))
}

pub fn fingerprint(msg: &Value) -> Result<String> {
    let mut payload = json!({});
    for key in [
        "text",
        "attachments",
        "references",
        "image",
        "resume",
        "delivery",
        "source",
    ] {
        if let Some(field) = msg.get(key) {
            payload[key] = field.clone();
        }
    }
    digest(payload)
}

fn ticket_id<'a>(sid: &str, msg: &'a Value) -> Result<&'a str> {
    validate(sid, 256)?;
    ensure!(
        msg.get("session_id").is_none_or(|v| v == sid),
        "session_mismatch"
    );
    let ticket = value(msg, "ticket_id");
    validate(ticket, 96).context("invalid_ticket_id")?;
    Ok(ticket)
}

fn correlation(sid: &str, msg: &Value, kind: &str) -> Value {
    let mut response = json!({"type":kind,"session_id":sid,"client_id":value(msg,"client_id")});
    if let Some(t) = msg["ticket_id"]
        .as_str()
        .filter(|s| s.chars().count() <= 96)
    {
        response["ticket_id"] = t.into();
    }
    if let Some(r) = msg["request_id"].as_str().filter(|v| !v.is_empty()) {
        response["request_id"] = trimmed(r).chars().take(512).collect::<String>().into();
    }
    response
}

fn rejected(sid: &str, msg: &Value, kind: &str, error: &str) -> Value {
    let mut row = correlation(sid, msg, kind);
    row["accepted"] = false.into();
    row["error"] = error.into();
    row
}

fn stale(msg: &Value, run: &str, admission: &str) -> bool {
    [("run_id", run), ("admission_id", admission)]
        .iter()
        .any(|(key, expected)| {
            msg.get(*key)
                .is_some_and(|arg| !arg.is_null() && arg != "" && arg != *expected)
        })
}

fn reserved(msg: &Value) -> bool {
    let source = trimmed(value(msg, "source"));
    source.starts_with("peer:")
        || source.starts_with("goal:")
        || trimmed(value(msg, "client_id")).starts_with("peer-message:")
}

impl Ledger {
    pub fn open(profile: &Path) -> Result<Self> {
        Ok(Self {
            db: Arc::new(Mutex::new(schema::open(profile)?)),
            origins: Arc::default(),
            instance: id("ledger")?,
        })
    }

    fn transaction<T>(
        &self,
        write: bool,
        body: impl FnOnce(&Connection) -> Result<T>,
    ) -> Result<T> {
        let mut db = self
            .db
            .lock()
            .map_err(|_| anyhow!("interactive ledger unavailable"))?;
        let tx = db.transaction_with_behavior(if write {
            TransactionBehavior::Immediate
        } else {
            TransactionBehavior::Deferred
        })?;
        let out = body(&tx)?;
        tx.commit()?;
        Ok(out)
    }

    fn proof(&self, sid: &str, ticket: &str, run: &str, admission: &str, root: bool) -> Value {
        json!({"chat_id":sid,"run_id":run,"admission_id":admission,
            "ticket_id":ticket,"native_ledger":self.instance,"root":root})
    }

    fn fresh(db: &Connection, sid: &str, run: &str, admission: &str) -> Result<()> {
        validate(run, 512)?;
        validate(admission, 512)?;
        let exists = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM astb_input_ticket WHERE chat_id=?1 AND
              (run_id=?2 OR initial_admission_id=?3 OR json_extract(proof_json,'$.admission_id')=?3 OR
              (state IN ('running','preparing') AND json_extract(proof_json,'$.native_ledger') IS NOT NULL AND json_extract(proof_json,'$.root')=1)))
              OR EXISTS(SELECT 1 FROM astb_run_settlement WHERE chat_id=?1 AND (run_id=?2 OR admission_id=?3))
              OR EXISTS(SELECT 1 FROM astb_budget_charge WHERE chat_id=?1 AND run_id=?2)
              OR EXISTS(SELECT 1 FROM astb_outer_tool_call WHERE chat_id=?1 AND run_id=?2)",
            params![sid, run, admission],
            |r| r.get::<_, bool>(0),
        )?;
        ensure!(!exists, "admission_conflict");
        Ok(())
    }

    fn owner(
        &self,
        db: &Connection,
        sid: &str,
        run: &str,
        admission: &str,
        committed: bool,
    ) -> Result<String> {
        schema::writable(db, sid)?;
        db.query_row(
            "SELECT ticket_id FROM astb_input_ticket WHERE chat_id=?1 AND run_id=?2
             AND json_extract(proof_json,'$.admission_id')=?3 AND json_extract(proof_json,'$.native_ledger')=?4
             AND json_extract(proof_json,'$.root')=1 AND state IN ('running','preparing')
             AND (?5=0 OR transcript_committed_at IS NOT NULL)",
            params![sid, run, admission, self.instance, committed],
            |r| r.get(0),
        )
        .optional()?
        .context("stale_run")
    }

    pub fn lookup(&self, sid: &str, msg: &Value, active: &Value) -> Result<Option<Value>> {
        ticket_id(sid, msg)?;
        if reserved(msg) {
            return Ok(Some(rejected(
                sid,
                msg,
                "chat:rejected",
                "invalid_submission_source",
            )));
        }
        let hash = fingerprint(msg)?;
        self.transaction(false, |db| self.prior(db, sid, msg, &hash, active))
    }

    pub fn admit(
        &self,
        sid: &str,
        msg: &Value,
        run: &str,
        admission: &str,
    ) -> Result<Option<Value>> {
        self.submit(sid, msg, run, admission, false)
    }

    pub fn admit_goal(
        &self,
        sid: &str,
        msg: &Value,
        run: &str,
        admission: &str,
    ) -> Result<Option<Value>> {
        ensure!(
            matches!(value(msg, "source"), "goal:submit" | "goal:continue")
                && !trimmed(value(msg, "client_id")).starts_with("peer-message:"),
            "invalid_goal_source"
        );
        self.submit(sid, msg, run, admission, true)
    }

    fn submit(
        &self,
        sid: &str,
        msg: &Value,
        run: &str,
        admission: &str,
        goal: bool,
    ) -> Result<Option<Value>> {
        let ticket = ticket_id(sid, msg)?;
        if !goal && reserved(msg) {
            return Ok(Some(rejected(
                sid,
                msg,
                "chat:rejected",
                "invalid_submission_source",
            )));
        }
        let hash = fingerprint(msg)?;
        self.transaction(true, |db| {
            if let Some(response) = self.prior(db, sid, msg, &hash, &Value::Null)? {
                return Ok(Some(response));
            }
            if stale(msg, "", "") {
                return Ok(Some(rejected(sid, msg, "chat:queue_rejected", "stale_run")));
            }
            Self::fresh(db, sid, run, admission)?;
            schema::ensure_runtime(db, sid)?;
            if let Some(code)=budget::blocked(db,sid) {
                let mut refusal = rejected(sid,msg,"chat:rejected",code);
                refusal["text"]=if code=="paused_budget_exhausted" {
                    "This chat is paused at its usage limit. Review the session budget before continuing."
                } else {
                    "The saved session budget is unavailable. Review it before continuing."
                }.into();
                return Ok(Some(refusal));
            }
            db.execute(
                "INSERT INTO astb_input_ticket(ticket_id,chat_id,delivery,text,state,submission_fingerprint,
                 initial_admission_id,run_id,proof_json,created_at,updated_at,selected_at)
                 VALUES(?1,?2,'initial','','running',?3,?4,?5,?6,?7,?7,?7)",
                params![ticket, sid, hash, admission, run, self.proof(sid, ticket, run, admission, true).to_string(), now()?],
            )?;
            Ok(None)
        })
    }

    pub fn committed(&self, sid: &str, ticket: &str, run: &str, admission: &str) -> Result<()> {
        self.transaction(true, |db| {
            self.owner(db, sid, run, admission, false)?;
            let count = db.execute(
                "UPDATE astb_input_ticket SET state='running',updated_at=?1,transcript_committed_at=?1,
                 proof_json=json_set(proof_json,'$.delivered_at',?1) WHERE chat_id=?2 AND ticket_id=?3 AND run_id=?4
                 AND json_extract(proof_json,'$.admission_id')=?5 AND json_extract(proof_json,'$.native_ledger')=?6
                 AND state IN ('running','preparing') AND transcript_committed_at IS NULL",
                params![now()?, sid, ticket, run, admission, self.instance],
            )?;
            ensure!(count == 1, "ticket_delivery_conflict");
            Ok(())
        })
    }

    pub fn reject(
        &self,
        sid: &str,
        ticket: &str,
        run: &str,
        admission: &str,
        reason: &str,
    ) -> Result<()> {
        self.transaction(true, |db| {
            let root = self.owner(db, sid, run, admission, false)?;
            let count = db.execute(
                "UPDATE astb_input_ticket SET state='rejected',error=?1,updated_at=?2,completed_at=?2
                 WHERE chat_id=?3 AND ticket_id=?4 AND run_id=?5 AND json_extract(proof_json,'$.admission_id')=?6
                 AND json_extract(proof_json,'$.native_ledger')=?7 AND state IN ('running','preparing')
                 AND transcript_committed_at IS NULL",
                params![reason.chars().take(512).collect::<String>(), now()?, sid, ticket, run, admission, self.instance],
            )?;
            ensure!(count == 1, "ticket_delivery_conflict");
            if root == ticket {
                self.park_pending(db, sid, "launch_failed")?;
            }
            Ok(())
        })
    }
}
