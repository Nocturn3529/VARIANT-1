mod annotations;
mod append;
mod attachments;
mod changes;
mod checkpoints;
mod context;
mod context_view;
mod display;
mod gateway;
mod history;
pub mod interactive;
mod metadata;
mod notebook;
mod peer;
mod project;
mod projection;
mod receipts;
mod schema;
mod search;
mod state;
mod store;
mod transcript;

pub use attachments::ChatInput;
pub(crate) use checkpoints::path as checkpoint_path;
pub(crate) use store::{id, now};
pub use store::{DeletionPlan, ModelSwitch, SessionHead, SessionStore};
pub use transcript::pages::{HistoryCursor, HistoryPage};

use anyhow::{ensure, Result};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::cell::OnceCell;
use std::path::{Path, PathBuf};
use std::time::Duration;

const SCHEMA_VERSION: i64 = 2;
const ANCESTRY: &str = "
    WITH RECURSIVE ancestry(node_id) AS (
        SELECT ? UNION
        SELECT e.from_node_id FROM ancestry a CROSS JOIN conversation_edge e
        WHERE e.to_node_id=a.node_id AND e.conversation_id=? AND e.from_node_id IS NOT NULL
    )";

#[derive(Clone)]
pub struct SessionReader {
    pub(crate) conversations: PathBuf,
    peers: PathBuf,
    owner: Option<SessionStore>,
}

struct Snapshot<'a> {
    db: &'a Connection,
    peer_path: &'a Path,
    peers: OnceCell<Result<Option<Connection>>>,
    fts: bool,
}

fn open_read_only(path: &Path) -> Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let db = Connection::open_with_flags(path, flags)?;
    db.busy_timeout(Duration::from_secs(30))?;
    db.pragma_update(None, "query_only", true)?;
    Ok(db)
}

fn field(msg: &Value, key: &str) -> String {
    match &msg[key] {
        Value::Null | Value::Bool(false) => String::new(),
        Value::Number(n) if n.as_f64() == Some(0.0) => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(true) => "True".into(),
        Value::Array(v) if v.is_empty() => String::new(),
        Value::Object(v) if v.is_empty() => String::new(),
        other => other.to_string(),
    }
}

pub(crate) fn hidden_mention_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{ad}' | '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{fffd}'
        )
}

fn trimmed(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

fn search_results(query: &str, items: Vec<Value>, request: &Value) -> Value {
    let mut frame = json!({"type":"chat:search:results","query":query,"items":items});
    if let Some(id) = request
        .as_str()
        .filter(|v| !v.is_empty() && v.chars().count() <= 512)
    {
        frame["request_id"] = json!(id);
    }
    frame
}

fn limit(value: &Value) -> usize {
    let n = match value {
        Value::Number(n) if n.as_f64() != Some(0.0) => n.as_f64().map(|v| v as i64),
        Value::String(s) => trimmed(s).parse().ok(),
        Value::Bool(true) => Some(1),
        _ => None,
    };
    n.unwrap_or(12).clamp(1, 30) as usize
}

fn validate_version(db: &Connection) -> Result<()> {
    let version: i64 = db.query_row(
        "SELECT max(version) FROM conversation_schema_migration",
        [],
        |row| row.get(0),
    )?;
    ensure!(version == SCHEMA_VERSION, "unsupported conversation schema");
    Ok(())
}

fn has_fts(db: &Connection) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='conversation_node_fts')",
        [], |row| row.get(0),
    )?)
}

impl SessionReader {
    pub fn from_profile(profile: impl AsRef<Path>) -> Self {
        let root = profile.as_ref().join("data");
        let conversations = std::env::var_os("VARIANT1_CONVERSATION_DB")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join("conversations/conversations.sqlite3"));
        Self {
            conversations,
            peers: profile
                .as_ref()
                .canonicalize()
                .unwrap_or_else(|_| profile.as_ref().to_owned())
                .join("data/astb/astb.sqlite3"),
            owner: None,
        }
    }

    fn read<T>(&self, action: impl FnOnce(&Snapshot<'_>) -> Result<T>) -> Result<T> {
        if let Some(store) = &self.owner {
            return store.read(action);
        }
        let mut db = open_read_only(&self.conversations)?;
        let tx = db.transaction()?;
        validate_version(&tx)?;
        action(&Snapshot {
            db: &tx,
            peer_path: &self.peers,
            peers: OnceCell::new(),
            fts: has_fts(&tx)?,
        })
    }

    pub async fn handle(&self, msg: &Value, pinned_chat_id: Option<&str>) -> Option<Value> {
        let kind = msg.get("type")?.as_str()?;
        if !matches!(kind, "chat:search" | "chat:history:around") {
            return None;
        }
        let sid = field(msg, "session_id");
        let chat = field(msg, "chat_id");
        if let Some(owner) = pinned_chat_id {
            if [&sid, &chat]
                .iter()
                .any(|id| !trimmed(id).is_empty() && trimmed(id) != owner)
            {
                return Some(json!({"type":"error","error":"detached_chat_owner_mismatch"}));
            }
        }
        let request: String = field(msg, "request_id").chars().take(512).collect();
        let error = || {
            let session = [&sid, &chat]
                .into_iter()
                .find(|s| !s.is_empty())
                .cloned()
                .unwrap_or_else(|| field(msg, "id"));
            json!({"type":"error", "error":format!("handler_failed:{kind}"),
                   "request_id":request, "session_id":session})
        };
        let reader = self.clone();
        let query = field(msg, "query");
        if kind == "chat:search" {
            let key = &msg["request_id"];
            if trimmed(&query).is_empty() {
                return Some(search_results(&query, vec![], key));
            }
            let cap = limit(&msg["limit"]);
            let owner = pinned_chat_id.map(str::to_owned);
            let result = tokio::task::spawn_blocking(move || -> Result<_> {
                let term = trimmed(&query);
                ensure!(
                    term.chars().count() <= 1000 && !term.contains('\0'),
                    "invalid query"
                );
                let items = reader.read(|db| db.search(term, cap, owner.as_deref()))?;
                Ok((query, items))
            })
            .await;
            return Some(
                result
                    .ok()
                    .and_then(Result::ok)
                    .map(|(query, items)| search_results(&query, items, key))
                    .unwrap_or_else(error),
            );
        }
        let node = field(msg, "node_id");
        let mut reply = json!({"type":"chat:history:window", "session_id":sid, "request_id":request,
            "node_id":node.chars().take(512).collect::<String>()});
        if !sid.is_empty() && !request.is_empty() && !node.is_empty() && node.chars().count() <= 512
        {
            let session = sid.clone();
            let result = tokio::task::spawn_blocking(move || {
                let query: String = trimmed(&query).chars().take(1000).collect();
                reader.read(|db| db.window(&session, &node, &query))
            })
            .await;
            match result {
                Ok(Ok(Some(window)))
                    if msg.get("expected_branch_id").is_none_or(|branch| {
                        branch.as_str() == Some(&window.branch_id) && !window.branch_id.is_empty()
                    }) =>
                {
                    reply["branch_id"] = json!(window.branch_id);
                    reply["messages"] = Value::Array(window.messages);
                    reply["has_before"] = json!(window.has_before);
                    reply["has_after"] = json!(window.has_after);
                    return Some(reply);
                }
                Ok(Ok(_)) => {}
                _ => return Some(error()),
            }
        }
        reply["error"] = json!("history_node_unavailable");
        reply["messages"] = json!([]);
        Some(reply)
    }
}
