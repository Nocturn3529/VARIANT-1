use serde_json::Value;
use std::{collections::HashSet, path::Path};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Kind {
    Terminal,
    Process,
}

impl Kind {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Terminal => "terminal",
            Self::Process => "process",
        }
    }

    pub(super) fn id_field(self) -> &'static str {
        match self {
            Self::Terminal => "terminal_id",
            Self::Process => "process_id",
        }
    }

    pub(super) fn read(self) -> &'static str {
        match self {
            Self::Terminal => "read",
            Self::Process => "logs",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    pub kind: Kind,
    pub id: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Pty,
    Pipes,
    Process,
}

pub struct Entry {
    pub key: Key,
    pub label: String,
    pub cwd: String,
    pub state: String,
    pub mode: Mode,
    pub pid: Option<u64>,
    pub code: Option<i64>,
    pub end: u64,
    pub revision: u64,
    pub(super) size: Option<super::Dimensions>,
    pub(super) viewport: Option<super::Dimensions>,
    pub(super) chat_owned: bool,
}

fn title(value: &str) -> String {
    value
        .chars()
        .filter(|c| !c.is_control() && !matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
        .take(140)
        .collect()
}

fn owner_matches(value: &Value, chat: &str) -> bool {
    !chat.is_empty()
        && value["scope"]["chat_id"] == chat
        && value["kind"].as_str().is_some_and(|k| !k.is_empty())
        && value["id"].as_str().is_some_and(|id| !id.is_empty())
        && (value["kind"] != "chat" || value["id"] == chat)
}

impl Entry {
    pub fn live(&self) -> bool {
        matches!(
            self.state.as_str(),
            "starting" | "restarting" | "running" | "healthy" | "terminating"
        )
    }

    pub fn running(&self) -> bool {
        self.pid.is_some()
            && self.revision > 0
            && matches!(self.state.as_str(), "running" | "healthy")
    }

    pub(super) fn parse(chat: &str, kind: Kind, row: &Value) -> Option<Self> {
        let id = row["id"].as_str()?;
        if id.is_empty()
            || id.len() > 512
            || id.trim() != id
            || id.chars().any(char::is_control)
            || row["schema"] != format!("variant1.execution-{}.v1", kind.name())
            || !owner_matches(&row["owner"], chat)
            || row.get("chat_id").is_some_and(|v| v != chat)
        {
            return None;
        }
        let (mode, label, folder) = match kind {
            Kind::Terminal => {
                let mode = match (
                    row["transport"].as_str()?,
                    row["capabilities"]["true_pty"].as_bool()?,
                ) {
                    ("posix_pty" | "conpty", true) => Mode::Pty,
                    ("pipe" | "pipe_fallback", false) => Mode::Pipes,
                    _ => return None,
                };
                (mode, title(row["profile"].as_str()?), row["cwd"].as_str()?)
            }
            Kind::Process => {
                let recipe = &row["recipe"];
                let command = recipe["argv"][0].as_str()?;
                let name = Path::new(command)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("Process");
                (Mode::Process, title(name), recipe["cwd"].as_str()?)
            }
        };
        let state = row["state"].as_str()?;
        if !matches!(
            state,
            "starting"
                | "running"
                | "exited"
                | "terminating"
                | "terminated"
                | "failed"
                | "unknown_effect"
        ) && !(kind == Kind::Process && matches!(state, "healthy" | "restarting"))
        {
            return None;
        }
        Some(Self {
            key: Key {
                kind,
                id: id.into(),
            },
            label,
            mode,
            cwd: folder
                .chars()
                .map(|c| {
                    if c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
                    {
                        '�'
                    } else {
                        c
                    }
                })
                .collect(),
            state: state.into(),
            pid: row["pid"].as_u64().filter(|id| *id > 0),
            code: row["exit_code"].as_i64(),
            end: row["output_cursor"].as_u64()?,
            revision: row["revision"].as_u64()?,
            size: super::Dimensions::parse(row, mode),
            viewport: super::Dimensions::reported(row),
            chat_owned: row["owner"]["kind"] == "chat",
        })
    }
}

pub(super) fn inventory(chat: &str, frame: &Value) -> Option<Vec<Entry>> {
    if frame["type"] != "execution:snapshot"
        || frame["schema"] != "variant1.execution-snapshot.v1"
        || frame["chat_id"] != chat
        || frame["scope"]["chat_id"] != chat
    {
        return None;
    }
    let mut keys = HashSet::new();
    let mut rows = Vec::new();
    for (kind, name) in [(Kind::Terminal, "terminals"), (Kind::Process, "processes")] {
        let items = frame[name].as_array().filter(|items| items.len() <= 200)?;
        for item in items {
            let row = Entry::parse(chat, kind, item)?;
            if !keys.insert(row.key.clone()) {
                return None;
            }
            rows.push(row);
        }
    }
    rows.sort_by_key(|r| !r.live());
    Some(rows)
}
