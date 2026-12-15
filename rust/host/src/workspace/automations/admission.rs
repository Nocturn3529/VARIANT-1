use super::definitions::{discard, epoch, execution_snapshot, route_valid, token};
use super::{document::Document, schedule, Rejected, KIND};
use crate::sessions::now;
use crate::workspace::{empty, jobs, records, store, text};
use anyhow::{ensure, Context, Result};
use rusqlite::Connection;
use serde_json::{json, Value};
use subtle::ConstantTimeEq;

pub enum Webhook {
    Missing,
    Conflict,
    Accepted(Value),
}

pub(super) fn webhook(
    db: &Connection,
    mut tasks: Document,
    secret: &str,
    request: &str,
    payload: &str,
    service: &super::AutomationService,
) -> Result<Webhook> {
    ensure!(
        !secret.is_empty()
            && secret.len() <= 512
            && request.chars().count() <= 200
            && !request.chars().any(char::is_control)
            && payload.chars().count() <= 8000,
        "invalid webhook"
    );
    let mut matches = tasks.rows_mut().iter_mut().filter(|task| {
        task["enabled"] == true
            && task["trigger"]["type"] == "webhook"
            && task["trigger"]["token"]
                .as_str()
                .is_some_and(|token| bool::from(token.as_bytes().ct_eq(secret.as_bytes())))
    });
    let Some(task) = matches.next() else {
        return Ok(Webhook::Missing);
    };
    ensure!(matches.next().is_none(), "ambiguous webhook");
    let id = text(&task["id"]);
    let claim_id = if request.is_empty() {
        format!("trigger:{id}:{}", token::<12>()?)
    } else {
        format!("webhook:{id}:{request}")
    };
    let key = format!("automation:{id}:{claim_id}");
    let occurrence = Occurrence {
        source: "webhook",
        kind: "trigger",
        claim_id: &claim_id,
        payload,
    };
    let prior = lookup(db, &id, &key)?;
    let claims = task["trigger_claims"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let existing = claims.iter().find(|claim| claim["claim_id"] == claim_id);
    if existing.is_some_and(|claim| claim["source"] != "webhook" || claim["payload"] != payload)
        || prior
            .as_ref()
            .is_some_and(|job| !occurrence.matches(&job["input_manifest"]))
    {
        return Ok(Webhook::Conflict);
    }
    let receipt = |job: &Value| {
        Webhook::Accepted(
            json!({"ok":true,"triggered":text(&job["input_manifest"]["task"]["name"]),
        "claim_id":claim_id,"work_job_id":job["job_id"]}),
        )
    };
    if let Some(job) = prior {
        return Ok(receipt(&job));
    }
    let snapshot = match existing {
        Some(claim) => {
            ensure!(claim["status"] == "claimed", "claim unavailable");
            claim["task_snapshot"].clone()
        }
        None => execution_snapshot(task),
    };
    ensure!(
        service.available(&snapshot["model_route"]),
        "unavailable model"
    );
    let job = occurrence.enqueue(db, task, &snapshot, &key)?;
    ensure!(service.enabled(), "automation service stopped");
    if existing.is_none() {
        ensure!(claims.len() < 100, "too many uncompleted webhooks");
        let mut claims = claims.to_vec();
        claims.push(
            json!({"claim_id":claim_id,"payload":payload,"source":"webhook",
            "claimed_at":now()?,"status":"claimed","task_snapshot":snapshot}),
        );
        task["trigger_claims"] = Value::Array(claims);
        tasks.save()?;
    }
    Ok(receipt(&job))
}

pub(super) fn unscoped(job: &Value) -> Result<bool> {
    Ok(job["scope"] == records::normalized_scope(&Value::Null)?)
}

fn lookup(db: &Connection, id: &str, key: &str) -> Result<Option<Value>> {
    let mut statement = db.prepare_cached(
        "SELECT * FROM work_job WHERE owner_kind='automation' AND owner_id=?
         AND kind=? AND idempotency_key=?",
    )?;
    let mut rows = statement.query([id, KIND, key])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let job = records::job(row)?;
    ensure!(unscoped(&job)?, "foreign automation job");
    Ok(Some(job))
}

pub(in crate::workspace) fn manual_receipt(
    db: &Connection,
    id: &str,
    key: &str,
) -> Result<Option<Value>> {
    let Some(job) = lookup(db, id, &format!("automation:{id}:manual:{key}"))? else {
        return Ok(None);
    };
    let manifest = &job["input_manifest"];
    ensure!(
        manifest["trigger_source"] == "manual"
            && manifest["task"]["id"] == id
            && empty(&manifest["claim_id"])
            && empty(&manifest["claim_kind"])
            && empty(&manifest["payload"]),
        "invalid manual receipt"
    );
    Ok(Some(receipt(&job, id, key)))
}

fn receipt(job: &Value, id: &str, request: &str) -> Value {
    json!({"type":"automation:accepted","action":"run","id":id,"request_id":request,
        "job_id":job["job_id"],"status":job["status"]})
}

pub(super) fn manual(
    db: &Connection,
    tasks: &Document,
    id: &str,
    request: &str,
    available: &dyn Fn(&Value) -> bool,
) -> Result<Value> {
    let task = tasks
        .find(id)
        .ok_or_else(|| Rejected::new("automation_not_found"))?;
    ensure!(
        available(&task["model_route"]),
        Rejected::new("automation_model_route_unavailable")
    );
    ensure!(
        request.trim() == request && !request.contains('\0'),
        Rejected::new("invalid_request_id")
    );
    let key = if request.is_empty() {
        token::<16>()?
    } else {
        request.to_owned()
    };
    let occurrence = Occurrence {
        source: "manual",
        kind: "",
        claim_id: "",
        payload: "",
    };
    let job = occurrence.enqueue(db, task, task, &format!("automation:{id}:manual:{key}"))?;
    Ok(receipt(&job, id, request))
}

struct Occurrence<'a> {
    source: &'a str,
    kind: &'a str,
    claim_id: &'a str,
    payload: &'a str,
}

impl<'a> Occurrence<'a> {
    fn from_claim(claim: &'a Value, kind: &'a str) -> Option<Self> {
        let claim_id = claim["claim_id"]
            .as_str()
            .filter(|s| !s.is_empty() && s.trim() == *s)?;
        let source = if kind == "scheduled" {
            "schedule"
        } else {
            claim["source"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("trigger")
        };
        Some(Self {
            source,
            kind,
            claim_id,
            payload: claim["payload"].as_str().unwrap_or_default(),
        })
    }

    fn matches(&self, manifest: &Value) -> bool {
        manifest["trigger_source"] == self.source
            && manifest["claim_id"] == self.claim_id
            && manifest["claim_kind"] == self.kind
            && manifest["payload"] == self.payload
    }

    fn enqueue(&self, db: &Connection, task: &Value, snapshot: &Value, key: &str) -> Result<Value> {
        ensure!(
            task["id"] == snapshot["id"] && epoch(task)? == epoch(snapshot)?,
            "stale automation snapshot"
        );
        ensure!(
            store::clean(key, 512, true)? == key,
            "invalid occurrence identity"
        );
        jobs::enqueue(
            db,
            &json!({
                "kind": KIND, "owner_kind":"automation", "owner_id":task["id"],
                "scope":{}, "idempotency_key": key,
                "input_manifest": {
                    "task":execution_snapshot(snapshot), "payload":self.payload, "trigger_source":self.source,
                    "claim_id":self.claim_id, "claim_kind":self.kind, "checkpoint_scope":"job",
                    "cancellation_epoch":epoch(task)?,
                },
                "max_attempts":3, "retry_policy":{"on_lease_expiry":"retry","base_delay_s":0.5,"max_delay_s":5.0}
            }),
        )
    }

    fn recover(
        &self,
        db: &Connection,
        task: &Value,
        claim: &Value,
        available: &dyn Fn(&Value) -> bool,
    ) -> Result<Option<String>> {
        let id = task["id"].as_str().context("missing automation ID")?;
        let key = format!("automation:{id}:{}", self.claim_id);
        if let Some(job) = lookup(db, id, &key)? {
            let manifest = &job["input_manifest"];
            ensure!(
                self.matches(manifest) && manifest["task"]["id"] == id,
                "automation occurrence conflict"
            );
            let status = match job["status"].as_str() {
                Some("succeeded") => job["progress"]["status"].as_str().unwrap_or("succeeded"),
                Some(status @ ("failed" | "cancelled" | "unknown_effect")) => status,
                _ => return Ok(None),
            };
            return Ok(Some(status.chars().take(40).collect()));
        }
        let snapshot = &claim["task_snapshot"];
        if claim["status"] == "claimed"
            && snapshot["id"] == task["id"]
            && available(&snapshot["model_route"])
        {
            self.enqueue(db, task, snapshot, &key)?;
        }
        Ok(None)
    }
}

fn claim_due(task: &mut Value, at: f64) -> Result<()> {
    let previous = task["last_run"].as_f64().unwrap_or(0.0);
    if task["trigger"]["type"] == "interval" && task["schedule_started_at"].is_null() {
        task["schedule_started_at"] = previous.into();
    }
    task["last_run"] = at.into();
    task["scheduled_claim"] = json!({
        "claim_id":format!("schedule:{}:{}",text(&task["id"]),token::<8>()?),
        "occurrence_at":at,"claimed_at":now()?,"status":"claimed",
        "previous_last_run":previous,"task_snapshot":execution_snapshot(task),
    });
    Ok(())
}

pub(super) fn poll(
    db: &Connection,
    mut tasks: Document,
    at: f64,
    service: &super::AutomationService,
) -> Result<()> {
    let available = &|route: &Value| service.available(route);
    ensure!(at.is_finite() && at >= 0.0, "invalid automation clock");
    let mut changed = false;
    for task in tasks.rows_mut() {
        if empty(&task["enabled"]) {
            changed |= discard(task);
            continue;
        }
        let due = task["scheduled_claim"].is_null()
            && available(&task["model_route"])
            && schedule::is_due(task, at);
        if due {
            claim_due(task, at)?;
            let claim = &task["scheduled_claim"];
            let occurrence =
                Occurrence::from_claim(claim, "scheduled").context("invalid scheduled claim")?;
            let key = format!("automation:{}:{}", text(&task["id"]), occurrence.claim_id);
            occurrence.enqueue(db, task, &claim["task_snapshot"], &key)?;
            changed = true;
        }
        let claim = &task["scheduled_claim"];
        if let Some(occurrence) = Occurrence::from_claim(claim, "scheduled").filter(|_| !due) {
            if let Some(status) = occurrence.recover(db, task, claim, available)? {
                if status == "skipped" {
                    task["last_run"] = claim["previous_last_run"].clone();
                }
                task.as_object_mut().unwrap().remove("scheduled_claim");
                task["last_schedule_status"] = status.into();
                changed = true;
            }
        }
        if let Some(claims) = task["trigger_claims"].as_array() {
            let mut kept = Vec::new();
            let mut completed = None;
            for claim in claims {
                if let Some(occurrence) = Occurrence::from_claim(claim, "trigger") {
                    if let Some(status) = occurrence.recover(db, task, claim, available)? {
                        completed = Some(status);
                        continue;
                    }
                }
                kept.push(claim.clone());
            }
            if let Some(status) = completed {
                if kept.is_empty() {
                    task.as_object_mut().unwrap().remove("trigger_claims");
                } else {
                    task["trigger_claims"] = Value::Array(kept);
                }
                task["last_trigger_status"] = status.into();
                changed = true;
            }
        }
    }
    ensure!(service.enabled(), "automation service stopped");
    if changed {
        tasks.save()?;
    }
    Ok(())
}

pub(super) fn eligible(task: &Value, job: &Value) -> Result<bool> {
    let manifest = &job["input_manifest"];
    let id = task["id"].as_str().context("missing automation ID")?;
    let snapshot = &manifest["task"];
    let key = job["idempotency_key"].as_str().unwrap_or_default();
    ensure!(
        job["kind"] == KIND
            && job["owner"]["kind"] == "automation"
            && job["owner"]["id"] == id
            && snapshot["id"] == id
            && unscoped(job)?
            && route_valid(&snapshot["model_route"]),
        "invalid automation identity"
    );
    if epoch(task)? != epoch(manifest)? || epoch(snapshot)? != epoch(manifest)? {
        return Ok(false);
    }
    if empty(&manifest["claim_id"]) {
        return Ok(manifest["trigger_source"] == "manual"
            && empty(&manifest["claim_kind"])
            && empty(&manifest["payload"])
            && key
                .strip_prefix(&format!("automation:{id}:manual:"))
                .is_some_and(|s| !s.is_empty()));
    }
    if empty(&task["enabled"]) {
        return Ok(false);
    }
    let kind = manifest["claim_kind"].as_str().unwrap_or_default();
    let claims = match kind {
        "scheduled" => std::slice::from_ref(&task["scheduled_claim"]),
        "trigger" => task["trigger_claims"]
            .as_array()
            .map_or(&[][..], Vec::as_slice),
        _ => return Ok(false),
    };
    Ok(claims.iter().any(|claim| {
        Occurrence::from_claim(claim, kind).is_some_and(|occ| {
            claim["status"] == "claimed"
                && occ.matches(manifest)
                && key == format!("automation:{id}:{}", occ.claim_id)
                && claim
                    .get("task_snapshot")
                    .is_none_or(|pinned| empty(pinned) || execution_snapshot(pinned) == *snapshot)
        })
    }))
}

pub(super) fn cancel(db: &Connection, id: &str, reason: &str) -> Result<()> {
    let mut query = db.prepare(
        "SELECT * FROM work_job WHERE owner_kind='automation' AND owner_id=? AND kind=?
         AND chat_id='' AND status IN ('queued','leased','running','waiting','paused')
         AND cancel_requested=0",
    )?;
    let mut rows = query.query([id, KIND])?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next()? {
        if records::scope(row)? == records::normalized_scope(&Value::Null)? {
            ids.push(row.get::<_, String>("job_id")?);
        }
    }
    drop(rows);
    for key in ids {
        jobs::cancel(db, "", &key, reason, &Value::Null)?;
    }
    Ok(())
}
