use super::{authoring, Catalog, Layout, Mount};
use crate::mutation::{
    contract::{self, MUTATION_HANDLER},
    lifecycle::{signature, Check},
    storage::{Lease, Storage},
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{collections::HashSet, sync::Arc};

#[derive(Clone)]
pub(super) struct Overlay {
    pub slot: String,
    pub category: String,
    pub version: u64,
    methods: HashSet<String>,
}

impl Overlay {
    pub fn check(&self, request: &Value) -> Result<()> {
        let args = request["args"]
            .as_object()
            .context("mutation arguments missing")?;
        ensure!(
            args.len() == 1 && args.get("arguments").is_some_and(Value::is_object),
            "invalid mutation envelope"
        );
        let method = args["arguments"].get("__mutation_method");
        if self.methods.is_empty() {
            ensure!(method.is_none(), "unexpected mutation method");
        } else {
            ensure!(
                method
                    .and_then(Value::as_str)
                    .is_some_and(|m| self.methods.contains(m)),
                "stale mutation method"
            );
        }
        Ok(())
    }
}

impl Layout {
    fn mutation_slots(&self) -> Vec<Value> {
        let mut slots = Vec::new();
        for binding in &self.bindings {
            if binding.category == "base" {
                continue;
            }
            let mut slot = binding.contract.clone();
            slot["slot_id"] = binding.slot(&self.release).into();
            slot["category_id"] = binding.category.into();
            slot["position"] = binding.position.into();
            slot["methods"] = json!(binding.methods);
            slot["bundle"] = binding.alias.into();
            slot["status"] = "seed".into();
            slots.push(slot);
        }
        for option in &self.options {
            for vacancy in option["vacant_slot_ids"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                if let Some((category, position)) = vacancy.split_once('/') {
                    slots.push(json!({"slot_id":format!("{}/{vacancy}",self.release),"category_id":category,
                        "position":position.parse::<usize>().unwrap(),"status":"vacant"}));
                }
            }
        }
        slots
    }

    pub(super) fn validate_overlays(&self, rows: &[Value]) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let slots = self.mutation_slots();
        let mut active = HashSet::new();
        let mut names = self
            .bindings
            .iter()
            .map(|b| b.alias)
            .collect::<HashSet<_>>();
        for row in rows {
            let id = row["slot_id"].as_str().context("missing mutation slot")?;
            let slot = slots
                .iter()
                .find(|s| s["slot_id"] == id)
                .context("unknown mutation slot")?;
            ensure!(
                active.insert(id)
                    && row["category_id"] == slot["category_id"]
                    && row["position"] == slot["position"]
                    && row["catalog_release_id"] == self.release
                    && row["version"].as_u64().is_some_and(|v| v > 0),
                "stale mutation target"
            );
            let alias = row["alias"]
                .as_str()
                .filter(|s| contract::valid_name(s))
                .context("invalid mutation alias")?;
            if slot["status"] == "vacant" {
                ensure!(
                    matches!(row["declared_kind"].as_str(), Some("create" | "revise")),
                    "shape_mismatch"
                );
            } else {
                let seed = slot["alias"].as_str().unwrap();
                if row["declared_kind"] == "method" {
                    let methods = row["methods"].as_object().context("missing method heads")?;
                    let known = slot["methods"]
                        .as_array()
                        .context("unsupported object slot")?;
                    ensure!(
                        methods.contains_key(alias)
                            && methods.iter().all(|(name, m)| known
                                .iter()
                                .any(|x| x["alias"] == *name)
                                && m["alias"] == *name
                                && m["declared_kind"] == "method"
                                && m["slot_id"] == id),
                        "unknown_method"
                    );
                    continue;
                }
                ensure!(row["declared_kind"] == "mutate", "shape_mismatch");
                if slot["methods"].as_array().is_some_and(|v| !v.is_empty()) {
                    continue;
                }
                if seed == alias {
                    continue;
                }
            }
            ensure!(
                names.insert(alias),
                "alias_conflict: duplicate mutation alias"
            );
        }
        Ok(())
    }
}

impl Catalog {
    pub(crate) fn mutation_slots(&self) -> Vec<Value> {
        self.0.layout.mutation_slots()
    }

    pub(crate) fn projection_check(&self) -> Check {
        let catalog = self.clone();
        Arc::new(move |rows| catalog.0.layout.validate_overlays(rows))
    }

    pub(super) fn mutation_report(&self, chat: &str) -> Result<Value> {
        let Some(storage) = &self.0.storage else {
            return Ok(super::mutation());
        };
        let status = storage.status(chat, 8)?;
        let auth = &status["authority"];
        let availability = if auth["effective_write_enabled"] == true {
            "available"
        } else if auth["write_enabled"] == true {
            "frozen"
        } else {
            "disabled_by_chat"
        };
        Ok(json!({"availability":availability,"authority":auth,"status":status}))
    }
}

impl Mount {
    pub(crate) fn mutation_lease(&self, storage: &Storage, write: bool) -> Result<Lease> {
        ensure!(
            self.catalog.0.storage.is_some() && self.document["worker"]["restricted"] != true,
            "mutation unavailable in restricted worker"
        );
        let lease = storage.lease(&self.chat, self.generation, write)?;
        ensure!(
            lease.catalog_release_id == self.catalog.release_id()
                && lease.epoch == self.epoch
                && lease.mount_revision == self.revision
                && lease.overlay_revision == self.document["session"]["overlay_revision"]
                && lease.revision == self.document["session"]["mutation_authority_revision"],
            "mount_conflict: stale category mount"
        );
        Ok(lease)
    }

    pub(crate) fn refresh(&mut self) -> Result<()> {
        let next = self.catalog.mount(&self.chat, "", self.generation)?;
        self.install(next);
        Ok(())
    }

    pub(super) fn install(&mut self, mut next: Self) {
        for field in ["work_scope", "workspace_root_ids", "worker"] {
            if let Some(value) = self.document.get(field) {
                next.document[field] = value.clone();
            }
        }
        *self = next;
    }

    pub(super) fn project_overlays(&mut self) -> Result<()> {
        let Some(storage) = self.catalog.0.storage.clone() else {
            return Ok(());
        };
        storage.observe_generation(&self.chat, self.generation)?;
        let lease = storage.lease(&self.chat, self.generation, false)?;
        ensure!(
            lease.mount_revision == self.revision
                && lease.catalog_release_id == self.catalog.release_id(),
            "mount_conflict: stale category mount"
        );
        let rows = storage.overlays(&self.chat, Some(self.revision))?;
        let report = self.catalog.mutation_report(&self.chat)?;
        storage.check(&lease, false)?;
        self.apply_overlays(rows, report, lease.overlay_revision)
    }

    pub(super) fn apply_overlays(
        &mut self,
        rows: Vec<Value>,
        report: Value,
        revision: u64,
    ) -> Result<()> {
        self.catalog.0.layout.validate_overlays(&rows)?;
        let auth = &report["authority"];
        let enabled = auth["effective_write_enabled"] == true;
        self.document["session"]["mutation_write_enabled"] = auth["write_enabled"].clone();
        self.document["session"]["mutation_authority_revision"] =
            auth["authority_revision"].clone();
        self.document["session"]["overlay_revision"] = revision.into();
        self.document["mutation"] = report;
        if !enabled {
            for entry in self.document["catalog_index"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .filter(|v| v["alias"] == "toolbelt")
            {
                retain_controls(entry);
            }
            retain_controls(&mut self.document["python_apis"]["toolbelt"]);
        }
        for row in rows {
            self.project_slot(&row)?;
        }
        self.document["mount_card"] = self
            .catalog
            .0
            .layout
            .render_card(
                &self.selected,
                self.revision,
                self.document["catalog_index"]
                    .as_array()
                    .context("missing catalog index")?,
            )
            .into();
        Ok(())
    }

    fn project_slot(&mut self, row: &Value) -> Result<()> {
        let layout = &self.catalog.0.layout;
        let slot = row["slot_id"].as_str().context("missing mutation target")?;
        let version = row["version"]
            .as_u64()
            .context("missing mutation version")?;
        let category = row["category_id"]
            .as_str()
            .context("missing mutation category")?;
        let position = row["position"]
            .as_u64()
            .context("missing mutation position")?;
        let seed = layout
            .bindings
            .iter()
            .find(|b| b.slot(&layout.release) == slot);
        let object = seed.filter(|b| !b.methods.is_empty());
        let method = row["declared_kind"] == "method";
        let namespace = object.map_or("tools", |b| b.alias);
        let reference = self.catalog.reference(
            &self.chat,
            self.generation,
            self.grant_epoch,
            &format!("{MUTATION_HANDLER}:{slot}:{version}"),
        );
        let mut identity = contract::overlay_ref(&layout.release, slot, version);
        identity["ref_id"] = reference.clone().into();
        let operation = |item: &Value| -> Result<Value> {
            let alias = item["alias"].as_str().context("invalid mutation alias")?;
            let mut descriptor = identity.clone();
            let operation = json!({"namespace":namespace,"alias":alias,"qualified_alias":if object.is_some(){format!("{namespace}.{alias}")}else{alias.to_owned()},
                "bundle":seed.map_or("session_tool",|b|b.alias),"mount_mode":"selected","mount_revision":self.revision,
                "category_id":category,"position":position,"session_local":true,"declared_kind":item["declared_kind"],
                "effect_class":"external_side_effect","description":item["purpose"],"params":item["params"],
                "signature":signature(alias,&item["params"],&item["parameter_order"]),"argument_envelope":true,
                "probation":row["probation"]});
            descriptor
                .as_object_mut()
                .unwrap()
                .extend(operation.as_object().unwrap().clone());
            if object.is_some() {
                descriptor["kind"] = "mounted_object_method".into();
            }
            if method {
                descriptor["fixed_arguments"] = json!({"__mutation_method":alias});
            }
            Ok(descriptor)
        };
        let old = seed.map(|b| {
            self.catalog
                .reference(&self.chat, self.generation, self.grant_epoch, b.alias)
        });
        let mut adapted = HashSet::new();
        let (projected, discovery) = if let Some(binding) = object {
            let base_id = old.as_deref().unwrap();
            let mut root = binding.projected(&layout.release, self.revision, base_id);
            let methods = root["methods"].as_array_mut().unwrap();
            if method {
                for existing in methods.iter_mut() {
                    existing["owner_version"] = version.into();
                    let alias = existing["alias"].as_str().unwrap();
                    if let Some(adaptation) = row["methods"].get(alias) {
                        adapted.insert(alias.to_owned());
                        self.replaced.insert((
                            base_id.to_owned(),
                            existing["fixed_arguments"]["operation"]
                                .as_str()
                                .unwrap()
                                .to_owned(),
                        ));
                        *existing = operation(adaptation)?;
                    }
                }
            } else {
                *methods = vec![operation(row)?];
            }
            let listing:Vec<_>=methods.iter().map(|v|json!({"alias":v["alias"],"signature":v["signature"],"description":v["description"],"effect_class":v["effect_class"]})).collect();
            root["method_count"] = listing.len().into();
            root["slot_version"] = version.into();
            root["session_local"] = true.into();
            let mut listing_row = layout
                .index
                .iter()
                .find(|r| r["slot_id"] == slot)
                .unwrap()
                .clone();
            listing_row["methods"] = listing.into();
            (root, listing_row)
        } else {
            let op = operation(row)?;
            let listing = json!({"alias":op["alias"],"category_id":category,"namespace":"tools","position":position,"slot_id":slot,
                "source_namespace":"tools","qualified_alias":op["alias"],"bundle":op["bundle"],"projection":"seeds","enabled":true,
                "call":format!("tools.{}",op["signature"].as_str().unwrap()),"description":op["description"],"signature":op["signature"],
                "effect_class":op["effect_class"],"handler_enabled":true});
            (op, listing)
        };
        let mut discovery = discovery;
        discovery["session_local"] = true.into();
        discovery["slot_version"] = version.into();
        let index = self.document["catalog_index"].as_array_mut().unwrap();
        if let Some(before) = index.iter_mut().find(|r| r["slot_id"] == slot) {
            *before = discovery;
        } else {
            index.push(discovery);
        }
        for option in self.document["category_options"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .filter(|o| o["category_id"] == category)
        {
            let vacancies = option["vacant_slot_ids"].as_array_mut().unwrap();
            let location = format!("{category}/{position}");
            vacancies.retain(|v| v != &location);
            option["vacant_slots"] = vacancies.len().into();
        }
        if !self.document["retained_category_ids"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == category)
        {
            return Ok(());
        }
        let ids = self.document["retained_capability_ref_ids"]
            .as_array_mut()
            .unwrap();
        if let Some(old) = old.filter(|_| !method) {
            self.grants.remove(&old);
            ids.retain(|v| v != &old);
        }
        ids.push(reference.clone().into());
        self.overlays.insert(
            reference,
            Overlay {
                slot: slot.to_owned(),
                category: category.to_owned(),
                version,
                methods: adapted,
            },
        );
        if self.selected == category {
            if object.is_some() {
                self.document["mounted_objects"][namespace] = projected;
            } else {
                let calls = self.document["capabilities"].as_array_mut().unwrap();
                calls.retain(|v| v["slot_id"] != slot);
                calls.push(projected);
                calls.sort_by_key(|v| v["position"].as_u64());
            }
        }
        Ok(())
    }
}

fn retain_controls(api: &mut Value) {
    if let Some(methods) = api["methods"].as_array_mut() {
        methods.retain(|method| {
            !authoring::write_method(method["alias"].as_str().unwrap_or_default())
        });
    }
}
