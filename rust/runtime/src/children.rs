mod history;
pub(crate) mod inspection;
mod observe;
mod outcomes;
mod retirement;
mod state;

use crate::{
    bridge::Cancellation,
    broker::{ToolCall, ToolRegistry},
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tokio::{
    task::spawn_blocking,
    time::{sleep, Instant},
};

pub use history::read_history;
pub use inspection::revision;
pub use outcomes::authorize_context;
pub use state::{apply, complete};
pub const JOB_KIND: &str = "child.execute.v1";
pub type ChildWork = Arc<dyn Fn(&Value) -> Result<Value> + Send + Sync>;

pub fn descriptor() -> Value {
    let mut row = json!({"alias":"children","category_id":"operate","schema_revision":"variant1.children-seed.v5",
        "handler_revision":"variant1.children-seed-handler.v4","effect_class":"external_side_effect",
        "description":"Spawn isolated child sessions. Keep the returned handles to inspect, send, wait, cancel or restart.",
        "methods":[
        {"name":"spawn","description":"Start a durable child and return its handle.","effect_class":"external_side_effect",
        "signature":"spawn(task, name=None, context=None)","params":{"task":{"type":"string","required":true},
            "name":{"type":"string"},"context":{"type":"string"}}},
        {"name":"list","description":"List this chat's most recent child handles.","effect_class":"read",
        "signature":"list(limit=20)","params":{"limit":{"type":"integer","minimum":1,"maximum":100,"default":20}}},
        {"name":"tree","description":"Inspect child status and usage.","effect_class":"read",
        "signature":"tree(limit=100)","params":{"limit":{"type":"integer","minimum":1,"maximum":100,"default":100}}}
    ]});
    row["methods"].as_array_mut().unwrap().push(json!({"name":"wait","effect_class":"read",
        "description":"Observe child IDs or handles until the first new result. Use after_cursor to skip earlier outcomes.",
        "signature":"wait(targets=None, limit=20, timeout_s=0, after_cursor=None)",
        "params":{"targets":{"type":"array"},"after_cursor":{"type":"string"},
            "limit":{"type":"integer","minimum":1,"maximum":100,"default":20},
            "timeout_s":{"type":"number","minimum":0,"maximum":30,"default":0}}}));
    row
}

fn handle(row: &Value, dispatch: &Value) -> Result<Value> {
    ensure!(
        row["read_only"] != true && row["source"] != "legacy",
        "historical children cannot be controlled"
    );
    let id = state::required(row, "child_id", 512)?;
    let generation = row["run_generation"]
        .as_u64()
        .filter(|v| *v > 0)
        .context("missing child generation")?;
    Ok(
        json!({"$variant1_handle":{"service":"children","kind":"child","id":id,
        "generation":generation,"revision":1,"_dispatch":dispatch,
        "metadata":{"name":row["name"],"status":row["status"],"work_job_id":row["work_job_id"],
            "terminal":state::terminal(row),"reported_text":row["reported_text"].as_str().unwrap_or("").chars().take(2000).collect::<String>()},
        "methods":{"schema":"variant1.remote-handle-methods.v1","items":[
            {"name":"refresh","description":"Connect to the current generation.","params":[],"returns":"child"},
            {"name":"wait","description":"Wait for a terminal or interrupted outcome.","returns":"child",
             "params":[{"name":"timeout_s","type":"number","required":false,"default":30.0}]},
            {"name":"inspect","description":"Inspect the child and its messages.","params":[],"returns":"dict"},
            {"name":"send","control":true,"description":"Send a message.","returns":"child",
             "params":[{"name":"text","type":"string","required":true}]},
            {"name":"cancel","control":true,"description":"Cancel the active child.","params":[],"returns":"child"},
            {"name":"restart","description":"Restart an interrupted or terminal child. Use the new handle.","params":[],"returns":"child"}
        ]}}}),
    )
}

pub fn register(registry: &mut ToolRegistry, work: ChildWork) -> Result<()> {
    outcomes::register(registry, work.clone())?;
    let service = work.clone();
    registry.register(descriptor(), move |call, cancel| {
        Box::pin(invoke(service.clone(), call, cancel))
    })?;
    registry.register_handles(
        "children",
        move |call, cancel| Box::pin(invoke(work.clone(), call, cancel)),
        |call| {
            let h = &call.args["handle"];
            h["service"] == "children"
                && h["kind"] == "child"
                && h["revision"] == 1
                && matches!(call.args["method"].as_str(), Some("send" | "cancel"))
        },
    )
}

fn request(call: &ToolCall) -> Result<Value> {
    let h = &call.args["handle"];
    let remote = call.alias == "remote_handle_dispatch";
    let (action, args, allowed): (&str, &Value, &[&str]) = if remote {
        ensure!(
            h["service"] == "children"
                && h["kind"] == "child"
                && h["revision"].as_u64() == Some(1)
                && h["generation"].as_u64().is_some_and(|v| v > 0)
                && h.as_object().is_some_and(|v| v.len() == 5)
                && call.args.as_object().is_some_and(|v| v.len() == 3),
            "invalid child handle"
        );
        let method = state::required(&call.args, "method", 64)?;
        let keys: &[&str] = match method {
            "refresh" | "cancel" | "inspect" | "restart" => &[],
            "send" => &["text"],
            "wait" => &["timeout_s"],
            _ => bail!("unsupported child handle method"),
        };
        (method, &call.args["arguments"], keys)
    } else {
        let action = state::required(&call.args, "operation", 64)?;
        let keys: &[&str] = match action {
            "spawn" => &["task", "context", "name"],
            "list" | "tree" => &["limit"],
            "wait" => &["targets", "limit", "timeout_s", "after_cursor"],
            _ => bail!("unknown children operation"),
        };
        (action, &call.args, keys)
    };
    let mut req = json!({"action":action,"parent_chat_id":call.chat_id,"scope":call.owner["scope"],
        "origin":call.origin,"workspace_root_ids":call.workspace_root_ids,"cwd":call.cwd});
    for (key, value) in args.as_object().context("invalid child arguments")? {
        if !remote && key == "operation" {
            continue;
        }
        ensure!(allowed.contains(&key.as_str()), "unexpected argument {key}");
        req[key] = value.clone();
    }
    if remote {
        req["child_id"] = state::required(h, "id", 512)?.into();
        req["generation"] = h["generation"].clone();
        if action == "wait" {
            req["action"] = "handle_wait".into();
        }
    }
    Ok(req)
}

async fn invoke(work: ChildWork, call: ToolCall, cancel: Cancellation) -> Result<Value> {
    let req = Arc::new(request(&call)?);
    let action = req["action"].as_str().unwrap();
    let seconds = match &req["timeout_s"] {
        Value::Null if action == "handle_wait" => 30.0,
        Value::Null => 0.0,
        v => v
            .as_f64()
            .filter(|n| (0.0..=30.0).contains(n))
            .context("invalid child wait timeout")?,
    };
    let end = Instant::now() + Duration::from_secs_f64(seconds);
    let mut interval = Duration::from_millis(20);
    loop {
        ensure!(!cancel.is_cancelled(), "child request cancelled");
        let run = work.clone();
        let args = req.clone();
        let mut row = spawn_blocking(move || run(&args)).await??;
        match action {
            "list" => {
                return Ok(Value::Array(
                    row.as_array()
                        .context("invalid child list")?
                        .iter()
                        .map(|item| {
                            let mut value = handle(item, &call.dispatch)?;
                            if item.get("legacy_read_only").is_some() {
                                let meta = &mut value["$variant1_handle"]["metadata"];
                                meta["legacy_read_only"] = item["legacy_read_only"].clone();
                                meta["legacy_incomplete"] = item["legacy_incomplete"].clone();
                            }
                            Ok(value)
                        })
                        .collect::<Result<_>>()?,
                ))
            }
            "inspect" | "tree" => return Ok(row),
            "wait" => {
                let updates = row["updates"].as_array().is_some_and(|v| !v.is_empty());
                if updates || row["settled"] == true || Instant::now() >= end {
                    row["reason"] = if updates {
                        "update"
                    } else if seconds == 0.0 || row["settled"] == true {
                        "snapshot"
                    } else {
                        "timeout"
                    }
                    .into();
                    for item in row["items"]
                        .as_array_mut()
                        .context("invalid child wait result")?
                    {
                        item["handle"] = handle(item, &call.dispatch)?;
                    }
                    return Ok(row);
                }
            }
            "handle_wait"
                if !state::terminal(&row)
                    && row["status"] != "interrupted"
                    && Instant::now() < end => {}
            _ => {
                call.set_receipt_metadata(
                    json!({"child_id":row["child_id"],"generation":row["run_generation"],
                    "work_job_id":row["work_job_id"],"status":row["status"]}),
                )?;
                return handle(&row, &call.dispatch);
            }
        }
        tokio::select! {
            _=cancel.cancelled()=>bail!("child wait cancelled"),
            _=sleep(interval.min(end.saturating_duration_since(Instant::now())))=>{}
        }
        interval = (interval * 2).min(Duration::from_millis(250));
    }
}
