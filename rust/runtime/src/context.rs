mod broker;
mod capture;
mod export;
mod snapshots;
mod store;
mod view;

pub use store::migrate_schema;

use crate::{
    artifacts::{files::Directory, ArtifactStore},
    bridge::Cancellation,
    execution_store::new_execution_id,
    kernel::KernelManager,
};
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use unicode_casefold::UnicodeCaseFold;

const SCHEMA: &str = "variant1.session-context-result.v1";
const PAGE: usize = 100;
const MAX_SOURCE: u64 = 64 * 1024 * 1024;

pub type Snapshot = Arc<dyn Fn(&Value) -> Result<Value> + Send + Sync>;

#[derive(Clone)]
pub struct SessionContext(Arc<Service>);

struct Service {
    root: PathBuf,
    manager: KernelManager,
    artifacts: Arc<ArtifactStore>,
    snapshot: Snapshot,
}

#[derive(Debug)]
struct Unavailable;

impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("retained context source or grant unavailable")
    }
}
impl std::error::Error for Unavailable {}

struct View {
    chat: String,
    source: String,
    child: String,
    id: String,
    watermarks: Value,
}

struct Access<'a> {
    service: &'a Service,
    caller: Value,
    cancel: &'a Cancellation,
}

fn text<'a>(obj: &'a Value, name: &str, max: usize) -> Result<&'a str> {
    let Some(val) = obj.get(name) else {
        return Ok("");
    };
    val.as_str()
        .filter(|s| s.chars().count() <= max && !s.contains('\0'))
        .with_context(|| format!("invalid context {name}"))
}

fn id<'a>(obj: &'a Value, name: &str) -> Result<&'a str> {
    let value = text(obj, name, 512)?;
    ensure!(
        !value.is_empty() && value.trim() == value && !value.chars().any(char::is_control),
        "invalid context {name}"
    );
    Ok(value)
}

fn number(obj: &Value, name: &str, default: usize) -> Result<usize> {
    match obj.get(name) {
        None => Ok(default),
        Some(n) => n
            .as_u64()
            .filter(|v| *v <= i64::MAX as u64)
            .and_then(|v| usize::try_from(v).ok())
            .with_context(|| format!("invalid context {name}")),
    }
}

fn digest(bytes: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn now() -> Result<f64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64())
}

impl SessionContext {
    pub fn open(data_root: &Path, manager: &KernelManager, snapshot: Snapshot) -> Result<Self> {
        ensure!(
            data_root.is_absolute() && manager.owns_root(&data_root.join("astb")),
            "context storage belongs to another kernel manager"
        );
        let root = data_root.to_path_buf();
        let service = Service {
            root,
            manager: manager.clone(),
            artifacts: manager.artifacts()?,
            snapshot,
        };
        service.initialize()?;
        Ok(Self(Arc::new(service)))
    }

    pub fn delete_chat(&self, chat: &str) -> Result<()> {
        ensure!(
            !chat.is_empty() && chat == chat.trim() && !chat.chars().any(char::is_control),
            "missing context owner"
        );
        self.0.delete_chat(chat)
    }

    pub fn operate(&self, chat: &str, message: &Value, cancel: &Cancellation) -> Result<Value> {
        ensure!(id(message, "chat_id")? == chat, "wrong context chat");
        let access = Access {
            service: &self.0,
            caller: json!({"surface":"websocket","chat_id":chat,"request_id":id(message,"request_id")?}),
            cancel,
        };
        access.check()?;
        let operation = id(message, "operation")?;
        let key = text(message, "view_id", 512)?;
        let child = text(message, "child_id", 512)?;
        if operation == "views" {
            return access.list(child, message);
        }
        let view = if operation == "capture" {
            ensure!(key.is_empty(), "capture cannot reopen a context view");
            access.capture(child)?
        } else {
            let found = access.view(key)?;
            ensure!(child.is_empty() || child == found.child, "wrong child view");
            if operation == "refresh" {
                access.capture(&found.child)?
            } else {
                found
            }
        };
        match operation {
            "capture" | "refresh" => Ok(json!({"view_id":view.id,"status":access.status(&view)?})),
            "export" => access.export(&view, message),
            _ => access.lookup(&view, operation, message),
        }
    }
}

impl Access<'_> {
    fn chat(&self) -> &str {
        self.caller["chat_id"].as_str().unwrap_or_default()
    }

    fn check(&self) -> Result<()> {
        ensure!(!self.cancel.is_cancelled(), "context operation cancelled");
        if self.caller["surface"] == "child_kernel" {
            ensure!(
                crate::broker::worker_runtime_id("child", self.chat())? == self.chat(),
                "invalid child context owner"
            );
        } else {
            ensure!(
                !self.chat().is_empty()
                    && !self.chat().starts_with("worker:")
                    && !self.chat().starts_with("childchat_"),
                "context needs an interactive owner"
            );
        }
        ensure!(
            self.service
                .manager
                .owns_root(&self.service.root.join("astb")),
            "context owner closed"
        );
        Ok(())
    }

    fn request(&self, action: &str, view: &View, after: usize, node: &str) -> Result<Value> {
        self.check()?;
        let child = self.caller["surface"] == "child_kernel";
        if child {
            ensure!(
                view.chat == self.chat()
                    && view.child.is_empty()
                    && (view.source.is_empty() || view.source == self.chat())
                    && view.watermarks["canonical"].is_null()
                    && matches!(action, "capture" | "authorize")
                    && node.is_empty()
                    && after == 0,
                "child context requires this child's committed evidence"
            );
        }
        let mut req = self.caller.clone();
        req["action"] = action.into();
        req["child_id"] = view.child.clone().into();
        req["view_id"] = view.id.clone().into();
        if !view.source.is_empty() {
            req["source_chat_id"] = view.source.clone().into();
        }
        req["head"] = view.watermarks["canonical"].clone();
        req["after"] = after.into();
        req["limit"] = PAGE.into();
        if !node.is_empty() {
            req["node_id"] = node.into();
        }
        let reply = (self.service.snapshot)(&req)?;
        self.check()?;
        if child {
            ensure!(
                reply["cursor"].is_null()
                    && reply["items"].as_array().is_some_and(Vec::is_empty)
                    && reply["has_more"] == false,
                "unexpected child transcript"
            );
        }
        let source = id(&reply, "source_chat_id")?;
        ensure!(
            reply["chat_id"] == view.chat
                && reply["child_id"] == view.child
                && (view.source.is_empty() || source == view.source)
                && if view.child.is_empty() {
                    source == view.chat
                } else {
                    source != view.chat
                },
            "context source unavailable or outside the calling session"
        );
        if let Some(conversation) = view.watermarks["canonical"]["conversation_id"].as_str() {
            ensure!(
                reply["cursor"]["conversation_id"] == conversation,
                "context conversation changed"
            );
        }
        Ok(reply)
    }

    fn view(&self, key: &str) -> Result<View> {
        self.check()?;
        ensure!(!key.is_empty(), "select a context view");
        let view = self.service.load_view(self.chat(), key)?;
        self.request("authorize", &view, 0, "")?;
        Ok(view)
    }
}
