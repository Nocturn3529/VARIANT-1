use super::{field, ChatInput};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

const MAX_TABS: usize = 8;
const UNAVAILABLE: &str =
    "[Mentioned browser tab is unavailable in this chat. Do not substitute another tab.]";

fn clean_id(raw: &str) -> Option<&str> {
    let id = raw.trim();
    let suffix = id
        .strip_prefix("url:")
        .or_else(|| id.strip_prefix("popup:"))
        .unwrap_or(id);
    (!suffix.is_empty()
        && id.len() <= 200
        && suffix
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_')))
    .then_some(id)
}

fn one_line(raw: &str, limit: usize) -> String {
    super::super::append::normalized(raw, limit)
}

pub(super) fn reference(raw: &Value) -> Option<Value> {
    let id = clean_id(field(raw, "tab_id"))?;
    let title = one_line(field(raw, "title"), 300);
    let url = one_line(field(raw, "url"), 2000);
    if !url.is_empty()
        && url != "about:blank"
        && !url.starts_with("https://")
        && !url.starts_with("http://")
    {
        return None;
    }
    Some(json!({"tab_id":id,"title":title,"url":url}))
}

fn inventory<'a>(sid: &str, raw: &'a Value) -> Option<HashMap<&'a str, &'a Value>> {
    if raw.get("ok").is_some_and(|ok| ok != true) {
        return None;
    }
    let rows = raw["tabs"].as_array().filter(|rows| rows.len() <= 256)?;
    let mut by_id = HashMap::new();
    for row in rows {
        let id = row.get("id").or_else(|| row.get("tab_id"))?.as_str()?;
        if clean_id(id) != Some(id)
            || row.get("tab_id").is_some_and(|v| v != id)
            || row["owner_chat_id"] != sid
            || by_id.insert(id, row).is_some()
        {
            return None;
        }
    }
    Some(by_id)
}

fn eligible_url(raw: &str) -> bool {
    if raw.len() > 8192 || raw.chars().count() > 2000 {
        return false;
    }
    let Ok(url) = reqwest::Url::parse(raw) else {
        return false;
    };
    matches!(url.scheme(), "http" | "https")
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && url.as_str() == raw
        && !url.query_pairs().any(|(key, _)| {
            let key = key.to_ascii_lowercase();
            [
                "key",
                "token",
                "secret",
                "signature",
                "password",
                "session",
                "code",
                "auth",
                "ticket",
                "credential",
                "assertion",
            ]
            .iter()
            .any(|m| key.contains(m))
        })
}

fn current_document(sid: &str, raw: &Value, live: &Value) -> bool {
    raw.as_object().is_some_and(|row| row.len() == 6)
        && raw["owner_chat_id"] == sid
        && raw["tab_id"]
            .as_str()
            .is_some_and(|id| clean_id(id) == Some(id))
        && raw["title"].as_str().is_some_and(|title| {
            title.chars().take(161).count() <= 160
                && !title.chars().any(crate::sessions::hidden_mention_char)
        })
        && raw["url"].as_str().is_some_and(eligible_url)
        && raw["document_epoch"].as_u64().is_some_and(|n| n > 0)
        && raw["document_epoch"] == live["document_epoch"]
        && live["loading"] == false
        && live["document_ready"] == true
}

impl ChatInput {
    pub fn add_tab_references(
        &mut self,
        sid: &str,
        references: &Value,
        tab_inventory: &Value,
    ) -> Result<()> {
        ensure!(self.owner == sid, "chat ownership changed");
        if references.is_null() {
            return Ok(());
        }
        let rows = references
            .as_array()
            .context("references must be an array")?;
        ensure!(rows.len() <= MAX_TABS, "too many browser references");
        if rows.is_empty() {
            return Ok(());
        }
        ensure!(!self.referenced, "browser references already added");
        let live = inventory(sid, tab_inventory).unwrap_or_default();
        let mut seen = HashSet::new();
        let mut notes = Vec::new();
        let mut chips = Vec::new();
        for raw in rows {
            let strict = raw["kind"] == "embedded_tab";
            ensure!(
                (strict || raw["kind"] == "browser_tab")
                    && ["tab_id", "owner_chat_id", "url", "title"]
                        .iter()
                        .all(|key| raw[key].is_null() || raw[key].is_string()),
                "invalid browser reference"
            );
            let claimed = field(raw, "owner_chat_id");
            if strict {
                ensure!(claimed == sid, "tab owner changed");
            }
            if !claimed.is_empty() && claimed != sid {
                notes.push(UNAVAILABLE.to_owned());
                continue;
            }
            let mut chip = reference(raw).context("invalid browser reference")?;
            let id = field(&chip, "tab_id");
            ensure!(seen.insert(id.to_owned()), "duplicate browser reference");
            let title = field(&chip, "title");
            let url = field(&chip, "url");
            let same = live.get(id).is_some_and(|tab| {
                tab["title"].is_string()
                    && tab["url"].is_string()
                    && field(tab, "title") == field(raw, "title")
                    && field(tab, "url") == field(raw, "url")
                    && field(raw, "title").chars().count() <= 300
                    && field(raw, "url").chars().count() <= 2000
            });
            if strict {
                ensure!(
                    same && live
                        .get(id)
                        .is_some_and(|tab| current_document(sid, raw, tab)),
                    "document changed"
                );
            }
            let note = if same {
                format!("[Mentioned browser tab {id}: {title}]\nURL: {url}\nRead this chat's exact built-in tab with browser.read(tab_id='{id}'). Verify its URL and title before acting. If it changed or closed, stop and report that.")
            } else {
                format!("[Mentioned browser tab {id} is unavailable: {title}]\nURL: {url}\nIt was closed or changed after the user mentioned it. Do not use or open a different tab in its place; tell the user it is unavailable.")
            };
            notes.push(note);
            let name = [title, url, id]
                .into_iter()
                .find(|s| !s.is_empty())
                .unwrap_or_default()
                .to_owned();
            chip["name"] = name.into();
            chip["kind"] = "browser_tab".into();
            chips.push(chip);
        }
        let text = match &mut self.content {
            Value::String(text) => text,
            Value::Array(parts) => match parts.first_mut().map(|v| &mut v["text"]) {
                Some(Value::String(text)) => text,
                _ => anyhow::bail!("invalid chat content"),
            },
            _ => anyhow::bail!("invalid chat content"),
        };
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&notes.join("\n\n"));
        if self.display_text.is_empty() {
            self.display_text = match chips.len() {
                0 => "Browser tab unavailable".into(),
                1 => "Mentioned a browser tab".into(),
                count => format!("Mentioned {count} browser tabs"),
            };
        }
        self.attachments.extend(chips);
        self.referenced = true;
        Ok(())
    }
}
