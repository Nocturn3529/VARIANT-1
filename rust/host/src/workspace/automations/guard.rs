use super::{document::Document, text, Rejected};
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::Path;

pub(super) fn revision(task: &Value) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(task)?)))
}

fn non_blank(value: &Value) -> bool {
    value.as_str().is_some_and(|s| !s.trim().is_empty())
}

fn identifier(value: &Value) -> bool {
    value.as_str().is_some_and(|s| {
        !s.is_empty() && s.trim() == s && !s.contains(char::is_control) && s.chars().count() <= 256
    })
}

fn trigger(value: &Value) -> bool {
    let Some(fields) = value.as_object() else {
        return false;
    };
    match value["type"].as_str() {
        Some("daily" | "weekdays") => fields.len() == 2 && value["time"].is_string(),
        Some("weekly") => {
            fields.len() == 3 && value["time"].is_string() && value["day"].is_string()
        }
        Some("interval") => fields.len() == 2 && value["seconds"].as_u64().is_some_and(|n| n >= 60),
        Some("cron") => {
            fields.len() == 2
                && value["expr"]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty() && s.is_ascii() && s.len() <= 1024)
        }
        _ => false,
    }
}

pub(super) fn valid(msg: &Value, revisions: bool) -> bool {
    let Some(fields) = msg.as_object() else {
        return false;
    };
    let kind = msg["type"].as_str().unwrap_or_default();
    if !kind.starts_with("automation:checked:") {
        return !fields.keys().any(|k| {
            k.starts_with("expected_")
                || matches!(
                    k.as_str(),
                    "checked_definition"
                        | "definition_revision"
                        | "review"
                        | "review_id"
                        | "approved"
                        | "confirmed"
                )
        });
    }
    if !revisions
        || !identifier(&msg["id"])
        || !identifier(&msg["request_id"])
        || !msg["expected_definition"].as_str().is_some_and(|s| {
            s.len() == 64
                && s.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
    {
        return false;
    }
    if kind != "automation:checked:update" {
        return fields.len() == 4;
    }
    if let Some(enabled) = fields.get("enabled") {
        return fields.len() == 5 && enabled.is_boolean();
    }
    fields.len() > 4
        && fields.iter().all(|(key, value)| match key.as_str() {
            "type" | "id" | "request_id" | "expected_definition" => true,
            "name" | "prompt" => non_blank(value),
            "misfire_policy" => matches!(value.as_str(), Some("latest" | "skip")),
            "trigger" => trigger(value),
            _ => false,
        })
}

pub(super) fn tasks(root: &Path, id: &str, msg: &Value) -> Result<Document> {
    let tasks = Document::tasks(root)?;
    if let Some(expected) = msg["expected_definition"].as_str() {
        let current = tasks
            .find(id)
            .ok_or_else(|| Rejected::new("automation_definition_changed"))?;
        ensure!(
            revision(current)? == expected,
            Rejected::new("automation_definition_changed")
        );
        ensure!(
            current["trigger"]["type"] != "webhook",
            Rejected::new("automation_confirmation_invalid")
        );
    }
    Ok(tasks)
}

pub(super) fn error(msg: &Value, action: &str, code: &str) -> Vec<Value> {
    let mut frame = json!({"type":"automation:error","request_id":text(&msg["request_id"]),
        "action":action,"error":code});
    if msg["type"]
        .as_str()
        .is_some_and(|kind| kind.starts_with("automation:checked:"))
    {
        frame["id"] = text(&msg["id"]).into();
    }
    vec![frame]
}
