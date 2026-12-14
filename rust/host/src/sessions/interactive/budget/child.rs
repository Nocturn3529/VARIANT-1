use super::super::digest;
use super::{charge, hold_unmeasured, now, schema, usage, validate, Budget, Ledger, KEYS};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use variant1_runtime::children::JOB_KIND;

const INVALID: &str = "invalid child charge";

pub struct ChildPermit {
    ledger: Ledger,
    run: String,
    parent: String,
    rollup: String,
    binding: String,
}

fn child_key(id: &str, prefix: &str) -> bool {
    id.strip_prefix(prefix).is_some_and(|suffix| {
        suffix.len() == 32
            && suffix
                .bytes()
                .all(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase())
    })
}

fn owner(parent: &str, id: &str, chat: &str, generation: i64) -> Result<String> {
    validate(parent, 256)?;
    ensure!(
        !parent.starts_with("childchat_")
            && !parent.starts_with("worker:")
            && child_key(id, "child_")
            && child_key(chat, "childchat_")
            && generation > 0,
        INVALID
    );
    Ok(format!("child-rollup:{id}:{generation}"))
}

pub(super) fn waiting(
    db: &Connection,
    parent: &str,
    limits: &Budget,
    include_running: bool,
) -> Result<bool> {
    if !KEYS.iter().any(|key| limits.limited(key)) {
        return Ok(false);
    }
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM native_child_budget WHERE parent_chat_id=?1
         AND state IN ('measured','running') AND (?2 OR state='measured'))",
        params![parent, include_running],
        |row| row.get(0),
    )?)
}

impl Ledger {
    pub fn begin_child_usage(&self, chat: &str, run: &str, job: &Value) -> Result<ChildPermit> {
        let id = job["owner"]["id"].as_str().context(INVALID)?;
        let parent = job["scope"]["chat_id"].as_str().context(INVALID)?;
        let generation = job["input_manifest"]["generation"]
            .as_i64()
            .context(INVALID)?;
        let rollup = owner(parent, id, chat, generation)?;
        let job_id = job["job_id"].as_str().context(INVALID)?;
        let binding = identity(parent, id, chat, generation, job_id, run)?;
        ensure!(
            job["kind"] == JOB_KIND
                && job["owner"]["kind"] == "child"
                && job["input_manifest"]["child_id"] == id
                && job["attempt"] == 1
                && job["cancel_requested"] != true,
            INVALID
        );
        self.transaction(true, |db| {
            schema::writable(db, parent)?;
            let budget = Budget::load(db, parent)?;
            ensure!(
                !budget.exhausted() && !waiting(db, parent, &budget, false)?,
                "parent budget unavailable"
            );
            let collision: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM native_child_budget WHERE
                  (child_id=?1 OR child_chat_id=?2) AND (child_id<>?1 OR child_chat_id<>?2
                    OR parent_chat_id<>?3 OR generation>=?4 OR state IN ('running','measured')))
                 OR EXISTS(SELECT 1 FROM astb_budget_charge WHERE chat_id=?3 AND run_id=?5)",
                params![id, chat, parent, generation, rollup],
                |row| row.get(0),
            )?;
            ensure!(!collision, "child generation unavailable");
            ensure!(db.execute(
                "INSERT INTO native_child_budget(child_id,child_chat_id,parent_chat_id,generation,
                 job_id,run_id,state,usage_json,binding_sha256,updated_at) VALUES(?,?,?,?,?,?,'running','',?,?)",
                params![id,chat,parent,generation,job_id,run,binding,now()?])? == 1, INVALID);
            Ok(())
        })?;
        Ok(ChildPermit {
            ledger: self.clone(),
            run: run.to_owned(),
            parent: parent.to_owned(),
            rollup,
            binding,
        })
    }
}

fn identity(
    parent: &str,
    id: &str,
    chat: &str,
    generation: i64,
    job: &str,
    run: &str,
) -> Result<String> {
    validate(job, 512)?;
    validate(run, 512)?;
    digest(json!([
        "native_child_budget.v1",
        parent,
        id,
        chat,
        generation,
        job,
        run
    ]))
}

fn measurement(value: &Value, run: &str) -> Result<Value> {
    ensure!(
        value["run_id"] == run
            && value["llm_calls"].is_u64()
            && value["total_tokens"].is_u64()
            && value["cost_known"].is_boolean()
            && value["tokens_known"].is_boolean()
            && value["wall_time_s"].is_number()
            && value["cost_usd"].is_number(),
        INVALID
    );
    usage(value)?;
    Ok(
        json!({"run_id":run, "cost_usd":value["cost_usd"],"llm_calls":value["llm_calls"],
        "total_tokens":value["total_tokens"],"wall_time_s":value["wall_time_s"],
        "tokens_known":value["tokens_known"],"cost_known":value["cost_known"]}),
    )
}

impl ChildPermit {
    pub fn settle(self, result: &Value) -> Result<()> {
        let usage = measurement(result, &self.run)?;
        let encoded = serde_json::to_string(&usage)?;
        let measured = digest(json!([self.binding, encoded]))?;
        self.ledger.transaction(true, |db| {
            ensure!(
                db.execute(
                    "UPDATE native_child_budget SET state='measured',usage_json=?,updated_at=?,binding_sha256=?
                 WHERE run_id=? AND parent_chat_id=? AND state='running' AND usage_json='' AND binding_sha256=?",
                    params![encoded, now()?, measured,self.run, self.parent,self.binding]
                )? == 1,
                INVALID
            );
            Ok(())
        })?;
        self.ledger.transaction(true, |db| {
            reconcile(db, &self.run, Some((&self.parent, &self.rollup, &encoded)))
        })
    }
}

fn reconcile(db: &Connection, run: &str, expected: Option<(&str, &str, &str)>) -> Result<()> {
    let (parent, id, chat, generation, state, encoded,job,binding) = db
        .query_row(
            "SELECT parent_chat_id,child_id,child_chat_id,generation,state,usage_json,job_id,binding_sha256
         FROM native_child_budget WHERE run_id=? AND length(CAST(usage_json AS BLOB))<=1024
         AND length(parent_chat_id)<=256 AND length(job_id)<=512 AND length(child_id)<=64
         AND length(child_chat_id)<=64 AND length(binding_sha256)=64",
            [run],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                ))
            },
        )
        .optional()?
        .context(INVALID)?;
    let rollup = owner(&parent, &id, &chat, generation)?;
    let original = identity(&parent, &id, &chat, generation, &job, run)?;
    let verified = if state == "measured" {
        digest(json!([original, encoded]))?
    } else {
        ensure!(
            state == "running" && encoded.is_empty() && expected.is_none(),
            INVALID
        );
        original
    };
    ensure!(verified == binding, INVALID);
    if let Some(binding) = expected {
        ensure!(
            binding == (parent.as_str(), rollup.as_str(), encoded.as_str()) && state == "measured",
            INVALID
        );
    }
    let retired: bool = db.query_row(
        "SELECT continuation_state='owner_tombstoned'
        OR lifecycle_state<>'active' OR COALESCE(tombstoned_at,0)<>0 OR deletion_saga_state<>''
        FROM astb_chat_runtime WHERE chat_id=?",
        [&parent],
        |row| row.get(0),
    )?;
    let status = if retired {
        "unknown"
    } else if state == "measured" {
        let mut snapshot = measurement(&serde_json::from_str(&encoded)?, run)?;
        snapshot["run_id"] = json!(rollup);
        charge(db, &parent, &rollup, &snapshot)?;
        "charged"
    } else {
        Budget::load(db, &parent)?;
        hold_unmeasured(db, &parent, &rollup)?;
        "unknown"
    };
    ensure!(
        db.execute(
            "UPDATE native_child_budget SET state=?,updated_at=?
        WHERE run_id=? AND parent_chat_id=? AND state=?",
            params![status, now()?, run, parent, state]
        )? == 1,
        INVALID
    );
    Ok(())
}

pub(in crate::sessions::interactive) fn recover(db: &mut Connection) -> Result<()> {
    let runs = db.prepare(
        "SELECT run_id FROM native_child_budget WHERE state IN ('running','measured') ORDER BY updated_at LIMIT 4096"
    )?.query_map([], |row| row.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    for run in runs {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if reconcile(&tx, &run, None).is_ok() {
            tx.commit()?;
        } else {
            tx.rollback()?;
            eprintln!("[op] level=warn source=child event=usage_pending");
        }
    }
    Ok(())
}
