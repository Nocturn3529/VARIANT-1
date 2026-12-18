mod agent;
pub mod bridge;
mod change;
pub use agent::{descriptor, read_descriptor};
pub use change::Change;
mod discovery;
mod mentions;
mod messages;
mod send;
mod store;

use crate::sessions::SessionStore;
use anyhow::{ensure, Result};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, OnceLock};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Clone)]
pub struct PeerService {
    database: PathBuf,
    sessions: SessionStore,
    writer: Arc<Mutex<Option<store::Writer>>>,
    observer: Arc<OnceLock<change::Observer>>,
    bridge: Arc<bridge::Operator>,
}

struct Snapshot<'a> {
    db: Option<&'a Connection>,
    tables: HashSet<String>,
    sessions: &'a SessionStore,
    busy: &'a [String],
}

#[derive(Debug)]
struct Failure {
    code: &'static str,
    message: String,
    commit_state: &'static str,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Failure {}

fn failure(code: &'static str, message: impl Into<String>) -> anyhow::Error {
    Failure {
        code,
        message: message.into(),
        commit_state: "not_committed",
    }
    .into()
}

fn invalid(message: impl Into<String>) -> anyhow::Error {
    failure("peer_request_failed", message)
}

fn error_json(error: anyhow::Error) -> Value {
    match error.downcast_ref::<Failure>() {
        Some(f) => json!({"code": f.code, "message":f.message,"commit_state":f.commit_state}),
        None => {
            json!({"code":"peer_request_failed","message":"Peer store unavailable","commit_state":"not_committed"})
        }
    }
}

fn field(value: &Value) -> String {
    match value {
        Value::Null | Value::Bool(false) => String::new(),
        Value::Bool(true) => "True".into(),
        Value::Number(n) if n.as_f64() == Some(0.0) => String::new(),
        Value::String(s) => s.clone(),
        Value::Array(v) if v.is_empty() => String::new(),
        Value::Object(v) if v.is_empty() => String::new(),
        other => other.to_string(),
    }
}

fn text<'a>(msg: &'a Value, name: &str) -> Result<&'a str> {
    msg[name]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid(format!("{name} must be a nonempty string")))
}

fn number(value: &Value, default: i64, maximum: i64) -> Result<i64> {
    match value {
        Value::Null => Ok(default),
        Value::Number(n) if n.as_u64().is_some() => {
            Ok(n.as_u64().unwrap().min(maximum as u64) as i64)
        }
        Value::Number(n) if n.as_str().bytes().all(|b| b.is_ascii_digit()) => Ok(maximum),
        _ => Err(invalid("cursor and limit must be non-negative integers")),
    }
}

fn object(raw: &str) -> Value {
    serde_json::from_str::<Value>(raw)
        .ok()
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}))
}

impl PeerService {
    pub fn open(profile: impl AsRef<Path>, sessions: &SessionStore) -> Result<Self> {
        ensure!(
            profile.as_ref().is_absolute(),
            "peer profile path must be absolute"
        );
        let database = profile
            .as_ref()
            .canonicalize()?
            .join("data/astb/astb.sqlite3");
        Ok(Self {
            database,
            sessions: sessions.clone(),
            writer: Arc::default(),
            observer: Arc::default(),
            bridge: Arc::default(),
        })
    }

    pub async fn handle(
        &self,
        msg: &Value,
        pinned_chat_id: Option<&str>,
        busy_chats: &[String],
    ) -> Option<Value> {
        let operation = msg["type"].as_str()?.strip_prefix("peers:")?;
        let chat = field(&msg["chat_id"]);
        let request = field(&msg["request_id"]);
        if pinned_chat_id.is_some_and(|owner| !chat.trim().is_empty() && owner != chat.trim()) {
            return Some(json!({"type":"error","error":"detached_chat_owner_mismatch"}));
        }
        let mut reply = json!({"type":"peers:result","operation":operation,
            "chat_id":chat.trim(), "request_id":request.trim(), "ok":false});
        let service = self.clone();
        let msg = msg.clone();
        let busy = busy_chats.to_vec();
        let result = tokio::task::spawn_blocking(move || service.execute(&msg, &busy)).await;
        match result {
            Ok(Ok(value)) => {
                reply["ok"] = true.into();
                reply["result"] = value;
            }
            Ok(Err(e)) => reply["error"] = error_json(e),
            Err(_) => {
                reply["error"] = json!({"code":"peer_request_failed","message":"Peer service interrupted","commit_state":"unknown"})
            }
        }
        Some(reply)
    }

    fn read_db(&self) -> Result<Option<Connection>> {
        if !store::checked(&self.database, false)? {
            return Ok(None);
        }
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        let db = Connection::open_with_flags(&self.database, flags)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF; BEGIN;")?;
        Ok(Some(db))
    }

    fn execute(&self, msg: &Value, busy: &[String]) -> Result<Value> {
        let chat = text(msg, "chat_id")?;
        let request = text(msg, "request_id")?;
        if request.chars().count() > 512 {
            return Err(invalid("request_id exceeds 512 characters"));
        }
        if self.sessions.get_session_metadata(chat)?.is_none() {
            return Err(invalid("Unknown chat"));
        }
        let source = format!("chat:{chat}");
        if matches!(msg["type"].as_str(), Some("peers:send" | "peers:reply")) {
            return self.send(&source, msg, busy);
        }
        match msg["type"].as_str() {
            Some("peers:grok:status") => return self.bridge.status(chat),
            Some("peers:grok:delivery") => return self.bridge.delivery(chat, msg),
            _ => {}
        }
        let db = self.read_db()?;
        let view = Snapshot::new(db.as_ref(), &self.sessions, busy)?;
        match msg["type"].as_str() {
            Some("peers:list") => view.list(msg, 100),
            Some("peers:get") => view.get(text(msg, "peer_id")?),
            Some("peers:inbox") => view.messages(&source, msg, None),
            Some("peers:history") => {
                let other = text(msg, "other_peer_id")?;
                view.get(other)?;
                view.messages(&source, msg, Some(other))
            }
            Some("peers:inspect") => view.inspect(&source, msg),
            _ => Err(failure(
                "peer_unavailable",
                "This peer operation is unavailable on the native host",
            )),
        }
    }
}

impl<'a> Snapshot<'a> {
    fn new(
        db: Option<&'a Connection>,
        sessions: &'a SessionStore,
        busy: &'a [String],
    ) -> Result<Self> {
        let tables = if let Some(db) = db {
            let mut stmt = db.prepare("SELECT name FROM sqlite_schema WHERE type='table' AND (name GLOB 'peer_*' OR name GLOB 'astb_*')")?;
            let names = stmt.query_map([], |row| row.get(0))?;
            names.collect::<rusqlite::Result<HashSet<String>>>()?
        } else {
            HashSet::new()
        };
        Ok(Self {
            db,
            tables,
            sessions,
            busy,
        })
    }

    fn table(&self, name: &str) -> Option<&Connection> {
        self.db.filter(|_| self.tables.contains(name))
    }
}
