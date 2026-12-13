use super::{text, WorkService};
use crate::workspace::automations::manual_receipt;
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
        let service = self.clone();
        let key = request.clone();
        let receipt =
            spawn_blocking(move || service.access(|db| manual_receipt(db, &id, &key))).await;
        match receipt {
            Ok(Ok(Some(reply))) => reply,
            _ => error("automation_run_unknown"),
        }
    }
}
