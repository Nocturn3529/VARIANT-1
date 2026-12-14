use super::events::job_change;
use super::records;
use super::store::{self, clean, creation, encode, field, fingerprint, object};
use crate::sessions::{id, now};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

pub(super) fn compatible(db: &Connection) -> Result<&'static str> {
    if !db.table_exists(None, "runtime_child")? {
        return Ok("kind<>'child.execute.v1'");
    }
    Ok(
        "(kind<>'child.execute.v1' OR (owner_kind='child' AND EXISTS(
        SELECT 1 FROM runtime_child AS child WHERE child.job_id=work_job.job_id
        AND child.child_id=work_job.owner_id AND child.parent_chat_id=work_job.chat_id
        AND CASE WHEN json_valid(work_job.input_manifest_json) THEN
            json_type(work_job.input_manifest_json,'$.child_id')='text'
            AND json_extract(work_job.input_manifest_json,'$.child_id')=child.child_id
            AND json_type(work_job.input_manifest_json,'$.generation')='integer'
            AND json_extract(work_job.input_manifest_json,'$.generation')=child.generation
        ELSE 0 END)))",
    )
}

fn ensure_owned(db: &Connection, job: &Value) -> Result<()> {
    if job["kind"] == variant1_runtime::children::JOB_KIND {
        let sql = format!(
            "SELECT 1 FROM work_job WHERE job_id=? AND {}",
            compatible(db)?
        );
        ensure!(
            db.prepare_cached(&sql)?
                .exists([field(job, "job_id", 512, true)?])?,
            "This child belongs to a different host or assignment"
        );
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct Lease {
    id: String,
    epoch: i64,
    owner: Arc<str>,
    ttl: f64,
    job: Arc<Value>,
}

impl Lease {
    pub fn job_id(&self) -> &str {
        &self.id
    }
    pub fn epoch(&self) -> i64 {
        self.epoch
    }
    pub fn job(&self) -> &Value {
        &self.job
    }

    pub(super) fn validate(&self, db: &Connection, worker: &Arc<str>, at: f64) -> Result<Value> {
        ensure!(Arc::ptr_eq(&self.owner, worker), "foreign worker");
        let job = store::job(db, &self.id)?;
        ensure_owned(db, &job)?;
        ensure!(
            matches!(job["status"].as_str(), Some("leased" | "running"))
                && job["lease"]["owner"] == worker.as_ref()
                && job["lease"]["epoch"] == self.epoch
                && job["lease"]["expires_at"]
                    .as_f64()
                    .is_some_and(|expiry| expiry > at),
            "work lease lost"
        );
        Ok(job)
    }

    fn actor(&self) -> Value {
        json!({"actor":{"kind":"worker","id":self.owner.as_ref()}})
    }
}

pub(super) fn enqueue(db: &Connection, data: &Value) -> Result<Value> {
    let kind = field(data, "kind", 240, true)?;
    let scope = records::normalized_scope(&data["scope"])?;
    let owner_kind = if data["owner_kind"].is_null() {
        "chat"
    } else {
        field(data, "owner_kind", 100, true)?
    };
    let owner = field(data, "owner_id", 512, false)?;
    let chat = scope["chat_id"].as_str().unwrap_or_default();
    if !chat.is_empty() {
        let removed: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM work_retired_chat WHERE chat_id=?)",
            [chat],
            |r| r.get(0),
        )?;
        ensure!(!removed, "chat retired");
    }
    let owner = if !owner.is_empty() {
        owner
    } else if !chat.is_empty() {
        chat
    } else {
        "variant1"
    };
    let priority = super::integer(&data["priority"], 0)?;
    let max = super::integer(&data["max_attempts"], 1)?.max(1);
    let idem = field(data, "idempotency_key", 512, false)?;
    let requested = field(data, "job_id", 512, false)?;
    let manifest = object(&data["input_manifest"])?;
    let policy = object(&data["retry_policy"])?;
    let mut refs = Vec::new();
    if !data["artifact_refs"].is_null() {
        let values = data["artifact_refs"]
            .as_array()
            .context("expected artifact list")?;
        ensure!(values.len() <= 1000, "too many artifact references");
        for value in values {
            refs.push(clean(
                value.as_str().context("invalid artifact reference")?,
                2000,
                true,
            )?);
        }
    }
    let arguments = json!({
        "kind":kind,"owner":{"kind":owner_kind,"id":owner},"scope":scope,
        "priority":priority,"input_manifest":manifest,"artifact_refs":refs,"retry_policy":policy,
        "max_attempts":max,
    });
    let digest = fingerprint("work.job.create", &arguments)?;
    let at = now()?;
    let ready = if data["available_at"].is_null() {
        at
    } else {
        data["available_at"]
            .as_f64()
            .context("invalid availability")?
    };
    ensure!(ready.is_finite(), "invalid availability");
    if !idem.is_empty() {
        let mut statement=db.prepare_cached("SELECT * FROM work_job WHERE owner_kind=? AND owner_id=? AND kind=? AND idempotency_key=?")?;
        let mut rows = statement.query([owner_kind, owner, kind, idem])?;
        if let Some(row) = rows.next()? {
            let job = records::job(row)?;
            ensure!(
                row.get_ref("request_fingerprint")?.as_str()? == digest
                    && (requested.is_empty() || job["job_id"] == requested)
                    && (data["available_at"].is_null()
                        || job["available_at"].as_f64() == Some(ready))
                    && store::canonical(creation(&job))? == store::canonical(arguments)?,
                "work job idempotency conflict"
            );
            return Ok(job);
        }
    }
    let key = if requested.is_empty() {
        id("job")?
    } else {
        requested.to_owned()
    };
    db.execute(
        "INSERT INTO work_job(job_id,owner_kind,owner_id,kind,status,scope_json,
        chat_id,workspace_id,goal_id,priority,revision,input_manifest_json,artifact_refs_json,
        attempt,max_attempts,retry_policy_json,progress_json,idempotency_key,request_fingerprint,
        available_at,created_at,updated_at)
        VALUES(?,?,?,?,'queued',?,?,?,?,?,1,?,?,0,?,?,'{}',?,?,?,?,?)",
        params![
            key,
            owner_kind,
            owner,
            kind,
            encode(&scope)?,
            chat,
            scope["workspace_id"].as_str(),
            scope["goal_id"].as_str(),
            priority,
            encode(&manifest)?,
            encode(&arguments["artifact_refs"])?,
            max,
            encode(&policy)?,
            idem,
            digest,
            ready,
            at,
            at
        ],
    )?;
    job_change(db, &key, "job.created", data, Value::Null)
}

pub(super) fn claim(
    db: &Connection,
    worker: &Arc<str>,
    max: usize,
    kinds: &[&str],
    ttl: Duration,
    allowed: impl Fn(&str, &str) -> Result<bool>,
) -> Result<Option<Lease>> {
    ensure!(!kinds.is_empty(), "provide supported work kinds");
    let kinds = kinds
        .iter()
        .map(|kind| clean(kind, 240, true))
        .collect::<Result<Vec<_>>>()?;
    let owned = compatible(db)?;
    let active: u64 = db.query_row(
        &format!("SELECT count(*) FROM work_job WHERE status IN ('leased','running') AND {owned}"),
        [],
        |r| r.get(0),
    )?;
    if active >= max as u64 {
        return Ok(None);
    }
    let at = now()?;
    let ttl = ttl.as_secs_f64().max(2.0);
    let expires = at + ttl;
    let next = {
        let mut query = db.prepare_cached(&format!(
            "SELECT job_id,revision,kind FROM work_job
        WHERE status='queued' AND available_at<=? AND cancel_requested=0
        AND NOT EXISTS (SELECT 1 FROM work_retired_chat WHERE chat_id=work_job.chat_id)
        AND (attempt<max_attempts OR continuation=1)
        AND kind IN (SELECT value FROM json_each(?))
        AND {owned}
        ORDER BY priority DESC, available_at, created_at, job_id"
        ))?;
        let mut rows = query.query(params![at, serde_json::to_string(&kinds)?])?;
        let mut next = None;
        while let Some(row) = rows.next()? {
            let id = row.get_ref(0)?.as_str()?;
            if allowed(row.get_ref(2)?.as_str()?, id)? {
                next = Some((id.to_owned(), row.get::<_, i64>(1)?));
                break;
            }
        }
        next
    };
    let Some((id, revision)) = next else {
        return Ok(None);
    };
    let epoch = db.query_row(
        "UPDATE work_job SET status='leased',lease_owner=?,lease_epoch=lease_epoch+1,
        lease_expires_at=?,attempt=attempt+CASE WHEN continuation=1 THEN 0 ELSE 1 END,
        revision=revision+1,heartbeat_at=?,updated_at=?,started_at=coalesce(started_at,?),error=''
        WHERE job_id=? AND status='queued' AND revision=? RETURNING lease_epoch",
        params![worker.as_ref(), expires, at, at, at, id, revision],
        |r| r.get::<_, i64>(0),
    )?;
    let job = job_change(
        db,
        &id,
        "job.leased",
        &json!({"actor":{"kind":"worker","id":worker.as_ref()}}),
        json!({"lease_epoch":epoch,"lease_expires_at":expires}),
    )?;
    Ok(Some(Lease {
        id,
        epoch,
        owner: worker.clone(),
        ttl,
        job: Arc::new(job),
    }))
}

pub(super) fn start(
    db: &Connection,
    lease: &Lease,
    worker: &Arc<str>,
    sync: bool,
) -> Result<Value> {
    let at = now()?;
    let job = lease.validate(db, worker, at)?;
    ensure!(
        job["status"] == "leased" && job["cancel_requested"] == false,
        "work admission lost"
    );
    ensure!(
        db.execute(
            "UPDATE work_job SET status='running',continuation=0,sync_handler=?,
        revision=revision+1,heartbeat_at=?,updated_at=? WHERE job_id=? AND revision=?",
            params![sync, at, at, lease.id, job["revision"].as_i64()]
        )? == 1,
        "job start conflict"
    );
    job_change(db, &lease.id, "job.started", &lease.actor(), Value::Null)
}

pub(super) fn heartbeat(
    db: &Connection,
    lease: &Lease,
    worker: &Arc<str>,
    progress: Option<&Value>,
) -> Result<Value> {
    let at = now()?;
    let job = lease.validate(db, worker, at)?;
    let progress = progress.unwrap_or(&job["progress"]);
    ensure!(progress.is_object(), "invalid progress");
    ensure!(
        db.execute(
            "UPDATE work_job SET lease_expires_at=?,heartbeat_at=?,updated_at=?,progress_json=?
        WHERE job_id=? AND revision=?",
            params![
                at + lease.ttl,
                at,
                at,
                encode(progress)?,
                lease.id,
                job["revision"].as_i64()
            ]
        )? == 1,
        "job heartbeat conflict"
    );
    store::job(db, &lease.id)
}

pub(super) fn settle(
    db: &Connection,
    lease: &Lease,
    worker: &Arc<str>,
    status: &str,
    result: &Value,
) -> Result<Value> {
    ensure!(
        matches!(
            status,
            "succeeded" | "failed" | "cancelled" | "unknown_effect"
        ),
        "invalid job settlement"
    );
    let at = now()?;
    let job = lease.validate(db, worker, at)?;
    ensure!(
        job["cancel_requested"] != true || status != "succeeded",
        "job cancellation requested"
    );
    let result_ref = field(result, "result_ref", 2000, false)?;
    let diagnostics_ref = field(result, "diagnostics_ref", 2000, false)?;
    let error = field(result, "error", 16000, false)?;
    let progress = if result["progress"].is_null() {
        &job["progress"]
    } else {
        &result["progress"]
    };
    ensure!(progress.is_object(), "invalid progress");
    ensure!(
        db.execute(
            "UPDATE work_job SET status=?,result_ref=?,diagnostics_ref=?,progress_json=?,error=?,
        lease_owner='',lease_expires_at=NULL,completed_at=?,revision=revision+1,updated_at=?
        WHERE job_id=? AND revision=?",
            params![
                status,
                result_ref,
                diagnostics_ref,
                encode(progress)?,
                error,
                at,
                at,
                lease.id,
                job["revision"].as_i64()
            ]
        )? == 1,
        "job settlement conflict"
    );
    let payload = if status == "cancelled" && job["cancel_requested"] == true && result.is_null() {
        Value::Null
    } else {
        json!({"result_ref":result_ref, "diagnostics_ref":diagnostics_ref, "error":error})
    };
    job_change(
        db,
        &lease.id,
        &format!("job.{status}"),
        &lease.actor(),
        payload,
    )
}

pub(super) fn cancel(
    db: &Connection,
    chat: &str,
    job_id: &str,
    reason: &str,
    expected: &Value,
) -> Result<Option<Value>> {
    let job = store::job(db, job_id)?;
    if job["scope"]["chat_id"] != "" && job["scope"]["chat_id"] != chat {
        return Ok(None);
    }
    ensure_owned(db, &job)?;
    let reason = clean(reason, 4000, false)?;
    let revision = job["revision"].as_i64().context("invalid job revision")?;
    ensure!(
        expected.is_null() || super::integer(expected, 0)? == revision,
        "job revision changed"
    );
    if matches!(
        job["status"].as_str(),
        Some("succeeded" | "failed" | "cancelled" | "unknown_effect")
    ) || job["cancel_requested"] == true
    {
        return Ok(Some(job));
    }
    let immediate = job["status"] != "running";
    let at = now()?;
    ensure!(
        db.execute(
            "UPDATE work_job SET status=?,cancel_requested=1,cancel_reason=?,
        lease_owner=CASE WHEN ? THEN '' ELSE lease_owner END,
        lease_expires_at=CASE WHEN ? THEN NULL ELSE lease_expires_at END,completed_at=?,
        revision=revision+1,updated_at=? WHERE job_id=? AND revision=?",
            params![
                if immediate { "cancelled" } else { "running" },
                reason,
                immediate,
                immediate,
                immediate.then_some(at),
                at,
                job_id,
                revision
            ]
        )? == 1,
        "job cancellation conflict"
    );
    let name = if immediate {
        "job.cancelled"
    } else {
        "job.cancel_requested"
    };
    Ok(Some(job_change(
        db,
        job_id,
        name,
        &Value::Null,
        json!({"reason":reason}),
    )?))
}
