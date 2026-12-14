use super::{field, Native};
use crate::native::Catalog;
use anyhow::Result;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::sync::Arc;
use variant1_host::models::ChatProfile;

const FIX: &str = "Open Settings → Models → Accounts. Check Credential access, then save the key again under Provider API keys.";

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
                    "Review the provider in Settings → Models → Accounts and check the selected model.",
                ));
            }
            findings.push(finding(
                "info",
                "Images in cloud chats",
                "When you send images or screenshots in a cloud chat, the selected provider can receive them.",
                "Check the chat’s model before sending. For local processing, choose a local model that supports images.",
            ));
        } else if settings["mode"] == "local" || settings.get("mode").is_none() {
            if let Some(row) = Catalog::server_finding(settings, "") {
                findings.push(finding(row.level, "Existing server", row.detail, row.fix));
            } else if !host.engine_ready() {
                findings.push(finding(
                    "warn",
                    "Local engine isn't ready",
                    if host.catalog.local.current().is_empty() {
                        "No model is loaded (none selected)."
                    } else {
                        "The selected local model is not loaded."
                    },
                    "Choose an installed model in Settings → Models → Local models. To add one, place a supported GGUF in this profile’s models/user folder and refresh.",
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
            "Check the server configuration in Settings → Tools → MCP.",
        ));
    }
    if findings.is_empty() {
        findings.push(finding(
            "ok",
            "Settings check passed",
            "No issues found in the settings checked. This check does not test connections or credentials.",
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
