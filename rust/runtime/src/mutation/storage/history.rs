use super::{
    authority, chat_id, digest,
    drafts::{failure, merge_dependencies},
    guard, new_execution_id, now, required,
    slots::active,
    stable, Lease, Storage, RETAINED, SCHEMA,
};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, types::ValueRef, Connection, Params};
use serde_json::{json, Value};

fn rows(db: &Connection, sql: &str, bindings: impl Params) -> Result<Vec<Value>> {
    let mut statement = db.prepare(sql)?;
    let mut rows = statement.query(bindings)?;
    let mut items = Vec::new();
    while let Some(row) = rows.next()? {
        let mut item = json!({});
        for (i, key) in row.as_ref().column_names().into_iter().enumerate() {
            let value = match row.get_ref(i)? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(n) => n.into(),
                ValueRef::Real(n) => n.into(),
                ValueRef::Text(bytes) => std::str::from_utf8(bytes)?.into(),
                ValueRef::Blob(_) => anyhow::bail!("unexpected mutation BLOB"),
            };
            if let Some(name) = key.strip_suffix("_json") {
                item[name] =
                    serde_json::from_str(value.as_str().context("mutation JSON field missing")?)?;
            } else {
                item[key] = value;
            }
        }
        items.push(item);
    }
    Ok(items)
}

pub(super) fn probation(db: &Connection, lease: &Lease, slot: &str) -> Result<Option<Value>> {
    Ok(rows(db,"SELECT chat_id,slot_id,version,draft_id,previous_version,lkg_version,status,calls,successful_calls,semantic_errors,mechanical_errors,updated_at
        FROM mutation_probation WHERE chat_id=? AND epoch=? AND slot_id=?",params![lease.chat_id,lease.epoch,slot])?.pop())
}

fn observe(
    db: &Connection,
    lease: &Lease,
    slot: &str,
    version: u64,
    ok: bool,
    mechanical: bool,
) -> Result<Option<Value>> {
    let chat = &lease.chat_id;
    let mut row = probation(db, lease, slot)?;
    if !authority(db, chat)?["effective_write_enabled"]
        .as_bool()
        .unwrap_or(false)
    {
        return Ok(row);
    }
    let updated = db.execute(
        "UPDATE mutation_probation SET calls=calls+1,successful_calls=successful_calls+?1,
        semantic_errors=semantic_errors+?2,mechanical_errors=mechanical_errors+?3,
        status=CASE WHEN successful_calls+?1>=2 THEN 'passed' ELSE 'probation' END,
        lkg_version=CASE WHEN successful_calls+?1>=2 THEN version ELSE lkg_version END,updated_at=?4
        WHERE chat_id=?5 AND epoch=?6 AND slot_id=?7 AND version=?8 AND status='probation'",
        params![
            ok,
            !ok && !mechanical,
            !ok && mechanical,
            now(),
            chat,
            lease.epoch,
            slot,
            version
        ],
    )?;
    if updated == 1 {
        row = probation(db, lease, slot)?;
        if let Some(passed) = row.as_ref().filter(|v| v["status"] == "passed") {
            db.execute("UPDATE mutation_version SET status='lkg' WHERE chat_id=? AND slot_id=? AND version=?",
                params![chat,slot,version])?;
            db.execute("UPDATE mutation_draft SET status='active',updated_at=? WHERE chat_id=? AND draft_id=?",
                params![now(),chat,passed["draft_id"].as_str()])?;
        }
    }
    Ok(row)
}

impl Storage {
    pub fn invocation(&self, lease: &Lease, record: &Value) -> Result<Value> {
        let chat = &lease.chat_id;
        let slot = required(record, "slot_id")?;
        let version = record["version"]
            .as_u64()
            .or_else(|| record["slot_version"].as_u64())
            .context("invalid mutation invocation version")?;
        let id = required(record, "draft_id")?;
        let method = record["method"].as_str().unwrap_or_default();
        let ok = record["ok"]
            .as_bool()
            .context("invalid mutation invocation status")?;
        let code = record["error"]["code"]
            .as_str()
            .unwrap_or("candidate_error");
        let mechanical = record["mechanical"].as_bool().unwrap_or({
            matches!(
                code,
                "worker_timeout"
                    | "worker_crash"
                    | "worker_protocol"
                    | "worker_frame_quota"
                    | "worker_unavailable"
                    | "candidate_contract_error"
            )
        });
        let observed = record
            .get("observed_calls")
            .cloned()
            .unwrap_or_else(|| json!([]));
        ensure!(observed.is_array(), "invalid mutation observations");
        let hash = digest(if ok {
            &record["result"]
        } else {
            &record["error"]
        })?;
        let duration = record["duration_ms"].as_f64().unwrap_or(0.0);
        ensure!(
            duration.is_finite() && duration >= 0.0,
            "invalid mutation duration"
        );
        let status = if ok { "succeeded" } else { "failed" };
        let metadata = json!({"run_id":record["run_id"],"outer_tool_call_id":record["outer_tool_call_id"],
            "cell_execution_id":record["cell_execution_id"],"nested_call_id":record["nested_call_id"],"method":method,"duration_ms":duration});
        self.write(|db|{
            guard(db,lease,false)?;
            let item=active(db,lease,slot,version,method)?;
            ensure!(item["draft_id"]==id,"stale_mutation_ref");
            if ok{
                merge_dependencies(db,&item,&record["dependencies"])?;
            }else{
                failure(db,&item,"invocation",code,&json!({"duration_ms":duration}))?;
            }
            let invocation=new_execution_id("minvoke")?;
            db.execute("INSERT INTO mutation_invocation VALUES(?,?,?,?,?,?,?,?,?,?,?)",
                params![invocation,chat,id,slot,version,lease.generation,status,stable(&observed)?,hash,stable(&metadata)?,now()])?;
            let probation=observe(db,lease,slot,version,ok,mechanical)?;
            Ok(json!({"invocation_id":invocation,"draft_id":id,"slot_id":slot,"version":version,"status":status,
                "result_sha256":hash,"probation":probation}))
        })
    }

    pub fn status(&self, chat: &str, limit: usize) -> Result<Value> {
        chat_id(chat)?;
        let limit = limit.clamp(1, 100);
        self.read(|db|{
            let drafts=rows(db,"SELECT draft_id,slot_id,
                CASE WHEN json_valid(body_json) THEN json_extract(body_json,'$.declared_kind') END AS declared_kind,
                CASE WHEN json_valid(body_json) THEN json_extract(body_json,'$.alias') END AS alias,
                CASE WHEN json_valid(body_json) THEN status ELSE 'unavailable' END AS status,
                CASE WHEN json_valid(body_json) THEN json_extract(body_json,'$.source_sha256') END AS source_sha256,created_at,updated_at
                FROM mutation_draft WHERE chat_id=?1
                AND epoch=(SELECT epoch FROM mounts WHERE chat_id=?1 ORDER BY mount_revision DESC LIMIT 1)
                ORDER BY created_at DESC LIMIT ?2",params![chat,limit])?;
            let active=rows(db,"SELECT slot_id,version,draft_id,mount_revision,created_at FROM mutation_activation
                WHERE chat_id=?1 AND epoch=(SELECT epoch FROM mounts WHERE chat_id=?1 ORDER BY mount_revision DESC LIMIT 1)
                AND active=1 ORDER BY slot_id",[chat])?;
            let probation=rows(db,"SELECT chat_id,slot_id,version,draft_id,previous_version,lkg_version,status,calls,successful_calls,
                semantic_errors,mechanical_errors,updated_at FROM mutation_probation WHERE chat_id=?1
                AND epoch=(SELECT epoch FROM mounts WHERE chat_id=?1 ORDER BY mount_revision DESC LIMIT 1) ORDER BY slot_id",[chat])?;
            let failures=rows(db,"SELECT failure_id,draft_id,stage,proposal_fingerprint,code,details_json,created_at
                FROM mutation_failure WHERE chat_id=?1 AND draft_id IN
                (SELECT draft_id FROM mutation_draft WHERE chat_id=?1
                 AND epoch=(SELECT epoch FROM mounts WHERE chat_id=?1 ORDER BY mount_revision DESC LIMIT 1))
                ORDER BY created_at DESC LIMIT ?2",params![chat,limit])?;
            Ok(json!({"schema":SCHEMA,"authority":super::effective_authority(db,chat)?,"drafts":drafts,"active":active,"probation":probation,
                "failures":failures,"retention":{"slot_versions":RETAINED}}))
        })
    }

    pub fn history(&self, chat: &str, limit: usize) -> Result<Value> {
        chat_id(chat)?;
        let limit = limit.clamp(1, 100);
        self.read(|db|{
            let receipts=rows(db,"SELECT receipt_id,draft_id,kind,payload_json,receipt_digest,created_at FROM mutation_receipt
                WHERE chat_id=? ORDER BY created_at DESC LIMIT ?",params![chat,limit])?;
            for receipt in &receipts{
                ensure!(receipt["receipt_digest"]==digest(&receipt["payload"])?,"mutation receipt digest changed");
            }
            let versions=rows(db,"SELECT slot_id,version,draft_id,previous_version,content_sha256,status,created_at
                FROM mutation_version WHERE chat_id=? ORDER BY created_at DESC LIMIT ?",params![chat,limit])?;
            let activations=rows(db,"SELECT slot_id,version,draft_id,
                CASE WHEN epoch=(SELECT epoch FROM mounts WHERE chat_id=?1 ORDER BY mount_revision DESC LIMIT 1)
                     THEN active ELSE 0 END AS active,action,mount_revision,receipt_digest,created_at
                FROM mutation_activation WHERE chat_id=?1 ORDER BY mount_revision DESC LIMIT ?2",params![chat,limit])?;
            let invocations=rows(db,"SELECT invocation_id,draft_id,slot_id,version,generation AS kernel_generation,status,
                observed_calls_json,result_sha256,metadata_json,created_at FROM mutation_invocation WHERE chat_id=? ORDER BY created_at DESC LIMIT ?",params![chat,limit])?;
            Ok(json!({"schema":SCHEMA,"versions":versions,"activations":activations,"receipts":receipts,"invocations":invocations}))
        })
    }

    pub fn gc(&self, lease: &Lease, older_than: std::time::Duration) -> Result<Value> {
        self.write(|db|{
            guard(db,lease,false)?;
            let retired=db.execute("UPDATE mutation_version AS v SET status='garbage_collected' WHERE v.rowid IN (
                SELECT i.rowid FROM mutation_version i WHERE i.chat_id=? AND i.epoch=? AND i.status NOT IN ('lkg','garbage_collected') AND i.created_at<?
                AND NOT EXISTS(SELECT 1 FROM mutation_activation a WHERE a.chat_id=i.chat_id AND a.slot_id=i.slot_id AND a.version=i.version AND a.active=1)
                AND NOT EXISTS(SELECT 1 FROM mutation_probation p WHERE p.chat_id=i.chat_id AND p.slot_id=i.slot_id
                    AND i.version IN (p.version,p.previous_version,p.lkg_version))
                ORDER BY i.created_at LIMIT 100)",params![lease.chat_id,lease.epoch,now()-older_than.as_secs_f64()])?;
            Ok(json!({"garbage_collected":retired}))
        })
    }
}
