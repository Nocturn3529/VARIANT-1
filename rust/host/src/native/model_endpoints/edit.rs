use super::{
    credentials, field, form, Catalog, Draft, Problem, BAD_FORM, NEW_ENDPOINT, NO_CREDENTIALS,
    UNKNOWN,
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::Path;
use variant1_host::credentials::CredentialStore;
use variant1_host::models::{ChatProfile, ModelAccess, ModelCatalog};

const SECTIONS: [&str; 7] = [
    "credential_pools",
    "keys",
    "credential_revisions",
    "pool_strategies",
    "pool_cursors",
    "provider_options",
    "oauth",
];
const RETIRED: &str = "retired_custom_endpoint_ids";
const UNAVAILABLE: &str = "The selected endpoint or model is unavailable. Verify its credentials and model qualification.";

fn retired(cloud: &Value, id: &str) -> bool {
    cloud[RETIRED]
        .get(ModelCatalog::endpoint_fingerprint(id))
        .is_some()
}

fn records(settings: &Value) -> Result<&[Value]> {
    let cloud = &settings["cloud"];
    let Some(rows) = cloud.get("custom_endpoints") else {
        return Ok(&[]);
    };
    let records = rows.as_array().context("invalid endpoint registry")?;
    ensure!(records.len() <= 64, "invalid endpoint registry");
    let mut seen = HashSet::new();
    for row in records {
        let id = field(row, "id");
        ensure!(
            form::id(id) && row["id"] == id && !retired(cloud, id) && seen.insert(id),
            "invalid endpoint registry"
        );
    }
    Ok(records)
}

fn fresh_id(cloud: &Value, stem: &str, reserved: &[String]) -> Result<String> {
    let mut used = reserved.iter().map(String::as_str).collect::<HashSet<_>>();
    for section in SECTIONS {
        if let Some(map) = cloud.get(section) {
            used.extend(
                map.as_object()
                    .context("invalid cloud configuration")?
                    .keys()
                    .map(String::as_str),
            );
        }
    }
    used.insert(field(cloud, "provider"));
    for key in cloud.as_object().context("invalid cloud settings")?.keys() {
        if let Some(id) = key.strip_suffix("_model") {
            used.insert(id);
        }
    }
    for row in cloud["custom_endpoints"].as_array().into_iter().flatten() {
        used.insert(field(row, "id"));
    }
    for id in cloud["fallback_chain"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        used.insert(id);
    }
    for key in cloud["context_windows"]
        .as_object()
        .into_iter()
        .flat_map(|v| v.keys())
    {
        used.insert(key.split('/').next().unwrap_or(key));
    }
    for n in 1u32.. {
        let suffix = if n == 1 {
            String::new()
        } else {
            format!("-{n}")
        };
        let id = format!(
            "{}{suffix}",
            stem[..stem.len().min(80 - suffix.len())].trim_end_matches('-')
        );
        if !used.contains(id.as_str()) && !retired(cloud, &id) {
            return Ok(id);
        }
    }
    anyhow::bail!("no available endpoint identity")
}

fn clear_context(cloud: &mut Value, id: &str) -> Result<()> {
    if let Some(values) = cloud.get_mut("context_windows") {
        let prefix = format!("{id}/");
        values
            .as_object_mut()
            .context("invalid context settings")?
            .retain(|key, _| !key.starts_with(&prefix));
    }
    Ok(())
}

fn public(settings: &Value, row: &Value) -> Result<Value> {
    let id = field(row, "id");
    let (destination, count) = credentials::endpoint_status(settings, id)?;
    let name = field(row, "name");
    let model = field(row, "model");
    ensure!(
        [name, model]
            .iter()
            .all(|v| !v.chars().any(char::is_control))
            && name.chars().count() <= 120
            && !model.is_empty()
            && model.chars().count() <= 300,
        "invalid endpoint details"
    );
    Ok(json!({
        "id":id, "name":if name.is_empty(){id}else{name}, "base_url":destination,
        "model":model,"models":form::models(&row["models"], "")?,
        "context_length":form::context(&row["context_length"])?,
        "discover_models":row["discover_models"] != false,
        "is_current":settings["mode"]=="cloud" && settings["cloud"]["provider"]==id,
        "has_api_key":count!=0, "credential_count":count
    }))
}

pub(super) fn list(settings: &Value) -> Result<Value> {
    let items = records(settings)?
        .iter()
        .filter_map(|row| public(settings, row).ok())
        .collect();
    Ok(Value::Array(items))
}

pub(super) fn validate(settings: &Value, draft: &mut Draft) -> Result<ChatProfile> {
    let previous = if draft.explicit {
        Some(
            records(settings)?
                .iter()
                .find(|row| row["id"] == draft.row["id"])
                .context(Problem(UNKNOWN))?,
        )
    } else {
        None
    };
    let profile = draft.bind(previous)?;
    if draft.explicit {
        ensure!(
            credentials::endpoint_status(settings, field(&draft.row, "id"))?.0
                == profile.base_url(),
            Problem(NEW_ENDPOINT)
        );
    }
    let mut candidate = draft.row.clone();
    if field(&candidate, "model").is_empty() {
        candidate["model"] = "validation".into();
    }
    let temp = json!({"cloud":{"custom_endpoints":[candidate]}});
    credentials::endpoint_status(&temp, field(&draft.row, "id")).map_err(|_| Problem(BAD_FORM))?;
    Ok(profile)
}

fn choose(settings: &mut Value, id: &str, model: &str) {
    settings["mode"] = "cloud".into();
    settings["cloud"]["provider"] = id.into();
    settings["cloud"][format!("{id}_model")] = model.into();
}

fn verify(endpoint: &Value, models: &ModelCatalog) -> Result<()> {
    if endpoint["is_current"] == true {
        ensure!(
            models.default["provider"] == endpoint["id"]
                && models.default["model"] == endpoint["model"],
            Problem(UNAVAILABLE)
        );
    }
    Ok(())
}

fn bound(settings: &Value, row: &Value, selector: Option<&Path>) -> Result<Value> {
    let endpoint = public(settings, row)?;
    if endpoint["has_api_key"] == true {
        ModelAccess::verify_custom_key(
            settings,
            selector.context(Problem(NO_CREDENTIALS))?,
            field(&endpoint, "id"),
            field(&endpoint, "base_url"),
        )
        .map_err(|_| Problem(NO_CREDENTIALS))?;
    }
    Ok(endpoint)
}

pub(super) fn activate(catalog: &Catalog, id: &str) -> Result<Value> {
    catalog.update_cloud_checked(
        |settings| {
            let row = records(settings)?
                .iter()
                .find(|row| row["id"] == id)
                .context(Problem(UNKNOWN))?
                .clone();
            choose(settings, id, field(&row, "model"));
            bound(settings, &row, catalog.credential_path())
        },
        verify,
    )
}

fn stage(
    settings: &mut Value,
    draft: &mut Draft,
    reserved: &[String],
    selector: Option<&Path>,
) -> Result<Value> {
    if settings.get("cloud").is_none() {
        settings["cloud"] = json!({});
    }
    let cloud = &settings["cloud"];
    let rows = records(settings)?;
    let index = if draft.explicit {
        Some(
            rows.iter()
                .position(|row| row["id"] == draft.row["id"])
                .context(Problem(UNKNOWN))?,
        )
    } else {
        ensure!(rows.len() < 64, Problem("The custom endpoint limit is 64."));
        let id = fresh_id(cloud, field(&draft.row, "id"), reserved)?;
        draft.row["id"] = id.into();
        None
    };
    let profile = draft.bind(index.map(|i| &rows[i]))?;
    let id = field(&draft.row, "id").to_owned();
    let model = field(&draft.row, "model");
    let cloud = &mut settings["cloud"];
    if let Some(i) = index {
        cloud["custom_endpoints"][i]
            .as_object_mut()
            .context("invalid endpoint")?
            .extend(draft.row.as_object().context("invalid draft")?.clone());
    } else {
        if cloud.get("custom_endpoints").is_none() {
            cloud["custom_endpoints"] = json!([]);
        }
        cloud["custom_endpoints"]
            .as_array_mut()
            .context("invalid endpoints")?
            .push(draft.row.clone());
    }
    cloud[format!("{id}_model")] = model.into();
    clear_context(cloud, &id)?;
    if draft.row["context_length"] != 0 {
        cloud["context_windows"][format!("{id}/{model}")] = draft.row["context_length"].clone();
    }
    if draft.activate {
        choose(settings, &id, model);
    }
    if let Some(key) = draft.key.take() {
        let path = selector.context(Problem(NO_CREDENTIALS))?;
        let store = CredentialStore::open(path)?;
        credentials::replace_endpoint_key(settings, &id, key, &draft.label, &store)?;
    }
    let endpoint = bound(settings, &draft.row, selector)?;
    ensure!(
        endpoint["base_url"] == profile.base_url(),
        Problem(BAD_FORM)
    );
    ensure!(
        profile.is_loopback() || selector.is_some() && endpoint["has_api_key"] == true,
        Problem(NO_CREDENTIALS)
    );
    Ok(endpoint)
}

pub(super) fn save(catalog: &Catalog, mut draft: Draft, reserved: &[String]) -> Result<Value> {
    catalog.update_cloud_checked(
        |settings| stage(settings, &mut draft, reserved, catalog.credential_path()),
        verify,
    )
}

pub(super) fn remove(catalog: &Catalog, id: &str) -> Result<Value> {
    let present = catalog.inspect_cloud(|s| Ok(records(s)?.iter().any(|row| row["id"] == id)))?;
    if !present {
        return Ok(json!({"id":id, "removed":false, "fallback_mode":""}));
    }
    catalog.update_cloud(|settings| {
        let index = records(settings)?
            .iter()
            .position(|row| row["id"] == id)
            .context(Problem(UNKNOWN))?;
        let selected = settings["cloud"]["provider"] == id;
        let active = settings["mode"] == "cloud" && selected;
        let cloud = &mut settings["cloud"];
        cloud["custom_endpoints"]
            .as_array_mut()
            .context("invalid endpoints")?
            .remove(index);
        cloud
            .as_object_mut()
            .context("invalid cloud settings")?
            .remove(&format!("{id}_model"));
        clear_context(cloud, id)?;
        for section in SECTIONS {
            if let Some(entries) = cloud.get_mut(section) {
                entries
                    .as_object_mut()
                    .context("invalid provider registry")?
                    .remove(id);
            }
        }
        if let Some(chain) = cloud.get_mut("fallback_chain") {
            chain
                .as_array_mut()
                .context("invalid fallback chain")?
                .retain(|v| v != id);
        }
        if cloud.get(RETIRED).is_none() {
            cloud[RETIRED] = json!({});
        }
        cloud[RETIRED]
            .as_object_mut()
            .context("invalid retirement registry")?
            .insert(ModelCatalog::endpoint_fingerprint(id), true.into());
        if selected {
            cloud["provider"] = "anthropic".into();
            cloud["model"] = field(cloud, "anthropic_model").into();
            settings["mode"] = "local".into();
        }
        Ok(json!({"id":id,"removed":true,"fallback_mode":if active{"local"}else{""}}))
    })
}
