use crate::broker::ToolRegistry;
use crate::extensions::{catalog, sha};
use anyhow::{ensure, Context, Result};
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use unicode_casefold::UnicodeCaseFold;

pub fn descriptor() -> Value {
    json!({
        "alias":"skills","category_id":"operate","effect_class":"read",
        "description":"Search and inspect skills contributed by enabled plugins.",
        "schema_revision":"variant1.skills.v1","handler_revision":"variant1.skills-handler.v1",
        "methods":[
            {"name":"search","description":"Search compact metadata for enabled skills.",
             "effect_class":"read","signature":"search(query, limit=8)",
             "params":{"query":{"type":"string","required":true},"limit":{"type":"integer","minimum":1,"maximum":50}}},
            {"name":"inspect","description":"Load exact instructions for one versioned skill.",
             "effect_class":"read","signature":"inspect(name)",
             "params":{"name":{"type":"string","required":true}}}
        ]
    })
}

pub(crate) fn parse_skill(text: &str) -> (BTreeMap<String, String>, &str) {
    static FRONT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?s)\A---\s*\n(.*?)\n---\s*\n?(.*)\z").unwrap());
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut fields = BTreeMap::new();
    let Some(parts) = FRONT.captures(text) else {
        return (fields, text.trim());
    };
    for line in parts[1].lines() {
        if line.trim_start().starts_with('#') {
            continue;
        }
        if let Some((key, value)) = line.split_once(':') {
            fields.insert(
                key.trim().to_lowercase(),
                value.trim().trim_matches('"').trim_matches('\'').to_owned(),
            );
        }
    }
    (fields, parts.get(2).unwrap().as_str().trim())
}

fn field<'a>(item: &'a Value, key: &str, fallback: &'a str) -> &'a str {
    item[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback)
}

fn metadata(row: &Value) -> Value {
    let d = &row["descriptor"];
    json!({
        "name":field(d,"name",field(row,"id","")), "description":field(d,"description","(no description)"),
        "body_sha256":field(d,"body_sha256",""),"body_chars":d["body_chars"].as_u64().unwrap_or_default(),
        "package_id":row["package_id"], "package_digest": row["package_digest"],
        "contribution_id":row["id"],"descriptor_digest":row["descriptor_digest"],"immutable":true,
    })
}

fn folded(text: &str) -> String {
    text.case_fold().collect()
}

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Search { query: String, limit: Option<usize> },
    Inspect { name: String },
}

#[derive(Clone)]
pub struct Skills {
    root: PathBuf,
}

impl Skills {
    pub fn open(data_root: impl AsRef<Path>) -> Result<Self> {
        Ok(Self::from_root(
            std::path::absolute(data_root)?.join("extensions"),
        ))
    }

    pub(crate) fn from_root(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn list(&self, chat_id: &str) -> Result<Vec<Value>> {
        let mut rows: Vec<_> = catalog::resolved(&self.root, "skills", chat_id)?
            .iter()
            .map(metadata)
            .collect();
        rows.sort_by_cached_key(|row| folded(field(row, "name", "")));
        Ok(rows)
    }

    pub fn count(&self) -> Result<usize> {
        Ok(self.list("")?.len())
    }

    pub fn search(&self, chat_id: &str, query: &str, limit: usize) -> Result<Vec<Value>> {
        let terms = folded(query);
        let terms: BTreeSet<_> = terms
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .filter(|s| !s.is_empty())
            .collect();
        let mut rows = self.list(chat_id)?;
        rows.sort_by_cached_key(|row| {
            let name = folded(field(row, "name", ""));
            let description = folded(field(row, "description", ""));
            let score: usize = terms
                .iter()
                .map(|term| {
                    8 * usize::from(name.contains(term))
                        + 2 * usize::from(description.contains(term))
                })
                .sum();
            Reverse(score)
        });
        rows.truncate(limit.clamp(1, 50));
        Ok(rows)
    }

    pub fn inspect(&self, chat_id: &str, name: &str) -> Result<Option<Value>> {
        let key = folded(name.trim());
        ensure!(!key.is_empty(), "skill name required");
        let Some(row) = catalog::resolved(&self.root, "skills", chat_id)?
            .into_iter()
            .find(|r| {
                folded(field(&r["descriptor"], "name", "")) == key
                    || folded(field(r, "id", "")) == key
            })
        else {
            return Ok(None);
        };
        let resource = catalog::resource(&self.root, &row, "SKILL.md")?;
        let text = resource["text"]
            .as_str()
            .context("skill requires UTF-8 text")?;
        let (_, body) = parse_skill(text);
        let mut result = metadata(&row);
        let normalized = body.replace("\r\n", "\n").replace('\r', "\n");
        ensure!(
            result["body_sha256"] == sha(normalized.as_bytes())
                && result["body_chars"] == normalized.chars().count(),
            "skill metadata does not match the pinned instructions"
        );
        result["instructions"] = body.into();
        Ok(Some(result))
    }

    pub fn invoke(&self, chat_id: &str, args: &Value) -> Result<Value> {
        ensure!(!chat_id.trim().is_empty(), "skills require a chat scope");
        match serde_json::from_value(args.clone())? {
            Request::Search { query, limit } => {
                let limit = limit.unwrap_or(8);
                ensure!(
                    (1..=50).contains(&limit),
                    "skills.search limit must be between 1 and 50"
                );
                Ok(self.search(chat_id, &query, limit)?.into())
            }
            Request::Inspect { name } => self
                .inspect(chat_id, &name)?
                .context("skill is unavailable"),
        }
    }

    pub fn register(&self, registry: &mut ToolRegistry) -> Result<()> {
        let skills = self.clone();
        registry.register(descriptor(), move |call, cancel| {
            let skills = skills.clone();
            Box::pin(async move {
                tokio::task::spawn_blocking(move || {
                    ensure!(!cancel.is_cancelled(), "skills operation cancelled");
                    let result = skills.invoke(&call.chat_id, &call.args)?;
                    ensure!(!cancel.is_cancelled(), "skills operation cancelled");
                    Ok(result)
                })
                .await?
            })
        })
    }
}
