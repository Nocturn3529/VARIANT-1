use super::{field, inventory, now, send, Native, Peer};
use anyhow::{ensure, Context, Result};
use reqwest::{redirect, Client};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

#[derive(Default, Clone)]
pub(super) struct Reports(Arc<Mutex<BTreeMap<String, (Value, Value)>>>);

impl Reports {
    pub(super) fn project(&self, page: &mut Value) {
        let nodes = match page["type"].as_str() {
            Some("inference:nodes") => page,
            Some("inference:platform") => &mut page["nodes"],
            _ => return,
        };
        let Some(items) = nodes["items"].as_array_mut() else {
            return;
        };
        let Ok(mut cache) = self.0.lock() else { return };
        cache.retain(|id, (key, _)| items.iter().any(|item| item["id"] == *id && item == key));
        for item in items {
            if let Some((_, report)) = cache.get(field(item, "id")) {
                item["probe"] = report.clone();
            }
        }
    }
}

fn clean(value: &str) -> bool {
    !value.is_empty() && value.len() <= 500 && !value.chars().any(char::is_control)
}

fn array(data: &Value) -> &[Value] {
    data.as_array()
        .or_else(|| data["items"].as_array())
        .or_else(|| data["data"].as_array())
        .map_or(&[], Vec::as_slice)
}

fn project(data: &Value, key: &str) -> Value {
    if matches!(key, "health" | "status") {
        let mut result = inventory::select(
            data,
            &["status", "state", "model", "version", "runtime_id"],
            &["active_requests", "queue_depth", "uptime_s"],
        );
        for name in ["ok", "ready", "engine_ready", "available"] {
            if data[name].is_boolean() {
                result[name] = data[name].clone()
            }
        }
        return result;
    }
    let rows: Vec<_> = array(data)
        .iter()
        .take(256)
        .map(|item| match key {
            "gpus" => inventory::select(
                item,
                &["name"],
                &["index", "vram_used_mb", "vram_total_mb", "utilization_pct"],
            ),
            "recipes" => inventory::select(
                item,
                &[
                    "name",
                    "id",
                    "recipe_id",
                    "runtime_id",
                    "model",
                    "model_id",
                    "model_format",
                ],
                &["context_size"],
            ),
            _ => inventory::select(
                item,
                &["id", "name", "runtime_id", "target_id", "status"],
                &[],
            ),
        })
        .collect();
    rows.into()
}

async fn get(client: &Client, url: String, token: Option<&str>) -> Result<Value> {
    let mut request = client.get(url);
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    let mut response = request.send().await?;
    ensure!(
        response.status() == reqwest::StatusCode::OK,
        "endpoint rejected"
    );
    let mut bytes = Vec::new();
    while let Some(block) = response.chunk().await? {
        ensure!(block.len() <= (2 << 20) - bytes.len(), "response too large");
        bytes.extend_from_slice(&block);
    }
    Ok(variant1_kernel_supervisor::bridge::parse_payload(&bytes)?)
}

#[derive(PartialEq)]
struct Target {
    profile: std::path::PathBuf,
    node: Value,
    token: Option<Zeroizing<String>>,
}

impl Target {
    fn read(host: &Native, id: &str) -> Result<Self> {
        let profile = host.inference.profile.canonicalize()?;
        let node = super::management::registered_node(&profile, id)?;
        let token = super::super::service_settings::node_token(
            &host.integrations.search,
            id,
            field(&node, "base_url"),
        )?
        .map(Zeroizing::new);
        ensure!(
            token.is_some() || field(&node, "api_key_env").is_empty(),
            "missing scoped credential"
        );
        Ok(Self {
            profile,
            node,
            token,
        })
    }

    fn validate(&self, host: &Native) -> Result<()> {
        ensure!(
            Self::read(host, field(&self.node, "id"))? == *self,
            "changed node"
        );
        Ok(())
    }
}

async fn query(host: &Arc<Native>, target: &Arc<Target>) -> Result<Value> {
    let node = &target.node;
    let base = field(node, "base_url");
    let manage = field(node, "management_url");
    let management = if manage.is_empty() { base } else { manage };
    let auth = target.token.as_deref().map(String::as_str);
    let client = Client::builder()
        .no_proxy()
        .redirect(redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()?;
    let mut result = json!({"node_id":node["id"],"name":node["name"],"ready":false,
        "models":[],"health":{},"status":{},"gpus":[],"runtime_targets":[],"recipes":[],
        "capabilities":[],"checked_at":now()?,"error":"The node did not return a model list."});
    let start = Instant::now();
    if let Ok(list) = get(&client, format!("{base}/v1/models"), auth).await {
        if let Some(items) = list["data"].as_array() {
            let ids: Vec<_> = items
                .iter()
                .filter_map(|v| v.as_str().or_else(|| v["id"].as_str()))
                .filter(|id| clean(id))
                .take(1024)
                .collect();
            result["models"] = json!(ids);
            result["ready"] = true.into();
            result["error"] = "".into();
            let owner = host.clone();
            let pinned = target.clone();
            tokio::task::spawn_blocking(move || {
                let _guard = owner.inference.writer.guard()?;
                pinned.validate(&owner)
            })
            .await??;
            let mut capabilities = vec!["openai"];
            let extra = if management == base { auth } else { None };
            let paths = [
                ("health", "health", "health"),
                ("status", "status", "status"),
                ("gpus", "gpus", "gpu_metrics"),
                ("runtime/targets", "runtime_targets", "runtime_targets"),
                ("recipes", "recipes", "recipes"),
            ];
            let tasks = paths.into_iter().map(|(path, key, cap)| {
                let request = get(&client, format!("{management}/{path}"), extra);
                async move { (key, cap, request.await) }
            });
            for (key, cap, response) in futures_util::future::join_all(tasks).await {
                if let Ok(value) = response {
                    result[key] = project(&value, key);
                    capabilities.push(cap);
                }
            }
            capabilities.sort_unstable();
            result["capabilities"] = json!(capabilities);
        }
    }
    result["latency_ms"] = (start.elapsed().as_secs_f64() * 1000.).into();
    if let Some(token) = auth {
        ensure!(
            token.is_empty() || !result.to_string().contains(token),
            "unexpected credential in response"
        );
    }
    Ok(result)
}

impl Native {
    async fn checked_probe(self: &Arc<Self>, msg: &Value) -> Result<(Value, Value)> {
        let id = field(msg, "id").to_owned();
        ensure!(
            clean(&id) && clean(field(msg, "request_id")),
            "missing identity"
        );
        let _slot = self.inference.slots.clone().try_acquire_owned()?;
        let host = self.clone();
        let key = id.clone();
        let target = tokio::task::spawn_blocking(move || {
            let _guard = host.inference.writer.guard()?;
            Target::read(&host, &key).map(Arc::new)
        })
        .await??;
        if let Some(expected) = msg.get("expected_updated_at") {
            ensure!(*expected == target.node["updated_at"], "changed node");
        }
        let result = query(self, &target).await?;
        let owner = self.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = owner.inference.writer.guard()?;
            target.validate(&owner)?;
            let reports = &owner.inference.reports;
            let mut page = inventory::nodes(&target.profile)?;
            let visible = page["items"]
                .as_array()
                .and_then(|v| v.iter().find(|item| item["id"] == id))
                .context("missing node")?
                .clone();
            reports
                .0
                .lock()
                .map_err(|_| anyhow::anyhow!("probe cache unavailable"))?
                .insert(id, (visible, result.clone()));
            reports.project(&mut page);
            Ok((result, page))
        })
        .await?
    }

    pub(super) async fn probe(self: &Arc<Self>, peer: &Peer, msg: &Value) -> Result<()> {
        let id = field(msg, "request_id");
        match self.checked_probe(msg).await {
            Ok((mut result, mut page)) => {
                result["type"] = "inference:node:probe".into();
                result["request_id"] = id.into();
                page["request_id"] = id.into();
                send(&peer.out, result).await?;
                send(&peer.out, page).await
            }
            Err(_) => send(
                &peer.out,
                json!({"type":"error","request_id":id,"error":"inference_operation_unavailable"}),
            )
            .await,
        }
    }
}
