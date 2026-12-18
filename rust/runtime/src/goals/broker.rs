use crate::{
    bridge::Cancellation,
    broker::{unknown_effect, ToolCall, ToolRegistry},
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::sync::Arc;

type GoalWork = Arc<dyn Fn(&Value) -> Result<Value> + Send + Sync>;

pub fn register(registry: &mut ToolRegistry, work: GoalWork) -> Result<()> {
    let methods = vec![
        json!({"name":"get_goal","condition":"chat_goal_owner","effect_class":"read","params":{},
            "description":"Read this chat's current goal, status, token use and remaining budget. Returns goal=None when absent."}),
        json!({"name":"create_goal","condition":"chat_goal_owner","effect_class":"external_side_effect",
            "signature":"create_goal(objective, token_budget=None)",
            "description":"Create a standing goal only at the user's explicit request. Supply a token budget only if the user requested one. An unfinished goal cannot be replaced.",
            "params":{"objective":{"type":"string","required":true,"maxLength":32000},"token_budget":{"type":"integer","required":false}}}),
        json!({"name":"update_goal","condition":"chat_goal_owner","effect_class":"external_side_effect",
            "description":"Mark complete only after verifying every requirement. Mark blocked only after the same blocker stops three consecutive goal turns. Pause only at the user's request. This cannot resume a goal or increase its budget.",
            "params":{"status":{"type":"string","required":true,"enum":["complete","blocked","paused"]}}}),
    ];
    registry.register_session(false, methods, move |call, cancel| {
        Box::pin(invoke(work.clone(), call, cancel))
    })
}

async fn invoke(work: GoalWork, call: ToolCall, cancel: Cancellation) -> Result<Value> {
    let action = call.args["operation"]
        .as_str()
        .context("missing goal operation")?;
    let fields: &[&str] = match action {
        "get_goal" => &[],
        "create_goal" => &["objective", "token_budget"],
        "update_goal" => &["status"],
        _ => anyhow::bail!("unsupported goal operation"),
    };
    let mut arguments = call
        .args
        .as_object()
        .context("invalid goal arguments")?
        .clone();
    arguments.remove("operation");
    ensure!(
        arguments.keys().all(|k| fields.contains(&k.as_str())),
        "unexpected goal argument"
    );
    let request = json!({"action":action,"chat_id":call.chat_id,"run_id":call.run_id,
        "generation":call.generation,"origin":call.origin,"scope":call.owner["scope"],"arguments":arguments});
    let effect = action != "get_goal";
    tokio::task::spawn_blocking(move || {
        ensure!(
            !cancel.is_cancelled(),
            "goal call cancelled before admission"
        );
        let result = work(&request)?;
        if let Some(view) = result.get("goal").filter(|g| g.is_object()) {
            ensure!(
                view["session_id"] == request["chat_id"],
                "goal belongs to another chat"
            );
        }
        Ok(result)
    })
    .await
    .map_err(|_| {
        if effect {
            unknown_effect("Goal commit not confirmed. Read this chat's goal before continuing.")
        } else {
            anyhow::anyhow!("goal service unavailable")
        }
    })?
}
