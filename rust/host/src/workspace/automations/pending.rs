use super::{admission, definitions, KIND};
use serde_json::Value;

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.trim() == value
        && !value.contains('\0')
        && value.chars().count() <= 512
}

fn valid_receipt(value: &Value) -> bool {
    value
        .as_str()
        .and_then(|s| s.strip_prefix("artifact://sha256/"))
        .is_some_and(|digest| {
            digest.len() == 64
                && digest
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
}

fn python_checkpoint(plan: &Value, progress: &Value) -> bool {
    if progress.get("native_automation_started").is_some() {
        return false;
    }
    match (
        plan.get("checkpoint_scope"),
        progress.get("checkpoint_scope"),
    ) {
        (Some(a), Some(b)) if a == "job" && b == "job" => {}
        (Some(marker), None) | (None, Some(marker)) if marker == "job" => {}
        _ => return false,
    }
    let stored = progress.get("automation_completion_ref");
    if stored.is_some_and(|value| !valid_receipt(value)) {
        return false;
    }
    let started = progress.get("notification_started");
    match progress.get("automation_finished") {
        Some(status) if status == "ok" || status == "completed" => {
            started.is_none_or(|flag| flag == true)
        }
        Some(status) => status == "skipped" && started.is_none(),
        None => stored.is_some() && started.is_none(),
    }
}

pub(super) fn matches_owner(job: &Value) -> bool {
    job["owner"]["kind"] == "automation"
        && job["owner"]["id"] == job["input_manifest"]["task"]["id"]
        && admission::unscoped(job).unwrap_or(false)
}

pub(in crate::workspace) fn python_result_pending(job: &Value) -> bool {
    let plan = &job["input_manifest"];
    let task = &plan["task"];
    let lease = &job["lease"];
    let progress = &job["progress"];
    let Some(attempt) = job["attempt"].as_u64() else {
        return false;
    };
    if job["kind"] != KIND
        || job["status"] != "queued"
        || job["cancel_requested"] != false
        || attempt == 0
        || attempt >= job["max_attempts"].as_u64().unwrap_or_default()
        || lease["epoch"].as_u64().unwrap_or_default() < attempt
        || lease.get("owner") != Some(&Value::Null)
        || lease["expires_at"].as_f64() != Some(0.0)
        || !python_checkpoint(plan, progress)
    {
        return false;
    }
    match lease["continuation"].as_bool() {
        Some(false) => {}
        Some(true)
            if attempt > 1
                && job["error"] == "job lease expired before handler start"
                && job["completed_at"].as_f64() == Some(0.0)
                && job["event_cursor"]
                    .as_u64()
                    .is_some_and(|cursor| cursor > 0) => {}
        _ => return false,
    }
    let Some(owner) = job["owner"]["id"].as_str().filter(|s| valid_id(s)) else {
        return false;
    };
    let Ok(epoch) = definitions::epoch(plan) else {
        return false;
    };
    if !matches_owner(job)
        || !job["job_id"].as_str().is_some_and(valid_id)
        || progress.get("automation_id").is_some_and(|id| id != owner)
        || definitions::epoch(task).ok() != Some(epoch)
        || !definitions::route_valid(&task["model_route"])
    {
        return false;
    }
    let Some(key) = job["idempotency_key"]
        .as_str()
        .filter(|s| valid_id(s))
        .and_then(|key| key.strip_prefix(&format!("automation:{owner}:")))
    else {
        return false;
    };
    match (plan["claim_id"].as_str(), plan["claim_kind"].as_str()) {
        (Some(""), Some("")) => key.strip_prefix("manual:").is_some_and(valid_id),
        (Some(claim), Some("trigger" | "scheduled")) => valid_id(claim) && claim == key,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::{jobs, records, recovery, store, WorkService};
    use rusqlite::{params, Connection};
    use serde_json::json;
    use std::{sync::Arc, time::Duration};

    fn retry() -> Value {
        json!({
            "job_id":"job-1","kind":KIND,"owner":{"kind":"automation","id":"demo"},
            "status":"queued","cancel_requested":false,"attempt":1,"max_attempts":3,
            "lease":{"epoch":1,"owner":null,"expires_at":0.0,"continuation":false},
            "idempotency_key":"automation:demo:manual:r1",
            "scope":records::normalized_scope(&Value::Null).unwrap(),
            "input_manifest":{
                "task":{"id":"demo","cancellation_epoch":2,
                    "model_route":{"mode":"cloud","provider":"fixture","model":"inert"}},
                "checkpoint_scope":"job","claim_id":"","claim_kind":"",
                "trigger_source":"manual","payload":"","cancellation_epoch":2
            },
            "progress":{"automation_completion_ref":format!("artifact://sha256/{}", "a".repeat(64))}
        })
    }

    #[test]
    fn preserves_python_results_for_the_exact_occurrence() {
        let mut job = retry();
        assert!(python_result_pending(&job));
        job["input_manifest"]
            .as_object_mut()
            .unwrap()
            .remove("checkpoint_scope");
        assert!(!python_result_pending(&job));
        job["progress"]["checkpoint_scope"] = json!("job");
        assert!(python_result_pending(&job));
        for (kind, source) in [("scheduled", "schedule"), ("trigger", "webhook")] {
            job["input_manifest"]["trigger_source"] = json!(source);
            job["input_manifest"]["claim_kind"] = json!(kind);
            job["input_manifest"]["claim_id"] = json!("occurrence");
            job["idempotency_key"] = json!("automation:demo:occurrence");
            assert!(python_result_pending(&job));
            job["input_manifest"]["claim_id"] = json!("different");
            assert!(!python_result_pending(&job));
        }
        for status in ["ok", "completed", "skipped"] {
            let mut job = retry();
            job["progress"] = json!({"automation_finished":status});
            assert!(python_result_pending(&job));
            job["progress"]["notification_started"] = json!(true);
            assert_eq!(python_result_pending(&job), status != "skipped");
        }
    }

    #[test]
    fn first_attempts_and_ambiguous_effects_keep_the_existing_path() {
        let mut job = retry();
        job["attempt"] = json!(0);
        assert!(!python_result_pending(&job));
        for progress in [
            json!({}),
            json!({"automation_finished":"failed"}),
            json!({"automation_finished":"completed","notification_started":"true"}),
            json!({"automation_completion_ref":"artifact://sha256/short"}),
            json!({"automation_completion_ref":format!("artifact://sha256/{}", "A".repeat(64))}),
            json!({"automation_completion_ref":"other","automation_finished":"completed"}),
        ] {
            let mut job = retry();
            job["progress"] = progress;
            assert!(!python_result_pending(&job));
        }
        for (key, value) in [
            ("notification_started", json!(true)),
            ("notification_started", json!(false)),
            ("native_automation_started", json!(true)),
            ("native_automation_started", json!(false)),
            ("automation_finished", Value::Null),
            ("checkpoint_scope", json!("shared")),
            ("automation_id", json!("other")),
        ] {
            let mut job = retry();
            job["progress"][key] = value;
            assert!(!python_result_pending(&job), "{key}");
        }
    }

    #[test]
    fn stale_inactive_and_other_owner_records_are_not_python_retries() {
        for status in [
            "running",
            "leased",
            "waiting",
            "paused",
            "failed",
            "cancelled",
            "unknown_effect",
            "succeeded",
        ] {
            let mut job = retry();
            job["status"] = json!(status);
            assert!(!python_result_pending(&job), "{status}");
        }
        for (path, value) in [
            ("/kind", json!("other")),
            ("/job_id", json!("")),
            ("/owner/id", json!("other")),
            ("/owner/kind", json!("chat")),
            ("/idempotency_key", json!("automation:other:manual:r1")),
            ("/input_manifest/task/id", json!("other")),
            ("/scope/chat_id", json!("other")),
            ("/input_manifest/task/model_route", json!({})),
            ("/input_manifest/cancellation_epoch", json!(3)),
            ("/input_manifest/task/cancellation_epoch", json!(-1)),
            ("/input_manifest/claim_kind", json!("scheduled")),
            ("/input_manifest/checkpoint_scope", json!("shared")),
            ("/attempt", json!(3)),
            ("/cancel_requested", json!(true)),
            ("/lease/epoch", json!(0)),
            ("/lease/owner", json!("former-worker")),
            ("/lease/expires_at", json!(1.0)),
            ("/lease/continuation", json!(true)),
        ] {
            let mut job = retry();
            *job.pointer_mut(path).unwrap() = value;
            assert!(!python_result_pending(&job), "{path}");
        }
    }

    #[test]
    fn unused_retry_lease_keeps_the_result_after_rehearsal_and_recovery() -> anyhow::Result<()> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("../schema.sql"))?;
        let sample = retry();
        jobs::enqueue(
            &db,
            &json!({
                "job_id":"pending","kind":KIND,"owner_kind":"automation","owner_id":"demo","max_attempts":3,
                "input_manifest":sample["input_manifest"],"idempotency_key":sample["idempotency_key"]
            }),
        )?;
        db.execute(
            "UPDATE work_job SET attempt=1,lease_epoch=1,progress_json=? WHERE job_id='pending'",
            params![sample["progress"].to_string()],
        )?;
        let claim = jobs::claim(
            &db,
            &Arc::from("inert"),
            1,
            &[KIND],
            Duration::from_secs(30),
            |_, _| Ok(true),
        )?
        .unwrap();
        assert_eq!(claim.job()["attempt"], 2);
        db.execute(
            "UPDATE work_job SET lease_expires_at=1 WHERE job_id='pending'",
            [],
        )?;
        let before = store::job(&db, "pending")?;
        assert_eq!(before["status"], "leased");
        assert!(!python_result_pending(&before));
        let report = WorkService::rehearse_recovery(&mut db)?.unwrap();
        assert_eq!(report["recovered_jobs"], 1);
        assert_eq!(report["queued_automations"], 1);
        assert_eq!(store::job(&db, "pending")?, before);

        let tx = db.transaction()?;
        let report = recovery::reconcile(&tx, 2.0)?;
        assert_eq!(report["recovered_jobs"], 1);
        assert_eq!(report["unknown_effect_jobs"], 0);
        let recovered = store::job(&tx, "pending")?;
        assert_eq!(recovered["status"], "queued");
        assert_eq!(recovered["lease"]["continuation"], true);
        assert_eq!(recovered["progress"], before["progress"]);
        assert!(python_result_pending(&recovered));
        assert!(jobs::claim(
            &tx,
            &Arc::from("other"),
            1,
            &[KIND],
            Duration::from_secs(30),
            |_, id| { Ok(!python_result_pending(&store::job(&tx, id)?)) }
        )?
        .is_none());
        assert_eq!(store::job(&tx, "pending")?, recovered);
        for (path, value) in [
            (
                "/error",
                json!("job lease expired while handler was running"),
            ),
            ("/error", json!("")),
            ("/attempt", json!(1)),
            ("/event_cursor", json!(0)),
            ("/completed_at", json!(1.0)),
            ("/lease/epoch", json!(1)),
            ("/progress", json!({"notification_started":true})),
        ] {
            let mut stale = recovered.clone();
            *stale.pointer_mut(path).unwrap() = value;
            assert!(!python_result_pending(&stale), "{path}");
        }
        Ok(())
    }

    #[test]
    fn claim_skips_committed_python_delivery_and_leases_the_next_job() -> anyhow::Result<()> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("../schema.sql"))?;
        let tx = db.transaction()?;
        let mut sample = retry();
        sample["progress"]["notification_started"] = json!(true);
        sample["progress"]["automation_finished"] = json!("completed");
        for (id, priority) in [("previous", 10), ("fresh", 0)] {
            jobs::enqueue(
                &tx,
                &json!({"job_id":id,"kind":KIND,"priority":priority,
                "owner_kind":"automation","owner_id":"demo","max_attempts":3,
                "input_manifest":sample["input_manifest"],
                "idempotency_key":format!("automation:demo:manual:{id}")}),
            )?;
        }
        tx.execute(
            "UPDATE work_job SET attempt=1,lease_epoch=1,lease_owner='',lease_expires_at=NULL,
            progress_json=? WHERE job_id='previous'",
            params![sample["progress"].to_string()],
        )?;
        let previous = store::job(&tx, "previous")?;
        assert_eq!(previous["lease"], sample["lease"]);
        assert!(python_result_pending(&previous));
        let lease = jobs::claim(
            &tx,
            &Arc::from("inert"),
            1,
            &[KIND],
            Duration::from_secs(30),
            |_, id| {
                let row = store::job(&tx, id)?;
                Ok(matches_owner(&row) && !python_result_pending(&row))
            },
        )?
        .unwrap();
        assert_eq!(lease.job_id(), "fresh");
        assert_eq!(lease.job()["attempt"], 1);
        assert_eq!(store::job(&tx, "previous")?, previous);
        Ok(())
    }
}
