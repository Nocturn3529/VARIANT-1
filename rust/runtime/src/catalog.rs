mod authoring;
mod capsules;
mod channels;
mod evidence;
mod inspection;
pub(crate) use inspection::collect_rows;
mod overlays;
use crate::mutation::{contract::MUTATION_HANDLER, storage::Storage};
use std::collections::HashSet;
mod handoff;
pub(crate) use handoff::legacy_changed;
mod layout;
mod legacy;
mod lifecycle;
mod operator;
mod peek;
mod prompt;
mod releases;
mod replay;
mod search;
mod state;

use anyhow::{bail, ensure, Context, Result};
use layout::{category_id, Binding, Layout};
pub use operator::CatalogReleases;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use state::{Selection, Store};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, OnceLock};

pub type ConnectorCatalog = Arc<dyn Fn(&str) -> Result<Vec<Value>> + Send + Sync>;

const PROFILE: &str = "trusted-local.v1";
const DISPATCH: &str = "remote_handle_dispatch";

struct Inner {
    layout: Arc<Layout>,
    storage: Option<Storage>,
    store: Store,
    secret: [u8; 32],
    connectors: OnceLock<ConnectorCatalog>,
}

#[derive(Clone)]
pub struct Catalog(Arc<Inner>);

#[derive(Clone)]
pub struct Mount {
    pub(crate) category_changed: bool,
    pub document: Value,
    pub dispatch: Value,
    catalog: Catalog,
    chat: String,
    generation: u64,
    revision: u64,
    epoch: u64,
    grant_epoch: u64,
    selected: String,
    grants: HashMap<String, Option<usize>>,
    overlays: HashMap<String, overlays::Overlay>,
    replaced: HashSet<(String, String)>,
}

fn mutation() -> Value {
    json!({"availability":"disabled_by_chat","authority":{"write_enabled":false,"authority_revision":0}})
}

impl Catalog {
    pub fn verify_upgrade(copy: &mut rusqlite::Connection) -> Result<()> {
        Storage::migrate_schema(copy)?;
        Store::initialize_schema(copy)?;
        let mut layouts = copy.prepare("SELECT release_id FROM catalog_layouts")?;
        let mut rows = layouts.query([])?;
        while let Some(row) = rows.next()? {
            let release = row.get_ref(0)?.as_str()?;
            ensure!(release.len() <= 64, "invalid catalog identifier");
            state::source(copy, release)?;
        }
        Ok(())
    }

    pub fn release_id(&self) -> &str {
        &self.0.layout.release
    }

    pub fn open(root: &Path, descriptors: Vec<Value>) -> Result<Self> {
        Self::configured(root, descriptors, None)
    }

    pub(crate) fn configured(
        root: &Path,
        descriptors: Vec<Value>,
        storage: Option<Storage>,
    ) -> Result<Self> {
        Self::initialize(root, descriptors, storage, false)
    }

    pub(crate) fn for_worker(root: &Path, descriptors: Vec<Value>) -> Result<Self> {
        Self::initialize(root, descriptors, None, true)
    }

    fn initialize(
        root: &Path,
        descriptors: Vec<Value>,
        storage: Option<Storage>,
        worker: bool,
    ) -> Result<Self> {
        let layout = Arc::new(Layout::compile(descriptors, storage.is_some())?);
        let mut secret = [0; 32];
        getrandom::fill(&mut secret)
            .map_err(|e| anyhow::anyhow!("catalog entropy unavailable: {e}"))?;
        Ok(Self(Arc::new(Inner {
            store: Store::open(root, layout.clone(), worker)?,
            layout,
            storage,
            secret,
            connectors: OnceLock::new(),
        })))
    }

    pub fn set_connector_catalog(&self, lookup: ConnectorCatalog) -> Result<()> {
        self.0
            .connectors
            .set(lookup)
            .map_err(|_| anyhow::anyhow!("connector catalog already registered"))
    }

    fn report(&self, chat: &str, state: &Selection) -> Result<Value> {
        let layout = &self.0.layout;
        Ok(json!({
            "schema":"variant1.astb.mount-selection.v1","chat_id":chat,
            "catalog_release_id":layout.release,"category_id":state.selected,
            "mount_revision":state.revision,"unchanged":state.unchanged,
            "mount_card":layout.card(&state.selected, state.revision),"mutation":self.mutation_report(chat)?,
        }))
    }

    pub fn select(&self, chat_id: &str, category: &str) -> Result<Value> {
        let selected = category_id(category)?;
        let state = self
            .0
            .store
            .snapshot(chat_id, &self.0.layout.release, Some(selected), None)?;
        let mut report = self.report(chat_id, &state)?;
        if self.0.storage.is_some() {
            let generation: u64 = self.0.store.connection()?.query_row(
                "SELECT COALESCE((SELECT generation FROM mutation_authority WHERE chat_id=?1),0)",
                [chat_id],
                |row| row.get(0),
            )?;
            if generation != 0 {
                report["mount_card"] =
                    self.project(chat_id, generation, state)?.document["mount_card"].take();
            }
        }
        Ok(report)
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
        self.project(chat_id, generation, state)
    }

    fn reference(&self, chat: &str, generation: u64, epoch: u64, alias: &str) -> String {
        let release = self.release_id();
        let mut digest = Sha256::new();
        digest.update(self.0.secret);
        digest.update(generation.to_be_bytes());
        digest.update(epoch.to_be_bytes());
        digest.update(format!("{release}\0{chat}\0{alias}"));
        format!("cap_{}", &format!("{:x}", digest.finalize())[..28])
    }

    fn project(&self, chat: &str, generation: u64, state: Selection) -> Result<Mount> {
        let mut mount = self.base_mount(chat, generation, state);
        mount.project_overlays()?;
        Ok(mount)
    }

    fn base_mount(&self, chat: &str, generation: u64, state: Selection) -> Mount {
        let layout = &self.0.layout;
        let release = &layout.release;
        let revision = state.revision;
        let reference = |alias: &str| self.reference(chat, generation, state.grant_epoch, alias);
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
        let child_outcome_available = apis["session"]["methods"]
            .as_array()
            .is_some_and(|methods| methods.iter().any(|m| m["operation"] == "report_outcome"));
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
                "chat_id":chat,"kernel_generation":generation,"continuation_state":"ready","child_outcome_available":child_outcome_available,
                "action_surface":PROFILE,"trust_profile":PROFILE,"overlay_revision":0,
                "mutation_write_enabled":false,"mutation_authority_revision":0,
            },
            "mutation":mutation(),"worker":{"source":null,"restricted":false},
        });
        Mount {
            category_changed: !state.unchanged,
            document,
            dispatch,
            catalog: self.clone(),
            chat: chat.to_owned(),
            generation,
            revision,
            epoch: state.epoch,
            grant_epoch: state.grant_epoch,
            selected: state.selected,
            grants,
            overlays: HashMap::new(),
            replaced: HashSet::new(),
        }
    }
}

impl Mount {
    pub fn resolve(&self, request: &Value) -> Result<String> {
        let reference = request["ref_id"]
            .as_str()
            .context("missing capability reference")?;
        let layout = &self.catalog.0.layout;
        let overlay = self.overlays.get(reference);
        let binding: Option<&Binding> = if overlay.is_some() {
            None
        } else {
            self.grants
                .get(reference)
                .context("capability reference unavailable")?
                .map(|i| &layout.bindings[i])
        };
        let category = overlay
            .map(|o| o.category.as_str())
            .or_else(|| binding.map(|b| b.category))
            .unwrap_or_default();
        let slot = overlay
            .map(|o| o.slot.clone())
            .or_else(|| binding.map(|b| b.slot(&layout.release)))
            .unwrap_or_default();
        let version = overlay.map_or(0, |o| o.version);
        let revision = request["mount_revision"]
            .as_u64()
            .context("missing mount revision")?;
        ensure!(
            request["catalog_release_id"] == layout.release
                && request["category_id"] == category
                && request["slot_id"] == slot
                && request["slot_version"].as_u64() == Some(version)
                && revision <= self.revision
                && revision >= self.grant_epoch,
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
        let selected = self
            .catalog
            .0
            .store
            .issued_category(&self.chat, self.epoch, revision)?;
        ensure!(
            category.is_empty() || category == "base" || category == selected,
            "stale category mount"
        );
        if let Some(overlay) = overlay {
            overlay.check(request)?;
            return Ok(MUTATION_HANDLER.into());
        }
        if let Some(args) = request.get("args") {
            ensure!(args.is_object(), "capability arguments must be an object");
            if let Some(binding) = binding.filter(|b| !b.methods.is_empty()) {
                let operation = args["operation"].as_str().context("missing operation")?;
                ensure!(
                    !self
                        .replaced
                        .contains(&(reference.to_owned(), operation.to_owned())),
                    "stale category mount"
                );
                if binding.alias == "toolbelt" && authoring::write_method(operation) {
                    ensure!(
                        self.document["mutation"]["authority"]["effective_write_enabled"] == true,
                        "mutation_write_disabled"
                    );
                }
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
                let mut report = self.catalog.report(&self.chat, &state)?;
                report["installed"] = false.into();
                report["installed_mount_revision"] = Value::Null;
                report["mount_status"] = "pending".into();
                report["message"] =
                    "Category selected. Awaiting installation in the Python worker.".into();
                let next = self.catalog.project(&self.chat, self.generation, state)?;
                report["mount_card"] = next.document["mount_card"].clone();
                self.install(next);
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
                self.rank(query, width as usize)
            }
            _ => bail!("unknown toolbelt operation"),
        }
    }

    pub fn session(&self, args: &Value) -> Result<Value> {
        self.session_status(args, &json!({}))
    }

    pub fn session_status(&self, args: &Value, host: &Value) -> Result<Value> {
        ensure!(args["operation"] == "status", "unknown session operation");
        check_args(args, &[])?;
        ensure!(host.is_object(), "invalid host session status");
        let continuation = host
            .get("continuation_state")
            .unwrap_or(&self.document["session"]["continuation_state"]);
        ensure!(
            continuation.as_str().is_some_and(|s| !s.trim().is_empty()),
            "invalid continuation state"
        );
        let mut status = json!({
            "chat_id":self.chat, "action_surface":PROFILE, "catalog_release_id":self.catalog.0.layout.release,
            "mount_revision":self.revision,"selected_category_id":(!self.selected.is_empty()).then_some(&self.selected),
            "overlay_revision":self.document["session"]["overlay_revision"],"kernel_generation":self.generation,"continuation_state":continuation,
            "work_scope":self.document.get("work_scope").cloned().unwrap_or_else(|| json!({})),
        });
        for field in ["kernel", "budget_limits", "budget_used"] {
            let value = host.get(field).cloned().unwrap_or_else(|| json!({}));
            ensure!(value.is_object(), "invalid session status field {field}");
            status[field] = value;
        }
        Ok(status)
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
