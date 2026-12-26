use super::{correlation, id, rejected, validate, value, Ledger, Origins};
use anyhow::{anyhow, ensure, Result};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};

impl Origins {
    fn certifies_absence(&self, connection: &str, ticket: &str) -> bool {
        if self.open.len() != 1 || !self.open.contains(connection) {
            return false;
        }
        let Some((origin, key)) = ticket.split_once('.') else {
            return false;
        };
        (origin == connection || self.drained.iter().any(|item| item == origin))
            && key.len() == 36
            && key.bytes().enumerate().all(|(index, b)| match index {
                8 | 13 | 18 | 23 => b == b'-',
                _ => b.is_ascii_hexdigit(),
            })
    }
}

impl Ledger {
    pub fn open_origin(&self) -> Result<String> {
        let name = id("attach")?;
        let mut origins = self
            .origins
            .lock()
            .map_err(|_| anyhow!("origin registry unavailable"))?;
        ensure!(
            origins.open.insert(name.clone()),
            "duplicate attachment identity"
        );
        Ok(name)
    }

    pub fn retire_origin(&self, connection: &str) -> Result<()> {
        let mut origins = self
            .origins
            .lock()
            .map_err(|_| anyhow!("origin registry unavailable"))?;
        if origins.open.remove(connection) {
            if origins.drained.len() >= 256 {
                origins.drained.pop_front();
            }
            origins.drained.push_back(connection.to_owned());
        }
        Ok(())
    }

    pub(super) fn prior(
        &self,
        db: &Connection,
        sid: &str,
        msg: &Value,
        hash: &str,
        active: &Value,
    ) -> Result<Option<Value>> {
        let ticket = value(msg, "ticket_id");
        let known = db.query_row("SELECT chat_id=?1 AND submission_fingerprint=?2 FROM astb_input_ticket WHERE ticket_id=?3", [sid, hash, ticket], |row| row.get::<_, bool>(0)).optional()?;
        match known {
            None => Ok(None),
            Some(false) => Ok(Some(rejected(
                sid,
                msg,
                "chat:rejected",
                "submission_ticket_conflict",
            ))),
            Some(true) => {
                let mut response = correlation(sid, msg, "chat:execution");
                response["submission"] = self.observation(db, sid, ticket, active)?;
                Ok(Some(response))
            }
        }
    }

    fn observation(
        &self,
        db: &Connection,
        sid: &str,
        ticket: &str,
        active: &Value,
    ) -> Result<Value> {
        let mut out = json!({"ticket_id":ticket,"status":"unknown"});
        let mut statement = db.prepare_cached(
            "SELECT chat_id,state,delivery,error,run_id,initial_admission_id,proof_json
             FROM astb_input_ticket WHERE ticket_id=?",
        )?;
        let mut rows = statement.query([ticket])?;
        let Some(row) = rows.next()? else {
            let origins = self
                .origins
                .lock()
                .map_err(|_| anyhow!("origin registry unavailable"))?;
            if origins.certifies_absence(value(active, "connection_id"), ticket) {
                out["status"] = "absent".into();
            }
            return Ok(out);
        };
        if row.get::<_, String>("chat_id")? != sid {
            return Ok(out);
        }
        let state = row.get::<_, String>("state")?;
        let delivery = row.get::<_, String>("delivery")?;
        let proof: Value = serde_json::from_str(&row.get::<_, String>("proof_json")?)?;
        let (admission, run) = if delivery == "initial" {
            (
                row.get::<_, String>("initial_admission_id")?,
                row.get::<_, String>("run_id")?,
            )
        } else {
            let admission = value(&proof, "admission_id");
            let run = value(&proof, "run_id");
            if proof.get("chat_id").is_some_and(|v| v != sid)
                || proof.get("ticket_id").is_some_and(|v| v != ticket)
            {
                return Ok(out);
            }
            (admission.to_owned(), run.to_owned())
        };
        out["delivery"] = delivery.clone().into();
        out["ticket_state"] = state.clone().into();
        if row.get_ref("error")?.as_str()? == "input_saved_run_unconfirmed" {
            out["transcript_saved"] = true.into();
            out["reason"] = "input_saved_run_unconfirmed".into();
        }
        if !run.is_empty() {
            out["run_id"] = run.clone().into();
        }
        if !admission.is_empty() {
            out["admission_id"] = admission.clone().into();
        }
        if let Some(settlement) = super::terminal::settlement(db, sid, &run, &admission)? {
            out["status"] = "settled".into();
            out["settlement"] = settlement;
        } else if matches!(state.as_str(), "rejected" | "cancelled") {
            out["status"] = "rejected".into();
            let reason = row.get::<_, String>("error")?;
            if matches!(
                reason.as_str(),
                "cancelled_before_start" | "launch_failed" | "removed_by_user"
            ) {
                out["reason"] = reason.into();
            }
        } else if !admission.is_empty()
            && active["active_admission_id"] == admission
            && ((!run.is_empty() && active["active_run_id"] == run)
                || (run.is_empty() && active["ticket_id"] == ticket))
        {
            out["status"] = "admitted".into();
        } else if delivery != "initial"
            && matches!(
                state.as_str(),
                "queued" | "resume_queued" | "parked" | "selected" | "preparing"
            )
        {
            out["status"] = "queued".into();
        }
        Ok(out)
    }

    pub fn execution(&self, sid: &str, msg: &Value, active: &Value) -> Result<Value> {
        validate(sid, 256)?;
        ensure!(
            msg.get("session_id").is_none_or(|v| v == sid),
            "session_mismatch"
        );
        let request: String = value(msg, "request_id").chars().take(512).collect();
        ensure!(!request.is_empty(), "request_id_required");
        let run: String = value(msg, "run_id").chars().take(512).collect();
        let admission: String = value(msg, "admission_id").chars().take(512).collect();
        let live_run = value(active, "active_run_id");
        let live_admission = value(active, "active_admission_id");
        self.transaction(false, |db| {
            let mut out = json!({"type":"chat:execution","session_id":sid,"request_id":request,
                "observed_run_id":run,"observed_admission_id":admission,
                "active_run_id":live_run,"active_admission_id":live_admission,
                "busy":active["busy"]==true || !live_run.is_empty() || !live_admission.is_empty()});
            out["queue"] = super::queue::snapshot(db, sid)?;
            out["calls"] = super::calls::results(db, sid, &run, &msg["call_ids"])?;
            out["settlement"] =
                super::terminal::settlement(db, sid, &run, &admission)?.unwrap_or(Value::Null);
            let ticket = value(msg, "ticket_id");
            if !ticket.is_empty() && ticket.chars().count() <= 96 {
                out["ticket_id"] = ticket.into();
                out["submission"] = self.observation(db, sid, ticket, active)?;
            }
            Ok(out)
        })
    }
}
