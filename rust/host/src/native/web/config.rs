use super::{credentials, ensure, field, json, Context, Result, Value, WebSearch, FAILED};
use reqwest::Url;

pub(super) fn provider(msg: &Value) -> Result<String> {
    let text = field(msg, "provider").to_ascii_lowercase();
    let name = match text.as_str() {
        "ddg" => "ddgs",
        "brave" => "brave-free",
        "none" => "disabled",
        name => name,
    };
    ensure!(
        matches!(name, "variant1" | "ddgs" | "searxng" | "disabled")
            || credentials::destination(name).is_some(),
        FAILED
    );
    Ok(name.to_owned())
}

pub(super) fn url(value: &Value) -> Result<Value> {
    let raw = value.as_str().context(FAILED)?.trim().trim_end_matches('/');
    ensure!(raw.len() <= 2048, FAILED);
    let parsed = Url::parse(raw)?;
    ensure!(
        parsed.as_str().trim_end_matches('/') == raw
            && matches!(parsed.scheme(), "http" | "https")
            && parsed.host_str().is_some()
            && parsed.username().is_empty()
            && parsed.password().is_none()
            && parsed.query().is_none()
            && parsed.fragment().is_none()
            && !raw.contains('\\')
            && !raw.chars().any(char::is_control)
            && !["%2e", "%25", "%2f", "%5c"]
                .iter()
                .any(|c| parsed.path().to_ascii_lowercase().contains(c)),
        FAILED
    );
    Ok(raw.into())
}

fn option(name: &str, key: &str, value: &Value) -> Result<Value> {
    match (name, key) {
        ("variant1", "engines") => {
            ensure!(
                value.as_str().is_some_and(|s| s.len() <= 256)
                    || value.as_array().is_some_and(|rows| rows.len() <= 16
                        && rows
                            .iter()
                            .all(|v| v.as_str().is_some_and(|s| s.len() <= 32))),
                FAILED
            );
            let validation =
                WebSearch::new(&json!({"provider":name,"variant1":{"engines":value}}))?;
            Ok(validation.public_status()["variant1"]["engines"].take())
        }
        ("searxng" | "tavily" | "firecrawl" | "xai", "base_url") => url(value),
        ("searxng", "managed" | "autostart") => match value {
            Value::Bool(_) => Ok(value.clone()),
            Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
                "true" | "on" | "yes" | "1" => Ok(true.into()),
                "false" | "off" | "no" | "0" => Ok(false.into()),
                _ => anyhow::bail!(FAILED),
            },
            _ => anyhow::bail!(FAILED),
        },
        ("searxng", "port") => value
            .as_u64()
            .or_else(|| value.as_str()?.parse().ok())
            .filter(|p| (1..=65535).contains(p))
            .map(Value::from)
            .context(FAILED),
        ("searxng", "language" | "engines") | ("xai", "model") => {
            let s = value.as_str().context(FAILED)?.trim();
            ensure!(
                s.len() <= 256
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_. ,".contains(&b)),
                FAILED
            );
            Ok(s.into())
        }
        ("xai", "timeout") => value
            .as_u64()
            .filter(|n| (1..=180).contains(n))
            .map(Value::from)
            .context(FAILED),
        _ => anyhow::bail!(FAILED),
    }
}

fn block(config: &mut Value, name: &str, values: &Value) -> Result<()> {
    for (key, value) in values.as_object().context(FAILED)? {
        ensure!(config.get(name).is_none_or(Value::is_object), FAILED);
        config[name][key] = option(name, key, value)?;
    }
    Ok(())
}

pub(super) fn select(config: &mut Value, name: &str) -> Result<()> {
    if config.is_null() {
        *config = json!({});
    }
    let fields = config.as_object_mut().context(FAILED)?;
    fields.remove("enabled");
    fields.remove("native_choice");
    config["provider"] = name.into();
    Ok(())
}

pub(super) fn update(tools: &mut Value, msg: &Value) -> Result<()> {
    let config = &mut tools["web_search"];
    if config.is_null() {
        *config = json!({});
    }
    let selected = msg.get("provider").map(|_| provider(msg)).transpose()?;
    if let Some(name) = &selected {
        select(config, name)?;
    }
    if config["native_choice"]["provider"] == "searxng"
        && msg.as_object().is_some_and(|m| {
            m.keys()
                .any(|k| k == "searxng" || k.starts_with("searxng_"))
        })
    {
        config
            .as_object_mut()
            .context(FAILED)?
            .remove("native_choice");
    }
    for name in ["searxng", "variant1"] {
        if let Some(values) = msg.get(name) {
            block(config, name, values)?;
        }
    }
    if let Some(values) = msg.get("options") {
        block(config, selected.as_deref().context(FAILED)?, values)?;
    }
    for key in ["base_url", "managed", "autostart"] {
        if let Some(value) = msg.get(format!("searxng_{key}")) {
            block(config, "searxng", &json!({(key):value}))?;
        }
    }
    for (_, block) in config.as_object_mut().context(FAILED)? {
        if let Some(fields) = block.as_object_mut() {
            fields.retain(|k, _| !matches!(k.as_str(), "api_key" | "secret" | "token" | "key"));
        }
    }
    Ok(())
}

pub(super) fn project(status: &mut Value, config: &Value) {
    if status["provider"] != "variant1" && config["variant1"].get("engines").is_some() {
        if let Ok(engines) =
            WebSearch::new(&json!({"provider":"variant1","variant1":config["variant1"]}))
        {
            status["variant1"] = engines.public_status()["variant1"].take();
        }
    }
    let engines = status["variant1"]["engines"].clone();
    if let Some(rows) = status["providers"].as_array_mut() {
        for row in rows {
            let id = field(row, "id");
            let mut options = json!({});
            if id == "variant1" {
                options["engines"] = engines.clone();
            } else if let Some(settings) = config[id].as_object() {
                for (key, value) in settings {
                    if let Ok(safe) = option(id, key, value) {
                        options[key] = safe;
                    }
                }
            }
            row["config"] = options;
        }
    }
    let searx = &config["searxng"];
    if let Ok(base) = url(&searx["base_url"]) {
        status["searxng"]["base_url"] = base;
    }
    for key in ["managed", "autostart"] {
        status["searxng"][key] = searx[key].as_bool().unwrap_or(false).into();
    }
    if let Ok(port) = option("searxng", "port", &searx["port"]) {
        status["searxng"]["port"] = port;
    }
}
