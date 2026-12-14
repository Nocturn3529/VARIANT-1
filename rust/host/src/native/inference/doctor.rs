use super::{field, Native};
use anyhow::Result;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::sync::Arc;
use variant1_host::models::ChatProfile;

const FIX: &str = "Re-enter the credential in Settings → API keys to encrypt it for this platform.";

fn finding(level: &str, title: &str, detail: &str, fix: &str) -> Value {
    json!({"level":level,"title":title,"detail":detail,"fix":fix})
}

fn name(provider: &str) -> Option<&'static str> {
    ChatProfile::builtin_providers().find(|id| *id == provider)
}

fn credential_risk(token: &str) -> Option<(&'static str, &'static str, &'static str)> {
    if token.is_empty() {
        return None;
    }
    if token.starts_with("dpapi:") {
        return (!cfg!(windows)).then_some((
            "critical",
            "key uses Windows-only encryption",
            "DPAPI credentials require the Windows account that saved them.",
        ));
    }
    if token.starts_with("fernet:") {
        return cfg!(windows).then_some((
            "critical",
            "key uses Unix/macOS encryption",
            "Fernet credentials are supported on Unix/macOS. This Windows store uses DPAPI.",
        ));
    }
    if token.starts_with("plain:") {
        return Some(if cfg!(windows) {
            (
                "critical",
                "key stored as plaintext (dev)",
                "Legacy plaintext credentials are disabled on Windows.",
            )
        } else {
            (
                "warn",
                "key stored as plaintext (dev)",
                "This is a non-encrypted legacy development credential.",
            )
        });
    }
    Some((
        "critical",
        "key is not encrypted",
        "The stored credential has no recognized encryption format and may be plaintext.",
    ))
}

fn credentials(cloud: &Value, findings: &mut Vec<Value>) {
    let mut titles = BTreeSet::new();
    let mut inspect = |provider: &str, secret: &Value| {
        let Some((level, risk, detail)) = credential_risk(secret.as_str().unwrap_or_default())
        else {
            return;
        };
        let title = format!("{} {risk}", name(provider).unwrap_or("Provider"));
        if titles.insert(title.clone()) {
            findings.push(finding(level, &title, detail, FIX));
        }
    };
    for (id, secret) in cloud["keys"].as_object().into_iter().flatten() {
        inspect(id, secret);
    }
    for (id, pool) in cloud["credential_pools"].as_object().into_iter().flatten() {
        for row in pool.as_array().into_iter().flatten() {
            inspect(id, &row["secret"]);
        }
    }
}

fn check(host: &Native) -> Result<Value> {
    let mut findings = vec![];
    host.catalog.inspect_runtime(|settings| {
        let cloud = &settings["cloud"];
        credentials(cloud, &mut findings);
        if settings["mode"] == "cloud" {
            let provider = name(field(cloud, "provider")).unwrap_or("the provider");
            let route = host.catalog.default_route();
            if route["mode"] != "cloud" || host.catalog.profile_for(&route).is_none() {
                findings.push(finding(
                    "warn",
                    &format!("Cloud mode selected but no usable route for {provider}"),
                    "The selected model or credential is unavailable.",
                    "Check the model and credential in Settings → API keys.",
                ));
            }
            findings.push(finding(
                "info",
                "Cloud vision is active",
                "Requested screenshots are sent to the selected model provider.",
                "Select a local multimodal model when local image processing is required.",
            ));
        } else if settings["mode"] == "local" || settings.get("mode").is_none() {
            if !host.engine_ready() {
                findings.push(finding(
                    "warn",
                    "Local engine isn't ready",
                    if host.catalog.local.current().is_empty() {
                        "No model is loaded (none selected)."
                    } else {
                        "The selected local model is not loaded."
                    },
                    "Choose or download a model in Settings → Local models.",
                ));
            }
        } else {
            findings.push(finding(
                "warn",
                "Model route is unavailable",
                "The current model configuration is invalid.",
                "Choose a model in Settings.",
            ));
        }
        Ok(())
    })?;
    let records = host.integrations.connectors.registry()?.configured()?;
    if records.iter().any(|r| r["status"] == "error") {
        findings.push(finding(
            "warn",
            "An MCP server is in an error state",
            "Its tools won't be available.",
            "Reconnect or correct the server configuration in Settings → Plugins.",
        ));
    }
    if findings.is_empty() {
        findings.push(finding(
            "ok",
            "Looks healthy",
            "No risky or broken settings found.",
            "",
        ));
    }
    findings.sort_by_key(|f| match field(f, "level") {
        "critical" => 0,
        "warn" => 1,
        "info" => 2,
        _ => 3,
    });
    Ok(json!({"type":"doctor:result","summary":findings[0]["level"],"findings":findings}))
}

pub(super) async fn run(host: &Arc<Native>) -> Value {
    let owner = host.clone();
    if let Ok(Ok(result)) = tokio::task::spawn_blocking(move || check(&owner)).await {
        return result;
    }
    json!({"type":"doctor:result","summary":"warn","findings":[finding("warn","Health check failed to run",
        "The current settings could not be verified.","Review the saved configuration and reopen the app.")]})
}
