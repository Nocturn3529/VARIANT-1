mod live;
use super::{failure, headless, Grant, ToolCall, ToolRegistry, ToolRuntime};
use crate::{
    artifacts::ArtifactStore,
    bridge::Cancellation,
    catalog::Catalog,
    mutation::{
        contract::{self, MUTATION_HANDLER},
        lifecycle::{self, Authoring},
        storage::{Lease, Storage},
    },
    mutation_worker::MutationWorkerClient,
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{sync::atomic::Ordering, sync::Arc};
use tokio::task::spawn_blocking;

#[derive(Clone)]
pub(super) struct Engine {
    storage: Storage,
    author: Authoring,
    client: MutationWorkerClient,
}

impl Engine {
    pub fn new(
        client: MutationWorkerClient,
        storage: Storage,
        catalog: &Catalog,
        artifacts: Arc<ArtifactStore>,
    ) -> Self {
        Self {
            author: Authoring::new(
                storage.clone(),
                client.clone(),
                artifacts,
                catalog.mutation_slots(),
            ),
            storage,
            client,
        }
    }

    fn status(&self, chat: &str, limit: usize) -> Result<Value> {
        let mut report = self.storage.status(chat, limit)?;
        report["execution"] = MutationWorkerClient::execution_status();
        Ok(report)
    }
}

impl ToolRegistry {
    pub fn mutation_worker(&mut self, client: MutationWorkerClient) {
        self.worker = Some(client);
    }
}

impl ToolRuntime {
    pub fn set_mutation_allowed(&self, allowed: bool) -> Result<()> {
        ensure!(
            !self.0.closing.load(Ordering::Acquire),
            "tool runtime closed"
        );
        self.0
            .mutations
            .as_ref()
            .context("mutation worker unavailable")?
            .storage
            .set_allowed(allowed)
    }

    fn mutations(&self, chat: &str) -> Result<&Engine> {
        headless::interactive(chat)?;
        ensure!(
            !self.0.closing.load(Ordering::Acquire),
            "tool runtime closed"
        );
        self.0
            .mutations
            .as_ref()
            .context("mutation worker unavailable")
    }

    pub fn set_mutation(
        &self,
        chat: &str,
        enabled: bool,
        expected_revision: u64,
        actor: &Value,
    ) -> Result<Value> {
        let engine = self.mutations(chat)?;
        ensure!(
            actor.is_object() && serde_json::to_vec(actor)?.len() <= 8192,
            "invalid mutation actor"
        );
        if enabled {
            ensure!(
                self.0.catalog.peek(chat)?["rebase_required"] != true,
                "stale_catalog_release: explicit structural rebase required"
            );
        }
        engine
            .storage
            .set_authority(chat, enabled, expected_revision, &actor.to_string())
    }
    pub fn mutation_status(&self, chat: &str, limit: usize) -> Result<Value> {
        self.mutations(chat)?.status(chat, limit)
    }
    pub fn mutation_history(&self, chat: &str, limit: usize) -> Result<Value> {
        self.mutations(chat)?.storage.history(chat, limit)
    }
}

pub(super) fn handles(call: &ToolCall) -> bool {
    call.alias == MUTATION_HANDLER
        || call.alias == "toolbelt"
            && !matches!(call.args["operation"].as_str(), Some("search" | "mount"))
}

#[derive(Clone)]
pub(super) struct Route {
    slot: String,
    version: u64,
    chain: Vec<(String, u64, String)>,
}

impl Route {
    pub fn new(packet: &Value) -> Result<Self> {
        Ok(Self {
            slot: packet["slot_id"]
                .as_str()
                .context("missing mutation slot")?
                .to_owned(),
            version: packet["slot_version"]
                .as_u64()
                .filter(|v| *v > 0)
                .context("missing mutation version")?,
            chain: Vec::new(),
        })
    }
}

impl Grant {
    async fn mutation_lease(&self, engine: &Engine, write: bool) -> Result<Lease> {
        let mount = self.mount.clone();
        let storage = engine.storage.clone();
        spawn_blocking(move || {
            mount
                .lock()
                .map_err(|_| anyhow::anyhow!("category state unavailable"))?
                .mutation_lease(&storage, write)
        })
        .await?
    }

    pub(super) async fn mutation(
        self: &Arc<Self>,
        call: ToolCall,
        cancel: Cancellation,
    ) -> Result<(Value, Value)> {
        headless::interactive(&call.chat_id)?;
        let engine = self
            .host
            .mutations
            .as_ref()
            .context("mutation worker unavailable")?;
        if call.alias == MUTATION_HANDLER {
            return self.live(engine, call, cancel).await;
        }
        let action = call.args["operation"]
            .as_str()
            .context("missing mutation operation")?;
        let read = matches!(
            action,
            "mutation_status" | "rollback" | "reset" | "reset_all"
        );
        let lease = self.mutation_lease(engine, !read).await?;
        let check = self.host.catalog.projection_check();
        let roots = serde_json::from_value::<Vec<String>>(call.workspace_root_ids.clone())?;
        let mut result = if read {
            let args = call.args.clone();
            let snapshot = lease.clone();
            let engine = engine.clone();
            let stop = cancel.clone();
            spawn_blocking(move || {
                ensure!(!stop.is_cancelled(), "mutation control cancelled");
                recovery(&engine, &snapshot, &args, check)
            })
            .await??
        } else {
            engine
                .author
                .execute(&lease, action, &call.args, &roots, check, &cancel)
                .await?
        };
        let refresh = result.get("mount_revision").is_some()
            && (result["activated"] == true
                || matches!(action, "rollback" | "reset" | "reset_all"));
        let mut metadata = json!({});
        let mut namespace = None;
        let mut refresh_error = None;
        if refresh {
            let state = self.mount.clone();
            let refreshed = spawn_blocking(move || {
                let mut mount = state
                    .lock()
                    .map_err(|_| anyhow::anyhow!("category state unavailable"))?;
                mount.refresh()?;
                Ok::<_, anyhow::Error>(mount.document.clone())
            })
            .await?;
            match refreshed {
                Ok(document) => namespace = Some(document),
                Err(error) => refresh_error = Some(error.to_string()),
            }
        }
        let first = call
            .args
            .get("invoke")
            .filter(|v| v.is_object() && result["activated"] == true);
        let mut reply = if let Some(arguments) = first {
            let answer = self
                .first_call(engine, &call, &result, arguments, cancel)
                .await;
            first_report(&mut result, answer, &mut metadata)
        } else {
            json!({"ok":true,"result":result})
        };
        if let Some(document) = namespace {
            reply["namespace"] = document;
        }
        if let Some(error) = refresh_error {
            reply["refresh_error"] = error.into();
        }
        Ok((reply, metadata))
    }
}

fn recovery(
    engine: &Engine,
    lease: &Lease,
    args: &Value,
    check: lifecycle::Check,
) -> Result<Value> {
    let action = args["operation"].as_str().context("unknown control")?;
    if let Some(expected) = args.get("expected_mount_revision").filter(|v| !v.is_null()) {
        ensure!(
            expected.as_u64() == Some(lease.mount_revision),
            "mount_conflict: stale category mount"
        );
    }
    let allowed: &[&str] = match action {
        "mutation_status" => &["limit"],
        "rollback" => &["slot", "to_version", "expected_mount_revision"],
        "reset" => &["slot", "expected_mount_revision"],
        "reset_all" => &[],
        _ => anyhow::bail!("unknown mutation control"),
    };
    ensure!(
        args.as_object().is_some_and(|v| v
            .keys()
            .all(|k| k == "operation" || allowed.contains(&k.as_str()))),
        "unknown mutation argument"
    );
    let storage = &engine.storage;
    if action == "mutation_status" {
        let limit = args
            .get("limit")
            .filter(|v| !v.is_null())
            .map(|v| {
                v.as_u64()
                    .filter(|n| (1..=100).contains(n))
                    .context("invalid history limit")
            })
            .transpose()?
            .unwrap_or(20);
        return engine.status(&lease.chat_id, limit as usize);
    }
    if action == "reset_all" {
        return storage.reset(lease, None, |rows| check(rows));
    }
    let reference = args["slot"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| args["slot"].as_u64().map(|n| n.to_string()))
        .context("invalid mutation slot")?;
    let slot = engine.author.resolve_slot(lease, &reference)?;
    let id = slot["slot_id"].as_str().context("invalid mutation slot")?;
    if action == "reset" {
        return storage.reset(lease, Some(id), |rows| check(rows));
    }
    let target = args
        .get("to_version")
        .filter(|v| !v.is_null())
        .map(|v| v.as_u64().context("invalid mutation version"))
        .transpose()?;
    storage.rollback(lease, id, target, |rows| check(rows))
}

fn unsuccessful(result: &Value) -> Option<Value> {
    let action = result["action_status"]
        .as_str()
        .unwrap_or_default()
        .to_lowercase();
    let code = if matches!(
        action.as_str(),
        "no_effect" | "unknown_effect" | "failed" | "error"
    ) {
        &action
    } else if result["ok"] == false || result["success"] == false {
        result["code"].as_str().unwrap_or("unsuccessful_result")
    } else if result["is_error"] == true {
        result["code"].as_str().unwrap_or("tool_result_error")
    } else {
        return None;
    };
    let message = ["action_error", "error", "message"]
        .into_iter()
        .find_map(|key| result[key].as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Capability returned {code}."));
    Some(json!({"code":code,"message":message}))
}

fn first_report(result: &mut Value, answer: Result<(Value, Value)>, meta: &mut Value) -> Value {
    let (mut reply, target) = match answer {
        Ok(pair) => pair,
        Err(error) => (
            failure(lifecycle::error_code(&error), error, false),
            Value::Null,
        ),
    };
    let ok = reply["ok"] == true;
    result["adapted"] = result["invocation"]["qualified_name"].clone();
    result["first_call"] = json!({"status":reply["receipt"]["status"].as_str().unwrap_or("failed"),"receipt_id":reply["receipt"]["receipt_id"]});
    if let Some(error) = if ok {
        unsuccessful(&reply["result"])
    } else {
        Some(reply["error"].clone())
    } {
        let first = &mut result["first_call"];
        first["target"] = target;
        first["receipt"] = reply["receipt"].clone();
        first["error"] = error;
        if !ok {
            result["ok"] = false.into();
            let message = format!(
                "{} v{} activated. First call failed. {}",
                result["adapted"].as_str().unwrap_or_default(),
                result["slot_version"],
                reply["error"]["message"].as_str().unwrap_or_default()
            );
            *meta = json!({"mutation_activation":result});
            reply["error"]["message"] = message.into();
            reply.as_object_mut().unwrap().remove("receipt");
            return reply;
        }
        first["status"] = "unsuccessful".into();
    }
    result["result"] = reply["result"].take();
    json!({"ok":true,"result":result})
}
