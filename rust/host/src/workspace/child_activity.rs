use super::{records, validate_schema, WorkReader, WorkService};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, Row};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::{sync::watch, task::spawn_blocking};
use variant1_runtime::{broker::ToolRuntime, children};

pub struct ChildChanges {
    reader: WorkReader,
    chat: String,
    changes: watch::Receiver<u64>,
    offset: u64,
    sequence: u64,
}

impl ChildChanges {
    pub async fn next_revision(&mut self) -> Result<u64> {
        loop {
            self.changes.changed().await?;
            tokio::time::sleep(Duration::from_millis(40)).await;
            self.changes.borrow_and_update();
            let reader = self.reader.clone();
            let chat = self.chat.clone();
            let sequence = spawn_blocking(move || {
                let mut db = reader.open_readonly()?;
                let tx = db.transaction()?;
                validate_schema(&tx)?;
                available(&tx, &chat)?;
                children::revision(&tx, &chat)
            })
            .await??;
            if sequence > self.sequence {
                self.sequence = sequence;
                return sequence
                    .checked_add(self.offset)
                    .filter(|n| *n < (1 << 53))
                    .context("child revision overflow");
            }
        }
    }
}

const ACTIVITY: &str = "SELECT operation_id,kind,status,revision,created_at,updated_at,
    completed_at,scope_json,json_extract(request_json,'$.attribution.run_id') run_id,
    json_extract(request_json,'$.attribution.cell_execution_id') cell_execution_id
    FROM work_operation WHERE json_extract(scope_json,'$.chat_id')=?1
    ORDER BY updated_at DESC,operation_id DESC LIMIT ?2";

fn identifier(row: &Row<'_>, key: &str, optional: bool) -> Result<Option<String>> {
    let id = row.get::<_, Option<String>>(key)?;
    ensure!(
        id.as_deref().is_some_and(|s| (optional || !s.is_empty())
            && s.len() <= 512
            && s.trim() == s
            && !s.chars().any(char::is_control))
            || (optional && id.is_none()),
        "invalid activity identifier"
    );
    Ok(id)
}

fn available(db: &Connection, chat: &str) -> Result<()> {
    let retired: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM work_retired_chat WHERE chat_id=?)",
        [chat],
        |row| row.get(0),
    )?;
    ensure!(!retired, "chat retired");
    Ok(())
}

fn activity(db: &Connection, chat: &str, cap: usize) -> Result<Vec<Value>> {
    available(db, chat)?;
    let mut statement = db.prepare_cached(ACTIVITY)?;
    let mut rows = statement.query(params![chat, cap])?;
    let mut items = Vec::new();
    while let Some(row) = rows.next()? {
        let mut scope = records::scope(row)?;
        ensure!(scope["chat_id"] == chat, "invalid child operation scope");
        let run = identifier(row, "run_id", true)?;
        scope["run_id"] = json!(run);
        items.push(json!({
            "operation_id":identifier(row,"operation_id",false)?,
            "kind":identifier(row,"kind",false)?,"status":identifier(row,"status",false)?,
            "revision":row.get::<_,u64>("revision")?,"scope":scope,
            "created_at":row.get::<_,f64>("created_at")?,"updated_at":row.get::<_,f64>("updated_at")?,
            "completed_at":row.get::<_,Option<f64>>("completed_at")?,
            "run_id":run,"cell_execution_id":identifier(row,"cell_execution_id",true)?
        }));
    }
    Ok(items)
}

fn last_activity(child: &Value, latest: Option<&Value>) -> Option<Value> {
    let row = latest?;
    let started = child["started_at"].as_f64()?;
    let run = child["run_id"].as_str().filter(|s| !s.is_empty())?;
    if child["status"] != "running"
        || row["run_id"] != run
        || row["created_at"].as_f64()? + 0.001 < started
    {
        return None;
    }
    Some(
        json!({"event":"work.operation","tool":row["kind"],"status":row["status"],
        "title":row["kind"],"ts":row["updated_at"],"run_id":run}),
    )
}

impl WorkService {
    pub fn authorize_child_context(&self, request: &Value) -> Result<String> {
        let (reader, _) = self.child_reader()?;
        let mut db = reader.open_readonly()?;
        let tx = db.transaction()?;
        validate_schema(&tx)?;
        let parent = children::authorize_context(&tx, request)?;
        available(&tx, &parent)?;
        available(
            &tx,
            request["chat_id"].as_str().context("missing child owner")?,
        )?;
        Ok(parent)
    }

    pub fn child_inspection(
        &self,
        tools: &ToolRuntime,
        chat: &str,
        child: &str,
        limit: usize,
    ) -> Result<(Value, ChildChanges)> {
        let (reader, changes) = self.child_reader()?;
        let mut db = reader.open_readonly()?;
        let tx = db.transaction()?;
        validate_schema(&tx)?;
        available(&tx, chat)?;
        let reply = inspect_children(&tx, tools, chat, child, limit)?;
        let sequence = children::revision(&tx, chat)?;
        let offset = reply["revision"]
            .as_u64()
            .and_then(|n| n.checked_sub(sequence))
            .context("invalid child revision")?;
        Ok((
            reply,
            ChildChanges {
                reader: reader.clone(),
                chat: chat.to_owned(),
                changes,
                offset,
                sequence,
            },
        ))
    }
}

fn inspect_children(
    tx: &Connection,
    tools: &ToolRuntime,
    chat: &str,
    child: &str,
    limit: usize,
) -> Result<Value> {
    let mut snapshot = tools.child_inspection(tx, chat, child, limit)?;
    if child.is_empty() {
        for item in snapshot["children"]
            .as_array_mut()
            .context("invalid child roster")?
        {
            if item["status"] == "running"
                && item["cleanup"].is_null()
                && item["run_id"].is_string()
            {
                let target = item["child_chat_id"]
                    .as_str()
                    .context("invalid child chat")?;
                let rows = activity(tx, target, 1)?;
                item["last_activity"] = last_activity(item, rows.first()).unwrap_or_default();
            }
        }
        snapshot["type"] = "children:snapshot".into();
        snapshot["schema"] = "variant1.children-snapshot.v1".into();
        return Ok(snapshot);
    }
    let mut item = snapshot["children"][0].take();
    ensure!(
        item["child_id"] == child && item["cleanup"].is_null(),
        "child unavailable"
    );
    let target = item["child_chat_id"]
        .as_str()
        .context("invalid child chat")?;
    let cap = limit.clamp(1, 100);
    let mut rows = activity(tx, target, cap + 1)?;
    item["last_activity"] = last_activity(&item, rows.first()).unwrap_or_default();
    let truncated = rows.len() > cap;
    rows.truncate(cap);
    let revision: u64 = tx.query_row(
        "SELECT revision FROM work_operation_clock WHERE id=1",
        [],
        |r| r.get(0),
    )?;
    ensure!(revision < (1 << 53), "activity revision overflow");
    let mut detail = json!({"type":"children:detail","schema":"variant1.child-detail.v1",
        "revision":snapshot["revision"],"child":item,"activity":rows,"activity_revision":revision,
        "truncated":truncated,"activity_provenance":"canonical_work_operations"});
    if let Some(native) = snapshot.get_mut("native_receipts") {
        detail["native_receipts"] = native.take();
    }
    Ok(detail)
}
