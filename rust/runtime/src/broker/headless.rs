use super::{receipts::WorkerAccess, Catalog, ToolRuntime};
use crate::bridge::InvokeHandler;
use crate::kernel::CellRequest;
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::Arc;

pub fn worker_runtime_id(source: &str, key: &str) -> Result<String> {
    let key = key.trim();
    ensure!(
        !key.is_empty() && !key.contains('\0') && key.len() <= 8192,
        "invalid worker key"
    );
    match source {
        "automation" => {
            let mut clean = String::new();
            let mut separated = false;
            for ch in key.chars() {
                if ch.is_ascii_alphanumeric() || "._-".contains(ch) {
                    clean.push(ch);
                    separated = false;
                } else if !separated {
                    clean.push('-');
                    separated = true;
                }
            }
            let prefix = "worker:automation:";
            let mut clean = clean.trim_matches(['-', '.']).to_string();
            if clean.is_empty() {
                clean = "default".to_owned();
            }
            if prefix.len() + clean.len() > 240 {
                let hash = format!("{:x}", Sha256::digest(key.as_bytes()));
                clean.truncate(219 - prefix.len());
                clean.push('-');
                clean.push_str(&hash[..20]);
            }
            Ok(format!("{prefix}{clean}"))
        }
        "child" => {
            ensure!(
                key.starts_with("childchat_")
                    && key.len() > "childchat_".len()
                    && key.len() <= 240
                    && key
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c)),
                "invalid child worker identity"
            );
            Ok(key.to_owned())
        }
        _ => bail!("unsupported noninteractive worker source"),
    }
}

pub(super) fn interactive(chat: &str) -> Result<()> {
    ensure!(
        !chat.starts_with("worker:") && !chat.starts_with("childchat_"),
        "headless runtime requires its assigned worker"
    );
    Ok(())
}

pub(super) fn allowed(row: &Value) -> bool {
    matches!(
        row["alias"].as_str(),
        Some("read_file" | "glob" | "grep" | "run_command" | "artifacts" | "web_search" | "skills")
    )
}

fn category(name: &str, empty: bool) -> Result<()> {
    let id = name.trim().to_ascii_lowercase();
    ensure!(
        (empty && id.is_empty()) || matches!(id.as_str(), "build" | "explore" | "operate"),
        "invalid worker category"
    );
    Ok(())
}

struct Projection<'a> {
    catalog: &'a Catalog,
    receipt: Value,
    index: Value,
}

pub(super) fn identity(source: &str, chat: &str, legacy: &impl serde::Serialize) -> Value {
    json!({
        "source":source,"runtime_id":chat,"action_surface":"trusted-local.v1","trust_profile":"trusted-local.v1",
        "graph_revision":"worker.ipython.v2","provider_tool_schema_revision":"ipython.portable.v6",
        "restricted":true,"mutation_enabled":false,"legacy":legacy
    })
}

fn visible(row: &Value) -> bool {
    row["hidden"] != true
        && row["enabled"] != false
        && row["handler_enabled"] != false
        && row["disabled_reason"]
            .as_str()
            .unwrap_or_default()
            .is_empty()
}

impl ToolRuntime {
    fn worker_parent(&self, owner: &str) -> Result<()> {
        ensure!(
            !owner.is_empty()
                && owner.len() <= 512
                && owner.trim() == owner
                && !owner.chars().any(char::is_control),
            "invalid worker parent"
        );
        interactive(owner)?;
        self.0.manager.check_worker_parent(owner)
    }

    pub fn worker_assignment(
        &self,
        source: &str,
        key: &str,
        parent_chat_id: Option<&str>,
    ) -> Result<Value> {
        let chat = worker_runtime_id(source, key)?;
        ensure!(
            (source == "child") == parent_chat_id.is_some(),
            "invalid worker owner"
        );
        if let Some(parent) = parent_chat_id {
            self.worker_parent(parent)?;
        }
        Ok(self
            .restricted(&chat, source, key, parent_chat_id, None)?
            .receipt)
    }

    pub fn worker_status(&self, source: &str, key: &str) -> Result<Option<Value>> {
        let chat = worker_runtime_id(source, key)?;
        Ok(self
            .worker_projection(&chat, source, key, WorkerAccess::Inspect, None)?
            .map(|view| view.receipt))
    }

    pub fn worker_prompt(
        &self,
        source: &str,
        key: &str,
        parent_chat_id: Option<&str>,
        assignment: &Value,
        web_search_available: bool,
    ) -> Result<String> {
        let chat = worker_runtime_id(source, key)?;
        ensure!(
            (source == "child") == parent_chat_id.is_some(),
            "invalid worker owner"
        );
        let view = self
            .worker_projection(
                &chat,
                source,
                key,
                WorkerAccess::Pinned(parent_chat_id),
                None,
            )?
            .context("missing worker assignment")?;
        ensure!(
            view.receipt == *assignment && view.receipt["parent_chat_id"] == json!(parent_chat_id),
            "worker assignment changed"
        );
        let selected = view.receipt["selected_category_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("none");
        let mut prompt = format!(
            "This {source} worker uses persistent local Python with the user's permissions. Stay within the assigned task. \
             Use ipython with category, code, or both. Base calls stay available. Select one other category at a time. \
             Use toolbelt.search(query) for signatures and check installed after toolbelt.mount(category). \
             Current category is {selected}."
        );
        let rows = view.index.as_array().context("missing worker catalog")?;
        for category in ["base", "build", "explore", "operate"] {
            let mut names = Vec::new();
            for row in rows
                .iter()
                .filter(|row| row["category_id"] == category && visible(row))
            {
                let alias = row["alias"].as_str().context("missing worker alias")?;
                if (alias == "web_search" && !web_search_available)
                    || (category != "base" && !allowed(row))
                {
                    continue;
                }
                let descriptor = self.descriptors().iter().find(|d| d["alias"] == alias);
                if descriptor.is_some_and(|d| !visible(d)) {
                    continue;
                }
                if let Some(methods) = row["methods"].as_array() {
                    for method in methods.iter().filter(|m| visible(m)) {
                        let name = method["alias"].as_str().context("missing worker method")?;
                        if descriptor
                            .and_then(|d| d["methods"].as_array())
                            .is_some_and(|original| {
                                original.iter().any(|m| {
                                    (m["name"] == name || m["alias"] == name) && !visible(m)
                                })
                            })
                        {
                            continue;
                        }
                        names.push(format!("{alias}.{name}"));
                    }
                } else {
                    names.push(format!("tools.{alias}"));
                }
            }
            prompt.push_str(&format!(
                "\n{category} provides {}.",
                if names.is_empty() {
                    "no available calls".to_owned()
                } else {
                    names.join(", ")
                }
            ));
        }
        ensure!(prompt.len() <= 4096, "worker prompt too large");
        Ok(prompt)
    }

    fn restricted(
        &self,
        chat: &str,
        source: &str,
        key: &str,
        parent: Option<&str>,
        run: Option<&str>,
    ) -> Result<Projection<'_>> {
        self.worker_projection(chat, source, key, WorkerAccess::Assign(parent), run)?
            .context("missing worker assignment")
    }

    fn worker_projection(
        &self,
        chat: &str,
        source: &str,
        key: &str,
        access: WorkerAccess<'_>,
        run: Option<&str>,
    ) -> Result<Option<Projection<'_>>> {
        ensure!(
            !self.0.closing.load(std::sync::atomic::Ordering::Acquire),
            "tool runtime closed"
        );
        ensure!(
            worker_runtime_id(source, key)? == chat,
            "worker does not own this runtime"
        );
        let legacy = self.0.manager.legacy_worker(chat, run)?;
        let mut profile = identity(source, chat, &legacy);
        let catalog = if source == "child" {
            let previous = self.0.child.as_ref().unwrap_or(&self.0.headless);
            let context = match self.0.receipts.child_context(chat)? {
                Some(enabled) => enabled,
                None => {
                    matches!(access, WorkerAccess::Assign(Some(_)))
                        && legacy.is_none()
                        && self.0.child_context.is_some()
                        && previous.peek(chat)?["exists"] == false
                }
            };
            if context {
                profile["child_context"] = true.into();
                self.0
                    .child_context
                    .as_ref()
                    .context("child context unavailable")?
            } else {
                previous
            }
        } else {
            &self.0.headless
        };
        let inspected = if matches!(access, WorkerAccess::Inspect | WorkerAccess::Pinned(_)) {
            let Some(owner) =
                self.0
                    .receipts
                    .worker_owner(chat, source, key.trim(), access, &profile)?
            else {
                return Ok(None);
            };
            Some(owner)
        } else {
            None
        };
        let mut status = catalog.peek(chat)?;
        ensure!(
            status["rebase_required"] == false
                && status["mutation_enabled"] == false
                && status["overlay_revision"] == 0,
            "stale_catalog_release: unattended worker requires explicit rebase"
        );
        let selected = status["selected_category_id"].as_str().unwrap_or_default();
        let revision = status["mount_revision"].as_u64().unwrap_or_default();
        ensure!(
            matches!(selected, "" | "build" | "explore" | "operate")
                && (selected.is_empty() || revision > 0)
                && revision < i64::MAX as u64,
            "invalid worker mount"
        );
        let owner = if let Some(owner) = inspected {
            owner
        } else {
            self.0
                .receipts
                .worker_owner(chat, source, key.trim(), access, &profile)?
                .context("missing worker assignment")?
        };
        if !matches!(access, WorkerAccess::Assign(Some(_))) && !owner.is_empty() {
            self.worker_parent(&owner)?;
        }
        profile.as_object_mut().unwrap().remove("legacy");
        profile.as_object_mut().unwrap().remove("child_context");
        profile["schema"] = "variant1.astb.worker-surface.v1".into();
        profile["parent_chat_id"] = if owner.is_empty() {
            Value::Null
        } else {
            owner.into()
        };
        profile["catalog_release_id"] = catalog.release_id().into();
        profile["selected_category_id"] = selected.into();
        profile["mount_revision"] = revision.into();
        profile["assignment_state"] = "pinned".into();
        profile["lifecycle_state"] = "active".into();
        Ok(Some(Projection {
            catalog,
            receipt: profile,
            index: status["catalog_index"].take(),
        }))
    }

    pub fn select_worker(
        &self,
        chat_id: &str,
        category_name: &str,
        source: &str,
        key: &str,
    ) -> Result<Value> {
        category(category_name, false)?;
        self.restricted(chat_id, source, key, None, None)?
            .catalog
            .select(chat_id, category_name)
    }

    pub fn prepare_worker(
        &self,
        request: &mut CellRequest,
        category_name: &str,
        source: &str,
        key: &str,
    ) -> Result<Arc<dyn InvokeHandler>> {
        Ok(self
            .prepare_worker_cell(request, category_name, source, key)?
            .handler)
    }

    pub fn prepare_worker_cell(
        &self,
        request: &mut CellRequest,
        category_name: &str,
        source: &str,
        key: &str,
    ) -> Result<super::PreparedCell> {
        category(category_name, true)?;
        ensure!(
            !request.run_id.is_empty()
                && request.run_id.trim() == request.run_id
                && !request.run_id.chars().any(char::is_control),
            "invalid worker run identity"
        );
        let projection =
            self.restricted(&request.chat_id, source, key, None, Some(&request.run_id))?;
        self.prepare_in(request, category_name, projection.catalog, Some(source))
    }
}
