mod handoff;

use super::{events, records, store};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, TransactionBehavior};
use serde_json::{json, Value};

impl super::WorkService {
    pub fn rehearse_recovery(copy: &mut Connection) -> Result<Option<Value>> {
        ensure!(
            copy.path().is_none_or(str::is_empty),
            "expected a temporary work database"
        );
        let tx = copy.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut report = reconcile(&tx, crate::sessions::now()?)?;
        let review = handoff::counts(&tx)?;
        let (queued, automations) = tx.query_row(
            "SELECT count(*), count(*) FILTER (WHERE kind=?) FROM work_job
             WHERE status='queued' AND cancel_requested=0",
            [super::automations::KIND],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )?;
        ensure!(
            !tx.prepare("PRAGMA foreign_key_check")?.exists([])?,
            "invalid recovery references"
        );
        tx.rollback()?;
        let fields = report.as_object_mut().context("missing recovery report")?;
        fields.remove("ran_at");
        fields.insert("queued_jobs".into(), queued.into());
        fields.insert("queued_automations".into(), automations.into());
        if !review.is_empty() {
            fields.insert("host_review".into(), Value::Object(review));
            return Ok(Some(report));
        }
        Ok(fields
            .values()
            .any(|n| n.as_u64().is_some_and(|v| v > 0))
            .then_some(report))
    }
}

fn recover_job(db: &Connection, id: &str, sync: bool, at: f64) -> Result<bool> {
    let job = store::job(db, id)?;
    let policy = &job["retry_policy"];
    let leased = job["status"] == "leased";
    let remaining = job["attempt"].as_i64().context("invalid attempt")?
        < job["max_attempts"].as_i64().context("invalid attempts")?;
    let target = if !leased
        && matches!(
            job["kind"].as_str(),
            Some(
                super::automations::KIND
                    | super::WorkService::RUNTIME_INSTALL
                    | super::WorkService::PYTHON_INSTALL
            )
        ) {
        "unknown_effect"
    } else if job["cancel_requested"] == true {
        "cancelled"
    } else if leased {
        if remaining {
            "queued"
        } else {
            "failed"
        }
    } else if sync {
        "unknown_effect"
    } else {
        match policy["on_lease_expiry"].as_str() {
            Some("retry") if remaining => "queued",
            Some("fail") => "failed",
            _ => "unknown_effect",
        }
    };
    let delay = match &policy["base_delay_s"] {
        value if super::empty(value) => 0.0,
        Value::String(text) => text.trim().parse::<f64>()?,
        Value::Bool(true) => 1.0,
        v => v.as_f64().context("invalid retry delay")?,
    };
    ensure!(delay.is_finite(), "invalid retry delay");
    let reason = if leased {
        "job lease expired before handler start"
    } else {
        "job lease expired while handler was running"
    };
    ensure!(db.execute("UPDATE work_job SET status=?,available_at=?,lease_owner='',lease_expires_at=NULL,continuation=?,
        error=?,completed_at=?,revision=revision+1,updated_at=? WHERE job_id=? AND revision=?",
        params![target,at+delay.max(0.0),leased && target=="queued",reason,(target!="queued").then_some(at),at,id,job["revision"].as_i64()])?==1,
        "work recovery conflict");
    let name = if target == "queued" {
        "lease_recovered"
    } else {
        target
    };
    events::job_change(
        db,
        id,
        &format!("job.{name}"),
        &Value::Null,
        json!({"previous_status":job["status"],"reason":reason}),
    )?;
    Ok(target == "unknown_effect")
}

pub(super) fn reconcile(db: &Connection, at: f64) -> Result<Value> {
    let mut expired = db.prepare(&format!(
        "SELECT job_id,sync_handler FROM work_job WHERE status IN ('leased','running')
        AND lease_expires_at<=? AND {} ORDER BY lease_expires_at,job_id LIMIT 128",
        super::jobs::compatible(db)?
    ))?;
    let mut jobs = 0;
    let mut unknown = 0;
    loop {
        let batch = expired
            .query_map([at], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if batch.is_empty() {
            break;
        }
        for (id, sync) in batch {
            unknown += usize::from(recover_job(db, &id, sync, at)?);
            jobs += 1;
        }
    }
    let outbox=db.execute("UPDATE work_outbox SET status='pending',available_at=?,lease_owner='',lease_expires_at=NULL,
        last_error=CASE WHEN last_error='' THEN 'delivery lease expired' ELSE last_error END
        WHERE status='leased' AND lease_expires_at<=?",[at,at])?;
    let mut stale=db.prepare("SELECT operation_id,revision,scope_json FROM work_operation
        WHERE status IN ('planned','running') AND updated_at<? ORDER BY updated_at,operation_id LIMIT 128")?;
    let mut operations = 0;
    loop {
        let mut rows = stale.query([at - 86400.0])?;
        let mut batch = Vec::new();
        while let Some(row) = rows.next()? {
            batch.push((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                records::scope(row)?,
            ));
        }
        if batch.is_empty() {
            break;
        }
        for (id, revision, scope) in batch {
            let reason = "operation interrupted before a terminal receipt";
            ensure!(
                db.execute(
                    "UPDATE work_operation SET status='unknown_effect',revision=revision+1,error=?,
                updated_at=?,completed_at=? WHERE operation_id=? AND revision=?",
                    params![reason, at, at, id, revision]
                )? == 1,
                "work operation recovery conflict"
            );
            events::append(
                db,
                &json!({
                    "event_type":"operation.unknown_effect","aggregate_kind":"operation","aggregate_id":id,
                    "expected_aggregate_version":revision,"scope":scope,"payload":{"reason":reason}
                }),
            )?;
            operations += 1;
        }
    }
    Ok(json!({"recovered_jobs":jobs,"unknown_effect_jobs":unknown,
        "recovered_outbox_items":outbox,"recovered_operations":operations,"ran_at":at}))
}
