pub(super) mod review;

use super::{identifier, store, text, valid_adapter, State};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    fs::File,
    io::{Read, Write},
    path::Path,
};

const MAX_CONFIG: u64 = 4 << 20;
const FIELDS: &[&str] = &[
    "enabled",
    "allow_all",
    "mention_only",
    "allowed_users",
    "allowed_conversations",
    "prefix",
    "poll_timeout",
    "intents",
];

fn empty() -> Value {
    json!({"enabled":false,"adapters":{},"sessions":{},"pairing":{"pending":[],"approved":[]}})
}

fn scalar(value: &Value) -> Result<String> {
    if let Some(s) = value.as_str() {
        return Ok(s.to_owned());
    }
    ensure!(value.is_i64() || value.is_u64(), "invalid messaging value");
    Ok(value.to_string())
}

fn validate(data: &Value) -> Result<()> {
    ensure!(data["enabled"].is_boolean(), "invalid gateway control");
    for (name, row) in data["adapters"].as_object().context("invalid adapters")? {
        ensure!(
            valid_adapter(name) && row.is_object(),
            "invalid messaging adapter"
        );
        for key in FIELDS {
            let Some(value) = row.get(*key) else { continue };
            match *key {
                "allowed_users" | "allowed_conversations" => {
                    for item in value.as_array().context("expected allowlist")? {
                        identifier(&scalar(item)?)?;
                    }
                }
                "prefix" => ensure!(value.is_string(), "invalid prefix"),
                "intents" | "poll_timeout" => ensure!(value.is_i64(), "invalid adapter integer"),
                _ => ensure!(value.is_boolean(), "invalid adapter control"),
            }
        }
        ensure!(
            row.get("fields").is_none_or(Value::is_object),
            "invalid adapter fields"
        );
    }
    for group in ["pending", "approved"] {
        for row in data["pairing"][group]
            .as_array()
            .context("invalid pairing list")?
        {
            ensure!(
                valid_adapter(text(row, "platform")),
                "invalid pairing adapter"
            );
            identifier(&scalar(&row["user_id"])?)?;
            if group == "pending" {
                identifier(text(row, "request_id"))?;
            }
        }
    }
    for id in data["sessions"]
        .as_object()
        .context("invalid gateway bindings")?
        .values()
    {
        identifier(id.as_str().context("invalid session")?)?;
    }
    Ok(())
}

pub(super) fn load(path: &Path) -> Result<Value> {
    let mut config = empty();
    if !store::check(path, false)? {
        return Ok(config);
    }
    let mut data = Vec::new();
    File::open(path)?
        .take(MAX_CONFIG + 1)
        .read_to_end(&mut data)?;
    ensure!(
        data.len() <= MAX_CONFIG as usize,
        "gateway settings too large"
    );
    let value: Value = serde_json::from_slice(&data)?;
    let parsed = value.as_object().context("invalid messaging config")?;
    config.as_object_mut().unwrap().extend(parsed.clone());
    ensure!(config["pairing"].is_object(), "invalid pairing");
    for group in ["pending", "approved"] {
        if config["pairing"].get(group).is_none() {
            config["pairing"][group] = json!([]);
        }
    }
    validate(&config)?;
    Ok(config)
}

pub(super) fn save(path: &Path, data: &Value) -> Result<()> {
    validate(data)?;
    let bytes = serde_json::to_vec_pretty(data)?;
    ensure!(
        bytes.len() <= MAX_CONFIG as usize,
        "gateway settings too large"
    );
    store::check(path, true)?;
    let dir = path.parent().context("missing messaging directory")?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(&bytes)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    Ok(())
}

fn normalized(spec: &Value, value: &Value) -> Result<Value> {
    let kind = text(spec, "value_type");
    if kind == "list" {
        let list: Vec<String> = if let Some(items) = value.as_array() {
            items.iter().map(scalar).collect::<Result<_>>()?
        } else {
            scalar(value)?
                .split([',', '\r', '\n'])
                .map(str::to_owned)
                .collect()
        };
        return Ok(json!(list
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()));
    }
    if kind == "boolean" && value.is_boolean() {
        return Ok(value.clone());
    }
    let raw = scalar(value)?;
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(Value::Null);
    }
    Ok(match kind {
        "boolean" => match raw.to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => true.into(),
            "0" | "false" | "no" | "off" => false.into(),
            _ => bail!("invalid messaging boolean"),
        },
        "integer" => raw.parse::<i64>()?.into(),
        _ => raw.into(),
    })
}

fn set(state: &State, config: &mut Value, msg: &Value) -> Result<()> {
    let name = text(msg, "adapter");
    ensure!(
        msg.get("adapter").is_none_or(Value::is_string),
        "invalid messaging adapter"
    );
    if name.is_empty() {
        config["enabled"] = msg["enabled"].as_bool().context("enabled required")?.into();
        return Ok(());
    }
    let definition = state.catalog.iter().find(|row| row["id"] == name);
    ensure!(
        valid_adapter(name)
            && (definition.is_some()
                || state
                    .transports
                    .get(name)
                    .and_then(|v| v.upgrade())
                    .is_some()),
        "unknown adapter"
    );
    let target = &mut config["adapters"][name];
    if target.is_null() {
        *target = json!({});
    }
    let changes = msg.get("config").unwrap_or(msg);
    ensure!(changes.is_object(), "invalid messaging settings");
    for key in FIELDS {
        if let Some(value) = changes.get(*key) {
            target[*key] = value.clone();
        }
    }
    if let Some(changes) = changes.get("fields") {
        let fields = definition
            .and_then(|def| def["fields"].as_array())
            .context("platform fields unavailable")?;
        if target["fields"].is_null() {
            target["fields"] = json!({});
        }
        for (key, value) in changes.as_object().context("invalid platform fields")? {
            let spec = fields
                .iter()
                .find(|s| s["key"] == *key && s["secret"] == false)
                .context("invalid public field")?;
            let normalized = normalized(spec, value)?;
            let column = text(spec, "config_key");
            let extra = target["fields"]
                .as_object_mut()
                .context("invalid platform fields")?;
            extra.remove(key);
            if column.is_empty() {
                if !normalized.is_null() {
                    extra.insert(key.clone(), normalized);
                }
            } else if normalized.is_null() {
                target.as_object_mut().unwrap().remove(column);
            } else {
                target[column] = normalized;
            }
        }
    }
    Ok(())
}

fn paired(row: &Value, adapter: &str, user: &str) -> bool {
    row["platform"] == adapter && scalar(&row["user_id"]).is_ok_and(|s| s == user)
}

pub(super) fn enabled(cfg: &Value, adapter: &str) -> bool {
    cfg["enabled"] == true && cfg["adapters"][adapter]["enabled"] == true
}

pub(super) fn plugin_config(state: &State, cfg: &Value, name: &str) -> Result<Value> {
    ensure!(enabled(cfg, name), "messaging adapter disabled");
    let row = &cfg["adapters"][name];
    let mut public = json!({});
    for &key in FIELDS {
        if let Some(value) = row.get(key) {
            public[key] = value.clone();
        }
    }
    if let Some(fields) = state
        .catalog
        .iter()
        .find(|v| v["id"] == name)
        .and_then(|v| v["fields"].as_array())
    {
        for spec in fields.iter().filter(|f| f["secret"] == false) {
            let column = text(spec, "config_key");
            let key = text(spec, "key");
            let (value, target) = if column.is_empty() {
                (&row["fields"][key], key)
            } else {
                (&row[column], column)
            };
            if value.is_null() {
                ensure!(spec["required"] != true, "required adapter setting missing");
                continue;
            }
            let normalized = normalized(spec, value)?;
            ensure!(
                !normalized.is_null() || spec["required"] != true,
                "required adapter setting empty"
            );
            if column.is_empty() {
                public["fields"][target] = normalized;
            } else {
                public[target] = normalized;
            }
        }
    }
    Ok(public)
}

pub(super) fn allowed(cfg: &Value, payload: &Value) -> bool {
    let adapter = text(payload, "adapter");
    let user = text(payload, "user_id");
    let row = &cfg["adapters"][adapter];
    let approved = cfg["pairing"]["approved"]
        .as_array()
        .is_some_and(|rows| rows.iter().any(|r| paired(r, adapter, user)));
    let list = |key: &str| row[key].as_array().map_or(&[][..], Vec::as_slice);
    let users = list("allowed_users");
    let rooms = list("allowed_conversations");
    let present = |list: &[Value], id: &str| list.iter().any(|n| scalar(n).is_ok_and(|s| s == id));
    if row["allow_all"] != true
        && !approved
        && ((users.is_empty() && rooms.is_empty()) || (!users.is_empty() && !present(users, user)))
    {
        return false;
    }
    if !rooms.is_empty() && !present(rooms, text(payload, "conversation_id")) {
        return false;
    }
    let meta = &payload["metadata"];
    let access = payload
        .get("original_discord_authorization")
        .unwrap_or(meta);
    if adapter == "discord"
        && row["mention_only"] == true
        && !text(meta, "guild_id").is_empty()
        && access["mentioned"] != true
        && access["reply_to_bot"] != true
    {
        return false;
    }
    text(payload, "original_text")
        .trim_start()
        .starts_with(text(row, "prefix"))
}

pub(super) fn request_pairing(path: &Path, cfg: &mut Value, payload: &Value) -> Result<bool> {
    let adapter = text(payload, "adapter");
    ensure!(valid_adapter(adapter), "invalid pairing adapter");
    let user = identifier(text(payload, "user_id"))?;
    if cfg["pairing"]["approved"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| paired(r, adapter, user))
    {
        return Ok(false);
    }
    let pending = cfg["pairing"]["pending"].as_array_mut().unwrap();
    if pending.iter().any(|r| paired(r, adapter, user)) {
        return Ok(false);
    }
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!("pairing unavailable"))?;
    let request = format!("{:016x}", u64::from_be_bytes(bytes));
    ensure!(
        !pending
            .iter()
            .any(|r| r["platform"] == adapter && r["request_id"] == request),
        "ambiguous pairing identifier"
    );
    pending.push(json!({"request_id":request,"platform":adapter,"user_id":user,"user_name":payload["user_name"],"conversation_id":payload["conversation_id"]}));
    pending.drain(..pending.len().saturating_sub(200));
    save(path, cfg)?;
    Ok(true)
}

fn pairing(cfg: &mut Value, msg: &Value, operation: &str) -> Result<()> {
    let name = text(msg, "platform");
    ensure!(valid_adapter(name), "invalid pairing adapter");
    let pairing = &mut cfg["pairing"];
    if operation == "messaging:pairing:revoke" {
        let user = scalar(&msg["user_id"])?;
        let user = identifier(&user)?;
        let rows = pairing["approved"].as_array_mut().unwrap();
        let count = rows.len();
        rows.retain(|r| !paired(r, name, user));
        ensure!(count != rows.len(), "unpaired user");
        let pending = pairing["pending"].as_array_mut().unwrap();
        let retired: HashSet<_> = pending
            .iter()
            .filter(|r| paired(r, name, user))
            .map(|r| text(r, "request_id").to_owned())
            .collect();
        pending.retain(|r| r["platform"] != name || !retired.contains(text(r, "request_id")));
        return Ok(());
    }
    let request = identifier(text(msg, "request_id"))?;
    let pending = pairing["pending"].as_array().unwrap();
    let mut matches = pending
        .iter()
        .enumerate()
        .filter(|(_, r)| r["platform"] == name && r["request_id"] == request);
    let (index, row) = matches.next().context("unknown pairing")?;
    let user = scalar(&row["user_id"])?;
    ensure!(
        matches.next().is_none()
            && pending.iter().filter(|r| paired(r, name, &user)).count() == 1
            && msg
                .get("user_id")
                .is_none_or(|id| scalar(id).is_ok_and(|s| s == user)),
        "ambiguous pairing request"
    );
    if operation == "messaging:pairing:approve" {
        let mut grant = row.clone();
        grant.as_object_mut().unwrap().retain(|key, _| {
            matches!(
                key.as_str(),
                "platform" | "user_id" | "user_name" | "conversation_id"
            )
        });
        let approved = pairing["approved"].as_array_mut().unwrap();
        ensure!(
            !approved.iter().any(|r| paired(r, name, &user)),
            "already paired"
        );
        approved.push(grant);
    } else {
        ensure!(operation == "messaging:pairing:deny", "unknown decision");
    }
    pairing["pending"].as_array_mut().unwrap().remove(index);
    Ok(())
}

pub(super) fn public(state: &State) -> Value {
    projection(state, load(&state.config))
}

fn projection(state: &State, loaded: Result<Value>) -> Value {
    let (cfg, error) = match loaded {
        Ok(cfg) => (cfg, ""),
        Err(_) => (
            empty(),
            "Messaging settings are unreadable. Reload before saving.",
        ),
    };
    let credentials = state
        .credentials
        .as_ref()
        .map(|hooks| hooks.list())
        .transpose();
    let credential_error = credentials.is_err();
    let credential_fields = credentials.unwrap_or_default();
    let native_links = state.links.iter().any(|marker| marker.strong_count() > 0);
    let mut rows = state.catalog.clone();
    for (key, binding) in &state.transports {
        if binding.strong_count() > 0 && !rows.iter().any(|row| row["id"] == *key) {
            rows.push(json!({"name":key,"id":key,"fields":[],"description":"Plugin-contributed messaging platform."}));
        }
    }
    let mut unavailable: Vec<_> = state
        .failed
        .iter()
        .filter(|id| !rows.iter().any(|row| row["id"] == **id))
        .collect();
    unavailable.sort();
    for key in unavailable {
        rows.push(json!({"name":key,"id":key,"fields":[],"description":"Plugin-contributed messaging platform."}));
    }
    for row in &mut rows {
        let name = text(row, "id").to_owned();
        let settings = &cfg["adapters"][&name];
        let mut visible = json!({});
        for &key in FIELDS {
            if let Some(value) = settings.get(key) {
                visible[key] = value.clone();
            }
        }
        let mut values = json!({});
        let mut configured = true;
        let binding = state
            .transports
            .get(&name)
            .and_then(std::sync::Weak::upgrade);
        let (running, connected, error) = binding
            .as_ref()
            .map(|b| b.health.snapshot())
            .unwrap_or_else(|| {
                (
                    false,
                    false,
                    if state.failed.contains(&name) {
                        super::links::FAILED_TEXT
                    } else {
                        ""
                    },
                )
            });
        let saved = credential_fields.as_ref().and_then(|rows| rows.get(&name));
        let mut secrets = Vec::new();
        let mut credential = false;
        let mut primary = None;
        for spec in row["fields"].as_array().unwrap() {
            let key = text(spec, "key");
            if spec["secret"] == true {
                let present = if state.credentials.is_some() {
                    saved.is_some_and(|fields| fields.iter().any(|name| name == key))
                } else {
                    running
                };
                primary.get_or_insert(present);
                if present {
                    secrets.push(key.to_owned());
                }
                if spec["required"] == true {
                    credential = true;
                    configured &= present;
                }
                continue;
            }
            let column = text(spec, "config_key");
            let current = if column.is_empty() {
                &settings["fields"][key]
            } else {
                &settings[column]
            };
            if let Some(items) = current.as_array() {
                values[key] = items
                    .iter()
                    .filter_map(|v| scalar(v).ok())
                    .collect::<Vec<_>>()
                    .join(", ")
                    .into();
            } else if current.is_string() || current.is_boolean() || current.is_number() {
                values[key] = current.clone();
            }
            if spec["required"] == true {
                configured &= match &values[key] {
                    Value::String(v) => !v.trim().is_empty(),
                    Value::Number(v) => v.as_f64() != Some(0.),
                    Value::Bool(v) => *v,
                    _ => false,
                };
            }
        }
        secrets.sort();
        let registered =
            binding.is_some() || (native_links && matches!(name.as_str(), "telegram" | "discord"));
        if let Some(plugin) = binding.as_ref().and_then(|binding| binding.plugin.as_ref()) {
            row["extension"] = true.into();
            for key in [
                "package_id",
                "package_digest",
                "descriptor_digest",
                "contribution_id",
            ] {
                row[key] = plugin[key].clone();
            }
        }
        row["display_name"] = row["name"].clone();
        row["name"] = name.into();
        row["runtime_available"] = registered.into();
        row["connected"] = connected.into();
        row["running"] = running.into();
        row["last_error"] = error.into();
        row["configured"] = configured.into();
        row["configured_fields"] = json!(secrets);
        row["credential_required"] = credential.into();
        row["credential_configured"] = (!credential || primary == Some(true)).into();
        row["config"] = visible;
        row["values"] = values;
    }
    let mut pairs = json!({});
    for group in ["pending", "approved"] {
        let list = cfg["pairing"][group].as_array().unwrap();
        pairs[group]=Value::Array(list.iter().map(|r|{
            let mut out=json!({"platform":r["platform"],"user_id":scalar(&r["user_id"]).unwrap_or_default(),
                "user_name":text(r,"user_name"),"conversation_id":text(r,"conversation_id")});
            if group=="pending" {out["request_id"]=r["request_id"].clone();}
            out
        }).collect());
    }
    let mut result = json!({"type":"messaging:gateway","enabled":cfg["enabled"],"config_error":error,
        "adapters":rows,"stats":state.stats,"session_count":cfg["sessions"].as_object().unwrap().len(),
        "plugin_errors":[],"pairing":pairs,"pairing_deny_supported":true,"pairing_guard_required":true});
    if credential_error {
        result["credential_error"] = super::credentials::UNAVAILABLE.into();
    }
    result
}

pub(super) fn write_result(msg: &Value, accepted: bool, error: &str) -> Vec<Value> {
    if text(msg, "request_id").is_empty() {
        return if accepted {
            vec![]
        } else {
            vec![json!({"type":"messaging:error","error":error})]
        };
    }
    vec![
        json!({"type":"messaging:write_result","request_id":msg["request_id"],"operation":msg["type"],
        "adapter":text(msg,"adapter"),"field":text(msg,"field"),"accepted":accepted,"error":error}),
    ]
}

fn save_policy(state: &mut State, cfg: &Value) -> Result<()> {
    state.policy_revision = state
        .policy_revision
        .checked_add(1)
        .context("messaging revision exhausted")?;
    save(&state.config, cfg)
}

fn stop_disabled(state: &State, cfg: &Value) {
    for (name, binding) in &state.transports {
        if !enabled(cfg, name) {
            if let Some(binding) = binding.upgrade() {
                binding.health.disable();
            }
        }
    }
}

pub(super) fn handle(state: &mut State, msg: &Value) -> Result<Vec<Value>> {
    match text(msg, "type") {
        "messaging:get" => Ok(vec![public(state)]),
        "messaging:set" => {
            let changed = load(&state.config).and_then(|mut cfg| {
                set(state, &mut cfg, msg)?;
                save_policy(state, &cfg)?;
                stop_disabled(state, &cfg);
                Ok(())
            });
            let mut snapshot = public(state);
            if changed.is_err() {
                let error = "Could not save the messaging settings.";
                let mut replies = write_result(msg, false, error);
                snapshot["lifecycle_error"] = error.into();
                replies.push(snapshot);
                return Ok(replies);
            }
            let mut replies = vec![snapshot];
            replies.extend(write_result(msg, true, ""));
            Ok(replies)
        }
        operation @ ("messaging:pairing:approve"
        | "messaging:pairing:deny"
        | "messaging:pairing:revoke") => {
            let mut cfg = load(&state.config)?;
            if pairing(&mut cfg, msg, operation).is_err() {
                return Ok(vec![
                    json!({"type":"messaging:error","error":if operation == "messaging:pairing:revoke" {"approved user was not found"}else{"pairing request is no longer pending"}}),
                ]);
            }
            save_policy(state, &cfg)?;
            state.pending.send_replace(false);
            Ok(vec![public(state)])
        }
        _ => bail!("unsupported messaging operation"),
    }
}
