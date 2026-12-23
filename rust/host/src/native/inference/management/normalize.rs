use super::{field, inventory, now};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};

fn text(value: &Value, max: usize) -> Result<&str> {
    let text = value.as_str().context("invalid text field")?.trim();
    ensure!(
        !text.chars().any(char::is_control) && text.chars().count() <= max,
        "invalid text field"
    );
    Ok(text)
}

fn number(value: Option<&Value>, default: u64, min: u64, max: u64) -> Result<u64> {
    let Some(value) = value else {
        return Ok(default);
    };
    let n = value
        .as_u64()
        .or_else(|| value.as_str()?.parse().ok())
        .context("invalid number")?;
    ensure!((min..=max).contains(&n), "number outside permitted range");
    Ok(n)
}

fn address(value: &str) -> Result<reqwest::Url> {
    ensure!(
        !inventory::endpoint(value).is_empty() && !value.contains('\\'),
        "invalid endpoint"
    );
    Ok(reqwest::Url::parse(value)?)
}

fn base(value: &str) -> Result<String> {
    let value = value.trim_end_matches('/');
    address(value)?;
    Ok(value
        .strip_suffix("/v1")
        .unwrap_or(value)
        .trim_end_matches('/')
        .to_owned())
}

fn boolean(value: &Value, name: &str, default: bool) -> Result<bool> {
    value
        .get(name)
        .map_or(Ok(default), |v| v.as_bool().context("invalid flag"))
}

fn merged(previous: &Value, change: &Value, fields: &[(&str, usize)]) -> Result<Value> {
    let mut row = previous.clone();
    for (name, len) in fields {
        row[*name] = match change.get(*name).or_else(|| previous.get(*name)) {
            Some(value) => text(value, *len)?.into(),
            None => "".into(),
        };
    }
    let time = now()?;
    if !row["created_at"].is_number() {
        row["created_at"] = time.into();
    }
    row["updated_at"] = time.into();
    Ok(row)
}

pub(super) fn node(previous: &Value, change: &Value) -> Result<Value> {
    let mut row = merged(
        previous,
        change,
        &[
            ("name", 100),
            ("base_url", 2048),
            ("management_url", 2048),
            ("api_key_env", 120),
            ("ssh_target", 240),
            ("model_directory", 500),
        ],
    )?;
    let url = base(field(&row, "base_url"))?;
    let manage = field(&row, "management_url");
    row["management_url"] = if manage.is_empty() {
        url.clone()
    } else {
        base(manage)?
    }
    .into();
    if field(&row, "name").is_empty() {
        row["name"] = address(&url)?
            .host_str()
            .context("missing endpoint host")?
            .into();
    }
    let key = field(&row, "api_key_env");
    if previous.get("id").is_some()
        && (!key.is_empty() || !field(previous, "api_key_env").is_empty())
        && change.get("api_key_env").and_then(Value::as_str) != Some("")
    {
        let prior = base(field(previous, "base_url"))?;
        let controller = match field(previous, "management_url") {
            "" => prior.clone(),
            address => base(address)?,
        };
        ensure!(
            url == prior && field(&row, "management_url") == controller,
            "clear the credential before changing the node address"
        );
    }
    ensure!(
        key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && variant1_execution_hosts::child_variable(key),
        "invalid credential name"
    );
    ensure!(
        field(&row, "ssh_target")
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-@".contains(&b)),
        "invalid SSH target"
    );
    row["base_url"] = url.into();
    row["enabled"] = boolean(
        change,
        "enabled",
        previous["enabled"].as_bool().unwrap_or(true),
    )?
    .into();
    Ok(row)
}

fn options(row: &mut Value, change: &Value) -> Result<()> {
    let redacted = boolean(change, "launch_options_redacted", false)?;
    if !redacted && change.get("arguments").is_some() {
        let input = change["arguments"]
            .as_array()
            .context("invalid arguments")?;
        ensure!(input.len() <= 100, "too many arguments");
        let mut args = Vec::new();
        let mut skip = false;
        for value in input {
            let word = text(value, 500)?;
            if word.is_empty() {
                continue;
            }
            if skip {
                skip = false;
                continue;
            }
            let lower = word.to_ascii_lowercase();
            if matches!(lower.as_str(), "--host" | "--port") {
                skip = true;
                continue;
            }
            if lower.starts_with("--host=") || lower.starts_with("--port=") {
                continue;
            }
            args.push(word);
        }
        row["arguments"] = json!(args);
    }
    if !redacted && change.get("environment").is_some() {
        let entries = change["environment"]
            .as_object()
            .context("invalid environment")?;
        ensure!(entries.len() <= 50, "too many variables");
        let mut environment = json!({});
        for (name, value) in entries {
            ensure!(
                !name.is_empty()
                    && name.len() <= 120
                    && variant1_execution_hosts::child_variable(name)
                    && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
                "invalid variable name"
            );
            environment[name] = text(value, 1000)?.into();
        }
        row["environment"] = environment;
    }
    if row["arguments"].is_null() {
        row["arguments"] = json!([]);
    }
    if row["environment"].is_null() {
        row["environment"] = json!({});
    }
    Ok(())
}

pub(super) fn recipe(previous: &Value, change: &Value) -> Result<Value> {
    if boolean(change, "autostart", previous["autostart"] == true)? {
        ensure!(
            previous["autostart"] == true,
            "automatic recipe launch is unavailable"
        );
        ensure!(
            change
                .as_object()
                .context("invalid recipe")?
                .iter()
                .all(|(key, value)| { key == "name" || previous.get(key) == Some(value) }),
            "disable automatic launch before editing a recipe"
        );
        return merged(previous, change, &[("name", 120)]);
    }
    if previous["autostart"] == true
        && change["autostart"] == false
        && change.as_object().is_some_and(|m| {
            m.keys()
                .all(|key| matches!(key.as_str(), "id" | "autostart"))
        })
    {
        let mut row = merged(previous, change, &[])?;
        row["autostart"] = false.into();
        return Ok(row);
    }
    let mut row = merged(
        previous,
        change,
        &[
            ("name", 120),
            ("runtime_id", 64),
            ("model", 500),
            ("model_path", 1000),
            ("mmproj_path", 1000),
            ("model_format", 80),
            ("source_repo", 300),
            ("target_id", 240),
            ("node_id", 120),
            ("remote_recipe_id", 240),
            ("endpoint", 2048),
            ("host", 200),
        ],
    )?;
    let runtime = match field(&row, "runtime_id") {
        "" => "llamacpp".to_owned(),
        name => name.to_ascii_lowercase(),
    };
    ensure!(
        matches!(
            runtime.as_str(),
            "llamacpp" | "vllm" | "sglang" | "mlx" | "openai_compatible"
        ),
        "invalid runtime"
    );
    let model = field(&row, "model");
    let path = field(&row, "model_path");
    ensure!(!model.is_empty() || !path.is_empty(), "missing model");
    if field(&row, "name").is_empty() {
        let fallback = if model.is_empty() {
            path.rsplit(['/', '\\']).next().unwrap_or_default()
        } else {
            model
        };
        row["name"] = fallback.chars().take(120).collect::<String>().into();
    }
    let endpoint = field(&row, "endpoint").trim_end_matches('/');
    let supplied = if endpoint.is_empty() {
        None
    } else {
        Some(address(endpoint)?)
    };
    let default = match runtime.as_str() {
        "sglang" => 30000,
        "mlx" => 8080,
        _ => 8000,
    };
    let port = if change.get("port").is_none()
        && change.get("endpoint").is_some()
        && supplied.as_ref().is_some_and(|v| v.port().is_some())
    {
        u64::from(supplied.as_ref().unwrap().port().unwrap())
    } else {
        number(
            change.get("port").or(previous.get("port")),
            default,
            1024,
            65535,
        )?
    };
    let host = match field(&row, "host") {
        "" => supplied
            .as_ref()
            .and_then(|url| url.host_str())
            .unwrap_or("127.0.0.1"),
        host => host,
    }
    .trim_matches(['[', ']'])
    .to_ascii_lowercase();
    if matches!(runtime.as_str(), "vllm" | "sglang" | "mlx") {
        ensure!(
            matches!(host.as_str(), "localhost" | "::1" | "127.0.0.1"),
            "bind host must be local"
        );
    }
    row["endpoint"] = if endpoint.is_empty() {
        format!("http://127.0.0.1:{port}")
    } else {
        endpoint.to_owned()
    }
    .into();
    row["host"] = host.into();
    row["port"] = port.into();
    row["runtime_id"] = runtime.into();
    row["context_size"] = number(
        change.get("context_size").or(previous.get("context_size")),
        32768,
        2048,
        1048576,
    )?
    .into();
    for (key, default) in [("autostart", false), ("restart_on_crash", true)] {
        row[key] = boolean(change, key, previous[key].as_bool().unwrap_or(default))?.into();
    }
    if let Some(input) = change.get("gpu_ids").or(previous.get("gpu_ids")) {
        let ids = input.as_array().context("invalid device list")?;
        ensure!(ids.len() <= 32, "device count limit");
        row["gpu_ids"] = ids
            .iter()
            .map(|id| number(Some(id), 0, 0, 65535))
            .collect::<Result<Vec<_>>>()?
            .into();
    } else {
        row["gpu_ids"] = json!([]);
    }
    options(&mut row, change)?;
    Ok(row)
}

pub(super) fn import(node: &Value, source: &Value) -> Result<Value> {
    let first = |names: &[&str]| {
        names
            .iter()
            .map(|name| field(source, name))
            .find(|v| !v.is_empty())
    };
    let id = first(&["id", "recipe_id"]).context("missing source recipe")?;
    let label = format!(
        "{} · {}",
        field(node, "name"),
        first(&["name"]).unwrap_or(id)
    );
    Ok(
        json!({"name":label.chars().take(120).collect::<String>(),"runtime_id":"openai_compatible",
        "model":first(&["model","model_id","model_path"]).unwrap_or(id),
        "model_format":first(&["model_format","format"]).unwrap_or("remote"),
        "node_id":node["id"],"remote_recipe_id":id,"endpoint":node["base_url"],
        "context_size":number(source.get("context_size"),32768,2048,1048576)?}),
    )
}
