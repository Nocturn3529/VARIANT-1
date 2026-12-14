use super::{fingerprint, Receipts};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, Row};
use serde_json::{json, Value};

fn current_run(
    work: &Connection,
    owner: &str,
    child: &Value,
    chat: &str,
    run: &str,
) -> Result<bool> {
    if !work.table_exists(None, "runtime_child_run")?
        || run.len() != 48
        || !run
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    {
        return Ok(false);
    }
    let mut matching = work.prepare_cached(
        "SELECT 1 FROM runtime_child c
         JOIN runtime_child_run r ON c.child_id=r.child_id AND c.generation=r.generation AND c.job_id=r.job_id
         JOIN work_job j ON j.job_id=c.job_id AND j.lease_epoch=r.lease_epoch
         WHERE c.parent_chat_id=?1 AND c.child_id=?2 AND c.child_chat_id=?3 AND c.generation=?4
         AND c.job_id=?5 AND r.run_id=?6 AND r.lease_epoch>0 AND r.lease_owner<>''
         AND (j.status<>'running' OR j.lease_owner=r.lease_owner)",
    )?;
    Ok(matching.exists(params![
        owner,
        child["child_id"].as_str(),
        chat,
        child["run_generation"].as_u64(),
        child["work_job_id"].as_str(),
        run,
    ])?)
}

fn receipt(row: &Row<'_>, chat: &str, run: &str) -> Result<Value> {
    let id = row.get_ref(0)?.as_str()?;
    let capability = row.get_ref(1)?.as_str()?;
    let status = row.get_ref(2)?.as_str()?;
    let generation: u64 = row.get(3)?;
    let origin: Value = serde_json::from_str(row.get_ref(4)?.as_str()?)?;
    ensure!(
        generation > 0
            && origin.as_object().is_some_and(|o| o.len() == 6)
            && ["nested_call_id", "cell_execution_id", "outer_tool_call_id"]
                .iter()
                .all(|key| origin[*key].as_str().is_some_and(|value| !value.is_empty()))
            && origin["chat_id"] == chat
            && origin["run_id"] == run
            && origin["kernel_generation"].as_str().is_some_and(|text| {
                matches!(text.as_bytes().first(), Some(b'1'..=b'9'))
                    && text.parse::<u64>() == Ok(generation)
            })
            && fingerprint(&origin)? == id
            && matches!(status, "ok" | "pending" | "failed" | "unknown_effect"),
        "invalid child tool receipt"
    );
    let kind = match capability {
        "session"
        | "read_file"
        | "glob"
        | "grep"
        | "run_command"
        | "artifacts"
        | "web_search"
        | "skills"
        | "remote_handle_dispatch" => capability,
        _ => "other",
    };
    Ok(json!({"receipt_id":id, "kind":kind, "status":status}))
}

impl Receipts {
    pub(in crate::broker) fn child_activity(
        &self,
        work: &Connection,
        parent: &str,
        child: &Value,
        limit: usize,
    ) -> Result<Option<Value>> {
        let Some(run) = child["run_id"].as_str() else {
            return Ok(None);
        };
        let chat = child["child_chat_id"]
            .as_str()
            .context("missing child chat")?;
        if !current_run(work, parent, child, chat, run)? {
            return Ok(None);
        }
        let mut db = self
            .db
            .lock()
            .map_err(|_| anyhow::anyhow!("receipt lock failed"))?;
        let read = db.transaction()?;
        let bound = read
            .prepare_cached(
                "SELECT 1 FROM kernel_worker_binding b JOIN kernel_worker_profile p USING(chat_id)
             WHERE b.chat_id=?1 AND b.source='child' AND b.key_hash=?2 AND p.parent_chat_id=?3
             AND json_extract(p.identity_json,'$.source')='child'
             AND json_extract(p.identity_json,'$.runtime_id')=?1
             AND json_type(p.identity_json,'$.restricted')='true'
             AND json_type(p.identity_json,'$.mutation_enabled')='false'",
            )?
            .exists(params![chat, fingerprint(&json!(["child", chat]))?, parent])?;
        if !bound {
            return Ok(None);
        }
        let cap = limit.clamp(1, 50);
        let mut statement = read.prepare_cached(
            "SELECT a.id,substr(a.capability,1,64),coalesce(o.status,'pending'),a.generation,
             CASE WHEN length(CAST(a.origin AS BLOB))<=16384 THEN a.origin END
             FROM kernel_tool_admission a LEFT JOIN kernel_tool_outcome o USING(id)
             WHERE a.chat_id=? AND a.run_id=? ORDER BY a.rowid DESC LIMIT ?",
        )?;
        let mut rows = statement.query(params![chat, run, cap + 1])?;
        let mut items = Vec::new();
        while items.len() < cap {
            let Some(row) = rows.next()? else { break };
            items.push(receipt(row, chat, run)?);
        }
        let truncated = rows.next()?.is_some();
        Ok(Some(json!({
            "schema":"variant1.child-receipts.v1","parent_chat_id":parent,
            "child_id":child["child_id"],"child_chat_id":chat,"run_id":run,
            "run_generation":child["run_generation"], "truncated":truncated,"items":items
        })))
    }
}
