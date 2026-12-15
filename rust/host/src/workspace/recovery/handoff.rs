use crate::workspace::{automations, jobs, records, WorkService, EXTENSION_PACKAGE_JOB};
use anyhow::Result;
use rusqlite::Connection;
use serde_json::{json, Map, Value};

pub(super) fn counts(db: &Connection) -> Result<Map<String, Value>> {
    let native = jobs::compatible(db)?;
    let collision = if db.table_exists(None, "runtime_child")? {
        "EXISTS(SELECT 1 FROM runtime_child c
         WHERE c.job_id=work_job.job_id OR c.child_id=work_job.owner_id)"
    } else {
        "0"
    };
    let sql = format!(
        "WITH pending AS (
            SELECT CASE
                WHEN kind=?1 THEN 'python_install'
                WHEN kind=?2 THEN 'python_recipe'
                WHEN kind=?3 THEN 'python_extension'
                WHEN {collision} THEN 'conflicting_child'
                ELSE 'unmatched_child'
            END AS family,
            CASE
                WHEN status<>'queued' OR cancel_requested<>0
                  OR EXISTS(SELECT 1 FROM work_retired_chat WHERE chat_id=work_job.chat_id)
                  OR (attempt>=max_attempts AND continuation<>1) THEN 'held'
                WHEN continuation=1 THEN 'continuation'
                WHEN attempt>0 THEN 'retry'
                ELSE 'queued'
            END AS phase
            FROM work_job
            WHERE status IN ('queued','leased','running','waiting','paused')
              AND (kind IN (?1,?2,?3) OR (kind=?4 AND NOT ({native})))
         )
         SELECT family, count(*) FILTER (WHERE phase='queued'),
                count(*) FILTER (WHERE phase='continuation'),
                count(*) FILTER (WHERE phase='retry'),
                count(*) FILTER (WHERE phase='held')
         FROM pending GROUP BY family"
    );
    let mut query = db.prepare(&sql)?;
    let mut rows = query.query([
        WorkService::PYTHON_INSTALL,
        WorkService::PYTHON_LAUNCH,
        EXTENSION_PACKAGE_JOB,
        variant1_runtime::children::JOB_KIND,
    ])?;
    let mut result = Map::new();
    while let Some(row) = rows.next()? {
        result.insert(
            row.get(0)?,
            json!({
                "queued":row.get::<_,u64>(1)?,
                "continuation":row.get::<_,u64>(2)?,
                "retry":row.get::<_,u64>(3)?,
                "held":row.get::<_,u64>(4)?
            }),
        );
    }
    let mut query =
        db.prepare("SELECT * FROM work_job WHERE kind=? AND status='queued' AND attempt>0")?;
    let mut rows = query.query([automations::KIND])?;
    let (mut retries, mut continuations) = (0u64, 0u64);
    while let Some(row) = rows.next()? {
        let job = records::job(row)?;
        if automations::python_result_pending(&job) {
            if job["lease"]["continuation"] == true {
                continuations += 1;
            } else {
                retries += 1;
            }
        }
    }
    if retries != 0 || continuations != 0 {
        result.insert(
            "python_automation".into(),
            json!({"queued":0,"continuation":continuations,"retry":retries,"held":0}),
        );
    }
    Ok(result)
}
