use super::{
    contract::{Grant, Invocation},
    Extensions,
};
use crate::extensions::{
    catalog, digest,
    store::{now, stable},
};
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

pub(super) fn random_id(prefix: &str) -> Result<String> {
    let bytes = crate::execution_store::new_execution_id("")?;
    Ok(format!("{prefix}{}", &bytes[1..]))
}

fn fingerprint(row: &Value, kind: &str, arguments: &Value, context: &Value) -> Result<String> {
    let mut semantic = context.clone();
    if let Some(object) = semantic.as_object_mut() {
        for field in [
            "request_id",
            "outer_tool_call_id",
            "nested_call_id",
            "cell_execution_id",
        ] {
            object.remove(field);
        }
    }
    digest(&json!({"operation":"plugin.invoke","arguments":{
        "package_digest":row["package_digest"],"contribution_kind":kind,
        "contribution_id":row["contribution_id"],"handler":row["handler"],"effect_class":row["effect_class"],
        "arguments":arguments,"context":semantic
    }}))
}

fn public(arguments: &Value) -> Value {
    let mut value = arguments.clone();
    if let Some(object) = value.as_object_mut() {
        object.remove("token");
        object.remove("credentials");
    }
    value
}

pub(super) fn redact(value: &mut Value, arguments: &Value) {
    fn replace(value: &mut Value, secrets: &[&str]) {
        match value {
            Value::String(text) => {
                for secret in secrets {
                    *text = text.replace(secret, "[redacted]");
                }
            }
            Value::Array(items) => {
                for item in items {
                    replace(item, secrets);
                }
            }
            Value::Object(entries) => {
                for (mut name, mut child) in std::mem::take(entries) {
                    for secret in secrets {
                        name = name.replace(secret, "[redacted]");
                    }
                    replace(&mut child, secrets);
                    entries.insert(name, child);
                }
            }
            _ => {}
        }
    }
    let mut secrets = std::iter::once(&arguments["token"])
        .chain(
            arguments["credentials"]
                .as_object()
                .into_iter()
                .flat_map(|map| map.values()),
        )
        .filter_map(|v| v.as_str().filter(|s| !s.is_empty()))
        .collect::<Vec<_>>();
    secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
    if !secrets.is_empty() {
        replace(value, &secrets);
    }
}

fn operation(db: &Connection, id: &str) -> Result<Value> {
    let mut stmt =
        db.prepare("SELECT * FROM extension_worker_operation_v2 WHERE operation_id=?")?;
    let mut rows = stmt.query([id])?;
    let row = rows.next()?.context("unknown plugin operation")?;
    let mut out = json!({});
    for key in [
        "operation_id",
        "dedupe_key",
        "idempotency_key",
        "request_fingerprint",
        "package_id",
        "package_digest",
        "contribution_id",
        "handler",
        "effect_class",
        "status",
    ] {
        out[key] = row.get::<_, String>(key)?.into();
    }
    for key in ["attempt_count", "worker_generation"] {
        out[key] = row.get::<_, i64>(key)?.into();
    }
    for key in ["prepared_at", "dispatched_at", "finished_at"] {
        out[key] = row.get::<_, f64>(key)?.into();
    }
    for key in ["arguments", "context", "result", "error"] {
        let raw = row.get::<_, String>(format!("{key}_json").as_str())?;
        out[key] = if raw.is_empty() {
            if key == "error" {
                json!({})
            } else {
                Value::Null
            }
        } else {
            serde_json::from_str(&raw)?
        };
    }
    Ok(out)
}

fn migrate(db: &Connection) -> Result<()> {
    let migration = "messaging-credentials-v2";
    if db
        .prepare("SELECT 1 FROM extension_worker_migration WHERE name=?")?
        .exists([migration])?
    {
        return Ok(());
    }
    let mut after = 0_i64;
    loop {
        let batch=db.prepare("SELECT rowid,operation_id FROM extension_worker_operation_v2
          WHERE rowid>? AND json_extract(context_json,'$.surface')='messaging'
          AND (json_type(arguments_json,'$.token') IS NOT NULL OR json_type(arguments_json,'$.credentials') IS NOT NULL)
          ORDER BY rowid LIMIT 128")?
          .query_map([after],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?)))?
          .collect::<rusqlite::Result<Vec<_>>>()?;
        if batch.is_empty() {
            break;
        }
        for (index, id) in batch {
            after = index;
            let row = operation(db, &id)?;
            let arguments = &row["arguments"];
            let cleaned = public(arguments);
            let hash =
                |args: &Value| fingerprint(&row, "messaging_adapters", args, &row["context"]);
            let updated = if hash(arguments)? == row["request_fingerprint"] {
                hash(&cleaned)?
            } else {
                String::new()
            };
            let masked = |key: &str| -> Result<String> {
                let mut value = row[key].clone();
                redact(&mut value, arguments);
                stable(&value)
            };
            db.execute("UPDATE extension_worker_operation_v2 SET arguments_json=?,request_fingerprint=?,
                result_json=CASE WHEN result_json='' THEN '' ELSE ? END,error_json=CASE WHEN error_json='' THEN '' ELSE ? END WHERE operation_id=?",
                params![stable(&cleaned)?,updated,masked("result")?,masked("error")?,id])?;
        }
    }
    db.execute(
        "INSERT INTO extension_worker_migration(name) VALUES(?)",
        [migration],
    )?;
    Ok(())
}

pub(super) fn initialize(ext: &Extensions) -> Result<Value> {
    ext.transaction(|db|{
        db.execute_batch(include_str!("schema.sql"))?;
        migrate(db)?;
        let safe=db.execute("UPDATE extension_worker_operation_v2 SET status='prepared',error_json=?,worker_generation=0 WHERE status='dispatched'
            AND effect_class IN ('pure','read')",[stable(&json!({"code":"startup_recovery","message":"safe retry is prepared"}))?])?;
        let unknown=db.execute("UPDATE extension_worker_operation_v2 SET status='unknown_effect',finished_at=?,error_json=? WHERE status='dispatched'
            AND effect_class NOT IN ('pure','read')",params![now(),stable(&json!({"code":"unknown_effect","message":"backend restarted after effect dispatch"}))?])?;
        Ok(json!({"safe_prepared":safe,"unknown_effect":unknown}))
    })
}

pub(super) fn prepare(ext: &Extensions, request: &Invocation) -> Result<Value> {
    let key = request.key.trim();
    let dedupe = if key.is_empty() {
        random_id("auto:")?
    } else {
        key.to_owned()
    };
    let arguments = if request.kind == "messaging_adapters" {
        public(&request.arguments)
    } else {
        request.arguments.clone()
    };
    let fields = json!({"package_digest":request.digest,"contribution_id":request.contribution,"handler":request.handler,"effect_class":request.effect});
    let hash = fingerprint(&fields, &request.kind, &arguments, &request.context)?;
    ext.transaction(|db|{
        catalog::check_chat(db, request.context["chat_id"].as_str().unwrap_or_default())?;
        let prior:Option<(String,String)>=db.query_row(
            "SELECT operation_id, request_fingerprint FROM extension_worker_operation_v2 WHERE package_digest=? AND contribution_id=? AND dedupe_key=?",
            params![request.digest,request.contribution,dedupe], |r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        if let Some((id,previous))=prior {
            ensure!(previous==hash,"idempotency key was already used for a different plugin request");
            return operation(db,&id);
        }
        let id=random_id("plugin-op-")?;
        db.execute("INSERT INTO extension_worker_operation_v2(operation_id,dedupe_key,idempotency_key,request_fingerprint,
            package_id,package_digest,contribution_id,handler,effect_class,status,arguments_json,context_json,prepared_at)
            VALUES(?,?,?,?,?,?,?,?,?,'prepared',?,?,?)",
            params![id,dedupe,request.key,hash,request.id,request.digest,request.contribution,request.handler,request.effect,
                stable(&arguments)?,stable(&request.context)?,now()])?;
        operation(db,&id)
    })
}

pub(super) fn retire_chat(ext: &Extensions, chat: &str) -> Result<()> {
    ext.transaction(|db| {
        catalog::retire_chat(db, chat)?;
        db.execute(
            "UPDATE extension_worker_operation_v2
                SET status=CASE WHEN status='dispatched' AND effect_class NOT IN ('pure','read')
                                THEN 'unknown_effect' ELSE 'failed' END,
                    error_json=?2, finished_at=?3
              WHERE status IN ('prepared','dispatched')
                AND CASE WHEN json_valid(context_json) THEN
                    json_extract(context_json,'$.chat_id')=?1
                    AND (json_extract(context_json,'$.work_scope.chat_id')=?1 OR
                         (json_type(context_json,'$.work_scope') IS NULL AND
                          json_extract(context_json,'$.surface') IS NOT 'websocket'))
                    ELSE 0 END",
            params![
                chat,
                stable(
                    &json!({"code":"chat_retired","message":"plugin invocation was cancelled"})
                )?,
                now()
            ],
        )?;
        Ok(())
    })
}

pub(super) fn inspect(ext: &Extensions, id: &str) -> Result<Value> {
    operation(&catalog::connect(&ext.root, false)?, id)
}

pub(super) fn websocket_pending(ext: &Extensions, id: &str, chat: &str) -> Result<bool> {
    let db = catalog::connect(&ext.root, false)?;
    Ok(db.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM extension_worker_operation_v2
             WHERE operation_id=?1 AND status IN ('prepared','dispatched')
               AND json_extract(context_json,'$.surface')='websocket'
               AND json_extract(context_json,'$.chat_id')=?2
               AND json_extract(context_json,'$.work_scope.chat_id')=?2
        )",
        params![id, chat],
        |row| row.get(0),
    )?)
}

pub(super) fn operations(ext: &Extensions, limit: usize) -> Result<Vec<Value>> {
    let db = catalog::connect(&ext.root, false)?;
    let ids=db.prepare("SELECT operation_id FROM extension_worker_operation_v2 ORDER BY prepared_at DESC LIMIT ?")?
        .query_map([limit.clamp(1,500)],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    ids.iter().map(|id| operation(&db, id)).collect()
}

pub(super) fn expired() -> Value {
    json!({"code":"grant_expired","message":"plugin package grant expired"})
}

pub(super) fn transition(
    ext: &Extensions,
    id: &str,
    expected: &str,
    status: &str,
    dispatch: Option<(u64, Grant)>,
    payload: Value,
) -> Result<Value> {
    ext.transaction(|db|{
        let (status, generation, payload) = match dispatch {
            Some((generation, grant)) => {
                ensure!(status == "dispatched" && expected == "prepared", "invalid plugin dispatch");
                if grant.current(db)? {
                    (status, generation, payload)
                } else {
                    ("failed", 0, expired())
                }
            }
            None => {
                ensure!(status != "dispatched","missing plugin grant");
                (status, 0, payload)
            }
        };
        let dispatched=status=="dispatched";
        let terminal=matches!(status,"succeeded"|"failed"|"unknown_effect");
        let result=if status=="succeeded"{stable(&payload)?}else{String::new()};
        let error=if matches!(status,"prepared"|"failed"|"unknown_effect"){stable(&payload)?}else{String::new()};
        let changed=db.execute("UPDATE extension_worker_operation_v2 SET status=?1,worker_generation=CASE WHEN ?2 THEN ?3 ELSE worker_generation END,
            attempt_count=attempt_count+?2,dispatched_at=CASE WHEN ?2 THEN ?4 ELSE dispatched_at END,finished_at=CASE WHEN ?5 THEN ?4 ELSE finished_at END,
            result_json=?6,error_json=?7 WHERE operation_id=?8 AND status=?9",params![status,dispatched,generation,now(),terminal,result,error,id,expected])?;
        let row = operation(db,id)?;
        ensure!(changed==1 || (row["error"]["code"]=="chat_retired" && self::terminal(&row)),
            "plugin operation state changed");
        Ok(row)
    })
}

pub(super) fn terminal(row: &Value) -> bool {
    matches!(
        row["status"].as_str(),
        Some("succeeded" | "failed" | "unknown_effect")
    )
}

pub(super) fn uncertain(id: &str) -> anyhow::Error {
    crate::broker::unknown_effect(format!(
        "unknown_effect ({id}): the plugin operation could not be confirmed. Do not repeat the operation."
    ))
}

pub(super) fn receipt(row: &Value, replayed: bool) -> Result<Value> {
    if row["status"] != "succeeded" {
        let status = row["status"].as_str().unwrap_or_default();
        let id = row["operation_id"].as_str().unwrap_or_default();
        if status == "unknown_effect" {
            return Err(uncertain(id));
        }
        let message = row["error"]["message"]
            .as_str()
            .unwrap_or("plugin invocation failed");
        bail!("{status} ({id}): {message}");
    }
    Ok(
        json!({"schema":"variant1.plugin-invocation.v1","operation_id":row["operation_id"],
        "package_id":row["package_id"],"package_digest":row["package_digest"],"contribution_id":row["contribution_id"],
        "effect_class":row["effect_class"],"status":"succeeded","attempt_count":row["attempt_count"],
        "replayed":replayed,"result":row["result"]}),
    )
}
