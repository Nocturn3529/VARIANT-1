use super::{failure, Publication};
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::{env, path::Path};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
use variant1_runtime::identity::birth;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Owner {
    pub session: String,
    pub pid: u32,
    pub start: f64,
    pub runtime: u32,
    pub launched: f64,
}

fn invalid() -> anyhow::Error {
    failure(
        "bridge_request_failed",
        "The native peer identity could not be verified",
    )
}

pub(super) fn pid_value(value: &Value) -> Option<u32> {
    let digits = value.as_str()?;
    if digits.starts_with('0') || !digits.bytes().all(|v| v.is_ascii_digit()) {
        return None;
    }
    digits
        .parse()
        .ok()
        .filter(|pid| (2..=i32::MAX as u32).contains(pid))
}

pub(super) fn identifier(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|s| {
            !s.is_empty()
                && *s == s.trim()
                && s.chars().take(513).count() <= 512
                && !s.chars().any(char::is_control)
        })
        .ok_or_else(invalid)
}

fn probe(pid: u32, details: bool) -> Result<System> {
    let mut kind = ProcessRefreshKind::nothing().without_tasks();
    if details {
        kind = kind
            .with_cmd(UpdateKind::Always)
            .with_environ(UpdateKind::Always);
    }
    let mut system = System::new();
    let key = Pid::from_u32(pid);
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[key]), true, kind);
    ensure!(system.process(key).is_some(), invalid());
    Ok(system)
}

fn runtime(pid: u32) -> Result<(u32, f64)> {
    let mut current = pid;
    let mut prior = birth(pid)?;
    for _ in 0..32 {
        let proc = probe(current, false)?;
        let parent = proc
            .process(Pid::from_u32(current))
            .and_then(|p| p.parent())
            .ok_or_else(invalid)?;
        let parent_pid = parent.as_u32();
        if parent_pid <= 1 || parent_pid == current {
            break;
        }
        let start = birth(parent_pid)?;
        ensure!(start <= prior, invalid());
        let state = probe(parent_pid, false)?;
        let name = state
            .process(parent)
            .and_then(|p| p.name().to_str())
            .unwrap_or("");
        if name.eq_ignore_ascii_case("grok") || name.eq_ignore_ascii_case("grok.exe") {
            ensure!(birth(parent_pid)? == start, invalid());
            return Ok((parent_pid, start));
        }
        current = parent_pid;
        prior = start;
    }
    Err(invalid())
}

impl Owner {
    pub fn id(&self) -> String {
        format!("grok:{}:{:.6}", self.runtime, self.launched)
    }

    pub fn peer(&self) -> String {
        format!("grok:{}", self.session)
    }

    pub fn local(harness: &str) -> Result<Value> {
        ensure!(
            harness == "grok",
            failure(
                "harness_unsupported",
                "This harness needs a native session identity adapter."
            )
        );
        let session = env::var("GROK_SESSION_ID").unwrap_or_default();
        let session = session.trim();
        ensure!(
            !session.is_empty(),
            failure(
                "native_session_unavailable",
                "Grok did not provide this MCP process's native session ID."
            )
        );
        let pid = std::process::id();
        let (runtime, launched) = runtime(pid).map_err(|_| {
            failure(
                "native_runtime_unavailable",
                "The native Grok runtime is not available.",
            )
        })?;
        Ok(
            json!({"harness":"grok","native_session_id":session,"cwd":env::current_dir()?,
            "process_id":pid.to_string(),"process_started_at":birth(pid)?,
            "runtime_id":format!("grok:{runtime}:{launched:.6}"),"runtime_pid":runtime,
            "runtime_started_at":launched,"leader_socket":""}),
        )
    }

    pub fn from_registration(payload: &Value, publication: &Publication) -> Result<Self> {
        ensure!(payload["harness"] == "grok", invalid());
        let pid = pid_value(&payload["process_id"]).ok_or_else(invalid)?;
        let start = birth(pid).map_err(|_| invalid())?;
        let (runtime, launched) = runtime(pid).map_err(|_| invalid())?;
        let owner = Self {
            session: identifier(&payload["native_session_id"])?.to_owned(),
            pid,
            start,
            runtime,
            launched,
        };
        let claimed = payload["runtime_started_at"].as_f64().ok_or_else(invalid)?;
        ensure!(
            payload["process_started_at"]
                .as_f64()
                .is_some_and(|v| (v - start).abs() < 0.01)
                && payload["runtime_pid"].as_u64() == Some(runtime as u64)
                && (claimed - launched).abs() < 0.01
                && payload["runtime_id"] == format!("grok:{runtime}:{claimed:.6}"),
            invalid()
        );
        owner.check_client(publication).map_err(|_| invalid())?;
        Ok(owner)
    }

    fn check_client(&self, publication: &Publication) -> Result<()> {
        let state = probe(self.pid, true)?;
        let process = state.process(Pid::from_u32(self.pid)).ok_or_else(invalid)?;
        let session = process
            .environ()
            .iter()
            .filter_map(|v| v.to_str())
            .find_map(|s| s.strip_prefix("GROK_SESSION_ID="))
            .ok_or_else(invalid)?;
        let cmd = process.cmd();
        let index = cmd
            .iter()
            .position(|arg| arg == "--peer-bridge")
            .ok_or_else(invalid)?;
        let rest = cmd[index + 1..]
            .iter()
            .map(|arg| arg.to_str().map(str::to_owned).ok_or_else(invalid))
            .collect::<Result<Vec<_>>>()?;
        let args = super::stdio::Arguments::parse(&rest)?;
        ensure!(
            session.trim() == self.session
                && args.profile == publication.profile
                && args.harness == "grok"
                && args
                    .root
                    .as_deref()
                    .is_some_and(|root| root == Path::new(&publication.root))
                && birth(self.pid)? == self.start
                && birth(self.runtime)? == self.launched,
            invalid()
        );
        Ok(())
    }

    pub fn live(&self) -> bool {
        birth(self.pid).ok() == Some(self.start)
            && runtime(self.pid).ok() == Some((self.runtime, self.launched))
    }
}
