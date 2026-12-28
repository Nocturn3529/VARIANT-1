use serde_json::Value;
use std::collections::HashSet;

pub(super) fn revision(value: &Value) -> Option<u64> {
    value.as_u64().filter(|n| *n < (1 << 53))
}

fn visible(c: char) -> bool {
    !c.is_control()
        && !matches!(c, '\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
}

pub(super) fn token(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|s| (1..=512).contains(&s.len()) && s.trim() == *s && s.chars().all(visible))
}

fn copy(value: &Value, max: usize) -> Option<String> {
    let s = value.as_str()?;
    if s.len() > max * 4 || s.chars().nth(max).is_some() {
        return None;
    }
    Some(
        s.chars()
            .map(|c| {
                if visible(c) || matches!(c, '\n' | '\t') {
                    c
                } else {
                    '\u{fffd}'
                }
            })
            .collect(),
    )
}

fn chat(value: &Value) -> Option<&str> {
    token(value).filter(|s| {
        s.starts_with("childchat_")
            && s.len() > "childchat_".len()
            && s.len() <= 240
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
    })
}

#[derive(PartialEq, Eq)]
pub(crate) struct Agent {
    pub id: String,
    pub chat: String,
    parent_chat: String,
    pub parent: Option<String>,
    pub generation: u64,
    pub name: String,
    pub status: String,
    pub task: String,
    pub outcome: String,
    pub cleanup: Option<String>,
    pub run: Option<String>,
}

impl Agent {
    fn parse(v: &Value, owner: &str) -> Option<Self> {
        let parent_chat = token(&v["parent_chat_id"])?;
        let target = chat(&v["child_chat_id"])?;
        if target == owner || target == parent_chat {
            return None;
        }
        let parent = if parent_chat == owner {
            v["parent_child_id"].is_null().then_some(())?;
            None
        } else {
            chat(&v["parent_chat_id"])?;
            Some(token(&v["parent_child_id"])?.to_owned())
        };
        let outcome = token(&v["outcome"]["status"])?;
        if !matches!(
            outcome,
            "blocked" | "continuing" | "completed" | "unreported"
        ) || v["outcome"]["independently_verified"] != false
        {
            return None;
        }
        let cleanup = match v.get("cleanup")? {
            Value::Null => None,
            c => Some(token(&c["status"])?.to_owned()),
        };
        let run = match &v["run_id"] {
            Value::Null => None,
            id => Some(token(id)?.to_owned()),
        };
        Some(Self {
            id: token(&v["child_id"])?.into(),
            chat: target.into(),
            parent_chat: parent_chat.into(),
            parent,
            generation: revision(&v["run_generation"]).filter(|n| *n > 0)?,
            name: copy(&v["name"], 80)?,
            task: copy(&v["task"], 2000)?,
            status: token(&v["status"])?.into(),
            outcome: outcome.into(),
            cleanup,
            run,
        })
    }
}

pub(crate) struct Snapshot {
    pub rows: Vec<Agent>,
    // Aligned with the visible rows, in milliseconds. A running interval is
    // bounded by the observation, never by time spent looking at the panel.
    pub intervals: Vec<Option<(u64, u64)>>,
    pub total: u64,
    pub active: u64,
    pub blocked: u64,
}

pub(super) fn interval(item: &Value, observed: u64) -> Option<(u64, u64)> {
    if !item["cleanup"].is_null() {
        return None;
    }
    let time = |name: &str| {
        let s = item[name].as_f64()?;
        (s > 0. && s < 253402300800.).then(|| (s * 1000.).round() as u64)
    };
    let start = time("started_at")?;
    let end = if item["status"] == "running" && item["completed_at"].is_null() {
        observed
    } else {
        time("completed_at")?
    };
    (start <= end && end <= observed).then_some((start, end))
}

impl Snapshot {
    pub(super) fn parse(msg: &Value, owner: &str) -> Option<Self> {
        if msg["type"] != "children:snapshot" || msg["schema"] != "variant1.children-snapshot.v1" {
            return None;
        }
        let total = revision(&msg["total"])?;
        let active = revision(&msg["active"])?;
        let blocked = revision(&msg["blocked"])?;
        let items = msg["children"].as_array()?;
        if active > total
            || blocked > total
            || items.len() as u64 != total.min(100)
            || msg["truncated"] != (total > 100)
        {
            return None;
        }
        let mut ids = HashSet::new();
        let mut chats = HashSet::new();
        let mut rows = Vec::new();
        for v in items {
            if !ids.insert(token(&v["child_id"])?) || !chats.insert(chat(&v["child_chat_id"])?) {
                return None;
            }
            rows.push(Agent::parse(v, owner)?);
        }
        let mut omitted = HashSet::new();
        for (index, agent) in rows.iter().enumerate() {
            let mut current = agent;
            let mut seen = HashSet::new();
            while let Some(id) = &current.parent {
                if !seen.insert(id) {
                    return None;
                }
                let Some(next) = rows.iter().find(|a| &a.id == id) else {
                    if total <= 100 || chats.contains(current.parent_chat.as_str()) {
                        return None;
                    }
                    omitted.insert(index);
                    break;
                };
                if next.chat != current.parent_chat {
                    return None;
                }
                current = next;
            }
        }
        let observed = chrono::Utc::now().timestamp_millis().max(0) as u64;
        let (rows, intervals) = rows
            .into_iter()
            .enumerate()
            .filter(|(i, _)| !omitted.contains(i))
            .map(|(i, row)| (row, interval(&items[i], observed)))
            .unzip();
        Some(Self {
            rows,
            intervals,
            total,
            active,
            blocked,
        })
    }
}

pub(crate) struct Activity {
    pub kind: String,
    pub status: String,
    pub run: Option<String>,
}

pub(crate) struct Receipt {
    pub kind: String,
    pub status: &'static str,
}

pub(crate) struct Receipts {
    pub rows: Vec<Receipt>,
    pub truncated: bool,
}

impl Receipts {
    fn parse(value: &Value, owner: &str, agent: &Agent) -> Option<Self> {
        let run = agent.run.as_deref()?;
        if agent.parent.is_some()
            || agent.parent_chat != owner
            || !crate::local_models::hex(run, 48)
            || value.as_object()?.len() != 8
            || value["schema"] != "variant1.child-receipts.v1"
            || value["parent_chat_id"] != owner
            || value["child_id"] != agent.id
            || value["child_chat_id"] != agent.chat
            || value["run_id"] != run
            || value["run_generation"] != agent.generation
        {
            return None;
        }
        let items = value["items"]
            .as_array()
            .filter(|items| items.len() <= 50)?;
        let mut ids = HashSet::new();
        let mut rows = Vec::with_capacity(items.len());
        for item in items {
            let id = item["receipt_id"].as_str()?;
            let kind = item["kind"].as_str()?;
            if item.as_object()?.len() != 3
                || !crate::local_models::hex(id, 64)
                || !ids.insert(id)
                || !matches!(
                    kind,
                    "read_file"
                        | "glob"
                        | "grep"
                        | "run_command"
                        | "artifacts"
                        | "web_search"
                        | "skills"
                        | "session"
                        | "remote_handle_dispatch"
                        | "other"
                )
            {
                return None;
            }
            rows.push(Receipt {
                kind: kind.into(),
                status: match item["status"].as_str()? {
                    "ok" => "Succeeded",
                    "failed" => "Failed",
                    "unknown_effect" => "Effect unknown",
                    "pending" => "Pending",
                    _ => return None,
                },
            });
        }
        Some(Self {
            rows,
            truncated: value["truncated"].as_bool()?,
        })
    }
}

pub(crate) struct Detail {
    pub index: usize,
    pub summary: String,
    pub report: String,
    pub truncated: bool,
    pub activity: Vec<Activity>,
    pub more_activity: bool,
    pub receipts: Option<Receipts>,
    pub error: String,
    pub reason: String,
}
impl Detail {
    pub(super) fn parse(msg: &Value, owner: &str, agent: &Agent, index: usize) -> Option<Self> {
        let item = &msg["child"];
        if msg["type"] != "children:detail"
            || msg["schema"] != "variant1.child-detail.v1"
            || msg["activity_provenance"] != "canonical_work_operations"
            || agent.cleanup.is_some()
            || Agent::parse(item, owner)? != *agent
        {
            return None;
        }
        let rows = msg["activity"].as_array()?;
        if rows.len() > 50 {
            return None;
        }
        let mut ids = HashSet::new();
        let mut activity = Vec::new();
        for op in rows {
            let scope = &op["scope"];
            if scope["chat_id"] != agent.chat
                || scope["run_id"] != op["run_id"]
                || !ids.insert(token(&op["operation_id"])?)
            {
                return None;
            }
            let run = match &scope["run_id"] {
                Value::Null => None,
                s if s == "" => None,
                s => Some(token(s)?.to_owned()),
            };
            activity.push(Activity {
                kind: token(&op["kind"])?.into(),
                status: token(&op["status"])?.into(),
                run,
            });
        }
        let summary = match item["outcome"].get("summary") {
            None => String::new(),
            Some(v) => copy(v, 4000)?,
        };
        Some(Self {
            index,
            summary,
            report: copy(&item["report"], 16000)?,
            truncated: item["report_truncated"].as_bool()?,
            activity,
            more_activity: msg["truncated"].as_bool()?,
            receipts: Receipts::parse(&msg["native_receipts"], owner, agent),
            error: copy(&item["error"], 2000)?,
            reason: copy(&item["terminal_reason"], 80)?,
        })
    }
}
