use super::{
    state::{read, required},
    ChildWork, ToolRegistry, JOB_KIND,
};
use crate::{broker::unknown_effect, execution_store::normalize_scope};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

pub(super) fn register(registry: &mut ToolRegistry, work: ChildWork) -> Result<()> {
    let descriptor = json!({"name":"report_outcome","effect_class":"write",
        "description":"Report this child run's outcome once. Supply a clear summary and optional references to evidence. The parent can verify the result.",
        "signature":"report_outcome(status, summary, evidence_refs=None)",
        "params":{"status":{"type":"string","required":true,"enum":["completed","blocked","continuing"]},
            "summary":{"type":"string","required":true,"maxLength":4000},
            "evidence_refs":{"type":"array","items":{"type":"string","maxLength":2000},"maxItems":32}}});
    registry.register_session(true,vec![descriptor],move |call,cancel|{
        let work=work.clone();
        Box::pin(async move {
            ensure!(call.args.as_object().is_some_and(|fields|fields.keys().all(|k|matches!(k.as_str(),"operation"|"summary"|"status"|"evidence_refs"))),"unknown report argument");
            let req=json!({"action":"report_outcome","child_chat_id":call.chat_id,"run_id":call.run_id,"scope":call.owner["scope"],
                "kernel_generation":call.generation,"status":call.args["status"],"summary":call.args["summary"],"evidence_refs":call.args["evidence_refs"]});
            tokio::task::spawn_blocking(move||{
                ensure!(!cancel.is_cancelled(),"child report cancelled");
                work(&req)
            }).await.map_err(|_|unknown_effect("Child outcome commit not confirmed"))?
        })
    })
}

pub(super) fn bind(db: &Connection, req: &Value, row: &Value, at: f64) -> Result<Value> {
    let id = required(row, "child_id", 512)?;
    let run = required(req, "run_id", 512)?;
    let generation = row["run_generation"]
        .as_u64()
        .context("missing child generation")?;
    let job = &req["job"];
    let epoch = job["lease"]["epoch"]
        .as_u64()
        .context("missing lease epoch")?;
    let owner = required(&job["lease"], "owner", 512)?;
    let job_id = required(job, "job_id", 512)?;
    let inserted = db.execute(
        "INSERT INTO runtime_child_run(child_id,generation,run_id,job_id,lease_epoch,lease_owner)
        VALUES(?,?,?,?,?,?) ON CONFLICT(child_id,generation) DO NOTHING",
        params![id, generation, run, job_id, epoch, owner],
    )?;
    if inserted == 0 {
        ensure!(
            same_binding(db, id, generation, run, job)?,
            "stale child run"
        );
    } else {
        ensure!(
            row["outcome"]["status"] == "unreported",
            "child already reported"
        );
        ensure!(db.execute("UPDATE runtime_child SET outcome=?,updated_at=? WHERE child_id=? AND generation=? AND status='running'",
            params![json!({"run_id":run}).to_string(),at,id,generation])?==1,"child binding lost");
    }
    Ok(json!({"child_id":id,"generation":generation,"run_id":run}))
}

fn same_binding(
    db: &Connection,
    id: &str,
    generation: u64,
    run: &str,
    job: &Value,
) -> Result<bool> {
    Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM runtime_child_run WHERE child_id=? AND generation=? AND run_id=? AND job_id=? AND lease_epoch=? AND lease_owner=?)",
        params![id,generation,run,job["job_id"].as_str(),job["lease"]["epoch"].as_u64(),job["lease"]["owner"].as_str()],|r|r.get(0))?)
}

pub(super) fn completion(
    db: &Connection,
    row: &Value,
    job: &Value,
    result: &Value,
    run: &str,
) -> Result<Value> {
    if row["run_id"] != "" {
        ensure!(
            row["run_id"] == run
                && same_binding(
                    db,
                    required(row, "child_id", 512)?,
                    row["run_generation"]
                        .as_u64()
                        .context("missing child generation")?,
                    run,
                    job
                )?,
            "stale child completion"
        );
        return Ok(row["outcome"].clone());
    }
    Ok(result
        .get("outcome")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or_else(|| json!({"status":"unreported","basis":null})))
}

fn active_run(
    db: &Connection,
    chat: &str,
    run: &str,
    scope: &Value,
    kernel: &Value,
    at: f64,
) -> Result<Value> {
    let (id,parent,job_scope):(String,String,String) = db.query_row(
        "SELECT c.child_id,c.parent_chat_id,j.scope_json FROM runtime_child c
            JOIN runtime_child_run b ON b.child_id=c.child_id AND b.generation=c.generation AND b.job_id=c.job_id
            JOIN work_job j ON j.job_id=b.job_id AND j.owner_kind='child' AND j.owner_id=c.child_id
                AND j.chat_id=c.parent_chat_id AND j.lease_epoch=b.lease_epoch AND j.lease_owner=b.lease_owner
            WHERE c.child_chat_id=? AND c.status='running' AND b.run_id=? AND j.status='running'
                AND b.lease_epoch>0 AND b.lease_owner<>''
                AND json_extract(j.input_manifest_json,'$.generation')=c.generation
                AND json_extract(j.input_manifest_json,'$.child_id')=c.child_id
                AND j.kind=? AND j.lease_expires_at>? AND j.cancel_requested=0",
        params![chat,run,JOB_KIND,at],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?.context("child run is no longer active")?;
    let row = read(db, &parent, &id)?;
    let mut expected = normalize_scope(&row["work_scope"])?;
    expected["chat_id"] = parent.into();
    ensure!(
        normalize_scope(&serde_json::from_str(&job_scope)?)? == expected,
        "child job scope changed"
    );
    expected["chat_id"] = chat.into();
    let scope = normalize_scope(scope)?;
    let kernel = kernel
        .as_u64()
        .filter(|v| *v > 0)
        .context("missing kernel generation")?;
    expected["kernel_generation"] = kernel.into();
    expected["catalog_release_id"] = scope["catalog_release_id"].clone();
    ensure!(
        scope == expected && row["run_id"] == run,
        "child belongs to another run or workspace"
    );
    Ok(row)
}

pub fn authorize_context(db: &Connection, req: &Value) -> Result<String> {
    use std::time::{SystemTime, UNIX_EPOCH};

    let chat = required(req, "chat_id", 240)?;
    let run = required(req, "run_id", 512)?;
    let origin = &req["origin"];
    let scope = &req["scope"];
    let generation = req["generation"]
        .as_u64()
        .context("missing child kernel generation")?
        .to_string();
    ensure!(
        !db.is_autocommit()
            && req["surface"] == "child_kernel"
            && crate::broker::worker_runtime_id("child", chat)? == chat
            && req["child_id"] == ""
            && req["head"].is_null()
            && req.get("node_id").is_none()
            && req["after"] == 0
            && match req["action"].as_str() {
                Some("capture") => req.get("source_chat_id").is_none(),
                Some("authorize") => req["source_chat_id"] == chat,
                _ => false,
            },
        "invalid child context source"
    );
    ensure!(
        origin["chat_id"] == chat
            && origin["run_id"] == run
            && origin["kernel_generation"] == generation
            && scope == &normalize_scope(scope)?
            && scope["kernel_generation"] == req["generation"]
            && scope["chat_id"] == chat,
        "invalid child context owner"
    );
    for key in ["outer_tool_call_id", "cell_execution_id", "nested_call_id"] {
        required(origin, key, 512)?;
    }
    required(scope, "catalog_release_id", 512)?;
    let row = active_run(
        db,
        chat,
        run,
        scope,
        &req["generation"],
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64(),
    )?;
    let parent = required(&row, "parent_chat_id", 512)?;
    ensure!(
        !parent.starts_with("childchat_") && !parent.starts_with("worker:"),
        "invalid child parent"
    );
    Ok(parent.to_owned())
}

pub(super) fn report(db: &Connection, req: &Value, at: f64) -> Result<Value> {
    let chat = required(req, "child_chat_id", 512)?;
    let run = required(req, "run_id", 512)?;
    let status = required(req, "status", 32)?;
    ensure!(
        matches!(status, "completed" | "blocked" | "continuing"),
        "invalid child outcome"
    );
    let summary = required(req, "summary", 4000)?.trim();
    let refs = if req["evidence_refs"].is_null() {
        json!([])
    } else {
        req["evidence_refs"].clone()
    };
    ensure!(
        refs.as_array().is_some_and(|v| v.len() <= 32
            && v.iter()
                .all(|r| r.as_str().is_some_and(|s| !s.trim().is_empty()
                    && !s.contains('\0')
                    && s.chars().count() <= 2000))),
        "invalid evidence references"
    );
    let row = active_run(db, chat, run, &req["scope"], &req["kernel_generation"], at)?;
    let id = required(&row, "child_id", 512)?;
    let generation = row["run_generation"]
        .as_u64()
        .context("missing child generation")?;
    let prior = &row["outcome"];
    if prior["status"] != "unreported" {
        ensure!(
            prior["status"] == status
                && prior["summary"] == summary
                && prior["evidence_refs"] == refs,
            "this child generation already reported an outcome"
        );
        return Ok(prior.clone());
    }
    let outcome = json!({"schema":"variant1.child-outcome.v1","status":status,"summary":summary,"evidence_refs":refs,
        "basis":"agent_report","independently_verified":false,"child_id":id,"generation":generation,"run_id":run,"reported_at":at});
    ensure!(
        serde_json::to_vec(&outcome)?.len() <= 64 * 1024,
        "child outcome too large"
    );
    ensure!(db.execute("UPDATE runtime_child SET outcome=?,updated_at=? WHERE child_id=? AND generation=? AND status='running'",
        params![json!({"run_id":run,"outcome":outcome}).to_string(),at,id,generation])?==1,"stale child run");
    Ok(outcome)
}
