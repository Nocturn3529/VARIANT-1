use super::{
    configured_model, first, google, qualification, ChatProfile, Group, ModelAccess, Rule,
};
use crate::credentials::subscription::{CHATGPT, WORKSPACE, WORKSPACE_BASE};
use serde_json::Value;
use std::collections::BTreeMap;

pub(super) fn supported(rules: &[Rule], model: &str, adapter: &str) -> bool {
    let workspace = qualification(rules, WORKSPACE, model, adapter);
    let service = qualification(rules, "opencode-go", model, adapter);
    ![workspace, service].contains(&Some(false))
}

pub(super) fn destination(id: &str) -> Option<&'static str> {
    match id {
        CHATGPT => Some(crate::models::chatgpt::BASE),
        WORKSPACE => Some(WORKSPACE_BASE),
        google::PROVIDER => Some(google::BASE),
        _ => None,
    }
}

pub(super) fn selected<'a>(
    cloud: &'a Value,
    id: &str,
    discovered: &BTreeMap<String, Vec<Value>>,
) -> Option<(Vec<&'a Value>, bool)> {
    let account = &cloud["oauth"][id];
    if id == CHATGPT && !crate::models::chatgpt::valid_listing(&account["workspace_models"]) {
        return None;
    }
    let saved = account["workspace_models"].as_array()?;
    if account
        .get("listing_unavailable")
        .is_some_and(|v| v != false)
    {
        return None;
    }
    let options = &cloud["provider_options"][id];
    let checked = discovered
        .get(id)
        .filter(|_| options["discover_models"] != false);
    let allowed = options["models"].as_array();
    let mut rows = Vec::new();
    for row in saved.iter().take(super::MAX_MODELS) {
        let Some(model) = row["id"].as_str() else {
            continue;
        };
        if checked.is_some_and(|verified| !verified.contains(row)) {
            continue;
        }
        if id == google::PROVIDER {
            if !google::permitted(cloud, row, model) {
                continue;
            }
        } else if allowed
            .is_some_and(|rows| !rows.iter().any(|item| item == model || item["id"] == model))
        {
            continue;
        }
        rows.push(row);
    }
    Some((rows, checked.is_some()))
}

pub(super) fn group(
    settings: &Value,
    rules: &[Rule],
    access: Option<&ModelAccess>,
    discovered: &BTreeMap<String, Vec<Value>>,
    id: &str,
    base: &str,
) -> Group {
    let mut group = Group::default();
    let cloud = &settings["cloud"];
    let Some(grant) = access
        .and_then(|auth| auth.grant(settings, id, base, true))
        .filter(|g| g.principal.is_some())
    else {
        return group;
    };
    let Some((rows, live)) = selected(cloud, id, discovered) else {
        return group;
    };
    for row in rows {
        let Some(model) = row["id"].as_str() else {
            continue;
        };
        let Ok(mut profile) = ChatProfile::subscription(id, model) else {
            continue;
        };
        profile.grant = Some(grant.clone());
        if id == CHATGPT {
            profile.plan_summaries = row["supports_reasoning_summaries"] == true;
        }
        if matches!(id, CHATGPT | WORKSPACE) {
            profile.workspace_reasoning =
                crate::models::efforts::Workspace::from_row(row).map(Into::into);
        }
        group.add(cloud, rules, id, profile, row, live.then_some(row));
    }
    if id != CHATGPT {
        if let Some(model) = configured_model(cloud, id) {
            first(&mut group.rows, model);
        }
    }
    group
}
