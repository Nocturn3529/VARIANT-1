use super::{budget, canonical, now, schema, validate, Ledger};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use variant1_runtime::display::text;

const RECEIPT_LIMIT: usize = 256 * 1024;
const REPLY_LIMIT: usize = 16_000;

fn check(sid: &str, run: &str, admission: &str, receipt: &Value) -> Result<()> {
    ensure!(
        receipt["run_id"] == run
            && receipt["settled"] == true
            && ["chat_id", "session_id"]
                .iter()
                .all(|key| receipt.get(*key).is_none_or(|v| v == sid))
            && receipt.get("admission_id").is_none_or(|v| v == admission),
        "invalid settlement identity"
    );
    Ok(())
}

pub(super) fn projected_reply(reply: &str) -> (String, bool) {
    let clean = text(&json!(reply), REPLY_LIMIT + 1, false);
    let trimmed = reply.trim_start();
    let mut chars = reply[..reply.len() - trimmed.len()]
        .chars()
        .chain(clean.chars())
        .chain(trimmed[trimmed.trim_end().len()..].chars());
    let reply: String = chars.by_ref().take(REPLY_LIMIT).collect();
    let truncated = chars.next().is_some();
    (reply, truncated)
}

pub(super) fn settlement(
    db: &Connection,
    sid: &str,
    run: &str,
    admission: &str,
) -> Result<Option<Value>> {
    if run.is_empty() || admission.is_empty() {
        return Ok(None);
    }
    let mut query = db.prepare_cached(
        "SELECT sequence,receipt_json,final_reply,reply_truncated,settled_at
         FROM astb_run_settlement WHERE chat_id=? AND run_id=? AND admission_id=?",
    )?;
    let mut rows = query.query([sid, run, admission])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let raw = row.get_ref(1)?.as_str()?;
    let reply = row.get_ref(2)?.as_str()?;
    ensure!(
        raw.len() <= RECEIPT_LIMIT && reply.chars().count() <= REPLY_LIMIT,
        "invalid settlement size"
    );
    let receipt: Value = serde_json::from_str(raw)?;
    check(sid, run, admission, &receipt)?;
    Ok(Some(
        json!({"sequence":row.get::<_,i64>(0)?,"chat_id":sid,"admission_id":admission,
        "run_id":run,"receipt":receipt,"final_reply":reply,"reply_truncated":row.get::<_,bool>(3)?,
        "settled_at":row.get::<_,f64>(4)?,"basis":"native_turn_settlement"}),
    ))
}

pub(super) fn uncertain(db: &Connection, sid: &str, run: &str) -> Result<()> {
    db.execute(
        "UPDATE astb_outer_tool_call SET state='unknown_effect',updated_at=?1,
         error='interrupted_after_dispatch',
         outcome_json=json_object('status','needs_reconciliation','tool',tool_name,'call_id',call_id,
            'execution_id',json_extract(outcome_json,'$.execution_id'),
            'ok',json('false'),'executed',json('true'),'durable_replay',json('true'),
            'result','Dispatch unconfirmed. Inspect the effect before retrying.',
            'model_result','Dispatch unconfirmed. Inspect the effect before retrying.')
         WHERE chat_id=?2 AND run_id=?3 AND state='dispatched'",
        params![now()?, sid, run],
    )?;
    Ok(())
}

fn quarantine(
    db: &Connection,
    sid: &str,
    run: &str,
    admission: &str,
    instance: &str,
) -> Result<()> {
    uncertain(db, sid, run)?;
    if db.query_row("SELECT EXISTS(SELECT 1 FROM astb_input_ticket WHERE chat_id=?1 AND run_id=?2
        AND json_extract(proof_json,'$.admission_id')=?3 AND json_extract(proof_json,'$.native_ledger')=?4
        AND state='running' AND transcript_committed_at IS NOT NULL)",[sid,run,admission,instance],|r| r.get::<_,bool>(0))? {
        budget::hold_unmeasured(db,sid,run)?;
    }
    db.execute(
        "UPDATE astb_input_ticket SET state=CASE WHEN transcript_committed_at IS NULL
         THEN 'transcript_failed' ELSE 'completed' END,completed_at=?1,updated_at=?1,error='interrupted_before_settlement'
         WHERE chat_id=?2 AND run_id=?3 AND json_extract(proof_json,'$.admission_id')=?4
         AND json_extract(proof_json,'$.native_ledger')=?5 AND state IN ('running','preparing')",
        params![now()?, sid, run, admission, instance],
    )?;
    Ok(())
}

impl Ledger {
    pub fn startup(&self) -> Result<()> {
        self.transaction(true, |db| {
            let mut query = db.prepare(
                "SELECT t.chat_id, t.run_id,json_extract(t.proof_json,'$.admission_id'),
                 json_extract(t.proof_json,'$.native_ledger') FROM astb_input_ticket t
                 JOIN astb_chat_runtime r ON r.chat_id=t.chat_id
                 WHERE r.lifecycle_state='active' AND COALESCE(r.tombstoned_at,0)=0
                 AND t.state IN ('running','preparing') AND json_extract(t.proof_json,'$.root')=1
                 AND json_extract(t.proof_json,'$.native_ledger')<>?",
            )?;
            let pending = query.query_map([&self.instance], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
            for (chat, run, admission, instance) in pending {
                quarantine(db, &chat, &run, &admission, &instance)?;
            }
            db.execute(
                "UPDATE astb_input_ticket SET state='parked',updated_at=?1,error='held_for_explicit_resume_after_process_restart'
                 WHERE state IN ('queued','resume_queued') AND delivery IN ('steer','follow_up')
                 AND selected_at IS NULL AND transcript_committed_at IS NULL AND completed_at IS NULL
                 AND run_id='' AND initial_admission_id='' AND source NOT GLOB 'peer:*'
                 AND source NOT GLOB 'goal:*' AND client_id NOT GLOB 'peer-message:*'
                 AND (json(proof_json)='{}' OR (json_extract(proof_json,'$.native_ledger')<>?2
                 AND json_type(proof_json,'$.queued_for')='text'
                 AND (SELECT count(*) FROM json_each(proof_json))=2))
                 AND chat_id IN (SELECT chat_id FROM astb_chat_runtime WHERE lifecycle_state='active'
                 AND COALESCE(tombstoned_at,0)=0 AND deletion_saga_state='' AND continuation_state<>'owner_tombstoned'
                 AND creation_saga_state NOT GLOB 'worker:*' AND creation_saga_state NOT GLOB 'child:*'
                 AND action_surface='trusted-local.v1' AND trust_profile='trusted-local.v1')",
                params![now()?, self.instance],
            )?;
            Ok(())
        })
    }

    pub fn interrupt(&self, sid: &str, run: &str, admission: &str) -> Result<()> {
        self.transaction(true, |db| {
            self.owner(db, sid, run, admission, false)?;
            quarantine(db, sid, run, admission, &self.instance)?;
            self.park_pending(db, sid, "interrupted_before_settlement")
        })
    }

    pub fn unconfirmed(
        &self,
        sid: &str,
        run: &str,
        admission: &str,
        receipt: &Value,
    ) -> Result<()> {
        check(sid, run, admission, receipt)?;
        self.transaction(true, |db| {
            self.owner(db, sid, run, admission, true)?;
            budget::charge(db, sid, run, receipt)?;
            quarantine(db, sid, run, admission, &self.instance)?;
            self.park_pending(db, sid, "interrupted_before_settlement")
        })
        .or_else(|_| self.interrupt(sid, run, admission))
    }

    pub fn settle(
        &self,
        sid: &str,
        run: &str,
        admission: &str,
        receipt: &Value,
        reply: &str,
    ) -> Result<Value> {
        self.settle_inner(sid, run, admission, receipt, reply, None)
    }

    pub(super) fn settle_inner(
        &self,
        sid: &str,
        run: &str,
        admission: &str,
        receipt: &Value,
        reply: &str,
        recovery: Option<&str>,
    ) -> Result<Value> {
        validate(run, 512)?;
        validate(admission, 512)?;
        check(sid, run, admission, receipt)?;
        let payload = canonical(receipt.clone())?;
        ensure!(
            payload.len() <= RECEIPT_LIMIT,
            "settlement receipt too large"
        );
        let (reply, truncated) = projected_reply(reply);
        let stamp = now()?;
        let settled = receipt["settled_at"]
            .as_f64()
            .filter(|s| s.is_finite() && *s > 0.)
            .unwrap_or(stamp);
        let confirmed = |db: &Connection| -> Result<Option<Value>> {
            schema::writable(db, sid)?;
            let prior = settlement(db, sid, run, admission)?;
            if let Some(record) = &prior {
                ensure!(
                    canonical(record["receipt"].clone())? == payload
                        && record["final_reply"] == reply
                        && record["reply_truncated"] == truncated,
                    "settlement_conflict"
                );
            }
            Ok(prior)
        };
        self.transaction(true, |db| {
            if let Some(prior) = confirmed(db)? {
                return Ok(prior);
            }
            if let Some(expected) = recovery {
                super::recovery::recheck(db, sid, expected)?;
            } else {
                self.owner(db, sid, run, admission, true)?;
            }
            ensure!(
                !db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM astb_input_ticket WHERE chat_id=?1 AND run_id=?2
                 AND state='preparing' AND json_extract(proof_json,'$.admission_id')=?3)",
                    [sid, run, admission],
                    |r| r.get::<_, bool>(0)
                )?,
                "uncommitted_input_ticket"
            );
            if receipt["status"]=="ok" {
                ensure!(!db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM astb_outer_tool_call WHERE chat_id=? AND run_id=?
                     AND state IN ('dispatched','unknown_effect'))",
                    [sid,run],|r|r.get::<_,bool>(0))?, "unconfirmed_tool_effect");
            }
            uncertain(db, sid, run)?;
            budget::charge(db,sid,run,receipt)?;
            db.execute(
                "INSERT INTO astb_run_settlement(chat_id,admission_id,run_id,receipt_json,final_reply,reply_truncated,settled_at)
                 VALUES(?,?,?,?,?,?,?)",
                params![sid, admission, run, payload, reply, truncated, settled],
            )?;
            db.execute(
                "UPDATE astb_input_ticket SET state='completed',completed_at=?1,updated_at=?1
                 WHERE chat_id=?2 AND run_id=?3 AND json_extract(proof_json,'$.admission_id')=?4
                 AND json_extract(proof_json,'$.native_ledger')=?5 AND state='running' AND transcript_committed_at IS NOT NULL",
                params![stamp, sid, run, admission, self.instance],
            )?;
            if recovery.is_none() {
                let reason = if receipt["status"] == "ok" { "turn_ok_before_input_delivery" } else { "turn_stopped_before_input_delivery" };
                self.park_pending(db, sid, reason)?;
            }
            settlement(db, sid, run, admission)?.context("missing settlement")
        }).or_else(|error| self.transaction(false, confirmed)?.ok_or(error))
    }
}
