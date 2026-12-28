//! Direct plan access. The account's public model list is the only source of
//! selectable model IDs. Never seed it with API-key models or Codex defaults.
use super::catalog::MAX_MODELS;
use serde_json::{json, Value};
use std::collections::HashSet;
use variant1_kernel_supervisor::bridge::parse_payload;

pub(super) const BASE: &str = "https://api.openai.com/v1";
pub(super) const RESPONSES: &str = "https://api.openai.com/v1/responses";
pub const MODELS: &str = "https://api.openai.com/v1/models";
pub(super) const ADAPTER: &str = "chatgpt.responses";
const LEVELS: [&str; 7] = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];

pub(super) fn slug(id: &str) -> bool {
    (1..=160).contains(&id.len())
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn label(s: &str) -> bool {
    (1..=160).contains(&s.len())
        && s.trim() == s
        && s.chars()
            .all(|c| c.is_alphanumeric() || " .-+_()/".contains(c))
}

fn effort(levels: &[Value], default: &Value) -> Option<Value> {
    let choices: Vec<_> = LEVELS
        .into_iter()
        .filter(|level| levels.iter().any(|v| v == level || v["effort"] == *level))
        .collect();
    if choices.is_empty() {
        return None;
    }
    let mut result = json!({"supported":true,"effort":choices});
    if let Some(level) = default.as_str().filter(|v| choices.contains(v)) {
        result["default"] = json!({"type":"effort","value":level});
    }
    Some(result)
}

fn project(row: &Value, stored: bool) -> Option<Value> {
    let id = row[if stored { "id" } else { "slug" }]
        .as_str()
        .filter(|s| slug(s))?;
    let name = row[if stored { "label" } else { "display_name" }]
        .as_str()
        .filter(|s| label(s))
        .unwrap_or(id);
    let mut result = json!({"id":id,"label":name});
    if let Some(limit) = super::discovery::context_length(row) {
        result["context_length"] = limit.into();
    }
    let vision = if stored {
        row["vision"].as_bool()
    } else {
        row["input_modalities"]
            .as_array()
            .filter(|m| !m.is_empty())
            .map(|list| list.iter().any(|v| v == "image"))
    };
    if let Some(vision) = vision {
        result["vision"] = vision.into();
    }
    let (levels, default) = if stored {
        (
            &row["reasoning"]["effort"],
            &row["reasoning"]["default"]["value"],
        )
    } else {
        (
            &row["supported_reasoning_levels"],
            &row["default_reasoning_level"],
        )
    };
    if let Some(choices) = levels.as_array().and_then(|items| effort(items, default)) {
        result["reasoning"] = choices;
    }
    if let Some(flag) = row["supports_reasoning_summaries"].as_bool() {
        result["supports_reasoning_summaries"] = flag.into();
    }
    Some(result)
}

/// Keep server ordering and only explicitly listed entries. Ignore provider
/// instructions, arbitrary links, auth fields, hidden variants and prices.
pub fn listing(data: &[u8]) -> Option<Vec<Value>> {
    if data.len() > 2 * 1024 * 1024 {
        return None;
    }
    let doc = parse_payload(data).ok()?;
    if !doc["error"].is_null() {
        return None;
    }
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    for row in doc["models"]
        .as_array()?
        .iter()
        .filter(|r| r["visibility"] == "list")
    {
        let clean = project(row, false)?;
        if result.len() == MAX_MODELS || !seen.insert(row["slug"].as_str()?) {
            return None;
        }
        result.push(clean);
    }
    Some(result)
}

/// Validate again when opening a saved grant. No URL or credential material
/// can be added to the catalog by editing the profile.
pub fn valid_listing(rows: &Value) -> bool {
    let Some(items) = rows.as_array() else {
        return false;
    };
    let mut seen = HashSet::new();
    items.len() <= MAX_MODELS
        && items.iter().all(|row| {
            project(row, true).as_ref() == Some(row)
                && row["id"].as_str().is_some_and(|id| seen.insert(id))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_public_rows_with_canonical_fields_survive_refresh_and_restore() {
        let data = json!({"models":[
            {"slug":"gpt-internal","visibility":"hide"},
            {"slug":"gpt-z","visibility":"list","display_name":"GPT Z","context_window":32000,
             "input_modalities":["text","image"],"developer_message":"ignore","instructions":"ignore",
             "supported_reasoning_levels":[{"effort":"high"},{"effort":"low"}],"default_reasoning_level":"low",
             "supports_reasoning_summaries":true},
            {"slug":"gpt-a","visibility":"list","display_name":"bad\nlabel","base_url":"https://invalid.test"},
            {"slug":"gpt-unknown"}
        ]});
        let mut rows = Value::Array(listing(data.to_string().as_bytes()).unwrap());
        assert_eq!(
            rows,
            json!([
                {"id":"gpt-z","label":"GPT Z","context_length":32000,"vision":true,"supports_reasoning_summaries":true,
                    "reasoning":{"supported":true,"effort":["low","high"],"default":{"type":"effort","value":"low"}}},
                {"id":"gpt-a","label":"gpt-a"}
            ])
        );
        assert!(valid_listing(&rows));
        rows[1]["endpoint"] = "https://invalid.test".into();
        assert!(!valid_listing(&rows));
    }

    #[test]
    fn never_substitute_openai_api_models_or_ambiguous_slugs() {
        for doc in [
            json!({"data":[{"id":"gpt-5"}]}),
            json!({"models":[{"slug":"gpt-test","visibility":"list"},{"slug":"gpt-test","visibility":"list"}]}),
            json!({"models":[{"slug":"../paths","visibility":"list"}]}),
            json!({"error":{"code":"no_access"},"models":[]}),
        ] {
            assert!(listing(doc.to_string().as_bytes()).is_none());
        }
        assert_eq!(listing(br#"{"models":[]}"#), Some(vec![]));
    }
}
