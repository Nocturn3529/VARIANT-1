use super::{definitions::webhook_text_editable, document::Document, text, Rejected};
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
        if current["trigger"]["type"] == "webhook" {
            // The digest covers the entire original trigger, including its secret.
            // A reviewed text edit may never replace or reconfigure that trigger.
            ensure!(
                msg["type"] == "automation:checked:update"
                    && webhook_text_editable(current)
                    && msg
                        .as_object()
                        .is_some_and(|fields| fields.keys().all(|key| matches!(
                            key.as_str(),
                            "type"
                                | "request_id"
                                | "expected_definition"
                                | "id"
                                | "name"
                                | "prompt"
                        )))
                    && !tasks.rows().iter().any(|other| {
                        other["id"] != id
                            && other["trigger"]["type"] == "webhook"
                            && other["trigger"]["token"] == current["trigger"]["token"]
                    }),
                Rejected::new("automation_confirmation_invalid")
            );
        }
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

#[cfg(test)]
mod tests {
    use super::super::{definitions, history};
    use super::*;

    #[test]
    fn checked_event_edits_keep_the_entire_trigger_and_reject_reconfiguration() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let root = folder.path().canonicalize()?;
        let task = json!({"id":"abcdef012345","name":"Event","prompt":"Instructions",
            "trigger":{"type":"webhook","token":"private-event-token","metadata":{"a":1}},
            "enabled":true,"misfire_policy":"skip","cancellation_epoch":3});
        let mut saved = Document::tasks(&root)?;
        saved.rows_mut().push(task.clone());
        saved.save()?;
        let listing = definitions::listing(&saved, true)?;
        let row = &listing["items"][0];
        assert_eq!(row["webhook_text_editable"], true);
        let mut command = json!({"type":"automation:checked:update","request_id":"decision",
            "id":task["id"],"expected_definition":row["definition_revision"]});
        for (kind, extra) in [
            ("run", json!({})),
            ("remove", json!({})),
            ("update", json!({"enabled":false})),
            (
                "update",
                json!({"prompt":"changed","misfire_policy":"latest"}),
            ),
            ("update", json!({"trigger":{"type":"daily","time":"12:30"}})),
        ] {
            let mut refused = command.clone();
            refused["type"] = format!("automation:checked:{kind}").into();
            refused
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            assert!(valid(&refused, true));
            assert!(tasks(&root, "abcdef012345", &refused).is_err());
        }
        command["prompt"] = "New instructions".into();
        assert!(valid(&command, true) && !valid(&command, false));
        let mut document = tasks(&root, "abcdef012345", &command)?;
        definitions::update(&mut document, 0, &command, None)?;
        document.save()?;
        let mut expected = task;
        expected["prompt"] = command["prompt"].clone();
        assert_eq!(Document::tasks(&root)?.rows(), &[expected]);
        assert!(tasks(&root, "abcdef012345", &command).is_err());
        for (key, value) in [
            ("trigger_claims", json!([{"id":"waiting"}])),
            ("scheduled_claim", json!({"id":"queued"})),
            ("trigger", json!({"type":"webhook","token":""})),
            ("enabled", Value::Null),
        ] {
            let mut invalid = document.rows()[0].clone();
            invalid[key] = value;
            assert!(!webhook_text_editable(&invalid));
        }
        Ok(())
    }

    #[test]
    fn latest_results_match_visible_tasks_by_completion_time_and_exclude_run_output() -> Result<()>
    {
        let folder = tempfile::tempdir()?;
        let root = folder.path().canonicalize()?;
        let mut tasks = Document::tasks(&root)?;
        tasks
            .rows_mut()
            .extend([json!({"id":"event"}), json!({"id":"other"})]);
        let mut runs = Document::history(&root)?;
        runs.rows_mut().extend([
            json!({"automation_id":"event","status":"failed","finished_at":20,"summary":"private"}),
            json!({"automation_id":"event","status":"ok","finished_at":10}),
            json!({"automation_id":"other","status":"private","finished_at":12}),
            json!({"automation_id":"deleted","status":"ok","finished_at":30}),
            json!({"automation_id":"other","status":"ok","finished_at":null}),
        ]);
        runs.save()?;
        assert_eq!(
            history::latest(&root, &tasks)?,
            json!({
                "event":{"status":"failed","finished_at":20.0},
                "other":{"status":"unknown","finished_at":12.0}
            })
        );
        Ok(())
    }
}
