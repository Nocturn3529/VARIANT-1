mod automations;
mod child_activity;
mod events;
mod interactions;
mod jobs;
mod records;
mod recovery;
mod service;
mod store;

pub use automations::{AutomationService, Webhook};
pub use child_activity::ChildChanges;
pub use jobs::Lease;
pub use service::{job_metadata, JobCommit, JobContext, JobOutcome, WorkService};

use anyhow::{ensure, Context, Result};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const NATIVE_EXTENSION_PACKAGE_JOB: &str = "extension.package.native.v2";
pub const EXTENSION_PACKAGE_JOB: &str = "extension.package.v2";

fn public_kind(kind: &mut Value) {
    if kind == NATIVE_EXTENSION_PACKAGE_JOB {
        *kind = EXTENSION_PACKAGE_JOB.into();
    }
}

pub fn public_job(mut job: Value) -> Value {
    public_kind(&mut job["kind"]);
    job
}

#[derive(Clone)]
pub struct WorkReader {
    profile: PathBuf,
    pub(crate) database: PathBuf,
}

enum View {
    Snapshot,
    Events,
    Jobs { kind: String, statuses: Vec<String> },
}

struct Query {
    view: View,
    chat: String,
    after: i64,
    limit: usize,
}

#[derive(Default)]
struct Page {
    cursor: i64,
    events: Vec<Value>,
    jobs: Vec<Value>,
}

fn empty(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => true,
        Value::Bool(true) => false,
        Value::Number(n) => n.as_f64() == Some(0.0),
        Value::String(s) => s.is_empty(),
        Value::Array(items) => items.is_empty(),
        Value::Object(fields) => fields.is_empty(),
    }
}

fn text(value: &Value) -> String {
    match value {
        value if empty(value) => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(true) => "True".into(),
        value => value.to_string(),
    }
}

fn failure(msg: &Value, kind: &str) -> Value {
    let session = ["session_id", "chat_id", "id"]
        .iter()
        .map(|key| text(&msg[*key]))
        .find(|s| !s.is_empty())
        .unwrap_or_default();
    json!({
        "type":"error", "error":format!("handler_failed:{kind}"),
        "request_id":text(&msg["request_id"]).chars().take(512).collect::<String>(), "session_id":session,
    })
}

fn validate_schema(db: &Connection) -> Result<()> {
    let supported: bool = db.query_row(
        "SELECT max(version) <= 6 AND max(version = 5) FROM work_schema_migration",
        [],
        |row| row.get(0),
    )?;
    ensure!(supported, "unsupported work schema");
    Ok(())
}

fn integer(value: &Value, default: i64) -> Result<i64> {
    match value {
        value if empty(value) => Ok(default),
        Value::Bool(true) => Ok(1),
        Value::String(s) => Ok(s.trim().parse()?),
        Value::Number(n) => match n.as_i64() {
            Some(v) => Ok(v),
            None => {
                let v = n.as_f64().context("invalid number")?;
                ensure!(v < i64::MAX as f64, "integer out of range");
                Ok(v as i64)
            }
        },
        _ => anyhow::bail!("invalid integer"),
    }
}

impl Query {
    fn parse(kind: &str, msg: &Value, chat: &str) -> Result<Self> {
        let view = match kind {
            "work:get" => View::Snapshot,
            "work:events" => View::Events,
            "work:jobs" => {
                let mut statuses = Vec::new();
                if let Some(values) = msg["statuses"].as_array() {
                    for status in values {
                        let state = status.as_str().context("invalid job state")?;
                        records::validate_status(state)?;
                        if !statuses.iter().any(|s| s == state) {
                            statuses.push(state.to_owned());
                        }
                    }
                }
                View::Jobs {
                    kind: text(&msg["kind"]),
                    statuses,
                }
            }
            _ => anyhow::bail!("unknown work query"),
        };
        Ok(Self {
            view,
            chat: chat.to_owned(),
            after: if kind == "work:jobs" {
                0
            } else {
                integer(&msg["after_sequence"], 0)?.max(0)
            },
            limit: integer(&msg["limit"], 100)?.clamp(1, 500) as usize,
        })
    }
}

impl WorkReader {
    pub fn from_profile(profile: impl AsRef<Path>) -> Self {
        let database = std::env::var_os("VARIANT1_WORK_DB")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| profile.as_ref().join("data/work/work.sqlite3"));
        Self {
            profile: profile.as_ref().to_owned(),
            database,
        }
    }

    fn open_readonly(&self) -> Result<Connection> {
        let path = match self.database.strip_prefix(&self.profile) {
            Ok(relative) => {
                ensure!(
                    relative
                        .components()
                        .all(|part| matches!(part, std::path::Component::Normal(_))),
                    "invalid work path"
                );
                self.profile.canonicalize()?.join(relative)
            }
            Err(_) => self.database.clone(),
        };
        let db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.busy_timeout(Duration::from_secs(30))?;
        db.pragma_update(None, "query_only", true)?;
        db.pragma_update(None, "trusted_schema", false)?;
        Ok(db)
    }

    fn read(&self, query: Query, offline: bool) -> Result<Page> {
        let mut page = Page {
            cursor: query.after,
            ..Page::default()
        };
        if offline && !self.database.try_exists()? {
            return Ok(page);
        }
        let mut db = self.open_readonly()?;
        let tx = db.transaction()?;
        validate_schema(&tx)?;
        if !matches!(query.view, View::Jobs { .. }) {
            (page.cursor, page.events) =
                records::events(&tx, &query.chat, query.after, query.limit)?;
        }
        page.jobs = match query.view {
            View::Snapshot => records::jobs(&tx, &query.chat, "", &[], 200)?,
            View::Jobs { kind, statuses } => {
                records::jobs(&tx, &query.chat, &kind, &statuses, query.limit)?
            }
            View::Events => Vec::new(),
        };
        Ok(page)
    }

    pub async fn handle(
        &self,
        msg: &Value,
        chat_id: &str,
        runtime: Option<&Value>,
    ) -> Option<Value> {
        let kind = msg.get("type")?.as_str()?;
        if !matches!(kind, "work:get" | "work:events" | "work:jobs") {
            return None;
        }
        let request_id = text(&msg["request_id"]);
        let error = || failure(msg, kind);
        let Ok(query) = Query::parse(kind, msg, chat_id) else {
            return Some(error());
        };
        let after = query.after;
        let offline = runtime.is_none();
        let reader = self.clone();
        let Ok(Ok(page)) = tokio::task::spawn_blocking(move || reader.read(query, offline)).await
        else {
            return Some(error());
        };
        let response = if kind == "work:get" {
            "work:snapshot"
        } else {
            kind
        };
        let mut reply = json!({
            "type": response, "request_id": request_id, "chat_id": (!chat_id.is_empty()).then_some(chat_id),
            "schema": format!("variant1.{}.v1", response.replace(':', "-"))
        });
        if kind != "work:jobs" {
            reply["after_sequence"] = after.into();
            reply["cursor"] = page.cursor.into();
            let events = page
                .events
                .into_iter()
                .map(|mut event| {
                    if event["aggregate"]["kind"] == "job" {
                        if let Some(kind) = event["payload"].get_mut("kind") {
                            public_kind(kind);
                        }
                    }
                    event
                })
                .collect();
            reply["events"] = Value::Array(events);
        }
        if kind != "work:events" {
            reply["jobs"] = Value::Array(page.jobs.into_iter().map(public_job).collect());
        }
        if kind == "work:get" {
            let mut state = runtime
                .cloned()
                .unwrap_or_else(|| json!({"schema":"variant1.work-runtime.v1","started":false}));
            let Some(fields) = state.as_object_mut() else {
                return Some(error());
            };
            fields.remove("database");
            if let Some(kinds) = state
                .pointer_mut("/scheduler/registered_kinds")
                .and_then(Value::as_array_mut)
            {
                kinds.iter_mut().for_each(public_kind);
            }
            reply["runtime"] = state;
        }
        Some(reply)
    }
}
