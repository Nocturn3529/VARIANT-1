use super::{observe, retirement, JOB_KIND};
use crate::{
    artifacts::canonical,
    execution_store::{new_execution_id, normalize_scope},
};
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) type Operation<'a> = dyn Fn(&Value) -> Result<Value> + 'a;

fn now() -> Result<f64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64())
}

pub(super) fn required<'a>(v: &'a Value, key: &str, max: usize) -> Result<&'a str> {
    v[key]
        .as_str()
        .filter(|s| !s.trim().is_empty() && !s.contains('\0') && s.chars().count() <= max)
        .with_context(|| format!("invalid child {key}"))
}

fn optional<'a>(v: &'a Value, key: &str, max: usize) -> Result<&'a str> {
    if v[key].is_null() || v[key] == "" {
        Ok("")
    } else {
        required(v, key, max)
    }
}

fn hash(input: &Value) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(canonical(input.clone())?)))
}

pub(super) fn terminal(row: &Value) -> bool {
    matches!(
        row["status"].as_str(),
        Some("cancelled" | "failed" | "completed")
    )
}

fn schema(db: &Connection) -> Result<()> {
    ensure!(
        !db.is_autocommit(),
        "child transitions require the work transaction"
    );
    db.execute_batch(include_str!("schema.sql"))?;
    Ok(())
}

pub(super) fn read(db: &Connection, parent: &str, id: &str) -> Result<Value> {
    retirement::active(db, parent)?;
    let row:String=db.query_row("SELECT json_object('child_id',child_id,'child_chat_id',child_chat_id,'parent_chat_id',parent_chat_id,
        'name',name,'depth',1,'action_surface','trusted-local.v1','status',status,'work_job_id',job_id,'run_generation',generation,
        'created_at',created_at,'started_at',started_at,'completed_at',completed_at,'updated_at',updated_at,'deletion_state','',
        'work_scope',json_extract(assignment,'$.scope'),'details',json(outcome))
        FROM runtime_child WHERE parent_chat_id=? AND child_id=?",params![parent,id],|r|r.get(0)).context("unknown child in this chat")?;
    let mut row: Value = serde_json::from_str(&row)?;
    row["work_scope"]["chat_id"] = row["child_chat_id"].clone();
    let details = row.as_object_mut().unwrap().remove("details").unwrap();
    for key in [
        "result_text",
        "reported_text",
        "artifact_ref",
        "error",
        "terminal_reason",
        "run_id",
    ] {
        row[key] = details[key].as_str().unwrap_or("").into();
    }
    row["usage"] = details.get("usage").cloned().unwrap_or_else(|| json!({}));
    row["outcome"]=details.get("outcome").cloned().unwrap_or_else(||json!({
        "schema":"variant1.child-outcome.v1","status":"unreported","basis":null,"independently_verified":false}));
    Ok(row)
}

fn enqueue_job(
    enqueue: &Operation<'_>,
    assignment: &Value,
    id: &str,
    generation: u64,
) -> Result<String> {
    let request = json!({"kind":JOB_KIND,"owner_kind":"child","owner_id":id,
        "scope":assignment["scope"],"input_manifest":{"child_id":id,"generation":generation},
        "max_attempts":1,"idempotency_key":format!("child:{id}:{generation}")});
    let job = enqueue(&request)?;
    ensure!(
        job["kind"] == JOB_KIND
            && job["owner"]["kind"] == "child"
            && job["owner"]["id"] == id
            && job["status"] == "queued"
            && job["scope"]["chat_id"] == assignment["scope"]["chat_id"]
            && job["input_manifest"] == request["input_manifest"],
        "child admission mismatch"
    );
    Ok(required(&job, "job_id", 512)?.to_owned())
}

fn capacity(db: &Connection, parent: &str) -> Result<()> {
    let count:i64=db.query_row("SELECT count(*) FROM runtime_child WHERE parent_chat_id=? AND status IN ('queued','running')",
        [parent],|r|r.get(0))?;
    ensure!(count < 16, "child admission capacity reached");
    Ok(())
}

fn assert_route(value: &Value) -> Result<()> {
    match value {
        Value::Object(fields) => {
            for (name, value) in fields {
                ensure!(
                    !matches!(
                        name.to_ascii_lowercase().as_str(),
                        "credentials"
                            | "password"
                            | "api_key"
                            | "apikey"
                            | "authorization"
                            | "token"
                            | "secret"
                            | "access_token"
                            | "headers"
                    ),
                    "child route cannot contain credentials"
                );
                assert_route(value)?;
            }
        }
        Value::Array(items) => {
            for item in items {
                assert_route(item)?;
            }
        }
        _ => (),
    }
    Ok(())
}

fn spawn(db: &Connection, parent: &str, req: &Value, enqueue: &Operation<'_>) -> Result<Value> {
    ensure!(
        !parent.starts_with("childchat_") && !parent.starts_with("worker:"),
        "headless workers cannot delegate"
    );
    let origin = &req["origin"];
    ensure!(origin["chat_id"] == parent, "child parent mismatch");
    for key in [
        "run_id",
        "outer_tool_call_id",
        "cell_execution_id",
        "nested_call_id",
    ] {
        required(origin, key, 512)?;
    }
    let task = required(req, "task", 128_000)?.trim();
    let name = optional(req, "name", 80)?.trim();
    let name = if name.is_empty() { "worker" } else { name };
    let context = optional(req, "context", 128_000)?;
    let cwd = required(req, "cwd", 16_384)?;
    let scope = normalize_scope(&req["scope"])?;
    ensure!(
        scope["chat_id"] == parent && Path::new(cwd).is_absolute(),
        "invalid child workspace"
    );
    ensure!(
        req["workspace_root_ids"]
            .as_array()
            .is_some_and(|roots| !roots.is_empty()
                && roots.len() <= 256
                && roots.iter().all(|v| v
                    .as_str()
                    .is_some_and(|s| !s.is_empty() && !s.contains('\0')))),
        "invalid child roots"
    );
    let route = &req["model_route"];
    ensure!(
        route.is_object() && serde_json::to_vec(route)?.len() <= 64 * 1024,
        "missing child model route"
    );
    assert_route(route)?;
    let assignment = json!({"task":task,"instructions":context,"model_route":route,"scope":scope,
        "cwd":cwd,"workspace_root_ids":req["workspace_root_ids"],"origin":origin});
    let origin_hash = hash(origin)?;
    let digest = hash(&json!([name, assignment]))?;
    if let Some((id, previous)) = db
        .query_row(
            "SELECT child_id,request_sha256 FROM runtime_child WHERE origin_sha256=?",
            [&origin_hash],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?
    {
        ensure!(
            previous == digest,
            "child request reused with different inputs"
        );
        return read(db, parent, &id);
    }
    capacity(db, parent)?;
    let id = new_execution_id("child")?;
    let chat = new_execution_id("childchat")?;
    let job = enqueue_job(enqueue, &assignment, &id, 1)?;
    let time = now()?;
    db.execute("INSERT INTO runtime_child(child_id,child_chat_id,parent_chat_id,origin_sha256,request_sha256,assignment,
        name,generation,job_id,status,created_at,updated_at) VALUES(?,?,?,?,?,?,?,1,?,'queued',?,?)",
        params![&id,chat,parent,origin_hash,digest,assignment.to_string(),name,job,time,time])?;
    read(db, parent, &id)
}

fn assignment(db: &Connection, id: &str) -> Result<Value> {
    let json: String = db.query_row(
        "SELECT assignment FROM runtime_child WHERE child_id=?",
        [id],
        |r| r.get(0),
    )?;
    Ok(serde_json::from_str(&json)?)
}

fn leased(db: &Connection, job: &Value, expected: &str) -> Result<Value> {
    ensure!(
        job["kind"] == JOB_KIND
            && job["owner"]["kind"] == "child"
            && job["input_manifest"]["child_id"] == job["owner"]["id"]
            && job["cancel_requested"] != true,
        "invalid child job"
    );
    let id = required(&job["owner"], "id", 512)?;
    let parent = required(&job["scope"], "chat_id", 512)?;
    let row = read(db, parent, id)?;
    let epoch = job["lease"]["epoch"]
        .as_u64()
        .context("missing child lease")?;
    let owner = required(&job["lease"], "owner", 512)?;
    let mut parent_scope = row["work_scope"].clone();
    parent_scope["chat_id"] = parent.into();
    ensure!(
        row["status"] == expected
            && row["work_job_id"] == job["job_id"]
            && row["run_generation"] == job["input_manifest"]["generation"]
            && normalize_scope(&job["scope"])? == parent_scope,
        "child generation or scope changed"
    );
    let active:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM work_job WHERE job_id=? AND owner_kind='child'
        AND owner_id=? AND chat_id=? AND kind=? AND status='running' AND lease_epoch=? AND lease_owner=?
        AND lease_expires_at>? AND cancel_requested=0)",params![required(job,"job_id",512)?,id,parent,JOB_KIND,epoch,owner,now()?],|r|r.get(0))?;
    ensure!(active, "child lease lost");
    Ok(row)
}

fn messages(db: &Connection, id: &str, generation: u64, all: bool) -> Result<Value> {
    let mut statement=db.prepare("SELECT json_object('message_id',message_id,'direction',direction,'text',text,
        'created_at',created_at,'consumed_at',consumed_at) FROM runtime_child_message WHERE child_id=? AND generation=?
        AND (? OR (consumed_at IS NULL AND direction='parent_to_child')) ORDER BY created_at,message_id LIMIT 100")?;
    let mut items = vec![];
    let mut total = 0;
    for row in statement.query_map(params![id, generation, all], |r| r.get::<_, String>(0))? {
        let item = row?;
        total += item.len();
        if total > 1024 * 1024 && !items.is_empty() {
            break;
        }
        items.push(serde_json::from_str(&item)?);
    }
    Ok(Value::Array(items))
}

fn message(db: &Connection, id: &str, generation: u64, direction: &str, text: &str) -> Result<()> {
    db.execute("INSERT INTO runtime_child_message(message_id,child_id,generation,direction,text,created_at) VALUES(?,?,?,?,?,?)",
        params![new_execution_id("cmsg")?,id,generation,direction,text,now()?])?;
    Ok(())
}

fn job_action(db: &Connection, action: &str, req: &Value) -> Result<Value> {
    let row = leased(
        db,
        &req["job"],
        if action == "begin" {
            "queued"
        } else {
            "running"
        },
    )?;
    let id = required(&row, "child_id", 512)?;
    let generation = row["run_generation"]
        .as_u64()
        .context("invalid child generation")?;
    if action == "begin" {
        let at = now()?;
        ensure!(db.execute("UPDATE runtime_child SET status='running',started_at=?,updated_at=? WHERE child_id=? AND status='queued'",
            params![at,at,id])?==1,"child already started");
        let mut data = assignment(db, id)?;
        for key in [
            "parent_chat_id",
            "child_chat_id",
            "child_id",
            "name",
            "work_job_id",
        ] {
            data[key] = row[key].clone();
        }
        data["generation"] = generation.into();
        data["work_scope"] = row["work_scope"].clone();
        return Ok(data);
    }
    if action == "bind_run" {
        return super::outcomes::bind(db, req, &row, now()?);
    }
    if action == "messages" {
        return messages(db, id, generation, false);
    }
    let ids = req["message_ids"]
        .as_array()
        .filter(|v| v.len() <= 100)
        .context("invalid child message IDs")?;
    let mut n = 0;
    let at = now()?;
    for key in ids {
        n+=db.execute("UPDATE runtime_child_message SET consumed_at=? WHERE message_id=? AND child_id=? AND generation=?
            AND direction='parent_to_child' AND consumed_at IS NULL",params![at,key.as_str().context("invalid message id")?,id,generation])?;
    }
    Ok(json!({"acknowledged":n}))
}

pub fn complete(db: &Connection, job: &Value, result: &Value) -> Result<Value> {
    schema(db)?;
    let row = leased(db, job, "running")?;
    let id = required(&row, "child_id", 512)?;
    let generation = row["run_generation"]
        .as_u64()
        .context("invalid generation")?;
    let status = required(result, "status", 32)?;
    ensure!(
        matches!(status, "completed" | "failed" | "cancelled"),
        "invalid child completion status"
    );
    let text = optional(result, "result_text", 256_000)?;
    let artifact = optional(result, "artifact_ref", 512)?;
    let error = optional(result, "error", 2000)?;
    let reason = optional(result, "terminal_reason", 80)?;
    let run = optional(result, "run_id", 512)?;
    let usage = result
        .get("usage")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}));
    ensure!(
        serde_json::to_vec(&usage)?.len() <= 64 * 1024,
        "child usage too large"
    );
    let mut outcome = super::outcomes::completion(db, &row, job, result, run)?;
    outcome["schema"] = "variant1.child-outcome.v1".into();
    outcome["independently_verified"] = false.into();
    ensure!(
        serde_json::to_vec(&outcome)?.len() <= 64 * 1024,
        "child outcome too large"
    );
    let projected = if text.is_empty() {
        String::new()
    } else {
        format!("[child {id}] {text}\n(Self-reported by the child. Verify critical results.)")
    };
    let detail = json!({"result_text":projected,"reported_text":text,"artifact_ref":artifact,"error":error,
        "terminal_reason":reason,"run_id":run,"usage":usage,"outcome":outcome});
    let at = now()?;
    ensure!(
        db.execute(
            "UPDATE runtime_child SET status=?,outcome=?,updated_at=?,completed_at=?
        WHERE child_id=? AND generation=? AND status='running'",
            params![status, detail.to_string(), at, at, id, generation]
        )? == 1,
        "stale child completion"
    );
    if !text.is_empty() {
        message(db, id, generation, "child_to_parent", &projected)?;
    }
    Ok(
        json!({"status":match status{"completed"=>"succeeded",other=>other},"result_ref":artifact,"error":error,
        "progress":{"phase":"complete","child_id":id,"child_status":status,"generation":generation}}),
    )
}

// A handle is scoped to one native child generation. Never initialize schema
// or create an assignment on the polling path.
pub(super) fn handle_wait(db: &Connection, req: &Value) -> Result<Value> {
    let parent = required(req, "parent_chat_id", 512)?;
    let row = read(db, parent, required(req, "child_id", 512)?)?;
    ensure!(
        row["run_generation"]
            .as_u64()
            .is_some_and(|generation| req["generation"].as_u64() == Some(generation)),
        "stale child handle, call refresh()"
    );
    Ok(row)
}

pub fn apply(
    db: &Connection,
    req: &Value,
    enqueue: &Operation<'_>,
    cancel: &Operation<'_>,
) -> Result<Value> {
    let action = required(req, "action", 64)?;
    if action == "handle_wait" {
        return handle_wait(db, req);
    }
    schema(db)?;
    if action == "report_outcome" {
        return super::outcomes::report(db, req, now()?);
    }
    if matches!(action, "begin" | "messages" | "ack" | "bind_run") {
        return job_action(db, action, req);
    }
    if action == "capacity" {
        return observe::capacity(db);
    }
    let parent = required(req, "parent_chat_id", 512)?;
    if action == "delete_chat" {
        return retirement::delete(db, parent, cancel, now()?);
    }
    retirement::active(db, parent)?;
    if action == "spawn" {
        return spawn(db, parent, req, enqueue);
    }
    if matches!(action, "list" | "tree" | "wait") {
        return observe::snapshot(db, parent, action, req);
    }
    let id = required(req, "child_id", 512)?;
    let mut row = read(db, parent, id)?;
    if action == "refresh" {
        return Ok(row);
    }
    let generation = row["run_generation"]
        .as_u64()
        .context("invalid child generation")?;
    ensure!(
        req["generation"].as_u64() == Some(generation),
        "stale child handle, call refresh()"
    );
    let at = now()?;
    match action {
        "inspect" => {
            row["messages"] = messages(db, id, generation, true)?;
            return Ok(row);
        }
        "cancel" => {
            if !terminal(&row) && row["status"] != "interrupted" {
                retirement::request_cancel(
                    cancel,
                    parent,
                    id,
                    generation,
                    required(&row, "work_job_id", 512)?,
                    "parent_cancelled",
                )?;
            }
        }
        "restart" => {
            ensure!(
                terminal(&row) || row["status"] == "interrupted",
                "child still active"
            );
            let spec = assignment(db, id)?;
            capacity(db, parent)?;
            let next = generation
                .checked_add(1)
                .context("child generation overflow")?;
            let job = enqueue_job(enqueue, &spec, id, next)?;
            ensure!(db.execute("UPDATE runtime_child SET generation=?,job_id=?,status='queued',
                updated_at=?,started_at=NULL,completed_at=NULL,outcome='{}' WHERE child_id=? AND generation=?",
                params![next,job,at,id,generation])?==1,"stale child restart");
        }
        "send" => {
            ensure!(
                matches!(row["status"].as_str(), Some("queued" | "running")),
                "child is not active"
            );
            let accepting:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM work_job WHERE job_id=? AND status IN ('queued','leased','running') AND cancel_requested=0)",
                [required(&row,"work_job_id",512)?],|r|r.get(0))?;
            ensure!(accepting, "child no longer accepts messages");
            message(
                db,
                id,
                generation,
                "parent_to_child",
                required(req, "text", 64_000)?,
            )?;
            db.execute(
                "UPDATE runtime_child SET updated_at=? WHERE child_id=?",
                params![at, id],
            )?;
        }
        _ => bail!("unknown child operation"),
    }
    read(db, parent, id)
}
