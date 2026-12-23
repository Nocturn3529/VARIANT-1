use super::{digest, now, validate, Ledger};
use anyhow::{ensure, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::BTreeSet;

pub struct CallPermit {
    instance: String,
    sid: String,
    run: String,
    admission: String,
    call: String,
    tool: String,
    fingerprint: String,
    execution: Option<String>,
}

impl Ledger {
    pub fn reserve_call(
        &self,
        sid: &str,
        run: &str,
        admission: &str,
        call_id: &str,
        tool: &str,
        args: &Value,
    ) -> Result<CallPermit> {
        self.reserve(sid, run, admission, call_id, tool, args, None)
    }

    #[expect(clippy::too_many_arguments)]
    pub fn reserve_cell(
        &self,
        sid: &str,
        run: &str,
        admission: &str,
        call_id: &str,
        tool: &str,
        args: &Value,
        execution_id: &str,
    ) -> Result<CallPermit> {
        validate(execution_id, 512)?;
        ensure!(execution_id != call_id, "outer_tool_call_conflict");
        self.reserve(sid, run, admission, call_id, tool, args, Some(execution_id))
    }

    #[expect(clippy::too_many_arguments)]
    fn reserve(
        &self,
        sid: &str,
        run: &str,
        admission: &str,
        call_id: &str,
        tool: &str,
        args: &Value,
        execution: Option<&str>,
    ) -> Result<CallPermit> {
        validate(call_id, 512)?;
        validate(tool, 512)?;
        ensure!(args.is_object(), "invalid tool arguments");
        let fingerprint = digest(json!({"operation":tool,"arguments":args}))?;
        self.transaction(true, |db| {
            self.owner(db, sid, run, admission, true)?;
            let prior = db.query_row(
                "SELECT call_id=?5 AND tool_name=?1 AND request_fingerprint=?2 FROM astb_outer_tool_call
                 WHERE chat_id=?3 AND run_id=?4 AND (call_id IN (?5,?6) OR
                 json_extract(outcome_json,'$.execution_id') IN (?5,?6))",
                params![tool, fingerprint, sid, run, call_id,execution],
                |r| r.get::<_, bool>(0),
            ).optional()?;
            if let Some(previous) = prior {
                ensure!(previous, "outer_tool_call_conflict");
                anyhow::bail!("outer_tool_call_already_dispatched");
            }
            let identity = json!({"execution_id":execution,"call_id":call_id,"tool":tool});
            db.execute(
                "INSERT INTO astb_outer_tool_call(chat_id,run_id,call_id,tool_name,request_fingerprint,state,created_at,updated_at,outcome_json)
                 VALUES(?1,?2,?3,?4,?5,'dispatched',?6,?6,?7)",
                params![sid, run, call_id, tool, fingerprint, now()?,identity.to_string()],
            )?;
            Ok(CallPermit {
                instance: self.instance.clone(),
                sid: sid.into(),
                run: run.into(),
                admission: admission.into(),
                call: call_id.into(),
                tool: tool.into(),
                fingerprint,
                execution: execution.map(str::to_owned),
            })
        })
    }

    pub fn finish_call(
        &self,
        permit: CallPermit,
        state: &str,
        status: &str,
        duration_ms: u64,
    ) -> Result<()> {
        ensure!(
            permit.instance == self.instance,
            "foreign outer tool permit"
        );
        ensure!(
            matches!(state, "succeeded" | "failed" | "unknown_effect"),
            "invalid outer tool state"
        );
        validate(status, 128)?;
        let summary = if state == "unknown_effect" {
            "Dispatch unconfirmed. Inspect the effect before retrying."
        } else {
            "The dispatch completed. Its output is omitted from this receipt."
        };
        let outcome = json!({"status":status,"duration_ms":duration_ms,
            "tool":permit.tool, "call_id":permit.call,"execution_id":permit.execution,"ok":state=="succeeded",
            "executed":true, "result":summary,"model_result":summary});
        self.transaction(true, |db| {
            self.owner(db, &permit.sid, &permit.run, &permit.admission, true)?;
            let updated = db.execute(
                "UPDATE astb_outer_tool_call SET state=?,outcome_json=?,updated_at=? WHERE chat_id=? AND run_id=?
                 AND call_id=? AND request_fingerprint=? AND state='dispatched'
                 AND json_extract(outcome_json,'$.execution_id') IS ? AND tool_name=?",
                params![state, outcome.to_string(), now()?, permit.sid, permit.run, permit.call, permit.fingerprint,permit.execution,permit.tool],
            )?;
            ensure!(updated == 1, "outer_tool_call_changed");
            Ok(())
        })
    }
}

pub(super) fn results(db: &Connection, sid: &str, run: &str, calls: &Value) -> Result<Value> {
    let ids: BTreeSet<String> = calls
        .as_array()
        .into_iter()
        .flatten()
        .take(256)
        .filter_map(Value::as_str)
        .map(|id| id.chars().take(512).collect())
        .collect();
    let mut output = Vec::new();
    let mut stmt = db.prepare_cached(
        "SELECT state,updated_at,json_object('status',json_extract(outcome_json,'$.status'),
           'duration_ms',json_extract(outcome_json,'$.duration_ms'))
         FROM astb_outer_tool_call WHERE chat_id=?1 AND run_id=?2 AND (call_id=?3 OR
           (json_extract(outcome_json,'$.execution_id')=?3 AND json_extract(outcome_json,'$.call_id')=call_id
            AND json_extract(outcome_json,'$.tool')=tool_name)) LIMIT 2"
    )?;
    for key in ids {
        let mut rows = stmt.query([sid, run, &key])?;
        if let Some(row) = rows.next()? {
            let state = row.get::<_, String>(0)?;
            let stamp = row.get::<_, f64>(1)?;
            let outcome: Value = serde_json::from_str(&row.get::<_, String>(2)?)?;
            ensure!(rows.next()?.is_none(), "ambiguous outer tool identity");
            output.push(json!({"call_id":key,"state":state,"updated_at":stamp,
                "status":outcome["status"].as_str().filter(|s|s.len()<=128),
                "duration_ms":outcome["duration_ms"].as_number()}));
        }
    }
    Ok(output.into())
}
