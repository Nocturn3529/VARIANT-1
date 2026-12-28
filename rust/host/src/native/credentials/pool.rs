use super::{field, provider, Change, Request, INVALID};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::time::{SystemTime, UNIX_EPOCH};
use variant1_host::{
    credentials::{CredentialPools, CredentialStore},
    models::{foundry, ChatProfile, DesktopProvider},
};

const LEGACY: &str = "legacy-primary";

fn revision(cloud: &Value, name: &str) -> Result<u64> {
    match cloud["credential_revisions"].get(name) {
        Some(v) => v.as_u64().context(INVALID),
        None => Ok(0),
    }
}

fn metadata(row: &Value, target: Option<&str>, now: u64) -> Result<Value> {
    let id = field(row, "id");
    ensure!(provider::id(id), INVALID);
    let label = field(row, "label");
    let label = if label.is_empty()
        || label.chars().any(char::is_control)
        || ["fernet:", "dpapi:", "plain:", "bearer "]
            .iter()
            .any(|s| label.to_lowercase().contains(s))
        || (!field(row, "secret").is_empty() && label.contains(field(row, "secret")))
    {
        "Credential"
    } else {
        label
    };
    let enabled = row.get("enabled").is_none_or(|value| value == true);
    let validity = CredentialPools::validity(row);
    let (expires, cooldown) = validity.as_ref().copied().unwrap_or_default();
    let status = match field(row, "status") {
        _ if validity.is_err() || row.get("enabled").is_some_and(|flag| !flag.is_boolean()) => {
            "invalid"
        }
        _ if expires.is_some_and(|deadline| now >= deadline) => "expired",
        _ if cooldown > now => "cooldown",
        "disabled" | "expired" | "invalid" | "failed" => field(row, "status"),
        _ => "ready",
    };
    let base = target
        .filter(|base| *base == field(row, "base_url").trim_end_matches('/'))
        .unwrap_or_default();
    let mut item = json!({"id":id,"label":label.chars().take(80).collect::<String>(),
        "base_url":base,"priority":row["priority"].as_i64().unwrap_or_default(),
        "enabled":enabled,"source":if row["source"]=="legacy" {"legacy"} else {"pool"},
        "status":status,
        "cooldown_until":if status=="cooldown" {cooldown} else {0},"failures":row["failures"].as_u64().unwrap_or_default(),"last_error":""});
    if let Some(nickname) = super::review::local_label(&row["local_label"]) {
        item["local_label"] = nickname.into();
    } else if let Some(label) = row["reviewed_nickname"]
        .as_str()
        .filter(|s| super::review::valid_nickname(s))
    {
        item["reviewed_nickname"] = label.into();
    }
    Ok(item)
}

fn legacy(token: Value) -> Value {
    json!({"id":LEGACY,"label":"Primary","secret":token,"priority":-1000,"enabled":true,"status":"ready","failures":0,"cooldown_until":0})
}

pub(super) fn snapshot(settings: &Value, name: &str, request: &str) -> Result<Value> {
    provider::known(settings, name)?;
    let cloud = &settings["cloud"];
    let target = provider::target(settings, name).ok();
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let mut items = Vec::new();
    if let Some(rows) = cloud["credential_pools"].get(name) {
        for row in rows.as_array().context(INVALID)? {
            if !field(row, "secret").is_empty() {
                items.push(metadata(row, target.as_deref(), now)?);
            }
        }
    }
    if !field(&cloud["keys"], name).is_empty() && !items.iter().any(|v| v["id"] == LEGACY) {
        let mut item = metadata(&legacy(Value::Null), None, now)?;
        item["source"] = "legacy".into();
        items.push(item);
    }
    if name == "opencode-go" {
        for item in &mut items {
            if item["base_url"] == "" {
                item["status"] = "invalid".into();
            }
        }
    }
    let strategy = if cloud["pool_strategies"][name] == "round_robin" {
        "round_robin"
    } else {
        "priority"
    };
    Ok(
        json!({"type":"cloud:credential:items","request_id":request,"provider":name,"items":items,"strategy":strategy,"revision":revision(cloud,name)?}),
    )
}

fn new_id() -> Result<String> {
    let mut bytes = [0u8; 6];
    getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!(INVALID))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn remove(cloud: &mut Value, section: &str, key: &str) -> Option<Value> {
    cloud.get_mut(section)?.as_object_mut()?.remove(key)
}

fn record<'a>(cloud: &'a mut Value, name: &str, id: &str) -> Result<&'a mut Value> {
    let missing = !cloud["credential_pools"][name]
        .as_array()
        .is_some_and(|rows| rows.iter().any(|row| row["id"] == id));
    if missing && id == LEGACY && !field(&cloud["keys"], name).is_empty() {
        let secret = remove(cloud, "keys", name).context(INVALID)?;
        if cloud["credential_pools"][name].is_null() {
            cloud["credential_pools"][name] = json!([]);
        }
        cloud["credential_pools"][name]
            .as_array_mut()
            .context(INVALID)?
            .push(legacy(secret));
    }
    cloud["credential_pools"][name]
        .as_array_mut()
        .context(INVALID)?
        .iter_mut()
        .find(|row| row["id"] == id && !field(row, "secret").is_empty())
        .context(INVALID)
}

pub(super) fn edit(
    settings: &mut Value,
    request: &Request,
    change: &Change,
    store: &CredentialStore,
) -> Result<(Value, Value)> {
    let name = request.provider.as_str();
    let custom = provider::known(settings, name)?.is_some();
    let target = if matches!(change, Change::Save { .. } | Change::Enable(_, true)) {
        Some(provider::target(settings, name)?)
    } else {
        None
    };
    let mut ack = request.reply("accepted");
    if settings.get("cloud").is_none() {
        settings["cloud"] = json!({});
    }
    let cloud = &mut settings["cloud"];
    ensure!(cloud.is_object(), INVALID);
    for key in [
        "credential_pools",
        "keys",
        "pool_strategies",
        "credential_revisions",
        "pool_cursors",
    ] {
        ensure!(cloud.get(key).is_none_or(Value::is_object), INVALID);
    }
    let before = revision(cloud, name)?;
    ensure!(request.expected.is_none_or(|r| r == before), INVALID);
    if name == DesktopProvider::LmStudio.id() || name == foundry::ID {
        ensure!(
            request.expected == Some(before) && !request.request.trim().is_empty(),
            INVALID
        );
    }
    let mut changed = true;
    match change {
        Change::Save {
            secret,
            label,
            local_label,
            priority,
            base,
            replace,
        } => {
            let destination = target.as_deref().context(INVALID)?;
            ensure!(base.as_deref().is_none_or(|s| s == destination), INVALID);
            if name == "opencode-go" && destination.starts_with("https://") {
                ensure!(base.as_deref() == Some(destination), INVALID);
                let options = &cloud["provider_options"][name];
                if field(options, "base_url").trim_end_matches('/') == provider::OLD_GO {
                    ensure!(*replace && request.expected == Some(before), INVALID);
                    cloud["provider_options"][name]["base_url"] = destination.into();
                }
            }
            if name == foundry::ID && !replace {
                ensure!(foundry::bound(cloud, destination), INVALID);
            }
            if name == DesktopProvider::LmStudio.id() || name == foundry::ID {
                ensure!(
                    base.as_deref() == Some(destination)
                        && secret.len() <= 16 * 1024
                        && secret.bytes().all(|b| b.is_ascii_graphic() && b != b','),
                    INVALID
                );
            }
            if let Some(fixed) = ChatProfile::builtin_base(name) {
                ensure!(fixed == destination || base.is_some(), INVALID);
            }
            let token = store.seal(secret)?;
            if *replace || cloud["credential_pools"][name].is_null() {
                cloud["credential_pools"][name] = json!([]);
            }
            if *replace {
                remove(cloud, "keys", name);
            }
            let rows = cloud["credential_pools"][name]
                .as_array_mut()
                .context(INVALID)?;
            let label = if *replace {
                provider::label(name)
            } else if label.is_empty() {
                format!("Credential {}", rows.len() + 1)
            } else {
                label.clone()
            };
            let priority = match priority {
                Some(v) => *v,
                None => rows
                    .iter()
                    .filter_map(|v| v["priority"].as_i64())
                    .max()
                    .unwrap_or(-1)
                    .max(-1)
                    .checked_add(1)
                    .context(INVALID)?,
            };
            let mut row = json!({"id":new_id()?,"label":label,"base_url":destination,"priority":priority,"enabled":true,"status":"ready","failures":0,"cooldown_until":0});
            if let Some(nickname) = local_label {
                let value = Value::String(nickname.clone());
                let slot = if super::review::local_label(&value).is_some() {
                    "local_label"
                } else {
                    "reviewed_nickname"
                };
                row[slot] = value;
            }
            if !*replace {
                ack["credential"] = row.clone();
            }
            row["secret"] = token.encoded().into();
            rows.push(row);
        }
        Change::Clear => {
            let legacy = remove(cloud, "keys", name);
            let old = remove(cloud, "credential_pools", name);
            changed = legacy.is_some()
                || old
                    .as_ref()
                    .and_then(Value::as_array)
                    .is_some_and(|rows| !rows.is_empty());
            if custom && (changed || old.is_some()) {
                cloud["credential_pools"][name] = json!([]);
            }
        }
        Change::Remove(id) => {
            record(cloud, name, id)?;
            let rows = cloud["credential_pools"][name]
                .as_array_mut()
                .context(INVALID)?;
            rows.retain(|row| row["id"] != *id);
            if id == LEGACY {
                remove(cloud, "keys", name);
            }
            ack["credential_id"] = id.clone().into();
        }
        Change::Enable(id, enabled) => {
            if *enabled && name == foundry::ID {
                ensure!(
                    foundry::bound(cloud, target.as_deref().context(INVALID)?),
                    INVALID
                );
            }
            let row = record(cloud, name, id)?;
            if *enabled {
                let trusted = target.as_deref().context(INVALID)?;
                let base = field(row, "base_url").trim_end_matches('/');
                ensure!(
                    base == trusted
                        || base.is_empty() && ChatProfile::builtin_base(name) == Some(trusted),
                    INVALID
                );
            }
            row["enabled"] = (*enabled).into();
            ack["credential_id"] = id.clone().into();
            ack["enabled"] = (*enabled).into();
        }
        Change::Priority(id, priority) => {
            record(cloud, name, id)?["priority"] = (*priority).into();
            ack["credential_id"] = id.clone().into();
            ack["priority"] = (*priority).into();
        }
        Change::Strategy(strategy) => {
            cloud["pool_strategies"][name] = strategy.clone().into();
            ack["strategy"] = strategy.clone().into();
        }
        Change::List => anyhow::bail!(INVALID),
    }
    if changed {
        cloud["credential_revisions"][name] = before.checked_add(1).context(INVALID)?.into();
        remove(cloud, "pool_cursors", name);
    }
    let updated = snapshot(settings, name, "")?;
    ack["revision"] = updated["revision"].clone();
    Ok((ack, updated))
}
