use super::{
    state::{required, Operation},
    JOB_KIND,
};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection};
use serde_json::{json, Value};

pub(super) fn active(db: &Connection, parent: &str) -> Result<()> {
    let retired: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM runtime_child_tombstone WHERE parent_chat_id=?)",
        [parent],
        |r| r.get(0),
    )?;
    ensure!(!retired, "parent chat is retired");
    Ok(())
}

pub(super) fn request_cancel(
    cancel: &Operation<'_>,
    parent: &str,
    child: &str,
    generation: u64,
    job: &str,
    reason: &str,
) -> Result<()> {
    let receipt = cancel(
        &json!({"chat_id":parent,"child_id":child,"generation":generation,"job_id":job,"reason":reason}),
    )?;
    ensure!(
        receipt["job_id"] == job
            && receipt["scope"]["chat_id"] == parent
            && receipt["kind"] == JOB_KIND
            && receipt["owner"]["kind"] == "child"
            && receipt["owner"]["id"] == child
            && receipt["input_manifest"]["child_id"] == child
            && receipt["input_manifest"]["generation"] == generation
            && (receipt["status"] == "cancelled" || receipt["cancel_requested"] == true),
        "child cancellation not recorded for this assignment"
    );
    Ok(())
}

fn roster(db: &Connection, parent: &str) -> Result<Vec<Value>> {
    let mut query = db.prepare(
        "SELECT c.child_id,c.child_chat_id,c.job_id,c.generation,
        j.status,j.cancel_requested,j.chat_id,j.owner_kind,j.owner_id,j.kind,
        json_extract(j.scope_json,'$.chat_id'),json_extract(j.input_manifest_json,'$.generation'),
        json_extract(j.input_manifest_json,'$.child_id')
        FROM runtime_child c LEFT JOIN work_job j ON j.job_id=c.job_id
        WHERE c.parent_chat_id=? ORDER BY c.created_at,c.child_id",
    )?;
    let mut selected = query.query([parent])?;
    let mut items = Vec::new();
    while let Some(row) = selected.next()? {
        let child = row.get_ref(0)?.as_str()?;
        let chat = row.get_ref(1)?.as_str()?;
        let generation: u64 = row.get(3)?;
        ensure!(
            row.get_ref(6)?.as_str()? == parent
                && row.get_ref(7)?.as_str()? == "child"
                && row.get_ref(8)?.as_str()? == child
                && row.get_ref(9)?.as_str()? == JOB_KIND
                && row.get_ref(10)?.as_str()? == parent
                && row.get::<_, u64>(11)? == generation
                && row.get_ref(12)?.as_str()? == child
                && crate::broker::worker_runtime_id("child", chat)? == chat
                && chat != parent,
            "child job ownership changed"
        );
        items.push(json!({"child_id":child,"child_chat_id":chat,"job_id":row.get_ref(2)?.as_str()?,
            "generation":generation,"status":row.get_ref(4)?.as_str()?,"cancelled":row.get::<_,bool>(5)?}));
    }
    Ok(items)
}

fn live(item: &Value) -> bool {
    !matches!(
        item["status"].as_str(),
        Some("succeeded" | "failed" | "cancelled" | "unknown_effect")
    )
}

pub(super) fn delete(
    db: &Connection,
    parent: &str,
    cancel: &Operation<'_>,
    at: f64,
) -> Result<Value> {
    ensure!(
        !parent.starts_with("childchat_")
            && !parent.starts_with("worker:")
            && parent.trim() == parent,
        "only a parent chat can retire children"
    );
    db.execute("INSERT INTO runtime_child_tombstone(parent_chat_id,started_at) VALUES(?,?) ON CONFLICT(parent_chat_id) DO NOTHING",params![parent,at])?;
    for item in roster(db, parent)?
        .iter()
        .filter(|item| live(item) && item["cancelled"] != true)
    {
        request_cancel(
            cancel,
            parent,
            required(item, "child_id", 512)?,
            item["generation"]
                .as_u64()
                .context("missing child generation")?,
            required(item, "job_id", 512)?,
            "parent_deleted",
        )?;
    }
    let mut children = roster(db, parent)?;
    let pending = children.iter().any(live);
    for item in &mut children {
        ensure!(
            !live(item) || item["cancelled"] == true,
            "child cancellation not durable"
        );
        let info = item.as_object_mut().context("invalid child roster")?;
        info.remove("cancelled");
        info.remove("status");
    }
    if !pending {
        for table in ["runtime_child_message", "runtime_child_run"] {
            db.execute(&format!("DELETE FROM {table} WHERE child_id IN (SELECT child_id FROM runtime_child WHERE parent_chat_id=?)"),[parent])?;
        }
        db.execute(
            "UPDATE runtime_child SET name='',assignment='{}',outcome='{}',updated_at=?
            WHERE parent_chat_id=? AND (name<>'' OR assignment<>'{}' OR outcome<>'{}')",
            params![at, parent],
        )?;
        db.execute("UPDATE runtime_child_tombstone SET completed_at=? WHERE parent_chat_id=? AND completed_at IS NULL",params![at,parent])?;
    }
    Ok(json!({"children":children,"pending":pending}))
}
