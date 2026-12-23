use super::{qualification, Rule, MAX_MODELS};
use crate::credentials::subscription::google::model as valid_model;
pub(super) use crate::credentials::subscription::google::{BASE, PROVIDER};
use serde_json::Value;

const LEGACY: &str = "google-antigravity";
const ADAPTER: &str = "google_ai.generate_content";

pub(super) fn supported(rules: &[Rule], model: &str, adapter: &str) -> bool {
    adapter == ADAPTER
        && valid_model(model)
        && [PROVIDER, LEGACY].into_iter().all(|provider| {
            [ADAPTER, "gemini.generate_content"]
                .into_iter()
                .all(|wire| qualification(rules, provider, model, wire) != Some(false))
        })
}

fn allowed(options: &Value, model: &str) -> bool {
    if options.is_null() {
        return true;
    }
    if !options.is_object() || options.get("enabled").is_some_and(|v| v != true) {
        return false;
    }
    let Some(list) = options.get("models") else {
        return true;
    };
    let Some(items) = list.as_array().filter(|rows| rows.len() <= MAX_MODELS) else {
        return false;
    };
    let mut included = false;
    for item in items
        .iter()
        .filter(|item| *item == model || item["id"] == model)
    {
        if item.get("enabled").is_some_and(|value| value != true)
            || item.get("selectable").is_some_and(|value| value != true)
            || item.get("disabled").is_some_and(|value| value != false)
        {
            return false;
        }
        included = true;
    }
    included
}

pub(super) fn permitted(cloud: &Value, row: &Value, model: &str) -> bool {
    row.as_object().is_some_and(|fields| fields.len() == 1)
        && valid_model(model)
        && [PROVIDER, LEGACY]
            .into_iter()
            .all(|provider| allowed(&cloud["provider_options"][provider], model))
}
