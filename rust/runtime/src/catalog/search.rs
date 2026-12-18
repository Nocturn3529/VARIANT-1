use super::{Catalog, Mount};
use anyhow::{ensure, Context, Result};
use regex::Regex;
use serde_json::{json, Value};
use std::cmp::Reverse;
use std::collections::HashSet;
use std::sync::LazyLock;

static LABELS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b([a-z][a-z0-9_]*)-([a-z0-9]{8,})\b").unwrap());
const STOPWORDS: &[&str] = &[
    "a", "an", "and", "current", "find", "for", "get", "in", "it", "my", "of", "on", "one", "or",
    "please", "server", "that", "the", "this", "to", "tool", "tools", "use", "using", "with",
];

pub(super) fn tokens(input: &str) -> HashSet<String> {
    let mut words = HashSet::new();
    for word in input
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|s| !s.is_empty())
    {
        words.insert(word.to_owned());
        words.extend(word.split('_').filter(|s| !s.is_empty()).map(str::to_owned));
        if word.len() > 3
            && word.ends_with('s')
            && !["is", "ss", "us"]
                .iter()
                .any(|suffix| word.ends_with(suffix))
        {
            words.insert(word[..word.len() - 1].to_owned());
        }
    }
    words
}

fn text<'a>(row: &'a Value, key: &str) -> &'a str {
    row[key].as_str().unwrap_or_default()
}

impl Catalog {
    pub fn top_k(&self, chat: &str, generation: u64, query: &str, width: usize) -> Result<Value> {
        ensure!((1..=5).contains(&width), "width must be between 1 and 5");
        self.mount(chat, "", generation)?.rank(query, width)
    }
}

impl Mount {
    pub(super) fn rank(&self, query: &str, width: usize) -> Result<Value> {
        let index = self.document["catalog_index"]
            .as_array()
            .context("missing catalog index")?;
        let mut live = Vec::new();
        if !query.trim().is_empty()
            && index.iter().any(|row| {
                row["enabled"] == true
                    && row["alias"] == "connectors"
                    && row["methods"]
                        .as_array()
                        .is_some_and(|m| m.iter().any(|v| v["alias"] == "search"))
            })
        {
            if let Some(rows) = self
                .catalog
                .0
                .connectors
                .get()
                .and_then(|lookup| lookup(&self.chat).ok())
            {
                live.extend(rows.iter().take(2048).filter_map(live_hint));
            }
        }
        Ok(rank(index.iter().chain(&live), query, width))
    }
}

fn live_hint(row: &Value) -> Option<Value> {
    if row["kind"] != "tool" {
        return None;
    }
    let descriptor = &row["descriptor"];
    let name = row["name"]
        .as_str()
        .or_else(|| descriptor["name"].as_str())?
        .trim();
    let server = text(row, "server_id").trim();
    if name.is_empty()
        || name.len() > 256
        || server.len() > 256
        || name.chars().chain(server.chars()).any(char::is_control)
    {
        return None;
    }
    let schema = descriptor
        .get("inputSchema")
        .unwrap_or(&descriptor["input_schema"]);
    let mut parts = vec![text(descriptor, "title"), text(descriptor, "description")];
    for (key, value) in schema["properties"]
        .as_object()
        .into_iter()
        .flatten()
        .take(256)
    {
        parts.extend([key.as_str(), text(value, "description")]);
    }
    let description = parts
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .flat_map(|s| s.chars().chain(std::iter::once(' ')))
        .take(4000)
        .collect::<String>();
    let literal = name.replace('\\', "\\\\").replace('\'', "\\'");
    Some(json!({
        "category_id":"operate","position":0,"slot_id":format!("live-mcp/{server}/{name}"),
        "namespace":"connectors","source_namespace":if server.is_empty(){"mcp"}else{server},"bundle":"live_mcp",
        "alias":name,"projection":"live_connector_hint","qualified_alias":format!("connectors.{name}"),
        "call":format!("connectors.search(query='{literal}').top_match"),"signature":"connectors.search(query=..., limit=...)",
        "description":description.trim_end(),
        "when":"A connected MCP tool directly matches the requested work.","avoid":"",
        "effect_class":"external_side_effect","condition":"live_connector","handler_enabled":true,
        "enabled":true,"baseline_version":0,"server_id":server,"live_connector":true,
    }))
}

fn rank<'a>(index: impl Iterator<Item = &'a Value>, query: &str, width: usize) -> Value {
    let phrase = query
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    let mut terms = tokens(&phrase);
    for word in STOPWORDS {
        terms.remove(*word);
    }
    for label in LABELS.captures_iter(&phrase) {
        if label[2].bytes().any(|c| c.is_ascii_digit()) {
            terms.remove(&label[1]);
        }
    }
    if terms.is_empty() {
        return json!([]);
    }
    let matches = |value: &str| tokens(value).intersection(&terms).count() as i64;
    let bonus = |alias: &str, qualified: &str, substring: &str| {
        100 * i64::from(
            phrase.eq_ignore_ascii_case(alias) || phrase.eq_ignore_ascii_case(qualified),
        ) + 30 * i64::from(substring.to_ascii_lowercase().contains(&phrase))
    };
    let mut hits = Vec::new();
    for row in index {
        if row["enabled"] != true {
            continue;
        }
        let alias = text(row, "alias");
        let label = row["qualified_alias"]
            .as_str()
            .filter(|a| !a.is_empty())
            .unwrap_or(alias);
        let category = text(row, "category_id");
        let namespace = text(row, "namespace");
        let description = [
            "bundle",
            "namespace",
            "source_namespace",
            "description",
            "when",
        ]
        .map(|key| text(row, key))
        .join(" ");
        let qualified = if namespace == "tools" {
            format!("tools.{alias}")
        } else {
            label.to_owned()
        };
        let mut score = bonus(alias, &qualified, label)
            + 14 * matches(label)
            + 8 * matches(category)
            + 2 * matches(&description)
            - 3 * matches(text(row, "avoid"));
        let mut methods = Vec::new();
        for method in row["methods"].as_array().into_iter().flatten() {
            let name = text(method, "alias");
            let description = matches(text(method, "description"));
            if matches(name) + description == 0 {
                continue;
            }
            let qualified = format!("{namespace}.{name}");
            let points =
                bonus(name, &qualified, &qualified) + 14 * matches(&qualified) + 2 * description;
            methods.push((Reverse(points), name, method));
            score = score.max(points);
        }
        if row["live_connector"] == true && matches(label) + matches(&description) > 0 {
            score += 24;
        }
        if score <= 0 {
            continue;
        }
        let mut hit = row.clone();
        hit.as_object_mut().unwrap().remove("methods");
        if category != "base" {
            hit["select"] = format!("ipython(category='{category}')").into();
        }
        if !methods.is_empty() {
            methods.sort_by_key(|(points, name, _)| (*points, *name));
            hit["matched_methods"] = methods
                .into_iter()
                .take(3)
                .map(|(_, _, method)| {
                    let mut result = method.clone();
                    result["call"] = format!("{namespace}.{}", text(method, "signature")).into();
                    result
                })
                .collect();
        }
        hit["score"] = score.into();
        let order = ["build", "explore", "operate", "base"]
            .iter()
            .position(|id| id == &category)
            .unwrap_or(usize::MAX);
        hits.push((
            (Reverse(score), order, row["position"].as_u64(), label),
            hit,
        ));
    }
    hits.sort_by_key(|(score, _)| *score);
    hits.into_iter()
        .take(width)
        .enumerate()
        .map(|(i, (_, mut hit))| {
            hit["rank"] = (i + 1).into();
            hit
        })
        .collect()
}
