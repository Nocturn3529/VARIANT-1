use super::{config, field};
use crate::native::{catalog::Catalog, credentials, model_endpoints};
use serde_json::{json, Value};
use variant1_host::credentials::{subscription, CredentialStore};
use variant1_host::models::{ChatProfile, ModelAccess};

fn selected_name<'a>(cloud: &'a Value, id: &str) -> &'a str {
    let mut name = field(cloud, &format!("{id}_model"));
    if name.is_empty() && field(cloud, "provider") == id {
        name = field(cloud, "model");
    }
    if name.chars().count() > 300
        || name.chars().any(char::is_control)
        || ["fernet:", "dpapi:", "plain:", "bearer "]
            .iter()
            .any(|prefix| name.to_ascii_lowercase().contains(prefix))
    {
        return "";
    }
    name
}

fn append(
    result: &mut Value,
    catalog: &Catalog,
    settings: &Value,
    id: &str,
    endpoint: Option<&Value>,
    personal: bool,
) {
    let cloud = &settings["cloud"];
    let (base, view) = match credentials::account(settings, id) {
        Ok(account) => account,
        Err(_) => return,
    };
    let rows = view["items"].as_array().unwrap();
    let available = !base.is_empty() && ModelAccess::permits_shared_key(cloud, id);
    let can_edit = available && catalog.credential_path().is_some();
    let stored = rows
        .iter()
        .any(|row| row["enabled"] == true && row["status"] == "ready");
    let key = can_edit && stored;
    let state = catalog.snapshot();
    let group = state.provider_profile(id);
    let custom = endpoint.is_some();
    let configured = key
        || group.is_some() && (custom || cloud["provider_options"][id]["synthetic_auth"] == true);
    let display = endpoint
        .map(|value| field(value, "name"))
        .or_else(|| ChatProfile::builtin_name(id))
        .unwrap_or(id);
    let methods = if custom {
        json!(["custom"])
    } else if can_edit {
        json!(["api_key"])
    } else {
        json!([])
    };
    let selected = selected_name(cloud, id);
    let default_model = endpoint.map(|v| field(v, "model")).unwrap_or(selected);
    let model = if selected.is_empty() {
        default_model
    } else {
        selected
    };
    let (reasoning, vision) = ChatProfile::builtin_capabilities(id).unwrap_or((false, false));
    let api = ChatProfile::builtin(id, model)
        .ok()
        .map(|p| p.adapter())
        .unwrap_or("openai.chat_completions");
    let detail = if configured {
        "Check the connection to verify current access."
    } else if !available {
        "This provider or its account type is unavailable."
    } else if !can_edit {
        "Model credential storage is unavailable."
    } else {
        "Add an API key to check this provider."
    };
    let mut provider = json!({
        "name":id,"display_name":display,"custom":custom,"origin":if custom {"custom"} else {"builtin"},
        "auth_methods":methods,"api_style":api,"auth_style":if custom {"optional"} else {"api_key"},
        "description":detail,"configured":configured,"api_key_configured":key,
        "credential_count":rows.len(),"credential_strategy":view["strategy"],
        "base_url":base,"base_url_editable":false,"model":model,"default_model":default_model,
        "supports_reasoning":reasoning,"supports_vision":vision,
        "connection":{"state":if configured {"saved"} else {"unchecked"},"detail":detail,"checked_at":0}
    });
    if id == "xai" {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(u64::MAX, |t| t.as_secs());
        let mut status = subscription::status(id, &cloud["oauth"][id], now);
        if subscription::available(cloud, id) {
            let ready = subscription::permitted(cloud, id)
                && status["connected"] == true
                && group.is_some()
                && catalog.credential_path().is_some();
            provider["auth_style"] = "oauth".into();
            provider["api_style"] = status["adapter"].clone();
            provider["auth_methods"] = json!([]);
            provider["configured"] = ready.into();
            provider["base_url"] = ChatProfile::builtin_base(id).into();
            let detail = if ready {
                "Using the saved xAI subscription."
            } else {
                "The saved xAI subscription is unavailable."
            };
            provider["description"] = detail.into();
            provider["connection"] =
                json!({"state":if ready {"saved"}else{"unchecked"},"detail":detail,"checked_at":0});
        }
        if let Some(allowed) = subscription::personal(cloud).filter(|_| personal && !custom) {
            status["personal_pkce"] = true.into();
            status["auth_flow"] = "pkce".into();
            status["policy"] = allowed.policy.into();
            status["key_after_disconnect"] = allowed.key_after_disconnect.into();
            provider["auth_methods"]
                .as_array_mut()
                .unwrap()
                .push("oauth".into());
            if !configured && status["stored"] == false {
                let detail = "Connect a personal xAI subscription to use this provider.";
                provider["description"] = detail.into();
                provider["connection"]["detail"] = detail.into();
            }
        }
        result["oauth_by_provider"][id] = status;
    }
    if let Some(connection) = state.connection(id) {
        provider["connection"] = connection.clone();
    }
    if result["provider"] == id {
        result["has_key"] = key.into();
    }
    result["providers"].as_array_mut().unwrap().push(provider);
    result["credentials_by_provider"][id] = view["items"].clone();
    result["credential_strategy_by_provider"][id] = view["strategy"].clone();
    result["credential_revision_by_provider"][id] = view["revision"].clone();
}

fn subscription_row(output: &mut Value, catalog: &Catalog, cloud: &Value, id: &str, storage: bool) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(u64::MAX, |t| t.as_secs());
    let ready = storage && subscription::editable(cloud, id);
    let status = subscription::status(id, &cloud["oauth"][id], now);
    let current = catalog.snapshot();
    let configured = ready && status["connected"] == true && current.provider_profile(id).is_some();
    let chosen = selected_name(cloud, id);
    let default = ChatProfile::subscription_default(id).unwrap_or("");
    let model = if chosen.is_empty() { default } else { chosen };
    let detail = if !ready {
        "Subscription sign-in is unavailable for this configuration."
    } else if configured {
        "Check this account to verify current access."
    } else {
        "Sign in to connect this subscription."
    };
    let mut row = json!({"name":id,"display_name":ChatProfile::subscription_name(id),
        "custom":false,"origin":"builtin","auth_methods":if ready{json!(["oauth"])}else{json!([])},
        "api_style":status["adapter"],"auth_style":"oauth","configured":configured,
        "description":detail,"api_key_configured":false,"credential_count":0,
        "base_url":ChatProfile::subscription_base(id),"base_url_editable":false,"model":model,
        "default_model":default,
        "connection":{"state":if configured{"saved"}else{"unchecked"},"detail":detail,"checked_at":0}});
    if id == "openai-codex" {
        row["supports_reasoning"] = true.into();
        row["supports_vision"] = true.into();
    }
    if let Some(connection) = current.connection(id) {
        row["connection"] = connection.clone();
    }
    output["providers"].as_array_mut().unwrap().push(row);
    output["oauth_by_provider"][id] = status;
    output["credential_revision_by_provider"][id] = subscription::revision(cloud, id).into();
}

pub(super) fn snapshot(catalog: &Catalog, main: bool, personal: bool) -> Value {
    let current = || config(&catalog.default_route(), catalog.local.prewarm());
    if !main {
        return current();
    }
    catalog
        .inspect_cloud(|settings| {
            let mut output = current();
            let cloud = &settings["cloud"];
            let custom = model_endpoints::endpoints(settings).unwrap_or_else(|_| json!([]));
            if output["model_ready"] != true && settings["mode"] == "cloud" {
                output["mode"] = "cloud".into();
                let provider = field(cloud, "provider");
                if ChatProfile::builtin_base(provider).is_some()
                    || ChatProfile::subscription_base(provider).is_some()
                    || custom
                        .as_array()
                        .is_some_and(|rows| rows.iter().any(|r| r["id"] == provider))
                {
                    output["provider"] = provider.into();
                    output["cloud_model"] = selected_name(cloud, provider).into();
                }
            }
            let storage = catalog.credential_path().is_some_and(|key| {
                key.symlink_metadata().is_ok_and(|meta| meta.is_file())
                    && CredentialStore::open(key).is_ok()
            });
            for id in ChatProfile::builtin_providers() {
                append(
                    &mut output,
                    catalog,
                    settings,
                    id,
                    None,
                    personal && storage,
                );
            }
            for id in ChatProfile::subscription_providers() {
                subscription_row(&mut output, catalog, cloud, id, storage);
            }
            for row in custom.as_array().into_iter().flatten() {
                append(
                    &mut output,
                    catalog,
                    settings,
                    field(row, "id"),
                    Some(row),
                    false,
                );
            }
            output["custom_endpoints"] = custom;
            Ok(output)
        })
        .unwrap_or_else(|_| current())
}
