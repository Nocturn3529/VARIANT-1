mod normalize;

use super::{field, inventory, now, send, Native, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};
use variant1_runtime::artifacts::files::{Directory, Stage};

#[derive(Clone, Default)]
pub(super) struct Writer(Arc<Mutex<()>>);

impl Writer {
    pub(super) fn guard(&self) -> Result<std::sync::MutexGuard<'_, ()>> {
        self.0
            .lock()
            .map_err(|_| anyhow::anyhow!("inventory locked"))
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Collection {
    Recipes,
    Nodes,
}

impl Collection {
    fn key(self) -> &'static str {
        match self {
            Self::Recipes => "recipe",
            Self::Nodes => "node",
        }
    }

    fn file(self) -> &'static str {
        match self {
            Self::Recipes => "recipes.json",
            Self::Nodes => "remote_nodes.json",
        }
    }

    fn load(self, profile: &Path) -> Result<Option<Value>> {
        let dir = profile.join("data/inference");
        if !inventory::directory(&dir)? {
            return Ok(None);
        }
        let Some(data) = inventory::read::<Value>(&dir.join(self.file()), 8 << 20)? else {
            return Ok(None);
        };
        let items = data["items"].as_array().context("invalid inventory")?;
        ensure!(
            data["version"] == 1 && items.len() <= 8192,
            "invalid inventory"
        );
        let mut ids = std::collections::HashSet::new();
        for item in items {
            let id = field(item, "id");
            ensure!(valid(id) && ids.insert(id), "ambiguous inventory identity");
        }
        Ok(Some(data))
    }

    fn snapshot(self, profile: &Path) -> Result<Value> {
        match self {
            Self::Recipes => inventory::recipes(profile),
            Self::Nodes => inventory::nodes(profile),
        }
    }
}

fn valid(id: &str) -> bool {
    !id.is_empty() && id.len() <= 240 && id.trim() == id && !id.chars().any(char::is_control)
}

pub(super) fn registered_node(profile: &Path, id: &str) -> Result<Value> {
    let data = Collection::Nodes
        .load(profile)?
        .context("no configured nodes")?;
    let rows = data["items"].as_array().unwrap();
    let node = &rows[row(rows, id).context("unknown node")?];
    ensure!(
        node["enabled"] != false && !inventory::endpoint(field(node, "base_url")).is_empty(),
        "missing node endpoint"
    );
    let management = field(node, "management_url");
    ensure!(
        management.is_empty() || !inventory::endpoint(management).is_empty(),
        "invalid management endpoint"
    );
    Ok(node.clone())
}

pub(super) fn registered_recipe(profile: &Path, id: &str) -> Result<Value> {
    ensure!(valid(id), "invalid recipe");
    let data = Collection::Recipes
        .load(profile)?
        .context("no configured recipes")?;
    let rows = data["items"].as_array().unwrap();
    let item = &rows[row(rows, id).context("unknown recipe")?];
    ensure!(
        item["runtime_id"] == "llamacpp"
            && field(item, "node_id").is_empty()
            && field(item, "remote_recipe_id").is_empty()
            && !field(item, "model_path").is_empty(),
        "unsupported recipe target"
    );
    Ok(item.clone())
}

fn row(items: &[Value], id: &str) -> Option<usize> {
    items.iter().position(|entry| entry["id"] == id)
}

fn change(profile: &Path, request: &Value) -> Result<(Value, Value)> {
    let kind = field(request, "type");
    let (collection, remove) = match kind {
        "inference:recipe:save" | "inference:node:recipe:import" => (Collection::Recipes, false),
        "inference:recipe:remove" => (Collection::Recipes, true),
        "inference:node:save" => (Collection::Nodes, false),
        "inference:node:remove" => (Collection::Nodes, true),
        _ => anyhow::bail!("unsupported change"),
    };
    let key = collection.key();
    let imported;
    let input = if kind == "inference:node:recipe:import" {
        let nodes = Collection::Nodes.load(profile)?.context("missing nodes")?;
        let rows = nodes["items"].as_array().unwrap();
        let node = &rows[row(rows, field(request, "node_id")).context("unknown node")?];
        ensure!(node["enabled"] != false, "inactive node");
        imported = normalize::import(node, &request["recipe"])?;
        &imported
    } else if remove {
        request
    } else {
        request.get(key).unwrap_or(request)
    };
    ensure!(input.is_object(), "invalid record");
    let id = match input.get("id") {
        Some(value) if value != "" => value.as_str().context("invalid record id")?.to_owned(),
        _ if !remove => format!("{key}-{}", &crate::secret()?[..16]),
        _ => anyhow::bail!("missing record id"),
    };
    ensure!(valid(&id), "invalid record id");
    let previous = collection.load(profile)?;
    let mut data = previous
        .clone()
        .unwrap_or_else(|| json!({"version":1,"items":[]}));
    let items = data["items"].as_array_mut().unwrap();
    let current = row(items, &id);
    let existing = current
        .map(|i| items[i].clone())
        .unwrap_or_else(|| json!({}));
    if let Some(stamp) = request.get("expected_updated_at") {
        ensure!(
            stamp.is_number() && existing["updated_at"] == *stamp,
            "record changed"
        );
    }
    if remove {
        if let Some(index) = current {
            if collection == Collection::Nodes {
                ensure!(
                    !inventory::items(profile, Collection::Recipes.file())?
                        .iter()
                        .any(|r| r["node_id"] == id),
                    "a recipe still uses this node"
                );
            }
            items.remove(index);
        }
    } else {
        let mut updated = match collection {
            Collection::Nodes => {
                let next = normalize::node(&existing, input)?;
                if inventory::items(profile, Collection::Recipes.file())?
                    .iter()
                    .any(|r| r["node_id"] == id && r["autostart"] == true)
                {
                    ensure!(
                        current.is_some()
                            && next.as_object().context("invalid node")?.iter().all(
                                |(name, value)| {
                                    matches!(name.as_str(), "name" | "updated_at")
                                        || existing.get(name) == Some(value)
                                }
                            ),
                        "disable automatic launch before changing the node"
                    );
                }
                next
            }
            Collection::Recipes => normalize::recipe(&existing, input)?,
        };
        updated["id"] = id.clone().into();
        if let Some(index) = current {
            items[index] = updated
        } else {
            ensure!(items.len() < 8192, "inventory limit");
            items.push(updated);
        }
    }
    if !remove || current.is_some() {
        let bytes = serde_json::to_vec(&data)?;
        ensure!(bytes.len() <= 8 << 20, "inventory too large");
        let dir = Directory::open(&profile.join("data/inference"), true)?;
        let mut staged = Stage::new(&dir)?;
        staged.writer().write_all(&bytes)?;
        ensure!(collection.load(profile)? == previous, "inventory changed");
        staged.publish(&dir, collection.file().as_ref(), previous.is_some())?;
    }
    let listing = collection.snapshot(profile)?;
    let ack = if remove {
        json!({"type":format!("inference:{key}:removed"),"removed":current.is_some()})
    } else {
        let visible = listing["items"]
            .as_array()
            .context("missing inventory")?
            .iter()
            .find(|item| item["id"] == id)
            .context("record unavailable")?;
        let mut reply = json!({"type":format!("inference:{key}:saved")});
        reply[key] = visible.clone();
        reply
    };
    Ok((ack, listing))
}

impl Native {
    pub(super) async fn change_inventory(
        self: &Arc<Self>,
        peer: &Peer,
        request: &Value,
    ) -> Result<()> {
        let host = self.clone();
        let input = request.clone();
        let id = field(request, "request_id");
        let outcome = tokio::task::spawn_blocking(move || {
            ensure!(valid(field(&input, "request_id")), "missing request ID");
            let _guard = host.inference.writer.guard()?;
            if input["type"] == "inference:recipe:remove" {
                let id = field(&input, "id");
                ensure!(
                    host.work
                        .pending_recipe()?
                        .is_none_or(|job| job["owner"]["id"] != id)
                        && !host
                            .inference
                            .launches
                            .is_active(id, host.catalog.local.status()["switching"] == true)?,
                    "stop the recipe before removing it"
                );
            }
            change(&host.inference.profile, &input)
        })
        .await?;
        let (mut ack, listing) = match outcome {
            Ok((ack, listing)) => (ack, Some(listing)),
            Err(_) => (
                json!({"type":"error","error":"inference_change_rejected"}),
                None,
            ),
        };
        ack["request_id"] = id.into();
        send(&peer.out, ack).await?;
        if let Some(mut page) = listing {
            if page["type"] == "inference:recipes" {
                self.project_launches(&mut page).await?;
            } else {
                self.inference.reports.project(&mut page);
            }
            page["request_id"] = id.into();
            send(&peer.out, page).await?;
        }
        Ok(())
    }
}
