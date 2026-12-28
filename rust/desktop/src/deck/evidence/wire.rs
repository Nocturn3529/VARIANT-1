use crate::local_models::hex;
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashSet;

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Patch,
    Cell,
    Artifact,
    Check,
    Tool,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    UnknownEffect,
    Pending,
    Error,
    Cancelled,
    Ok,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Verification {
    Current,
    Changed,
    Missing,
    Unverified,
    Earlier,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Action {
    Add,
    Update,
    Delete,
}

#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Item {
    pub id: String,
    pub kind: Kind,
    pub status: Status,
    pub label: String,
    pub path: Option<String>,
    pub action: Option<Action>,
    pub verification: Option<Verification>,
    pub artifact_ref: Option<String>,
    pub execution_count: Option<u64>,
    pub sequence: Option<u64>,
    pub generation: Option<u64>,
    pub exit_code: Option<i64>,
    pub result_preview: Option<String>,
}

fn unsafe_char(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn relative(path: &str) -> bool {
    path.len() <= 1024
        && !path.contains(['\\', ':'])
        && !path.chars().any(unsafe_char)
        && path.split('/').all(|part| {
            !matches!(part, "" | "." | "..")
                && !part.eq_ignore_ascii_case(".git")
                && !part.starts_with(".variant1-patch-")
        })
}

impl Item {
    fn valid(&self) -> bool {
        hex(&self.id, 64)
            && !self.label.trim().is_empty()
            && self.label.chars().count() <= 80
            && !self.label.chars().any(unsafe_char)
            && self
                .path
                .as_deref()
                .is_none_or(|s| matches!(self.kind, Kind::Patch | Kind::Artifact) && relative(s))
            && (self.action.is_none() || self.kind == Kind::Patch)
            && (self.verification != Some(Verification::Current)
                || match self.kind {
                    Kind::Cell => self.artifact_ref.is_some(),
                    Kind::Patch => self.path.is_some(),
                    Kind::Artifact => self.path.is_some() || self.artifact_ref.is_some(),
                    Kind::Tool | Kind::Check => false,
                })
            && (self.exit_code.is_none() || self.kind == Kind::Check)
            && self.artifact_ref.as_deref().is_none_or(|s| {
                matches!(self.kind, Kind::Cell | Kind::Artifact)
                    && s.strip_prefix("artifact://sha256/")
                        .is_some_and(|id| hex(id, 64))
            })
            && [self.execution_count, self.sequence, self.generation]
                .into_iter()
                .flatten()
                .all(|n| self.kind == Kind::Cell && n < 1 << 53)
            && self.result_preview.as_deref().is_none_or(|s| {
                self.kind == Kind::Cell
                    && self.artifact_ref.is_some()
                    && s.chars().count() <= 800
                    && !s
                        .chars()
                        .any(|c| unsafe_char(c) && !matches!(c, '\n' | '\t'))
            })
    }

    fn priority(&self) -> u8 {
        match self.status {
            Status::UnknownEffect => 0,
            Status::Pending => 1,
            Status::Error => 2,
            _ if matches!(
                self.verification,
                Some(Verification::Missing | Verification::Changed | Verification::Earlier)
            ) =>
            {
                3
            }
            _ => 4,
        }
    }
}

pub(crate) struct Report {
    pub items: Vec<Item>,
    pub truncated: bool,
}

impl Report {
    pub(super) fn parse(frame: &Value, branch: &str, revision: i64) -> Option<Self> {
        if frame["type"] != "chat:changes"
            || frame["ok"] != true
            || frame["branch_id"] != branch
            || frame["project_revision"].as_i64() != Some(revision)
            || frame
                .get("chat_id")
                .is_some_and(|id| *id != frame["session_id"])
            || frame.get("error").is_some()
        {
            return None;
        }
        let rows = frame["items"].as_array().filter(|rows| rows.len() <= 64)?;
        let mut items = Vec::with_capacity(rows.len());
        let mut ids = HashSet::new();
        for row in rows {
            let item = Item::deserialize(row).ok()?;
            if !item.valid() || !ids.insert(item.id.clone()) {
                return None;
            }
            items.push(item);
        }
        items.sort_by_key(Item::priority);
        Some(Self {
            items,
            truncated: frame["truncated"].as_bool()?,
        })
    }
}
