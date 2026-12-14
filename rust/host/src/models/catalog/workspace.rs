use super::{configured_model, first, qualification, ChatProfile, Group, ModelAccess, Rule};
use crate::credentials::subscription::{WORKSPACE, WORKSPACE_BASE};
use serde_json::Value;
use std::collections::BTreeMap;

pub(super) fn supported(rules: &[Rule], model: &str, adapter: &str) -> bool {
    let workspace = qualification(rules, WORKSPACE, model, adapter);
    let service = qualification(rules, "opencode-go", model, adapter);
    ![workspace, service].contains(&Some(false))
}

pub(super) fn group(
    settings: &Value,
    rules: &[Rule],
    access: Option<&ModelAccess>,
    discovered: &BTreeMap<String, Vec<Value>>,
) -> Group {
    let mut group = Group::default();
    let cloud = &settings["cloud"];
    let Some(grant) = access
        .and_then(|auth| auth.grant(settings, WORKSPACE, WORKSPACE_BASE, true))
        .filter(|g| g.principal.is_some())
    else {
        return group;
    };
    let account = &cloud["oauth"][WORKSPACE];
    let Some(saved) = account["workspace_models"].as_array() else {
        return group;
    };
    if account
        .get("listing_unavailable")
        .is_some_and(|v| v != false)
    {
        return group;
    }
    let options = &cloud["provider_options"][WORKSPACE];
    let checked = discovered
        .get(WORKSPACE)
        .filter(|_| options["discover_models"] != false);
    let list = saved;
    let allowed = options["models"].as_array();
    for row in list.iter().take(super::MAX_MODELS) {
        let Some(model) = row["id"].as_str() else {
            continue;
        };
        if checked.is_some_and(|verified| !verified.contains(row)) {
            continue;
        }
        if allowed.is_some_and(|rows| !rows.iter().any(|item| item == model || item["id"] == model))
        {
            continue;
        }
        let Ok(mut profile) = ChatProfile::subscription(WORKSPACE, model) else {
            continue;
        };
        profile.grant = Some(grant.clone());
        profile.workspace_reasoning =
            crate::models::efforts::Workspace::from_row(row).map(Into::into);
        group.add(cloud, rules, WORKSPACE, profile, row, checked.map(|_| row));
    }
    if let Some(model) = configured_model(cloud, WORKSPACE) {
        first(&mut group.rows, model);
    }
    group
}
