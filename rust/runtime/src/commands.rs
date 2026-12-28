use crate::execution::{after_launch, AfterLaunch, ExecutionService};
use crate::execution_store::normalize_owner;
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

mod arguments;
mod descriptors;
mod handles;
mod result;

use arguments::{environment, resolve_cwd, shell, validate};
use descriptors::RUN_COMMAND;

const OUTPUT_CHARS: usize = 100_000;

pub fn run_command_descriptor() -> Value {
    RUN_COMMAND.clone()
}

#[derive(Debug)]
pub struct CommandError {
    pub code: &'static str,
    message: String,
}

impl fmt::Display for CommandError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for CommandError {}

fn error(code: &'static str, message: impl Into<String>) -> anyhow::Error {
    CommandError {
        code,
        message: message.into(),
    }
    .into()
}

pub fn error_code(err: &anyhow::Error) -> &'static str {
    err.downcast_ref::<CommandError>()
        .map_or("tool_error", |failure| failure.code)
}

fn check_cancelled(cancelled: &dyn Fn() -> bool) -> Result<()> {
    if cancelled() {
        return Err(error("cancelled", "execution action cancelled"));
    }
    Ok(())
}

fn service_error(err: anyhow::Error, cancelled: &dyn Fn() -> bool) -> anyhow::Error {
    let code = if cancelled() {
        "cancelled"
    } else if err.to_string() == "execution admission limit reached" {
        "execution_busy"
    } else {
        return err;
    };
    let mapped = error(code, err.to_string());
    if err.is::<AfterLaunch>() {
        after_launch(mapped)
    } else {
        mapped
    }
}

fn live(record: &Value) -> bool {
    matches!(
        record["state"].as_str(),
        Some("starting" | "running" | "healthy" | "restarting" | "terminating")
    )
}

pub struct Commands {
    service: Arc<ExecutionService>,
    cwd: PathBuf,
    owner: Value,
    origin: Value,
    dispatch: Value,
    project: Value,
}

impl Commands {
    pub fn new(
        service: Arc<ExecutionService>,
        cwd: &Path,
        owner: &Value,
        origin: &Value,
        dispatch: &Value,
    ) -> Result<Self> {
        let owner = normalize_owner(owner)?;
        let scope = &owner["scope"];
        let chat = scope["chat_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("execution requires a chat scope")?;
        let field = match owner["kind"].as_str() {
            Some("chat") => "chat_id",
            Some("goal") => "goal_id",
            Some("workspace") => "workspace_id",
            _ => bail!("unsupported execution owner"),
        };
        ensure!(
            owner["id"] == scope[field],
            "execution owner does not match its scope"
        );
        ensure!(
            origin.is_object() && origin.get("chat_id").is_none_or(|id| id == chat),
            "execution origin does not match its scope"
        );
        ensure!(
            dispatch["schema"] == "variant1.remote-handle-dispatch.v1"
                && ["ref_id", "handler_revision"]
                    .iter()
                    .all(|key| dispatch[*key]
                        .as_str()
                        .is_some_and(|s| !s.trim().is_empty())),
            "invalid remote handle dispatch descriptor"
        );
        ensure!(cwd.is_absolute(), "project cwd must be absolute");
        Ok(Self {
            service,
            cwd: cwd.to_owned(),
            owner,
            origin: origin.clone(),
            dispatch: dispatch.clone(),
            project: Value::Null,
        })
    }

    pub fn with_project_environment(mut self, environment: &Value) -> Result<Self> {
        ensure!(
            environment.is_null() || environment.is_object(),
            "invalid project environment"
        );
        for key in ["variables", "shell"] {
            ensure!(
                environment[key].is_null() || environment[key].is_object(),
                "invalid project environment {key}"
            );
        }
        let profile_id = &environment["profile_id"];
        let terminal_profile = &environment["shell"]["profile"];
        ensure!(
            profile_id.is_null() || profile_id.is_string(),
            "invalid project profile id"
        );
        ensure!(
            terminal_profile.is_null() || terminal_profile.is_string(),
            "invalid project terminal profile"
        );
        self.project = json!({
            "variables":environment["variables"],
            "environment_profile_id":profile_id,
            "profile":terminal_profile,
        });
        Ok(self)
    }

    fn execution_id(&self, kind: &str, args: &Value) -> String {
        let key = args["idempotency_key"].as_str().unwrap_or_default().trim();
        if key.is_empty() {
            return String::new();
        }
        let owner = self.owner["kind"].as_str().unwrap_or_default();
        let id = self.owner["id"].as_str().unwrap_or_default();
        let digest = Sha256::digest(format!("{kind}\0{owner}\0{id}\0{key}"));
        let prefix = if kind == "terminal" { "term" } else { "proc" };
        format!("{prefix}_{digest:x}")
    }

    pub fn run_command(&self, args: &Value, cancelled: &dyn Fn() -> bool) -> Result<Value> {
        self.run_observed(args, cancelled, &mut Value::Null)
    }

    pub(crate) fn run_observed(
        &self,
        args: &Value,
        cancelled: &dyn Fn() -> bool,
        observed: &mut Value,
    ) -> Result<Value> {
        check_cancelled(cancelled)?;
        let mut args = validate(args)?;
        for key in ["profile", "environment_profile_id"] {
            if args[key].is_null() || args[key] == "" {
                args[key] = self.project[key].clone();
            }
        }
        let mode = args["mode"].as_str().unwrap_or("once");
        let check = args["check"] == true;
        ensure!(
            mode == "once" || !check,
            "run_command check is valid only for mode=once"
        );
        if matches!(mode, "terminals" | "processes") {
            let kind = if mode == "terminals" {
                "terminal"
            } else {
                "process"
            };
            let limit = args["limit"].as_i64().unwrap_or(50).clamp(1, 200) as usize;
            let records =
                self.service
                    .store()
                    .list(kind, "", "", Some(&self.owner["scope"]), limit)?;
            let mut handles = Vec::with_capacity(records.len());
            for record in records.into_iter().filter(|record| self.in_chat(record)) {
                check_cancelled(cancelled)?;
                handles.push(self.envelope(kind, &record, None)?);
            }
            return Ok(handles.into());
        }
        let requested = args["cwd"].as_str().unwrap_or_default();
        let project_root = match resolve_cwd(&self.cwd, "") {
            Ok(root) => root,
            Err(_) if Path::new(requested).is_absolute() => self.cwd.clone(),
            Err(e) => return Err(e),
        };
        let cwd = if requested.is_empty() {
            project_root.clone()
        } else {
            resolve_cwd(&project_root, requested)?
        };
        let mut argv = args["argv"].as_array().cloned().unwrap_or_default();
        let mut command = args["command"].as_str().unwrap_or_default().trim();
        if !command.is_empty() && !argv.is_empty() {
            argv.insert(0, command.into());
            command = "";
        }
        if mode == "terminal" {
            let newline = if cfg!(windows) { "\r\n" } else { "\n" };
            let initial = if command.is_empty() {
                String::new()
            } else {
                format!("{command}{newline}")
            };
            let launch = json!({
                "terminal_id":self.execution_id("terminal",&args), "cwd":cwd,
                "argv":(!argv.is_empty()).then_some(argv), "initial_input":initial,
                "profile":args["profile"], "cols":args["cols"], "rows":args["rows"],
                "environment":environment(&args,&self.project,false), "force_pipe_fallback":args["force_pipe_fallback"]
            });
            let record = self
                .service
                .open_terminal(&self.owner, &launch, cancelled)
                .map_err(|e| service_error(e, cancelled))?;
            return self
                .envelope("terminal", &record, None)
                .map_err(after_launch);
        }
        let (display, shell_name) = if argv.is_empty() {
            ensure!(!command.is_empty(), "run_command needs 'command' or 'argv'");
            let (invocation, name) = shell(command);
            argv = invocation;
            (command.to_owned(), name)
        } else {
            let text = argv
                .iter()
                .map(|s| arguments::repr(s.as_str().unwrap_or_default()))
                .collect::<Vec<_>>()
                .join(" ");
            (text, "exact argv")
        };
        let mut launch = json!({
            "process_id":self.execution_id("process",&args), "cwd":cwd, "argv":argv,
            "environment":environment(&args,&self.project,true), "environment_profile_id":args["environment_profile_id"],
        });
        if mode == "process" {
            for key in ["restart", "max_attempts", "restart_delay_s", "health_check"] {
                launch[key] = args[key].clone();
            }
            let record = self
                .service
                .start_process(&self.owner, &launch, cancelled)
                .map_err(|e| service_error(e, cancelled))?;
            return self
                .envelope("process", &record, None)
                .map_err(after_launch);
        }
        let timeout = args["timeout"].as_f64().unwrap_or(120.0).clamp(1., 600.) as u64;
        launch["timeout"] = timeout.into();
        launch["max_output_bytes"] = (OUTPUT_CHARS * 6).into();
        let result = self
            .service
            .run_bounded_process(&self.owner, &launch, cancelled)
            .map_err(|e| service_error(e, cancelled))?;
        let process = &result["process"];
        if process["state"] == "exited"
            && process["exit_code"].is_i64()
            && result["timed_out"] != true
            && result["cancelled"] != true
        {
            *observed = json!({"schema":"variant1.command-exit.v1","check":check,
                "exit_code":process["exit_code"]});
        }
        let output = self.once_result(&result, &display, shell_name, timeout, check, &project_root);
        if result::never_started(&result["process"]) {
            output
        } else {
            output.map_err(after_launch)
        }
    }
}
