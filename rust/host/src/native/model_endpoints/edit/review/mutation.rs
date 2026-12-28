use super::{
    super::{fresh_id, retire},
    credentials, field,
    input::{Change, Submission},
    records, Draft, Problem, Review, BAD_FORM, HELD, STALE,
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};

impl Review {
    fn save(&self, settings: &mut Value, mut draft: Draft, fixed: bool) -> Result<String> {
        if settings.get("cloud").is_none() {
            settings["cloud"] = json!({});
        }
        let rows = records(settings)?;
        let index = if draft.explicit {
            let (index, prior) = rows
                .iter()
                .enumerate()
                .find(|(_, row)| row["id"] == draft.row["id"])
                .context(Problem(STALE))?;
            let info = self.describe(settings, prior)?;
            ensure!(
                info["editable"] == true && info["base_url"] == draft.row["base_url"],
                Problem(HELD)
            );
            draft.bind(Some(prior))?;
            Some(index)
        } else {
            ensure!(rows.len() < 64, Problem(HELD));
            let id = fresh_id(&settings["cloud"], field(&draft.row, "id"), &self.reserved)?;
            ensure!(
                !fixed || draft.row["id"] == id,
                Problem("This provider ID is reserved or already used.")
            );
            draft.row["id"] = id.into();
            draft.bind(None)?;
            None
        };
        let id = field(&draft.row, "id").to_owned();
        let model = field(&draft.row, "model");
        let cloud = &mut settings["cloud"];
        if let Some(index) = index {
            let prior = &mut cloud["custom_endpoints"][index];
            ensure!(
                ["name", "model", "context_length", "discover_models"]
                    .iter()
                    .any(|k| draft.row.get(*k).is_some() && prior[*k] != draft.row[*k]),
                Problem(STALE)
            );
            for name in ["name", "model", "context_length", "discover_models"] {
                if let Some(value) = draft.row.get(name) {
                    prior[name] = value.clone();
                }
            }
        } else {
            if cloud.get("custom_endpoints").is_none() {
                cloud["custom_endpoints"] = json!([]);
            }
            cloud["custom_endpoints"]
                .as_array_mut()
                .context(Problem(BAD_FORM))?
                .push(draft.row.clone());
        }
        cloud[format!("{id}_model")] = model.into();
        let context = format!("{id}/{model}");
        let length = &draft.row["context_length"];
        if *length != 0 {
            if cloud.get("context_windows").is_none() {
                cloud["context_windows"] = json!({});
            }
            cloud["context_windows"]
                .as_object_mut()
                .context(Problem(STALE))?
                .insert(context, length.clone());
        } else if let Some(windows) = cloud.get_mut("context_windows") {
            windows
                .as_object_mut()
                .context(Problem(STALE))?
                .remove(&context);
        }
        let saved = records(settings)?
            .iter()
            .find(|row| row["id"] == id)
            .context(Problem(STALE))?;
        ensure!(
            self.describe(settings, saved)?["editable"] == true,
            Problem(STALE)
        );
        Ok(id)
    }

    pub(super) fn apply(&self, settings: &mut Value, change: Submission) -> Result<Value> {
        let mut id = change.id;
        match change.change {
            Change::Draft(draft, fixed) => {
                let activate = draft.activate;
                id = self.save(settings, draft, fixed)?;
                if activate {
                    let saved = records(settings)?
                        .iter()
                        .find(|row| row["id"] == id)
                        .context(Problem(STALE))?;
                    ensure!(
                        self.describe(settings, saved)?["can_activate"] == true,
                        Problem(HELD)
                    );
                    let model = field(saved, "model").to_owned();
                    super::super::choose(settings, &id, &model);
                }
            }
            action => {
                let prior = records(settings)?
                    .iter()
                    .find(|row| row["id"] == id)
                    .context(Problem(STALE))?
                    .clone();
                let item = self.describe(settings, &prior)?;
                ensure!(change.base == item["base_url"], Problem(STALE));
                let key_change = item["can_replace_key"] == true;
                match action {
                    Change::Activate if item["can_activate"] == true => {
                        super::super::choose(settings, &id, field(&prior, "model"));
                    }
                    Change::Remove if item["can_remove"] == true => {
                        retire(settings, &id)?;
                    }
                    Change::Set(secret) if key_change => {
                        let store = self.store.as_ref().context(Problem(STALE))?;
                        credentials::replace_endpoint_key(
                            settings,
                            &id,
                            secret,
                            "Endpoint key",
                            store,
                        )?;
                        ensure!(
                            self.describe(settings, &prior)?["credential_count"] == 1,
                            Problem(STALE)
                        );
                    }
                    Change::Clear if key_change && item["credential_count"] == 1 => {
                        let store = self.store.as_ref().context(Problem(STALE))?;
                        credentials::clear_endpoint_key(settings, &id, store)?;
                        ensure!(
                            self.describe(settings, &prior)?["credential_count"] == 0,
                            Problem(STALE)
                        );
                    }
                    _ => anyhow::bail!(Problem(HELD)),
                }
            }
        }
        Ok(json!({"action":change.action,"id":id,"base_url":change.base}))
    }
}
