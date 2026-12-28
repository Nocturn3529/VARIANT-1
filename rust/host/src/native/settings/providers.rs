use super::{config, field};
use crate::native::{catalog::Catalog, credentials, model_endpoints};
use serde_json::{json, Value};
use variant1_host::credentials::{subscription, CredentialStore};
use variant1_host::models::{foundry, ChatProfile, DesktopProvider, ModelAccess};

fn selected_name<'a>(cloud: &'a Value, id: &str) -> &'a str {
    if id == foundry::ID {
        return foundry::configured(cloud).map_or("", |(_, model)| model);
    }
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
    storage: bool,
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
    let dormant = endpoint.is_none() && subscription::xai_key_setup(cloud, id);
    let retains_grant = id == "xai" && subscription::xai_has_record(cloud);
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
    let api = ChatProfile::builtin_adapter(id, model).unwrap_or("openai.chat_completions");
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
        status["key_after_disconnect"] = false.into();
        status["policy"] = if dormant {
            "subscription_only"
        } else {
            "api_key_only"
        }
        .into();
        if retains_grant {
            let removable = subscription::xai_disconnect_policy(cloud)
                .filter(|_| storage && !custom && status["stored"] == true);
            status["policy"] = removable.unwrap_or("subscription_only").into();
            status["disconnect_only"] = removable.is_some().into();
            provider["auth_style"] = "oauth".into();
            provider["auth_methods"] = if removable.is_some() {
                json!(["oauth"])
            } else {
                json!([])
            };
            provider["base_url"] = ChatProfile::builtin_base(id).into();
            let detail = if key {
                "Only the separate paid xAI API key is active. Remove the old sign-in locally."
            } else {
                "The old Grok sign-in is inactive. Removing it will not enable a paid API key."
            };
            provider["description"] = detail.into();
            provider["connection"]["detail"] = detail.into();
        }
        result["oauth_by_provider"][id] = status;
    }
    if storage && (can_edit || dormant) && !custom && !retains_grant {
        if let Some(review) = catalog
            .credential_path()
            .and_then(|key| credentials::review::offer(settings, id, key, &view).ok())
        {
            if dormant {
                let detail = "Paid xAI API access is off. Review a new key and select a model separately in each chat.";
                provider["description"] = detail.into();
                provider["connection"]["detail"] = detail.into();
                provider["auth_methods"] = json!(["api_key"]);
            }
            provider["api_key_review"] = review;
        }
    }
    if let Some(connection) = state.connection(id).filter(|_| !dormant && !retains_grant) {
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

fn foundry_row(output: &mut Value, catalog: &Catalog, settings: &Value, storage: bool) {
    let id = foundry::ID;
    let cloud = &settings["cloud"];
    let Ok((base, view)) = credentials::account(settings, id) else {
        return;
    };
    let rows = view["items"].as_array().unwrap();
    let can_edit = storage && !base.is_empty();
    let key = can_edit
        && foundry::bound(cloud, &base)
        && rows.iter().any(|item| {
            item["enabled"] == true && item["status"] == "ready" && item["base_url"] == base
        });
    let configured = key && catalog.snapshot().provider_profile(id).is_some();
    let methods = if can_edit {
        json!(["api_key"])
    } else {
        json!([])
    };
    let detail = if base.is_empty() {
        "Review the HTTPS destination and deployment model."
    } else if !storage {
        "Model credential storage is unavailable."
    } else if !key {
        "Save an API key for this destination."
    } else if !configured {
        "This deployment is unavailable for the current profile."
    } else {
        "Saved for this deployment."
    };
    let row = json!({
        "name":id,"display_name":foundry::NAME,"custom":false,"origin":"builtin",
        "auth_methods":methods,"api_style":"openai.chat_completions","auth_style":"api_key",
        "description":detail,"configured":configured,"api_key_configured":key,
        "credential_count":rows.len(),"credential_strategy":view["strategy"],
        "foundry_setup":foundry::compatible(cloud),"base_url":base,"base_url_editable":true,
        "model":selected_name(cloud,id),"default_model":"","supports_reasoning":false,"supports_vision":false,
        "connection":{"state":if configured {"saved"} else {"unchecked"},"detail":detail,"checked_at":0}
    });
    if output["provider"] == id {
        output["has_key"] = key.into();
    }
    output["providers"].as_array_mut().unwrap().push(row);
    output["credentials_by_provider"][id] = view["items"].clone();
    output["credential_strategy_by_provider"][id] = view["strategy"].clone();
    output["credential_revision_by_provider"][id] = view["revision"].clone();
}

fn subscription_row(output: &mut Value, catalog: &Catalog, cloud: &Value, id: &str, storage: bool) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(u64::MAX, |t| t.as_secs());
    let account = &cloud["oauth"][id];
    let mut status = subscription::status(id, account, now);
    let legacy = subscription::legacy_only(id);
    let unverified = id == subscription::CHATGPT
        && status["stored"] == true
        && !catalog
            .credential_path()
            .and_then(|path| CredentialStore::open(path).ok())
            .is_some_and(|store| subscription::verified_chatgpt(&store, account));
    if unverified {
        for field in [
            "connected",
            "usable",
            "needs_refresh",
            "client_id_set",
            "account_id_present",
        ] {
            status[field] = false.into();
        }
        status["local_removal_only"] = true.into();
        status["scope"] = "".into();
        status["registrations"] = json!([]);
    }
    let ready =
        storage && subscription::editable(cloud, id) && (!legacy || status["stored"] == true);
    let current = catalog.snapshot();
    let configured = ready && status["connected"] == true && current.provider_profile(id).is_some();
    let chosen = if id == subscription::CHATGPT {
        ""
    } else {
        selected_name(cloud, id)
    };
    let default = if subscription::chat_scoped(id) && configured {
        cloud["oauth"][id]["workspace_models"][0]["id"]
            .as_str()
            .unwrap_or_default()
    } else {
        ChatProfile::subscription_default(id).unwrap_or("")
    };
    let model = if chosen.is_empty() { default } else { chosen };
    let detail = if legacy && status["stored"] == true {
        "This older connection is disabled. Disconnect removes it locally only."
    } else if legacy {
        "Sign-in with this client is retired."
    } else if unverified {
        "The saved ChatGPT grant could not be verified. Disconnect removes it locally only."
    } else if !ready {
        "Subscription sign-in is unavailable for this configuration."
    } else if configured {
        "ChatGPT plan usage and available credits may apply. Check for current models."
    } else if status["stored"] == true {
        "Check this account for available models or disconnect to sign in again."
    } else {
        "Continue with ChatGPT to allow access to your plan and available credits."
    };
    let mut row = json!({"name":id,"display_name":ChatProfile::subscription_name(id),
        "custom":false,"origin":"builtin","auth_methods":if ready{json!(["oauth"])}else{json!([])},
        "api_style":status["adapter"],"auth_style":"oauth","configured":configured,
        "description":detail,"api_key_configured":false,"credential_count":0,
        "base_url":ChatProfile::subscription_base(id),"base_url_editable":false,"model":model,
        "default_model":default,
        "connection":{"state":if configured{"saved"}else{"unchecked"},"detail":detail,"checked_at":0}});
    if id == "openai-codex" || subscription::chat_scoped(id) {
        row["supports_reasoning"] = true.into();
        row["supports_vision"] = true.into();
    }
    if let Some(connection) = current.connection(id).filter(|_| !legacy) {
        row["connection"] = connection.clone();
    }
    output["providers"].as_array_mut().unwrap().push(row);
    output["oauth_by_provider"][id] = status;
    output["credential_revision_by_provider"][id] = subscription::revision(cloud, id).into();
}

fn desktop_row(
    output: &mut Value,
    catalog: &Catalog,
    settings: &Value,
    helper: DesktopProvider,
    storage: bool,
) {
    let cloud = &settings["cloud"];
    let id = helper.id();
    let state = catalog.snapshot();
    let local = helper == DesktopProvider::LmStudio;
    let mut enabled = helper.enabled(cloud);
    let mut methods = json!([]);
    let mut count = 0;
    let mut key = false;
    if local {
        if let Ok((base, view)) = credentials::account(settings, id) {
            count = view["items"].as_array().map_or(0, Vec::len);
            if storage && base == helper.base() {
                methods = json!(["api_key"]);
                key = helper.uses_key(cloud) && count > 0 && catalog.desktop_key_ready(settings);
            }
            enabled &= key || !helper.uses_key(cloud) && count == 0;
            output["credentials_by_provider"][id] = view["items"].clone();
            output["credential_strategy_by_provider"][id] = view["strategy"].clone();
            output["credential_revision_by_provider"][id] = view["revision"].clone();
        } else {
            enabled = false;
        }
    }
    let detail = if enabled && local {
        "Verify that the local server is yours before checking its model list."
    } else if enabled {
        "Check the signed-in desktop helper to list available cloud models."
    } else {
        "Review the saved provider configuration before checking the desktop helper."
    };
    let connection = state
        .connection(id)
        .cloned()
        .unwrap_or_else(|| json!({"state":"unchecked","checked_at":0,"detail":detail}));
    let configured = enabled && state.provider_profile(id).is_some();
    let model = selected_name(cloud, id);
    let row = json!({"name":id,"display_name":helper.name(),"custom":false,"origin":"builtin",
        "desktop_check":enabled,"auth_methods":methods,"auth_style":"desktop","api_style":"openai.chat_completions",
        "base_url":helper.base(),"base_url_editable":false,"api_key_configured":key,"credential_count":count,
        "description":detail,"model":if model.is_empty(){helper.default_model()}else{model},
        "default_model":helper.default_model(),"configured":configured,
        "supports_reasoning":!local,"supports_vision":!local,"connection":connection});
    output["providers"].as_array_mut().unwrap().push(row);
}

pub(super) fn snapshot(catalog: &Catalog, main: bool) -> Value {
    let current = || {
        config(
            &catalog.default_route(),
            catalog.local.prewarm(),
            catalog.local.status(),
        )
    };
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
                if provider == foundry::ID
                    || DesktopProvider::named(provider).is_some()
                    || ChatProfile::builtin_base(provider).is_some()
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
                append(&mut output, catalog, settings, id, None, storage);
            }
            foundry_row(&mut output, catalog, settings, storage);
            for helper in DesktopProvider::all() {
                desktop_row(&mut output, catalog, settings, helper, storage);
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
