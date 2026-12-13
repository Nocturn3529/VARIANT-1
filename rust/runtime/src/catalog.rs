mod layout;
mod search;
mod state;

use anyhow::{bail, ensure, Context, Result};
use layout::{category_id, Binding, Layout};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use state::{Selection, Store};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

const PROFILE: &str = "trusted-local.v1";
const DISPATCH: &str = "remote_handle_dispatch";

struct Inner {
    layout: Layout,
    store: Store,
    secret: [u8; 32],
}

#[derive(Clone)]
pub struct Catalog(Arc<Inner>);

#[derive(Clone)]
pub struct Mount {
    pub document: Value,
    pub dispatch: Value,
    catalog: Catalog,
    chat: String,
    generation: u64,
    revision: u64,
    epoch: u64,
    selected: String,
    grants: HashMap<String, Option<usize>>,
}

fn mutation() -> Value {
    json!({"availability":"disabled_by_chat","authority":{"write_enabled":false,"authority_revision":0}})
}

impl Catalog {
    pub fn release_id(&self) -> &str {
        &self.0.layout.release
    }

    pub fn open(root: &Path, descriptors: Vec<Value>) -> Result<Self> {
        let layout = Layout::compile(descriptors)?;
        let mut secret = [0; 32];
        getrandom::fill(&mut secret)
            .map_err(|e| anyhow::anyhow!("catalog entropy unavailable: {e}"))?;
        Ok(Self(Arc::new(Inner {
            layout,
            store: Store::open(root)?,
            secret,
        })))
    }

    fn report(&self, chat: &str, state: &Selection) -> Value {
        let layout = &self.0.layout;
        json!({
            "schema":"variant1.astb.mount-selection.v1","chat_id":chat,
            "catalog_release_id":layout.release,"category_id":state.selected,
            "mount_revision":state.revision,"unchanged":state.unchanged,
            "mount_card":layout.card(&state.selected, state.revision),"mutation":mutation(),
        })
    }

    pub fn select(&self, chat_id: &str, category: &str) -> Result<Value> {
        let selected = category_id(category)?;
        let state = self
            .0
            .store
            .snapshot(chat_id, &self.0.layout.release, Some(selected), None)?;
        Ok(self.report(chat_id, &state))
    }

    pub fn mount(&self, chat_id: &str, category: &str, generation: u64) -> Result<Mount> {
        ensure!(
            generation > 0 && generation < i64::MAX as u64,
            "invalid kernel generation"
        );
        let selected = if category.trim().is_empty() {
            None
        } else {
            Some(category_id(category)?)
        };
        let state = self
            .0
            .store
            .snapshot(chat_id, &self.0.layout.release, selected, None)?;
        Ok(self.project(chat_id, generation, state))
    }

    fn project(&self, chat: &str, generation: u64, state: Selection) -> Mount {
        let layout = &self.0.layout;
        let release = &layout.release;
        let revision = state.revision;
        let reference = |alias: &str| {
            let mut digest = Sha256::new();
            digest.update(self.0.secret);
            digest.update(generation.to_be_bytes());
            digest.update(state.epoch.to_be_bytes());
            digest.update(format!("{release}\0{chat}\0{alias}"));
            format!("cap_{}", &format!("{:x}", digest.finalize())[..28])
        };
        let mut grants = HashMap::new();
        let mut retained = Vec::new();
        let mut capabilities = Vec::new();
        let mut objects = json!({});
        let mut apis = json!({});
        for (index, binding) in layout.bindings.iter().enumerate() {
            let base = binding.category == "base";
            if !base && !state.retained.iter().any(|c| c == binding.category) {
                continue;
            }
            let id = reference(binding.alias);
            grants.insert(id.clone(), Some(index));
            if !base {
                retained.push(id.clone());
                if binding.category != state.selected {
                    continue;
                }
            }
            let projected = binding.projected(release, revision, &id);
            if base {
                apis[binding.alias] = projected;
            } else if binding.methods.is_empty() {
                capabilities.push(projected);
            } else {
                objects[binding.alias] = projected;
            }
        }
        retained.sort_unstable();
        let hidden = reference(DISPATCH);
        grants.insert(hidden.clone(), None);
        let dispatch = json!({
            "schema":"variant1.remote-handle-dispatch.v1","ref_id":hidden,
            "handler_revision":"variant1.remote-handle-dispatch-handler.v3",
            "catalog_release_id":release,"category_id":"","slot_id":"","slot_version":0,
            "mount_revision":revision,
        });
        let document = json!({
            "schema":"variant1.astb.namespace.v1","profile":PROFILE,"worker_revision":"worker.ipython.v2",
            "catalog_release_id":release,"catalog_content_sha256":layout.digest,"catalog_fallback_from":null,
            "mount_revision":revision,"selected_category_id":(!state.selected.is_empty()).then_some(&state.selected),
            "retained_category_ids":state.retained,"retained_capability_ref_ids":retained,
            "base_category_ids":["base"],"category_options":layout.options,
            "capabilities":capabilities,"services":{},"mounted_objects":objects,"python_apis":apis,
            "catalog_index":layout.index,"top_k":[],"mount_card":layout.card(&state.selected, revision),
            "mount_history":state.history,
            "session":{
                "chat_id":chat,"kernel_generation":generation,"continuation_state":"ready","child_outcome_available":false,
                "action_surface":PROFILE,"trust_profile":PROFILE,"overlay_revision":0,
                "mutation_write_enabled":false,"mutation_authority_revision":0,
            },
            "mutation":mutation(),"worker":{"source":null,"restricted":false},
        });
        Mount {
            document,
            dispatch,
            catalog: self.clone(),
            chat: chat.to_owned(),
            generation,
            revision,
            epoch: state.epoch,
            selected: state.selected,
            grants,
        }
    }
}

impl Mount {
    pub fn resolve(&self, request: &Value) -> Result<String> {
        let reference = request["ref_id"]
            .as_str()
            .context("missing capability reference")?;
        let layout = &self.catalog.0.layout;
        let binding: Option<&Binding> = self
            .grants
            .get(reference)
            .context("capability reference unavailable")?
            .map(|index| &layout.bindings[index]);
        let category = binding.map_or("", |b| b.category);
        let slot = binding.map_or_else(String::new, |b| b.slot(&layout.release));
        let revision = request["mount_revision"]
            .as_u64()
            .context("missing mount revision")?;
        ensure!(
            request["catalog_release_id"] == layout.release
                && request["category_id"] == category
                && request["slot_id"] == slot
                && request["slot_version"].as_u64() == Some(0)
                && revision <= self.revision
                && revision >= self.epoch,
            "stale category mount"
        );
        if let Some(chat) = request.get("chat_id") {
            ensure!(chat == &self.chat, "invalid capability chat");
        }
        for key in ["generation", "kernel_generation"] {
            if let Some(generation) = request.get(key) {
                ensure!(
                    generation.as_u64() == Some(self.generation),
                    "stale kernel generation"
                );
            }
        }
        let issued;
        let selected = if revision == self.revision {
            self.selected.as_str()
        } else {
            issued = self
                .catalog
                .0
                .store
                .issued_category(&self.chat, self.epoch, revision)?;
            issued.as_str()
        };
        ensure!(
            category.is_empty() || category == "base" || category == selected,
            "stale category mount"
        );
        if let Some(args) = request.get("args") {
            ensure!(args.is_object(), "capability arguments must be an object");
            if let Some(binding) = binding.filter(|b| !b.methods.is_empty()) {
                ensure!(
                    binding
                        .methods
                        .iter()
                        .any(|method| method["operation"] == args["operation"]),
                    "unavailable operation"
                );
            }
        }
        Ok(binding.map_or(DISPATCH, |b| b.alias).to_owned())
    }

    pub fn toolbelt(&mut self, args: &Value) -> Result<Value> {
        match args["operation"].as_str() {
            Some("mount") => {
                check_args(args, &["category"])?;
                let category = category_id(args["category"].as_str().context("missing category")?)?;
                let state = self.catalog.0.store.snapshot(
                    &self.chat,
                    &self.catalog.0.layout.release,
                    Some(category),
                    Some(self.revision),
                )?;
                let mut report = self.catalog.report(&self.chat, &state);
                report["installed"] = false.into();
                report["installed_mount_revision"] = Value::Null;
                report["mount_status"] = "pending".into();
                report["message"] =
                    "Category selected. Awaiting installation in the Python worker.".into();
                let mut next = self.catalog.project(&self.chat, self.generation, state);
                for field in ["work_scope", "workspace_root_ids"] {
                    if let Some(value) = self.document.get(field) {
                        next.document[field] = value.clone();
                    }
                }
                *self = next;
                Ok(report)
            }
            Some("search") => {
                check_args(args, &["query", "width"])?;
                let query = args["query"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .context("missing query")?;
                let width = match args.get("width") {
                    Some(value) => value
                        .as_u64()
                        .filter(|n| (1..=5).contains(n))
                        .context("width must be between 1 and 5")?,
                    None => 5,
                };
                Ok(search::rank(
                    &self.catalog.0.layout.index,
                    query,
                    width as usize,
                ))
            }
            _ => bail!("unknown toolbelt operation"),
        }
    }

    pub fn session(&self, args: &Value) -> Result<Value> {
        ensure!(args["operation"] == "status", "unknown session operation");
        check_args(args, &[])?;
        Ok(json!({
            "chat_id":self.chat, "action_surface":PROFILE, "catalog_release_id":self.catalog.0.layout.release,
            "mount_revision":self.revision,"selected_category_id":(!self.selected.is_empty()).then_some(&self.selected),
            "overlay_revision":0,"kernel_generation":self.generation,"continuation_state":"ready",
            "work_scope":self.document.get("work_scope").cloned().unwrap_or_else(|| json!({})),
        }))
    }
}

fn check_args(args: &Value, names: &[&str]) -> Result<()> {
    for name in args
        .as_object()
        .context("arguments must be an object")?
        .keys()
    {
        ensure!(
            name == "operation" || names.contains(&name.as_str()),
            "unknown argument {name}"
        );
    }
    Ok(())
}
