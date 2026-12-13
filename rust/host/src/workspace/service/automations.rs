use super::{text, WorkService};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use tokio::task::spawn_blocking;

impl WorkService {
    pub(super) async fn automation_receipt(&self, msg: &Value) -> Value {
        let request = text(&msg["request_id"]);
        let error = |code: &str| json!({"type":"automation:error","request_id":request,"action":"run","error":code});
        if !msg["request_id"].is_string()
            || request.trim().is_empty()
            || request.chars().count() > 256
        {
            return error("invalid_request_id");
        }
        let id = text(&msg["id"]);
        if id.is_empty() {
            return error("automation_run_unknown");
        }
        let worker = self.clone();
        let task = id.clone();
        let key = format!("automation:{id}:manual:{request}");
        let receipt = spawn_blocking(move || {
            worker.access(|db| {
                Ok(db
                    .query_row(
                        "SELECT job_id,status FROM work_job WHERE owner_kind='automation'
                         AND owner_id=? AND kind='automation.execute.v1'
                         AND idempotency_key=? AND chat_id=''",
                        [task, key],
                        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                    )
                    .optional()?)
            })
        })
        .await;
        match receipt {
            Ok(Ok(Some((job, status)))) => json!({
                "type":"automation:accepted","action":"run","id":id,"request_id":request,
                "job_id":job,"status":status,
            }),
            _ => error("automation_run_unknown"),
        }
    }
}
