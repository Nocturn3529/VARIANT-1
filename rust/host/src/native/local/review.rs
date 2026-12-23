use super::{ensure, field, json, Arc, Context, Native, Peer, Result, Value};
use crate::native::service_settings::hub;
use std::time::{Duration, Instant};
use variant1_host::models::LocalEngine;

mod removal;
use removal::Removals;

const REVIEW: Duration = Duration::from_secs(120);
const CATALOG: Duration = Duration::from_secs(300);
const INVALID: &str = "Review this library operation again.";

fn proof() -> Result<String> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!(INVALID))?;
    Ok(bytes.iter().map(|c| format!("{c:02x}")).collect())
}

fn visible(s: &str) -> bool {
    !s.is_empty() && s.trim() == s && !s.chars().any(|c|
        c.is_control() || matches!(c, '\u{00ad}'|'\u{061c}'|'\u{200b}'..='\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2060}'..='\u{206f}'|'\u{feff}'))
}

fn request(msg: &Value) -> Result<&str> {
    let id = msg["request_id"].as_str().context(INVALID)?;
    ensure!(
        (1..=128).contains(&id.len()) && id.bytes().all(|c| c.is_ascii_graphic()),
        INVALID
    );
    Ok(id)
}

fn exact(input: &Value, keys: &[&str]) -> Result<()> {
    let map = input.as_object().context(INVALID)?;
    ensure!(
        map.len() == keys.len() && keys.iter().all(|k| map.contains_key(*k)),
        INVALID
    );
    Ok(())
}

struct Listing {
    id: String,
    value: Value,
    expires: Instant,
}

struct Pending {
    id: String,
    request: String,
    action: Value,
    manifest: Value,
    expires: Instant,
}

#[derive(Clone)]
struct Inventory {
    binding: String,
    revision: String,
    generation: u64,
    runtime: Value,
}

impl Inventory {
    fn check(&self, engine: &LocalEngine) -> Result<()> {
        ensure!(
            self.runtime["switching"] == false
                && engine.status() == self.runtime
                && engine.hub_generation() == self.generation,
            INVALID
        );
        Ok(())
    }

    fn credential(&self, action: &Value) -> Result<()> {
        ensure!(action["origin"] == hub::ORIGIN, INVALID);
        match action["credential"].as_str() {
            Some("anonymous") if action["credential_revision"] == "" => Ok(()),
            Some("saved")
                if !self.revision.is_empty() && action["credential_revision"] == self.revision =>
            {
                Ok(())
            }
            _ => anyhow::bail!(INVALID),
        }
    }
}

#[derive(Default)]
pub(in crate::native) struct HubReviews {
    inventory: Option<Inventory>,
    listing: Option<Listing>,
    pending: Option<Pending>,
    removals: Removals,
}

impl HubReviews {
    pub(super) fn inventory(
        &mut self,
        snapshot: &mut Value,
        generation: u64,
        binding: String,
        revision: Option<String>,
    ) {
        *self = Self::default();
        let revision = revision.unwrap_or_default();
        snapshot["hub_review"] = json!({"schema":"variant1.hub.v1", "origin":hub::ORIGIN,
            "saved_key_available":!revision.is_empty(), "credential_revision":revision});
        self.inventory = Some(Inventory {
            binding,
            revision,
            generation,
            runtime: snapshot["runtime"].clone(),
        });
    }

    fn files(&mut self, mut output: Value) -> Result<Value> {
        ensure!(serde_json::to_vec(&output)?.len() <= 1 << 20, INVALID);
        let id = proof()?;
        self.listing = Some(Listing {
            id: id.clone(),
            value: output.clone(),
            expires: Instant::now() + CATALOG,
        });
        output["catalog_id"] = id.into();
        output["remaining_ms"] = (CATALOG.as_millis() as u64).into();
        Ok(output)
    }

    fn listing(&self, action: &Value) -> Result<&Listing> {
        let listing = self.listing.as_ref().context(INVALID)?;
        ensure!(
            action["catalog_id"] == listing.id && Instant::now() < listing.expires,
            INVALID
        );
        Ok(listing)
    }

    fn prepare(&mut self, engine: &LocalEngine, msg: &Value) -> Result<Value> {
        self.pending = None;
        exact(msg, &["type", "request_id", "action"])?;
        let id = request(msg)?;
        let inventory = self.inventory.as_ref().context(INVALID)?;
        inventory.check(engine)?;
        let action = &msg["action"];
        let op = action["operation"].as_str().context(INVALID)?;
        let mut manifest = Value::Null;
        let mut expires = Instant::now() + REVIEW;
        if op == "delete" {
            manifest = self.removals.get(action)?["manifest"].clone();
        } else if op == "cancel" {
            exact(action, &["operation", "job_id"])?;
            let job = action["job_id"].as_str().context(INVALID)?;
            ensure!(
                job.strip_prefix("download_").is_some_and(|s| s.len() == 32
                    && s.bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))
                    && engine.hub_job_active(job)?,
                INVALID
            );
        } else {
            inventory.credential(action)?;
            let mut fields = vec!["operation", "origin", "credential", "credential_revision"];
            match op {
                "search" => {
                    fields.extend(["query", "limit"]);
                    let query = action["query"].as_str().context(INVALID)?;
                    ensure!(
                        visible(query)
                            && query.chars().count() <= 200
                            && action["limit"]
                                .as_u64()
                                .is_some_and(|n| (1..=50).contains(&n)),
                        INVALID
                    );
                }
                "files" => {
                    fields.extend(["repo", "revision"]);
                    LocalEngine::hub_repository(action["repo"].as_str().context(INVALID)?)?;
                    ensure!(action["revision"] == "main", INVALID);
                }
                "download" => {
                    fields.extend(["repo", "revision", "catalog_id", "paths"]);
                    let listing = self.listing(action)?;
                    expires = expires.min(listing.expires);
                    manifest = LocalEngine::hub_manifest(&listing.value, action)?;
                    ensure!(
                        manifest["files"]
                            .as_array()
                            .context(INVALID)?
                            .iter()
                            .all(|row| row["path"].as_str().is_some_and(visible)),
                        INVALID
                    );
                }
                _ => anyhow::bail!(INVALID),
            }
            exact(action, &fields)?;
        }
        let pending = Pending {
            id: proof()?,
            request: id.into(),
            action: action.clone(),
            manifest,
            expires,
        };
        let remaining = expires
            .saturating_duration_since(Instant::now())
            .as_millis() as u64;
        ensure!(remaining > 0, INVALID);
        let output = json!({"review_id":pending.id,"remaining_ms":remaining,
            "action":pending.action,"manifest":pending.manifest});
        self.pending = Some(pending);
        Ok(output)
    }

    fn take(&mut self, engine: &LocalEngine, msg: &Value) -> Result<Pending> {
        let pending = self.pending.take().context(INVALID)?;
        exact(
            msg,
            &["type", "request_id", "review_id", "approved", "action"],
        )?;
        ensure!(
            request(msg)? != pending.request
                && msg["review_id"] == pending.id
                && msg["approved"].is_boolean()
                && msg["action"] == pending.action
                && Instant::now() < pending.expires,
            INVALID
        );
        self.inventory.as_ref().context(INVALID)?.check(engine)?;
        if pending.action["operation"] == "download" {
            self.listing(&pending.action)?;
        }
        Ok(pending)
    }
}

impl Native {
    pub(super) async fn hub_inventory(
        self: &Arc<Self>,
        peer: &mut Peer,
        msg: &Value,
    ) -> Result<Value> {
        peer.hub_reviews = HubReviews::default();
        let main = peer.pinned.is_none() && request(msg).is_ok();
        let host = self.clone();
        let (mut snapshot, generation, binding, revision, removals) =
            tokio::task::spawn_blocking(move || {
                let engine = &host.catalog.local;
                let generation = engine.hub_generation();
                let mut result = engine.library_snapshot()?;
                let binding = main.then(|| host.catalog.install_binding().ok()).flatten();
                let revision = binding
                    .is_some()
                    .then(|| hub::available(&host.integrations.search))
                    .flatten();
                let removals = if binding.is_some() {
                    Removals::inventory(&host, &mut result)
                } else {
                    Removals::default()
                };
                Ok::<_, anyhow::Error>((result, generation, binding, revision, removals))
            })
            .await??;
        if let Some(binding) = binding {
            peer.hub_reviews
                .inventory(&mut snapshot, generation, binding, revision);
            peer.hub_reviews.removals = removals;
        }
        Ok(snapshot)
    }

    pub(super) async fn review_hub(
        self: &Arc<Self>,
        peer: &mut Peer,
        msg: &Value,
    ) -> Result<Value> {
        ensure!(peer.pinned.is_none(), INVALID);
        let state = &mut peer.hub_reviews;
        let engine = &self.catalog.local;
        if msg["type"] == "local-models:review" {
            state.pending = None;
            let inventory = state.inventory.as_ref().context(INVALID)?.clone();
            let saved = msg["action"]["credential"] == "saved";
            let removal = if msg["action"]["operation"] == "delete" {
                Some(state.removals.get(&msg["action"])?.clone())
            } else {
                None
            };
            let host = self.clone();
            tokio::task::spawn_blocking(move || {
                ensure!(
                    host.catalog.install_binding()? == inventory.binding,
                    INVALID
                );
                if let Some(proof) = removal {
                    Removals::verify(&host, &proof)?;
                }
                if saved {
                    ensure!(
                        !inventory.revision.is_empty()
                            && hub::available(&host.integrations.search).as_ref()
                                == Some(&inventory.revision),
                        INVALID
                    );
                }
                Ok::<_, anyhow::Error>(())
            })
            .await??;
            return state.prepare(engine, msg);
        }
        let pending = state.take(engine, msg)?;
        let action = &pending.action;
        let op = field(action, "operation");
        let approved = msg["approved"] == true;
        let output = if !approved {
            Value::Null
        } else if op == "delete" {
            state.remove(self, &pending).await?
        } else if op == "cancel" {
            let host = self.clone();
            let binding =
                tokio::task::spawn_blocking(move || host.catalog.install_binding()).await??;
            ensure!(
                state.inventory.as_ref().context(INVALID)?.binding == binding
                    && Instant::now() < pending.expires,
                INVALID
            );
            let id = field(action, "job_id");
            ensure!(engine.hub_job_active(id)?, INVALID);
            engine.cancel_download(id).await?
        } else {
            let inventory = state.inventory.as_ref().context(INVALID)?.clone();
            let lookup = (action["credential"] == "saved")
                .then(|| hub::lookup(&self.integrations.search, inventory.revision.clone()))
                .transpose()?;
            let host = Arc::downgrade(self);
            let expires = pending.expires;
            let admit = move || {
                let host = host.upgrade().context(INVALID)?;
                ensure!(
                    host.catalog.install_binding()? == inventory.binding
                        && Instant::now() < expires,
                    INVALID
                );
                inventory.check(&host.catalog.local)
            };
            state.listing = None;
            let output = engine
                .reviewed_hub_request(request(msg)?, action, pending.manifest, admit, lookup)
                .await?;
            if op == "files" {
                state.files(output)?
            } else {
                output
            }
        };
        Ok(json!({"operation":op,"review_id":pending.id,"approved":approved,"output":output}))
    }
}

#[cfg(test)]
mod tests;
