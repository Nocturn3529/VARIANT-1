mod executable;
#[cfg(test)]
mod tests;
mod url;

use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};

const MODES: &[&str] = &["embedded", "managed", "personal", "cdp", "cloud"];
const REMOTE: &[&str] = &["managed", "personal", "cdp", "cloud"];
const LOCAL: &[&str] = &["managed", "personal"];
const PROVIDERS: &[&str] = &["browserbase", "browser-use", "firecrawl"];
const INVALID: &str = "Check the selected browser mode and its settings.";
const PROFILE: &str = "Select an existing VARIANT-1 browser copy and profile explicitly.";

enum Field {
    Text,
    Boolean,
    Seconds,
    Choice(&'static [&'static str]),
}

const FIELDS: &[(&str, Field, &[&str])] = &[
    ("cdp_url", Field::Text, &["cdp"]),
    ("cloud_provider", Field::Choice(PROVIDERS), &["cloud"]),
    ("project_id", Field::Text, &["cloud"]),
    ("headed", Field::Boolean, LOCAL),
    ("executable_path", Field::Text, &["managed"]),
    ("command_timeout_s", Field::Seconds, REMOTE),
    ("click_timeout_s", Field::Seconds, REMOTE),
    ("navigation_timeout_s", Field::Seconds, REMOTE),
    (
        "dialog_policy",
        Field::Choice(&["auto_dismiss", "auto_accept"]),
        REMOTE,
    ),
    ("record_sessions", Field::Boolean, LOCAL),
    ("allow_private_urls", Field::Boolean, REMOTE),
    ("evaluate_enabled", Field::Boolean, MODES),
];

pub(super) fn catalog() -> Value {
    let fields: Vec<_> = FIELDS
        .iter()
        .map(|(name, kind, modes)| {
            let mut row = match kind {
                Field::Text => json!({"type":"string"}),
                Field::Boolean => json!({"type":"boolean"}),
                Field::Seconds => json!({"type":"number","min":1,"max":300}),
                Field::Choice(options) => json!({"type":"select","options":options}),
            };
            row["key"] = json!(name);
            row["modes"] = json!(modes);
            row
        })
        .collect();
    let providers: Vec<_> = PROVIDERS
        .iter()
        .map(|name| json!({"id":name,"credential_service":"browser"}))
        .collect();
    json!({
        "modes":MODES,"cloud_providers":providers,"fields":fields,
        "defaults":{"headed":true,"command_timeout_s":10,"click_timeout_s":4,
            "navigation_timeout_s":30,"dialog_policy":"auto_dismiss","record_sessions":false,
            "allow_private_urls":true,"evaluate_enabled":true}
    })
}

fn identifier(value: &Value, limit: usize) -> bool {
    let Some(name) = value.as_str() else {
        return false;
    };
    if !(1..=limit).contains(&name.len())
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    !["sk-", "ghp_", "github_pat_", "xoxb-", "xoxp-"]
        .iter()
        .any(|p| lower.starts_with(p))
        && !matches!(lower.as_str(), "con" | "prn" | "aux" | "nul")
        && !matches!(
            lower.as_bytes(),
            [b'c', b'o', b'm', b'0'..=b'9'] | [b'l', b'p', b't', b'0'..=b'9']
        )
}

pub(super) fn normalize(selection: &Value) -> Result<Value> {
    let fields = selection.as_object().context(INVALID)?;
    let mode = selection["mode"]
        .as_str()
        .filter(|m| REMOTE.contains(m))
        .context(INVALID)?;
    for (key, value) in fields {
        if key == "mode"
            || mode == "personal" && matches!(key.as_str(), "browser_id" | "profile_id")
        {
            continue;
        }
        let (_, kind, _) = FIELDS
            .iter()
            .find(|(field, _, modes)| key == field && modes.contains(&mode))
            .context(INVALID)?;
        match kind {
            Field::Boolean => ensure!(
                value.is_boolean(),
                "A browser switch must be true or false."
            ),
            Field::Seconds => ensure!(
                value.as_u64().is_some_and(|n| (1..=300).contains(&n)),
                "Browser timeouts must be whole seconds from 1 through 300."
            ),
            Field::Choice(options) => ensure!(
                value.as_str().is_some_and(|s| options.contains(&s)),
                INVALID
            ),
            Field::Text => ensure!(value.is_string(), INVALID),
        }
    }
    match mode {
        "managed" => {
            if let Some(path) = selection["executable_path"].as_str() {
                executable::validate(path)?;
            }
        }
        "personal" => ensure!(
            identifier(&selection["browser_id"], 128) && identifier(&selection["profile_id"], 128),
            PROFILE
        ),
        "cdp" => {
            cdp_authority(selection["cdp_url"].as_str().context(url::CDP)?)?;
        }
        "cloud" => {
            let provider = selection["cloud_provider"]
                .as_str()
                .context("Choose a cloud browser provider.")?;
            if provider == "browserbase" || fields.contains_key("project_id") {
                ensure!(
                    identifier(&selection["project_id"], 200),
                    "Choose a valid cloud browser project ID."
                );
            }
        }
        _ => unreachable!(),
    }
    Ok(selection.clone())
}

pub(super) fn cdp_authority(endpoint: &str) -> Result<String> {
    url::authority(endpoint)
}

pub(super) fn origin(address: &str) -> Option<String> {
    let origin = url::navigation(address)
        .ok()??
        .origin()
        .ascii_serialization();
    (origin.len() <= 512).then_some(origin)
}

pub(super) fn navigation(address: &str) -> Result<()> {
    url::navigation(address).map(|_| ())
}

pub(super) async fn permitted(address: &str, allow_private: bool) -> bool {
    url::permitted(address, allow_private).await
}
