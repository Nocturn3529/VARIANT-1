use crate::execution::ExecutionService;
use crate::execution_store::normalize_scope;
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

mod input;

pub fn handles(name: &str) -> bool {
    matches!(
        name,
        "execution:get"
            | "terminal:open"
            | "terminal:get"
            | "terminal:read"
            | "terminal:write"
            | "terminal:resize"
            | "terminal:signal"
            | "terminal:attach"
            | "terminal:detach"
            | "terminal:close"
            | "process:start"
            | "process:get"
            | "process:logs"
            | "process:write"
            | "process:signal"
            | "process:wait"
            | "process:stop"
    )
}

pub fn guarded_resize(message: &Value) -> bool {
    message["type"] == "terminal:resize"
        && ["expected_pid", "expected_revision", "approved"]
            .iter()
            .any(|&key| message.get(key).is_some())
}

pub fn guarded_input(message: &Value) -> bool {
    message["type"] == "terminal:write" && message.get("input_mode").is_some()
}

pub fn needs_project(message: &Value) -> bool {
    if !matches!(
        message["type"].as_str(),
        Some("terminal:open" | "process:start")
    ) {
        return false;
    }
    let path = Path::new(message["cwd"].as_str().unwrap_or_default().trim());
    !path.is_absolute() && !path.starts_with("~")
}

struct Request<'a> {
    message: &'a Value,
    family: &'a str,
    operation: &'a str,
    chat: &'a str,
    request: String,
}

impl<'a> Request<'a> {
    fn parse(message: &'a Value) -> Result<Self> {
        let (family, operation) = message["type"]
            .as_str()
            .filter(|name| handles(name))
            .and_then(|name| name.split_once(':'))
            .context("unsupported execution WebSocket command")?;
        let chat = message["chat_id"].as_str().unwrap_or_default().trim();
        let id = &message["request_id"];
        let request = match id {
            Value::String(s) => s.trim().chars().take(512).collect(),
            Value::Number(n) if n.as_i64() != Some(0) => n.to_string().chars().take(512).collect(),
            _ => String::new(),
        };
        Ok(Self {
            message,
            family,
            operation,
            chat,
            request,
        })
    }

    fn header(&self, status: &str) -> Value {
        let snapshot = self.family == "execution";
        let mut reply = json!({
            "type":format!("{}:{status}",self.family),
            "schema":if snapshot {"variant1.execution-snapshot.v1"}else{"variant1.execution-command.v1"},
            "request_id":self.request,
        });
        if !snapshot {
            reply["operation"] = self.operation.into();
        }
        if snapshot || !self.chat.is_empty() {
            reply["chat_id"] = self.chat.into();
        }
        reply
    }

    fn rejected(&self, code: &str, error: &str) -> Value {
        let mut reply = self.header("rejected");
        reply["reason_code"] = code.into();
        reply["error"] = error.into();
        if code == "ExecutionOutcomeUnconfirmed" {
            reply["outcome_unconfirmed"] = true.into();
        }
        reply
    }

    fn accepted(&self, mut result: Value) -> Value {
        let mut reply = self.header("accepted");
        result["chat_id"] = self.chat.into();
        reply["result"] = result;
        reply
    }

    fn integer(&self, name: &str, default: i64) -> Result<i64> {
        let value = match &self.message[name] {
            Value::Null => return Ok(default),
            Value::String(v) => v.trim().parse().ok(),
            v => v.as_i64(),
        }
        .with_context(|| format!("invalid {name}"))?;
        Ok(if value == 0 { default } else { value })
    }

    fn number(&self, name: &str, default: f64) -> Result<f64> {
        let value = match &self.message[name] {
            Value::Null => return Ok(default),
            Value::String(v) => v.trim().parse().ok(),
            v => v.as_f64(),
        }
        .filter(|n| n.is_finite())
        .with_context(|| format!("invalid {name}"))?;
        Ok(if value == 0.0 { default } else { value })
    }

    fn flag(&self, name: &str, default: bool) -> Result<bool> {
        match &self.message[name] {
            Value::Null => Ok(default),
            v => v
                .as_bool()
                .with_context(|| format!("{name} must be a boolean")),
        }
    }

    fn string(&self, name: &str, default: &'a str) -> Result<&'a str> {
        match &self.message[name] {
            Value::Null => Ok(default),
            Value::String(s) if s.is_empty() => Ok(default),
            v => v
                .as_str()
                .with_context(|| format!("{name} must be a string")),
        }
    }

    fn snapshot(&self, service: &ExecutionService, cancelled: &dyn Fn() -> bool) -> Result<Value> {
        let after = self.integer("after_sequence", 0)?.max(0);
        let limit = self.integer("limit", 200)?.clamp(1, 500) as usize;
        let store = service.store();
        let mut reply = self.header("snapshot");
        reply["scope"] = normalize_scope(&json!({"chat_id":self.chat}))?;
        reply["guarded_controls"] = true.into();
        for (kind, plural) in [("terminal", "terminals"), ("process", "processes")] {
            ensure!(!cancelled(), "execution snapshot cancelled");
            let mut records = store.list_for_chat(kind, self.chat, 200)?;
            if kind == "terminal" {
                for row in &mut records {
                    service.project_terminal_dimensions(row);
                }
            }
            let recovered = service.recovery_report()[plural].as_array();
            let ids: Vec<_> = records
                .iter()
                .filter(|row| recovered.is_some_and(|list| list.contains(&row["id"])))
                .map(|row| row["id"].clone())
                .collect();
            reply["recovery"][plural] = ids.into();
            reply[plural] = records.into();
        }
        ensure!(!cancelled(), "execution snapshot cancelled");
        let events = store.list_events_for_chat(self.chat, after, limit)?;
        reply["cursor"] = events
            .last()
            .map_or_else(|| Value::from(after), |last| last["sequence"].clone());
        reply["events"] = events.into();
        Ok(reply)
    }

    fn cwd(&self, pinned: &Path) -> Result<PathBuf> {
        let raw = self.string("cwd", "")?.trim();
        let supplied = Path::new(raw);
        let path = if let Ok(tail) = supplied.strip_prefix("~") {
            std::env::home_dir()
                .context("user home is unavailable")?
                .join(tail)
        } else if supplied.is_absolute() {
            supplied.to_owned()
        } else {
            ensure!(pinned.is_absolute() && pinned.is_dir(), "cwd is ambiguous");
            pinned.join(supplied)
        };
        ensure!(
            path.is_absolute() && path.is_dir(),
            "cwd is not a directory: {}",
            path.display()
        );
        Ok(path)
    }

    fn launch(
        &self,
        service: &ExecutionService,
        pinned: &Path,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Value> {
        ensure!(!self.guarded(), "unsupported guarded execution action");
        let owner = json!({"kind":"chat","id":self.chat,"scope":{"chat_id":self.chat}});
        let mut environment = json!({});
        if !self.message["environment"].is_null() {
            for (key, value) in self.message["environment"]
                .as_object()
                .context("environment must be an object")?
            {
                environment[key] = match value {
                    Value::String(_) => value.clone(),
                    Value::Bool(true) => "True".into(),
                    Value::Bool(false) => "False".into(),
                    Value::Number(n) => n.to_string().into(),
                    Value::Null => "None".into(),
                    _ => bail!("environment variables must be scalar values"),
                };
            }
        }
        let mut args = json!({
            "cwd":self.cwd(pinned)?,"environment":environment,
            "force_pipe_fallback":self.flag("force_pipe_fallback",false)?,
        });
        let record = if self.family == "terminal" {
            args["profile"] = self.string("profile", "")?.into();
            args["cols"] = self.integer("cols", 120)?.into();
            args["rows"] = self.integer("rows", 30)?.into();
            if !self.message["argv"].is_null() {
                ensure!(
                    self.message["argv"].is_array(),
                    "terminal argv must be an array"
                );
                args["argv"] = self.message["argv"].clone();
            }
            service.open_terminal(&owner, &args, cancelled)?
        } else {
            let command = &self.message["command"];
            ensure!(
                command.is_string() || command.is_array(),
                "command must be a string or argument array"
            );
            args["command"] = command.clone();
            args["environment_profile_id"] = self.string("environment_profile_id", "")?.into();
            args["shell"] = self.flag("shell", false)?.into();
            args["tty"] = self.flag("tty", false)?.into();
            args["restart"] = self.string("restart", "never")?.into();
            args["max_attempts"] = self.integer("max_attempts", 1)?.into();
            args["restart_delay_s"] = self.number("restart_delay_s", 0.25)?.into();
            args["health_check"] = self.message["health_check"].clone();
            service.start_process(&owner, &args, cancelled)?
        };
        Ok(self.accepted(record))
    }

    fn guarded(&self) -> bool {
        guarded_resize(self.message)
            || guarded_input(self.message)
            || (!matches!(self.operation, "get" | "read" | "logs")
                && (self.message.get("expected_pid").is_some()
                    || self.message.get("expected_revision").is_some()))
    }

    fn control(
        &self,
        service: &ExecutionService,
        record: &Value,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Value> {
        let message = self.message;
        ensure!(
            message.get("terminal_id").is_none() || message.get("process_id").is_none(),
            "ambiguous execution identity"
        );
        let pid = message["expected_pid"]
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .filter(|&v| v > 0)
            .context("expected_pid must be a positive integer PID")?;
        let revision = message["expected_revision"]
            .as_i64()
            .filter(|&v| v > 0)
            .context("expected_revision must be a positive integer")?;
        ensure!(
            record["pid"] == pid && record["revision"] == revision,
            "stale execution handle"
        );
        match (self.family, self.operation) {
            ("terminal", "resize") => {
                ensure!(
                    message.as_object().is_some_and(|fields| fields.len() == 9)
                        && message["approved"] == true
                        && message["request_id"] == self.request
                        && self.request.len() <= 128
                        && self.request.bytes().all(|b| b.is_ascii_graphic())
                        && message["chat_id"] == self.chat
                        && message["terminal_id"] == record["id"]
                        && record["owner"]["kind"] == "chat"
                        && record["owner"]["id"] == self.chat
                        && record["owner"]["scope"]["chat_id"] == self.chat,
                    "terminal resize requires exact approval"
                );
            }
            ("terminal", "write") if guarded_input(message) => {
                input::validate(message, record, self.chat, &self.request)?;
            }
            ("terminal", "write") => {
                let data = message["data"].as_str().context("write requires data")?;
                let line = data
                    .strip_suffix(['\r', '\n'])
                    .context("terminal input must end in CR or LF")?;
                ensure!(
                    message.get("data_base64").is_none()
                        && !line
                            .chars()
                            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')),
                    "terminal input requires one line of text"
                );
            }
            ("terminal", "close") | ("process", "stop") => {
                ensure!(message["force"] == true, "guarded stop requires force");
            }
            (_, "signal") => {
                ensure!(
                    message["name"] == "interrupt",
                    "guarded signal requires interrupt"
                );
            }
            _ => bail!("unsupported guarded execution action"),
        };
        let mut record =
            service.guarded_control(self.family, record, self.operation, message, cancelled)?;
        if self.family == "terminal" && self.operation != "resize" {
            service.project_terminal_dimensions(&mut record);
        }
        Ok(self.accepted(record))
    }

    fn action(&self, service: &ExecutionService, cancelled: &dyn Fn() -> bool) -> Result<Value> {
        let id = self.string(&format!("{}_id", self.family), "")?.trim();
        let kind = self.family;
        let op = self.operation;
        let store = service.store();
        let mut record = store.get_for_chat(kind, id, self.chat)?;
        ensure!(!cancelled(), "execution action cancelled");
        if self.guarded() {
            return self.control(service, &record, cancelled);
        }
        let mut signal = None;
        if op != "get" {
            let mut args = match op {
                "read" | "logs" => json!({
                    "after_cursor":self.integer("after_cursor",0)?.max(0),
                    "max_bytes":self.integer("max_bytes",262144)?.clamp(1,1048576),
                    "max_frames":self.integer("max_frames",500)?.clamp(1,1000),
                    "prefer_artifact_refs":self.flag("prefer_artifact_refs",false)?,
                }),
                "write" => json!({"data":self.string("data","")?}),
                "resize" => json!({
                    "cols":self.integer("cols",record["dimensions"]["cols"].as_i64().context("missing terminal columns")?)?,
                    "rows":self.integer("rows",record["dimensions"]["rows"].as_i64().context("missing terminal rows")?)?,
                }),
                "signal" => json!({"name":self.string("name","interrupt")?}),
                "attach" | "detach" => json!({}),
                "stop" | "close" => json!({"force":self.flag("force",true)?}),
                "wait" => json!({
                    "condition":self.string("condition","exit")?,
                    "timeout":self.number("timeout",0.)?.clamp(0.,30.),
                }),
                _ => bail!("unsupported execution operation"),
            };
            args["expected_revision"] = record["revision"].clone();
            let result = service.action_for_chat(kind, id, self.chat, op, &args, cancelled)?;
            match op {
                "read" | "logs" => return Ok(self.accepted(result)),
                "write" | "signal" | "resize" => {
                    if op == "signal" {
                        signal = Some(result);
                    }
                    record = store.get_for_chat(kind, id, self.chat)?;
                }
                _ => record = result,
            }
        }
        if kind == "terminal" {
            service.project_terminal_dimensions(&mut record);
        }
        record["input_writes"] = store.input_receipts(kind, id)?.into();
        if let Some(receipt) = signal {
            record["signal_receipt"] = receipt;
        }
        Ok(self.accepted(record))
    }
}

fn reason(error: &anyhow::Error) -> &'static str {
    let text = error.to_string();
    match text.as_str() {
        "execution record is outside the selected chat" => "ExecutionScopeMismatch",
        "execution snapshot cancelled"
        | "execution action cancelled"
        | "execution wait cancelled"
        | "execution start was cancelled" => "cancelled",
        "stale execution handle" => "ExecutionConflict",
        "terminal resize outcome unconfirmed" => "ExecutionOutcomeUnconfirmed",
        "execution admission limit reached" => "execution_busy",
        "command must be a string or argument array" | "cwd is ambiguous" => "ValueError",
        s if s.starts_with("terminal not found:") || s.starts_with("process not found:") => {
            "ExecutionNotFound"
        }
        s if s.starts_with("cwd is not a directory:") => "ValueError",
        s if s.contains("shutting down")
            || s.contains("retired")
            || s.contains("no active runtime")
            || s.contains("different backend")
            || s.contains("stopping")
            || s.contains("not running")
            || s.contains("no controllable runtime") =>
        {
            "ExecutionUnavailable"
        }
        _ if error.is::<rusqlite::Error>() || error.is::<std::io::Error>() => {
            "ExecutionUnavailable"
        }
        _ => "ExecutionValidationError",
    }
}

pub fn rejected(message: &Value, reason_code: &str, error: &str) -> Result<Value> {
    Ok(Request::parse(message)?.rejected(reason_code, error))
}

pub fn dispatch(
    service: &ExecutionService,
    message: &Value,
    chat_id: &str,
    cwd: &Path,
    cancelled: &dyn Fn() -> bool,
) -> Result<Value> {
    let request = Request::parse(message)?;
    let mutation = !matches!(request.operation, "get" | "read" | "logs");
    if mutation && request.request.is_empty() {
        return Ok(request.rejected("ValueError", "request_id is required"));
    }
    if request.chat.is_empty() {
        return Ok(request.rejected("execution_chat_id_required", "chat_id is required"));
    }
    if request.chat != chat_id {
        return Ok(request.rejected("execution_chat_unknown", "execution chat does not exist"));
    }
    if service.store().chat_retired(chat_id)? {
        return Ok(request.rejected("execution_chat_unknown", "execution chat is retired"));
    }
    if cancelled() {
        return Ok(request.rejected("cancelled", "execution action cancelled"));
    }
    if message.get("input_mode").is_some() && !guarded_input(message) {
        return Ok(request.rejected("ExecutionValidationError", "unexpected terminal input mode"));
    }
    if mutation
        && message.get("approved").is_some()
        && !guarded_resize(message)
        && !guarded_input(message)
    {
        return Ok(request.rejected("ExecutionValidationError", "unexpected execution approval"));
    }
    let response = match (request.family, request.operation) {
        ("execution", "get") => request.snapshot(service, cancelled),
        ("terminal", "open") | ("process", "start") => request.launch(service, cwd, cancelled),
        _ => request.action(service, cancelled),
    };
    Ok(response.unwrap_or_else(|error| request.rejected(reason(&error), &error.to_string())))
}
