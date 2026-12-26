use super::{
    correlation, fingerprint, now, rejected, reserved, schema, stale, ticket_id, trimmed, validate,
    value, Ledger,
};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde_json::{json, Value};

fn item(row: &Row<'_>) -> Result<Value> {
    let proof: Value = serde_json::from_str(&row.get::<_, String>("proof_json")?)?;
    ensure!(proof.is_object(), "invalid ticket proof");
    let mut result = json!({"proof":proof});
    for key in [
        "ticket_id",
        "chat_id",
        "delivery",
        "text",
        "state",
        "client_id",
        "source",
        "attachment_id",
        "run_id",
        "error",
    ] {
        result[key] = row.get::<_, String>(key)?.into();
    }
    for key in [
        "created_at",
        "updated_at",
        "selected_at",
        "transcript_committed_at",
        "completed_at",
    ] {
        let stamp = row.get::<_, Option<f64>>(key)?.unwrap_or_default();
        ensure!(stamp.is_finite(), "invalid queue timestamp");
        result[key] = stamp.into();
    }
    Ok(result)
}

fn revision(db: &Connection, sid: &str) -> Result<u64> {
    Ok(db
        .query_row(
            "SELECT revision FROM astb_input_queue_revision WHERE chat_id=?",
            [sid],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_default())
}

pub(super) fn snapshot(db: &Connection, sid: &str) -> Result<Value> {
    validate(sid, 256)?;
    let mut statement = db.prepare_cached(
        "SELECT * FROM astb_input_ticket WHERE chat_id=? AND state IN ('queued','resume_queued','parked','selected','preparing')
         ORDER BY created_at,ticket_id",
    )?;
    let mut rows = statement.query([sid])?;
    let mut items = vec![];
    while let Some(row) = rows.next()? {
        items.push(item(row)?);
    }
    Ok(
        json!({"type":"chat:queue_snapshot","schema":"variant1.input-queue.v1","session_id":sid,
        "revision":revision(db,sid)?,"items":items}),
    )
}

fn selected(db: &Connection, sid: &str, ticket: &str, expected: u64) -> Result<String> {
    schema::writable(db, sid)?;
    ensure!(revision(db, sid)? == expected, "stale_queue_revision");
    db.query_row(
        "SELECT state FROM astb_input_ticket WHERE chat_id=? AND ticket_id=?",
        [sid, ticket],
        |row| row.get(0),
    )
    .optional()?
    .context("queue_ticket_not_found")
}

pub struct IdleQueues<'a> {
    _guard: std::sync::MutexGuard<'a, Connection>,
    pub revisions: Vec<u64>,
}

impl Ledger {
    // Keep remove/claim from racing the catalog write. The ledger revision advances
    // on every change to a non-initial ticket, including changes to its contents.
    pub fn with_catalog_queue<T>(
        &self,
        sid: &str,
        parked: Option<&Value>,
        apply: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        validate(sid, 256)?;
        let db = self.db.try_lock().ok().context("session_busy")?;
        let mut query = db.prepare_cached(
            "SELECT ticket_id,state FROM astb_input_ticket WHERE chat_id=?
             AND state IN ('queued','resume_queued','parked','selected','preparing')
             ORDER BY created_at,ticket_id",
        )?;
        let mut rows = query.query([sid])?;
        let mut tickets = Vec::new();
        while let Some(row) = rows.next()? {
            ensure!(row.get::<_, String>(1)? == "parked", "session_busy");
            tickets.push(row.get::<_, String>(0)?);
        }
        if let Some(expected) = parked {
            schema::writable(&db, sid)?;
            ensure!(
                !tickets.is_empty()
                    && expected == &json!({"revision":revision(&db, sid)?, "tickets":tickets}),
                "stale_queue_revision"
            );
        } else {
            ensure!(tickets.is_empty(), "stale_queue_revision");
        }
        drop(rows);
        drop(query);
        apply()
    }

    pub fn pending_input_count(&self) -> Result<usize> {
        let db = self.db.try_lock().ok().context("session busy")?;
        Ok(db.query_row(
            "SELECT count(*) FROM astb_input_ticket INDEXED BY idx_astb_input_queue
             WHERE state IN ('queued','resume_queued','parked','selected','preparing')",
            [],
            |row| row.get(0),
        )?)
    }

    pub fn idle_queues(&self, owners: &[String]) -> Result<IdleQueues<'_>> {
        let db = self.db.try_lock().ok().context("session busy")?;
        let mut revisions = Vec::with_capacity(owners.len());
        for sid in owners {
            validate(sid, 256)?;
            let pending: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM astb_input_ticket
                 WHERE chat_id=? AND state IN ('queued','resume_queued','parked','selected','preparing'))",
                [sid], |r| r.get(0),
            )?;
            ensure!(!pending, "session busy");
            revisions.push(revision(&db, sid)?);
        }
        Ok(IdleQueues {
            _guard: db,
            revisions,
        })
    }

    pub fn snapshot(&self, sid: &str) -> Result<Value> {
        self.transaction(false, |db| snapshot(db, sid))
    }

    pub fn enqueue(
        &self,
        sid: &str,
        msg: &Value,
        attachment_id: &str,
        active: &Value,
    ) -> Result<Value> {
        let ticket = ticket_id(sid, msg)?;
        if reserved(msg) {
            return Ok(rejected(
                sid,
                msg,
                "chat:queue_rejected",
                "invalid_submission_source",
            ));
        }
        let hash = fingerprint(msg)?;
        let run = value(active, "active_run_id");
        let admission = value(active, "active_admission_id");
        let reject = |error: &str| rejected(sid, msg, "chat:queue_rejected", error);
        self.transaction(true, |db| {
            if let Some(result) = self.prior(db, sid, msg, &hash, active)? {
                return Ok(result);
            }
            if stale(msg, run, admission) || admission.is_empty() || run.is_empty() {
                return Ok(reject("stale_run"));
            }
            if active["finalizing"] == true {
                return Ok(reject("active_turn_finalizing"));
            }
            let root = match self.owner(db, sid, run, admission, false) {
                Ok(ticket) => ticket,
                Err(err) if matches!(err.to_string().as_str(), "stale_run" | "chat_closing") => return Ok(reject(&err.to_string())),
                Err(err) => return Err(err),
            };
            if !value(active, "ticket_id").is_empty() && active["ticket_id"] != root {
                return Ok(reject("stale_run"));
            }
            let text = trimmed(value(msg, "text"));
            if text.is_empty() {
                return Ok(reject("active_input_empty"));
            }
            if text.len() > 8 * 1024 * 1024 {
                return Ok(reject("active_input_too_large"));
            }
            if ["attachments", "references"].iter().any(|key| !msg[*key].is_null() && !msg[*key].as_array().is_some_and(Vec::is_empty)) || (!msg["image"].is_null() && msg["image"] != "") {
                return Ok(reject("active_input_attachments_not_supported"));
            }
            let delivery = if trimmed(value(msg, "delivery")).eq_ignore_ascii_case("follow_up") { "follow_up" } else { "steer" };
            let proof = json!({"native_ledger":self.instance,"queued_for":admission});
            db.execute(
                "INSERT INTO astb_input_ticket(ticket_id,chat_id,delivery,text,state,client_id,source,attachment_id,
                 submission_fingerprint,proof_json,created_at,updated_at) VALUES(?1,?2,?3,?4,'queued',?5,?6,?7,?8,?9,?10,?10)",
                params![ticket, sid, delivery, text, value(msg, "client_id"), value(msg, "source"), attachment_id, hash, proof.to_string(), now()?],
            )?;
            let queue = snapshot(db, sid)?;
            let size = queue["items"].as_array().unwrap().iter().filter(|row| row["state"] == "queued").count();
            let mut response = correlation(sid, msg, "chat:queued");
            response["run_id"] = run.into();
            response["admission_id"] = admission.into();
            response["id"] = ticket.into();
            response["delivery"] = delivery.into();
            response["queue_size"] = size.into();
            response["queue"] = queue;
            Ok(response)
        })
    }

    pub fn remove(&self, sid: &str, ticket: &str, expected: u64) -> Result<Value> {
        self.transaction(true, |db| {
            let state = selected(db, sid, ticket, expected)?;
            ensure!(matches!(state.as_str(), "queued" | "resume_queued" | "parked"), "ticket_not_removable");
            db.execute(
                "UPDATE astb_input_ticket SET state='cancelled',completed_at=?1,updated_at=?1,error='removed_by_user'
                 WHERE chat_id=?2 AND ticket_id=?3",
                params![now()?, sid, ticket],
            )?;
            snapshot(db, sid)
        })
    }

    pub(super) fn park_pending(&self, db: &Connection, sid: &str, reason: &str) -> Result<()> {
        db.execute(
            "UPDATE astb_input_ticket SET state='parked',updated_at=?1,error=?2
             WHERE chat_id=?3 AND state='queued' AND json_extract(proof_json,'$.native_ledger')=?4",
            params![
                now()?,
                reason.chars().take(512).collect::<String>(),
                sid,
                self.instance
            ],
        )?;
        Ok(())
    }

    pub fn park(&self, sid: &str, reason: &str) -> Result<Value> {
        self.transaction(true, |db| {
            schema::writable(db, sid)?;
            self.park_pending(db, sid, reason)?;
            snapshot(db, sid)
        })
    }

    fn take(
        &self,
        db: &Connection,
        sid: &str,
        ticket: &str,
        run: &str,
        admission: &str,
        root: bool,
    ) -> Result<Value> {
        let proof = self.proof(sid, ticket, run, admission, root);
        let count = db.execute(
            "UPDATE astb_input_ticket SET state='preparing',run_id=?1,proof_json=?2,selected_at=?3,updated_at=?3,
             delivery=CASE WHEN ?4 THEN 'follow_up' ELSE delivery END,error=''
             WHERE chat_id=?5 AND ticket_id=?6 AND state IN ('queued','parked')
             AND delivery IN ('steer','follow_up') AND source NOT GLOB 'peer:*'
             AND client_id NOT GLOB 'peer-message:*' AND transcript_committed_at IS NULL
             AND run_id='' AND selected_at IS NULL AND completed_at IS NULL AND initial_admission_id=''
             AND (json(proof_json)='{}' OR (json_type(proof_json,'$.native_ledger')='text'
             AND json_type(proof_json,'$.queued_for')='text'
             AND (SELECT count(*) FROM json_each(proof_json))=2))",
            params![run, proof.to_string(), now()?, root, sid, ticket],
        )?;
        ensure!(count == 1, "ticket_not_available");
        let mut query =
            db.prepare_cached("SELECT * FROM astb_input_ticket WHERE chat_id=? AND ticket_id=?")?;
        let mut rows = query.query([sid, ticket])?;
        let mut row = item(rows.next()?.context("missing queued input")?)?;
        ensure!(
            !reserved(&row)
                && !trimmed(value(&row, "text")).is_empty()
                && value(&row, "text").len() <= 8 * 1024 * 1024,
            "invalid_queued_input"
        );
        row["id"] = ticket.into();
        row["session_id"] = sid.into();
        row["admission_id"] = admission.into();
        Ok(row)
    }

    pub fn parked_text(&self, sid: &str, ticket: &str, expected: u64) -> Result<String> {
        self.transaction(false, |db| {
            validate(ticket, 96)?;
            ensure!(
                selected(db, sid, ticket, expected)? == "parked",
                "ticket_not_parked"
            );
            let text = db.query_row(
                "SELECT text FROM astb_input_ticket WHERE chat_id=? AND ticket_id=?
                 AND length(CAST(text AS BLOB))<=8388608",
                [sid, ticket],
                |row| row.get(0),
            )?;
            Ok(text)
        })
    }

    pub fn continue_ticket(
        &self,
        sid: &str,
        ticket: &str,
        expected: u64,
        run: &str,
        admission: &str,
    ) -> Result<Value> {
        self.transaction(true, |db| {
            ensure!(
                selected(db, sid, ticket, expected)? == "parked",
                "ticket_not_parked"
            );
            Self::fresh(db, sid, run, admission)?;
            if let Some(code) = super::budget::blocked(db, sid) {
                anyhow::bail!(code);
            }
            self.take(db, sid, ticket, run, admission, true)
        })
    }

    pub fn claim(
        &self,
        sid: &str,
        delivery: &str,
        run: &str,
        admission: &str,
    ) -> Result<Option<Value>> {
        ensure!(
            matches!(delivery, "steer" | "follow_up"),
            "invalid_delivery"
        );
        self.transaction(true, |db| {
            self.owner(db, sid, run, admission, true)?;
            let key = db
                .query_row(
                    "SELECT ticket_id FROM astb_input_ticket WHERE chat_id=?1 AND state='queued' AND delivery=?2
                 AND json_extract(proof_json,'$.native_ledger')=?3 AND json_extract(proof_json,'$.queued_for')=?4
                 ORDER BY created_at,ticket_id LIMIT 1",
                    params![sid, delivery, self.instance, admission],
                    |r| r.get::<_, String>(0),
                )
                .optional()?;
            key.map(|ticket| self.take(db, sid, &ticket, run, admission, false)).transpose()
        })
    }
}
