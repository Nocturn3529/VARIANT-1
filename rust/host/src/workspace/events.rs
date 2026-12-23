use super::records;
use super::store::{self, encode, field, fingerprint, object};
use crate::sessions::{id, now};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection};
use serde_json::{json, Value};

fn revision(value: &Value) -> Result<Option<i64>> {
    if value.is_null() {
        return Ok(None);
    }
    Ok(Some(value.as_i64().context("invalid work version")?))
}

pub(super) fn append(db: &Connection, event: &Value) -> Result<Value> {
    let kind = field(event, "aggregate_kind", 100, true)?;
    let aggregate = field(event, "aggregate_id", 512, true)?;
    let event_type = field(event, "event_type", 240, true)?;
    let expected = revision(&event["expected_aggregate_version"])?;
    let specified = revision(&event["aggregate_version"])?;
    let idem = field(event, "idempotency_key", 512, false)?;
    let correlation = field(event, "correlation_id", 512, false)?;
    let causation = field(event, "causation_id", 512, false)?;
    let payload_ref = field(event, "payload_ref", 2000, false)?;
    let scope = records::normalized_scope(&event["scope"])?;
    let (actor, actor_id) = if event["actor"].is_null() {
        ("system", "variant1")
    } else {
        (
            field(&event["actor"], "kind", 100, true)?,
            field(&event["actor"], "id", 512, true)?,
        )
    };
    let payload = object(&event["payload"])?;
    let event_digest = |version: i64| {
        fingerprint(
            "work.event.append",
            &json!({
                "aggregate":{"kind":kind,"id":aggregate,"version":version},
                "event_type":event_type,"scope":scope,"actor":{"kind":actor,"id":actor_id},
                "correlation_id":correlation,"causation_id":causation,"payload_ref":payload_ref,"payload":payload
            }),
        )
    };
    if !idem.is_empty() {
        let mut statement=db.prepare_cached("SELECT * FROM work_event WHERE aggregate_kind=? AND aggregate_id=? AND idempotency_key=?")?;
        let mut rows = statement.query([kind, aggregate, idem])?;
        if let Some(row) = rows.next()? {
            let version: i64 = row.get("aggregate_version")?;
            let digest: String = row.get("request_fingerprint")?;
            let prior = records::event(row, records::scope(row)?)?;
            ensure!(
                specified.is_none_or(|v| v == version)
                    && expected.is_none_or(|v| v == version - 1)
                    && (digest.is_empty() || digest == event_digest(version)?)
                    && prior["type"] == event_type
                    && prior["scope"] == scope
                    && prior["actor"]["kind"] == actor
                    && prior["actor"]["id"] == actor_id
                    && prior["correlation_id"].as_str().unwrap_or_default() == correlation
                    && prior["causation_id"].as_str().unwrap_or_default() == causation
                    && prior["payload_ref"].as_str().unwrap_or_default() == payload_ref
                    && store::canonical(prior["payload"].clone())? == store::canonical(payload)?,
                "event idempotency conflict"
            );
            return Ok(prior);
        }
    }

    let current:i64=db.query_row("SELECT coalesce(max(aggregate_version),0) FROM work_event WHERE aggregate_kind=? AND aggregate_id=?",
        [kind,aggregate],|r|r.get(0))?;
    let version = current.checked_add(1).context("work version overflow")?;
    ensure!(
        expected.is_none_or(|v| v == current) && specified.is_none_or(|v| v == version),
        "aggregate revision conflict"
    );
    let timestamp = now()?;
    let event_id = id("evt")?;
    db.execute(
        "INSERT INTO work_event (
        event_id,aggregate_kind,aggregate_id,aggregate_version,event_type,scope_json,
        actor_kind,actor_id,correlation_id,causation_id,idempotency_key,request_fingerprint,
        payload_ref,payload_json,created_at
    ) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        params![
            event_id,
            kind,
            aggregate,
            version,
            event_type,
            encode(&scope)?,
            actor,
            actor_id,
            correlation,
            causation,
            idem,
            event_digest(version)?,
            payload_ref,
            encode(&payload)?,
            timestamp
        ],
    )?;
    let sequence = db.last_insert_rowid();
    db.execute("INSERT INTO work_outbox(outbox_id,event_id,event_sequence,status,attempts,available_at,created_at)
        VALUES (?,?,?,'pending',0,?,?)",params![id("out")?,event_id,sequence,timestamp,timestamp])?;
    let mut statement = db.prepare_cached("SELECT * FROM work_event WHERE sequence=?")?;
    let mut rows = statement.query([sequence])?;
    records::event(rows.next()?.context("missing committed event")?, scope)
}

pub(super) fn job_change(
    db: &Connection,
    job_id: &str,
    name: &str,
    origin: &Value,
    extra: Value,
) -> Result<Value> {
    let mut job = store::job(db, job_id)?;
    let version = job["revision"].as_i64().context("missing job revision")?;
    ensure!(version > 0, "invalid job revision");
    let mut payload = json!({
        "job_id":job_id, "kind":job["kind"], "status":job["status"],
        "revision":version, "attempt":job["attempt"], "max_attempts":job["max_attempts"],
        "continuation":job["lease"]["continuation"], "progress":job["progress"],
        "cancel_requested":job["cancel_requested"]
    });
    if let Value::Object(fields) = extra {
        payload.as_object_mut().unwrap().extend(fields);
    }
    let record = append(
        db,
        &json!({
            "aggregate_kind":"job", "aggregate_id":job_id, "aggregate_version":version,
            "expected_aggregate_version":version-1, "event_type":name, "scope":job["scope"],
            "actor":origin["actor"], "correlation_id":origin["correlation_id"],
            "idempotency_key":origin["idempotency_key"], "payload":payload
        }),
    )?;
    let cursor = record["sequence"]
        .as_i64()
        .context("invalid event sequence")?;
    ensure!(
        db.execute(
            "UPDATE work_job SET event_cursor=? WHERE job_id=? AND revision=?",
            params![cursor, job_id, version]
        )? == 1,
        "job changed while recording event"
    );
    job["event_cursor"] = cursor.into();
    Ok(job)
}
