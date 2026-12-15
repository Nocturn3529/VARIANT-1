mod failures;
mod run;

use super::{field, inventory, management, now, send, Native, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::task::spawn_blocking;
use variant1_host::models::{LocalEviction, LocalInstance};
use variant1_host::workspace::WorkService;

const SCHEMA: &str = "variant1.native.recipe.launch.v1";

#[derive(Default)]
pub(super) struct Launches {
    changes: tokio::sync::Mutex<()>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    active: Option<Active>,
    failures: failures::Recent,
    last_error: String,
    entries: VecDeque<Value>,
}

struct Active {
    instance: LocalInstance,
    row: Value,
    digest: String,
}

fn digest(row: &Value) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(row)?)))
}

impl State {
    fn record(&mut self, id: &str, status: &'static str) {
        if self.entries.len() >= 500 {
            self.entries.pop_front();
        }
        self.entries
            .push_back(json!({"ts":now().ok(),"source":"runtime","recipe_id":id,"line":status}));
    }

    fn active(&self) -> Option<&Active> {
        self.active
            .as_ref()
            .filter(|a| a.instance.status().is_some())
    }

    fn process(&self, pending: &Value) -> Result<Value> {
        let mut result = inventory::process();
        result["launching_recipe_id"] = field(&pending["owner"], "id").into();
        result["launch_job_id"] = field(pending, "job_id").into();
        result["last_error"] = self.last_error.clone().into();
        if let Some((active, live)) = self
            .active
            .as_ref()
            .and_then(|a| a.instance.status().map(|s| (a, s)))
        {
            let row = &active.row;
            result["available"] = true.into();
            result["ready"] = live["ready"].clone();
            result["pid"] = live["pid"].clone();
            result["instance_id"] = live["instance_id"].clone();
            result["recipe_id"] = row["id"].clone();
            result["recipe_name"] = row["name"].clone();
            result["runtime_id"] = row["runtime_id"].clone();
            result["model"] = row["model_path"].clone();
            result["endpoint"] = inventory::endpoint(field(&live, "base_url")).into();
            let started = live["started_at"]
                .as_f64()
                .context("missing process start")?;
            result["started_at"] = started.into();
            result["uptime_s"] = (now()? - started).max(0.).into();
        }
        Ok(result)
    }
}

impl Launches {
    pub(super) fn is_active(&self, id: &str, switching: bool) -> Result<bool> {
        Ok(self.lock()?.active.as_ref().is_some_and(|live| {
            live.row["id"] == id && (switching || live.instance.status().is_some())
        }))
    }

    fn lock(&self) -> Result<MutexGuard<'_, State>> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("recipe state unavailable"))?;
        state.observe();
        Ok(state)
    }

    pub(super) fn logs(&self, limit: usize) -> Result<Value> {
        let state = self.lock()?;
        let items = state
            .entries
            .iter()
            .skip(state.entries.len().saturating_sub(limit))
            .collect::<Vec<_>>();
        Ok(json!({"type":"inference:logs","available":true,"items":items}))
    }
}

impl Native {
    pub(super) async fn pending_recipe(&self) -> Result<Value> {
        let work = self.work.clone();
        Ok(spawn_blocking(move || work.pending_recipe())
            .await??
            .unwrap_or_default())
    }

    pub(super) async fn project_launches(&self, page: &mut Value) -> Result<()> {
        self.show_launches(page, &self.pending_recipe().await?)
    }

    pub(super) fn show_launches(&self, page: &mut Value, pending: &Value) -> Result<()> {
        let state = self.inference.launches.lock()?;
        let process = state.process(pending)?;
        let page = match field(page, "type") {
            "inference:operations" => {
                page["runtime"] = process;
                return Ok(());
            }
            "inference:platform" => &mut page["recipes"],
            _ => page,
        };
        page["active_recipe_id"] = process["recipe_id"].clone();
        page["guarded_controls"] = true.into();
        page["launching_recipe_id"] = process["launching_recipe_id"].clone();
        page["launch_job_id"] = field(pending, "job_id").into();
        for item in page["items"].as_array_mut().context("no recipes")? {
            let failed = state.failures.snapshot(field(item, "id"));
            item["crash_loop"] = failed;
            if item["id"] == process["launching_recipe_id"] {
                item["status"] = "starting".into();
            } else if item["id"] == process["recipe_id"] && process["ready"] == true {
                item["status"] = "running".into();
            } else if item["crash_loop"]["blocked"] == true {
                item["status"] = "error".into();
            }
        }
        page["process"] = process;
        Ok(())
    }

    async fn start_recipe(self: &Arc<Self>, msg: &Value, restart: bool) -> Result<Value> {
        let (id, expected, instance) = if restart {
            let current = self.inference.launches.lock()?;
            let active = current.active().context("no active recipe")?;
            let id = field(&active.row, "id");
            ensure!(
                msg.get("id").is_none_or(|value| value == id),
                "recipe changed"
            );
            let status = active.instance.status().context("recipe changed")?;
            let instance = status["instance_id"]
                .as_str()
                .context("missing process identity")?;
            ensure!(
                msg.get("expected_instance")
                    .is_none_or(|value| value == instance),
                "recipe process changed"
            );
            (
                id.to_owned(),
                Some(active.digest.clone()),
                Some(instance.to_owned()),
            )
        } else {
            (field(msg, "id").to_owned(), None, None)
        };
        let host = self.clone();
        let request = field(msg, "request_id").to_owned();
        let stamp = msg.get("expected_updated_at").cloned();
        let job = spawn_blocking(move || {
            let _guard = host.inference.writer.guard()?;
            let profile = host.inference.profile.canonicalize()?;
            let row = management::registered_recipe(&profile, &id)?;
            let hash = digest(&row)?;
            ensure!(
                stamp.is_none_or(|time| time == row["updated_at"])
                    && expected.is_none_or(|h| h == hash),
                "recipe changed"
            );
            let local = &host.catalog.local;
            ensure!(
                local.status()["managed"] == true
                    && local.target(field(&row, "model_path")).is_some(),
                "unavailable model"
            );
            let manifest = json!({
                "schema": SCHEMA, "source": "user", "recipe": {"id": id},
                "file_identity":local.file_identity(field(&row,"model_path"))?,
                "digest": hash, "restart": restart, "expected_instance": instance
            });
            let blocked = host.inference.launches.lock()?.failures.blocked(&id);
            host.work.enqueue_recipe(&request, &manifest, !blocked)
        })
        .await??;
        let pending = self.pending_recipe().await?;
        let mut status = self.inference.launches.lock()?.process(&pending)?;
        status["type"] = "inference:runtime:process".into();
        status["job_id"] = job["job_id"].clone();
        status["job_status"] = job["status"].clone();
        Ok(status)
    }

    pub(in crate::native) async fn evict_process(
        &self,
        target: LocalEviction,
        id: Option<&str>,
        expected: Option<&str>,
    ) -> Result<()> {
        let _serial = self.inference.launches.changes.lock().await;
        ensure!(self.pending_recipe().await?.is_null(), "launch pending");
        let active = {
            let state = self.inference.launches.lock()?;
            state
                .active()
                .map(|a| (a.instance.clone(), field(&a.row, "id").to_owned()))
        };
        if let Some(id) = id {
            ensure!(
                active.as_ref().is_some_and(|(_, current)| current == id),
                "recipe changed"
            );
        }
        target
            .eject(active.as_ref().map(|(instance, _)| instance), expected)
            .await?;
        if let Some((_, id)) = active {
            let mut state = self.inference.launches.lock()?;
            state.active = None;
            state.record(&id, "Model ejected");
        }
        Ok(())
    }

    pub(super) async fn change_process(self: &Arc<Self>, msg: &Value) -> Result<Value> {
        let rid = field(msg, "request_id");
        ensure!(
            !rid.is_empty() && rid.len() <= 200 && !rid.chars().any(char::is_control),
            "missing request id"
        );
        if msg["type"] == "inference:runtime:evict" {
            let target = self.catalog.local.eviction_target()?;
            let id = msg["id"].as_str().context("missing recipe")?;
            let expected = msg
                .get("expected_instance")
                .map(|v| v.as_str().context("missing instance"))
                .transpose()?;
            self.evict_process(target, Some(id), expected).await?;
            return Ok(Value::Null);
        }
        let _serial = self.inference.launches.changes.lock().await;
        match field(msg, "type") {
            "inference:recipe:launch" => self.start_recipe(msg, false).await,
            "inference:runtime:restart" => self.start_recipe(msg, true).await,
            "inference:recipe:cancel" => {
                let work = self.work.clone();
                let expected = msg["job_id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .context("missing job")?
                    .to_owned();
                let cancelled = spawn_blocking(move || work.cancel_recipe(&expected)).await??;
                Ok(json!({"type":"inference:recipe:cancelled","cancelled":cancelled}))
            }
            _ => anyhow::bail!("invalid recipe action"),
        }
    }

    pub(super) async fn launch_request(self: &Arc<Self>, peer: &Peer, msg: &Value) -> Result<()> {
        let mut response = self
            .change_process(msg)
            .await
            .unwrap_or_else(|_| json!({"type":"error","error":"inference_operation_unavailable"}));
        if !response.is_null() {
            response["request_id"] = msg["request_id"].clone();
            send(&peer.out, response.clone()).await?;
            if response["type"] != "inference:recipe:cancelled" {
                return Ok(());
            }
        }
        let mut page = self
            .inference
            .inspect(&json!({"type":"inference:recipes"}), Value::Null, self)
            .await?;
        self.project_launches(&mut page).await?;
        page["request_id"] = msg["request_id"].clone();
        send(&peer.out, page).await
    }
}
