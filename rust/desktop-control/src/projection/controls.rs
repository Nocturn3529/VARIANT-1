use super::{text, Frame, MAX_ID, STALE};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::HashSet;

pub(super) fn token(v: &Value) -> Option<String> {
    if let Some(n) = v.as_u64().filter(|n| *n <= MAX_ID) {
        return Some(n.to_string());
    }
    let s = text(v, 1024)?;
    s.bytes()
        .all(|b| b.is_ascii_graphic())
        .then(|| s.to_owned())
}

fn reference(row: &Value) -> Option<String> {
    if row["element_token"].is_null() || row["element_token"] == "" {
        token(&row["id"])
    } else {
        token(&row["element_token"])
    }
}

fn sensitive(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        "password",
        "passwd",
        "passcode",
        "protected",
        "secure",
        "secret",
        "sensitive",
        "redacted",
        "credential",
    ]
    .iter()
    .any(|k| lower.contains(k))
}

pub(super) fn protected(row: &Value) -> bool {
    let fields = |v: &Value| {
        v.as_object().is_some_and(|o| {
            o.iter()
                .any(|(k, value)| sensitive(k) && value != false && !value.is_null())
        })
    };
    if fields(row) {
        return true;
    }
    ["role", "subrole", "type", "input_type", "state", "states"]
        .iter()
        .any(|k| {
            let v = &row[k];
            fields(v)
                || v.as_str().is_some_and(sensitive)
                || v.as_array().is_some_and(|items| {
                    items
                        .iter()
                        .any(|item| item.as_str().is_some_and(sensitive))
                })
        })
}

fn rows<'a>(state: &'a Value, key: &str) -> Result<&'a [Value]> {
    if state[key].is_null() {
        return Ok(&[]);
    }
    let rows = state[key].as_array().context(STALE)?;
    ensure!(rows.len() <= 5000, STALE);
    Ok(rows)
}

fn bound(row: &Value, state: &Value, snapshot: &str) -> bool {
    ["pid", "window_id"]
        .iter()
        .all(|k| row.get(k).is_none_or(|v| v == &state[k]))
        && row
            .get("snapshot_id")
            .is_none_or(|v| token(v).as_deref() == Some(snapshot))
        && ["hidden", "offscreen", "is_offscreen"]
            .iter()
            .all(|k| row.get(k).is_none_or(|v| v == false))
        && row.get("visible").is_none_or(|v| v == true)
}

pub(super) fn public_text(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    !lower.contains("bearer ")
        && !lower.contains("-----begin ")
        && !lower.split_once(['=', ':']).is_some_and(|(name, _)| {
            sensitive(name) || name.contains("token") || name.contains("api_key")
        })
}

pub(super) fn project(state: &Value, frame: &Frame, snapshot: &str) -> Result<Vec<Value>> {
    if state["degraded_reason"].as_str().is_some_and(|s| {
        matches!(
            s.split(':').next(),
            Some("accessibility_window_identity_unproven" | "ax_window_unresolved")
        )
    }) {
        return Ok(vec![]);
    }
    let elements = rows(state, "elements")?;
    let observations = rows(state, "observations")?;
    let mut tokens = HashSet::new();
    let mut ambiguous = HashSet::new();
    for key in elements.iter().chain(observations).filter_map(reference) {
        if !tokens.insert(key.clone()) {
            ambiguous.insert(key);
        }
    }
    let visible = |part: &str| part != snapshot && !tokens.contains(part);
    let public = |s: &str| visible(s) && s.split_whitespace().all(visible) && public_text(s);
    let mut result = Vec::new();
    for (rows, interactive) in [(elements, true), (observations, false)] {
        for row in rows {
            if !bound(row, state, snapshot) || protected(row) {
                continue;
            }
            let Some(name) = ["label", "name"]
                .iter()
                .find_map(|key| text(&row[key], 1024))
            else {
                continue;
            };
            let role = match row.get("role") {
                Some(v) if !v.is_null() => {
                    let Some(role) = text(v, 120) else { continue };
                    role
                }
                _ => "control",
            };
            if !public(name) || !public(role) {
                continue;
            }
            let Some(bounds) = frame.control(row) else {
                continue;
            };
            let key = reference(row)
                .filter(|key| {
                    interactive
                        && !ambiguous.contains(key)
                        && key != snapshot
                        && row.get("enabled").is_none_or(|v| v == true)
                        && row.get("disabled").is_none_or(|v| v == false)
                        && row.get("actionable").is_none_or(|v| v == true)
                })
                .unwrap_or_default();
            result.push(json!({"ref":key,"name":name,"role":role,"bounds":bounds,"actionable":!key.is_empty()}));
            if result.len() == 400 {
                return Ok(result);
            }
        }
    }
    Ok(result)
}
