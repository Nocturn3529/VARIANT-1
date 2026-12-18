use super::{Action, Draft, queued::Queued};
use crate::local_models::{Inventory, hex, path, text};
use serde_json::{Number, Value, json};
use std::collections::HashSet;

fn id(s: &str) -> bool {
    text(s, 240) && s.trim() == s
}

pub(super) fn optional<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    match v.get(key) {
        None => Some(""),
        Some(v) => v.as_str(),
    }
}

pub(crate) struct Recipe {
    pub id: String,
    pub name: String,
    pub runtime: String,
    pub model: String,
    pub local: bool,
    pub available: bool,
    pub automatic: bool,
    pub blocked: bool,
    version: Option<Number>,
}

impl Recipe {
    fn parse(row: &Value, files: &HashSet<&str>) -> Option<Self> {
        let key = row["id"].as_str()?;
        let label = row["name"].as_str()?;
        let runtime = row["runtime_id"].as_str()?;
        if !id(key) || !text(label, 512) || !text(runtime, 64) {
            return None;
        }
        let file = optional(row, "model_path")?;
        let local = runtime == "llamacpp"
            && optional(row, "node_id")?.is_empty()
            && optional(row, "remote_recipe_id")?.is_empty()
            && path(file);
        let model = if local { file } else { "" };
        Some(Self {
            id: key.into(),
            name: label.into(),
            runtime: runtime.into(),
            model: model.into(),
            local,
            available: local && files.contains(model),
            automatic: row["autostart"] != false,
            blocked: row.get("crash_loop").is_some_and(|v| v["blocked"] != false),
            version: row["updated_at"]
                .as_number()
                .filter(|n| n.as_f64().is_some_and(|v| v.is_finite() && v > 0.))
                .cloned(),
        })
    }
}

pub(crate) struct Book {
    pub rows: Vec<Recipe>,
    pub active: Option<usize>,
    pub starting: Option<usize>,
    pub job: String,
    pub pid: Option<u64>,
    pub guarded: bool,
    pub busy: bool,
    pub failed: bool,
    pub(super) queued: Option<Box<Queued>>,
    instance: String,
}

impl Book {
    pub fn parse(
        page: &Value,
        inventory: &Inventory,
        queued_read: Option<std::time::Instant>,
    ) -> Option<Self> {
        let active = page["active_recipe_id"].as_str()?;
        let starting = page["launching_recipe_id"].as_str()?;
        let job = page["launch_job_id"].as_str()?;
        let engine = &page["process"];
        let ready = engine["ready"].as_bool()?;
        let instance = optional(engine, "instance_id")?;
        let pid = engine["pid"].as_u64().filter(|v| *v > 0);
        let mut guarded = page["guarded_controls"] == true
            && engine["recipe_id"] == active
            && engine["launching_recipe_id"] == starting
            && (starting.is_empty() && job.is_empty() || id(starting) && id(job));
        let files = inventory
            .models
            .iter()
            .filter(|m| m.verified())
            .map(|m| m.path.as_str())
            .collect();
        let mut ids = HashSet::new();
        let mut rows = Vec::new();
        let items = page["items"].as_array()?;
        if items.len() > 8192 {
            return None;
        }
        for row in items {
            let Some(recipe) = Recipe::parse(row, &files) else {
                guarded = false;
                continue;
            };
            if !ids.insert(recipe.id.clone()) {
                guarded = false;
                continue;
            }
            rows.push(recipe);
        }
        let active_index = rows.iter().position(|r| r.id == active);
        let pending_index = rows.iter().position(|r| r.id == starting);
        if active.is_empty() {
            guarded &= !ready && instance.is_empty() && engine["pid"].is_null();
        } else {
            guarded &= active_index.is_some_and(|i| {
                rows[i].local
                    && engine["model"] == rows[i].model
                    && engine["runtime_id"] == "llamacpp"
            }) && ready
                && pid.is_some()
                && hex(instance, 64)
                && inventory.ready
                && inventory.instance == instance
                && engine["model"] == inventory.current;
        }
        let busy = inventory.switching
            || [page, engine]
                .iter()
                .any(|v| v.get("busy").is_some_and(|busy| busy != false));
        let queued = if guarded
            && active.is_empty()
            && !busy
            && let (Some(issued), Some(i)) = (queued_read, pending_index)
        {
            Queued::parse(page, &items[i], &rows[i], issued).map(Box::new)
        } else {
            None
        };
        guarded &= page.get("queued_python_launch").is_none()
            && (starting.is_empty() || pending_index.is_some_and(|i| rows[i].local));
        Some(Self {
            rows,
            queued,
            active: active_index,
            starting: pending_index,
            job: job.into(),
            pid,
            instance: instance.into(),
            guarded,
            busy,
            failed: engine["last_error"].as_str().is_some_and(|s| !s.is_empty()),
        })
    }

    pub fn can_edit(&self, index: Option<usize>) -> bool {
        self.guarded
            && !self.busy
            && self.job.is_empty()
            && index.is_none_or(|i| {
                self.active != Some(i)
                    && self
                        .rows
                        .get(i)
                        .is_some_and(|r| r.local && r.version.is_some() && !r.automatic)
            })
    }

    pub fn allowed(&self, inventory: &Inventory, action: Action) -> bool {
        if !self.guarded {
            return false;
        }
        if action == Action::Cancel {
            return !self.job.is_empty() && self.starting.is_some();
        }
        if !self.job.is_empty() || self.busy {
            return false;
        }
        match action {
            Action::Save(i) => self.can_edit(i),
            Action::Remove(i) => self.can_edit(Some(i)),
            Action::Stop(i) => self.active == Some(i) && !inventory.read_only,
            Action::Launch(i) | Action::Restart(i) => {
                let Some(row) = self.rows.get(i) else {
                    return false;
                };
                let state = if matches!(action, Action::Launch(_)) {
                    self.active.is_none() && !inventory.ready
                } else {
                    self.active == Some(i)
                };
                state
                    && row.local
                    && !row.blocked
                    && !row.automatic
                    && !inventory.read_only
                    && row.version.is_some()
                    && row.available
            }
            Action::Cancel | Action::CancelQueued => false,
        }
    }

    pub fn command(
        &self,
        inventory: &Inventory,
        action: Action,
        draft: Option<&Draft>,
    ) -> Option<Value> {
        if !self.allowed(inventory, action) {
            return None;
        }
        let mut cmd = json!({"type":action.command()});
        if let Some(i) = action.row() {
            let row = self.rows.get(i)?;
            if !matches!(action, Action::Save(_)) {
                cmd["id"] = json!(row.id);
            }
            if !matches!(action, Action::Stop(_)) {
                cmd["expected_updated_at"] = json!(row.version.as_ref()?);
            }
        }
        match action {
            Action::Save(index) => {
                let edit = draft.filter(|d| d.index == index && d.valid(inventory))?;
                let model = &inventory.models[edit.model?];
                let mut recipe = json!({"name":edit.name.trim(),"model_path":model.path,
                    "mmproj_path":model.projector,"runtime_id":"llamacpp","autostart":false});
                if let Some(i) = index {
                    recipe["id"] = json!(self.rows[i].id);
                }
                cmd["recipe"] = recipe;
            }
            Action::Stop(_) | Action::Restart(_) => cmd["expected_instance"] = json!(self.instance),
            Action::Cancel => cmd["job_id"] = json!(self.job),
            Action::CancelQueued => return None,
            Action::Launch(_) | Action::Remove(_) => {}
        }
        Some(cmd)
    }
}
