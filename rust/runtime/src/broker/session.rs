use super::{artifact_tools, headless, Grant, ToolCall};
use crate::{bridge::Cancellation, kernel::KERNEL_JOBS};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use tokio::task::spawn_blocking;

pub(super) fn extend(descriptors: &mut Vec<Value>) -> Result<()> {
    let boolean = json!({"type":"boolean","required":false});
    let text = json!({"type":"string","required":false});
    let job = json!({"reason":text,"idempotency_key":text});
    let methods = vec![
        json!({"name":"continuity","effect_class":"read","description":"Inspect this chat's checkpoint and automatic restore settings.","params":{}}),
        json!({"name":"configure_continuity","effect_class":"write","description":"Set or clear this chat's checkpoint and recovery settings.",
            "params":{"checkpoint_enabled":boolean,"restore_on_boot":boolean,"inherit_defaults":boolean}}),
        json!({"name":"checkpoint","effect_class":"write","description":"Queue a checkpoint when this cell is idle.","params":job}),
        json!({"name":"restart","effect_class":"write","description":"Queue a restart after this cell finishes, honoring the checkpoint policy.","params":job}),
    ];
    if let Some(session) = descriptors.iter_mut().find(|v| v["alias"] == "session") {
        session["methods"]
            .as_array_mut()
            .context("invalid session descriptor")?
            .extend(methods);
    } else {
        descriptors.push(json!({"alias":"session","category_id":"base","methods":methods,"schema_revision":"variant1.session.v1","handler_revision":"variant1.kernel-controls.v1"}));
    }
    Ok(())
}

pub(super) fn handles(call: &ToolCall) -> bool {
    call.alias == "session"
        && matches!(
            call.args["operation"].as_str(),
            Some("continuity" | "configure_continuity" | "checkpoint" | "restart")
        )
}

impl Grant {
    pub(super) async fn session_control(
        &self,
        call: ToolCall,
        cancel: Cancellation,
    ) -> Result<Value> {
        headless::interactive(&call.chat_id)?;
        let manager = self.host.manager.clone();
        let enqueue = self
            .host
            .registry
            .artifact_jobs
            .clone()
            .context("kernel jobs unavailable")?;
        spawn_blocking(move || {
            let args = &call.args;
            let op = args["operation"]
                .as_str()
                .context("missing kernel operation")?;
            let fields: &[&str] = match op {
                "continuity" => &[],
                "configure_continuity" => {
                    &["checkpoint_enabled", "restore_on_boot", "inherit_defaults"]
                }
                _ => &["reason", "idempotency_key"],
            };
            ensure!(
                args.as_object().is_some_and(|v| v
                    .keys()
                    .all(|k| k == "operation" || fields.contains(&k.as_str()))),
                "unknown kernel operation argument"
            );
            let chat = &call.chat_id;
            let scope = &call.owner["scope"];
            ensure!(
                scope["chat_id"] == *chat
                    && scope["kernel_generation"] == call.generation
                    && manager.generation(chat)? == call.generation,
                "stale kernel operation"
            );
            ensure!(!cancel.is_cancelled(), "kernel control cancelled");
            if op == "continuity" {
                return manager.continuity_status(chat);
            }
            if op == "configure_continuity" {
                let mut options = args.clone();
                options.as_object_mut().unwrap().remove("operation");
                let mut actor = call.origin.clone();
                actor["principal_actor_id"] = chat.clone().into();
                options["configured_by"] = actor;
                return manager.configure_continuity(chat, &options);
            }
            let restart = op == "restart";
            let kind = KERNEL_JOBS[usize::from(restart)];
            let field = |name: &str| {
                args.get(name)
                    .filter(|v| !v.is_null())
                    .map(|v| v.as_str().context("expected text"))
                    .transpose()
            };
            let reason = field("reason")?
                .filter(|s| !s.is_empty())
                .unwrap_or(if restart {
                    "ipython_restart"
                } else {
                    "model_requested"
                });
            let key = field("idempotency_key")?
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| call.origin["outer_tool_call_id"].as_str())
                .context("missing kernel job key")?;
            let input = json!({"runtime_chat_id":chat,"kernel_generation":call.generation,
                "requires_idle_kernel":true,"reason":reason.chars().take(512).collect::<String>()});
            let request = json!({"kind":kind,"owner_kind":"chat","owner_id":chat,"scope":scope,
                "input_manifest":input,"max_attempts":1,
                "idempotency_key":format!("kernel.{op}:{chat}:{key}")});
            let job = enqueue(&request)?;
            ensure!(
                job["kind"] == kind
                    && job["owner"]["id"] == *chat
                    && job["owner"]["kind"] == "chat"
                    && job["scope"]["chat_id"] == *chat
                    && job["scope"]["kernel_generation"] == call.generation
                    && job["input_manifest"] == input,
                "kernel job identity mismatch"
            );
            artifact_tools::publication::job_handle(&job, &call.dispatch)
        })
        .await?
    }
}
