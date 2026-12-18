mod process;

use crate::{
    artifacts::files::Directory,
    bridge::{Cancellation, InvokeFuture},
    kernel::ScratchRoot,
};
use anyhow::{anyhow, Result};
use process::Worker;
use serde_json::{json, Value};
use std::{collections::HashSet, path::Path, sync::Arc, time::Duration};
use tokio::{task::spawn_blocking, time::timeout};
use variant1_execution_hosts::JobLimits;

pub const WORKER_PROTOCOL: &str = "variant1.astb.mutation-worker.v2";

#[derive(Clone, Debug)]
pub struct ProxyCall {
    pub proxy: String,
    pub arguments: Value,
    pub request_id: String,
}

pub type ProxyHandler = Arc<dyn Fn(ProxyCall, Cancellation) -> InvokeFuture + Send + Sync>;

#[derive(Clone, Copy, Debug)]
pub struct WorkerLimits {
    pub timeout: Duration,
    pub max_processes: u32,
    pub process_memory_bytes: u64,
    pub job_memory_bytes: u64,
    pub cpu_percent: u32,
    pub max_frame_bytes: usize,
}

impl Default for WorkerLimits {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(180),
            max_processes: 8,
            process_memory_bytes: 1_500_000_000,
            job_memory_bytes: 2_000_000_000,
            cpu_percent: 90,
            max_frame_bytes: 2 * 1024 * 1024,
        }
    }
}

impl WorkerLimits {
    fn job(self) -> JobLimits {
        JobLimits {
            max_processes: self.max_processes,
            process_memory_bytes: self.process_memory_bytes,
            job_memory_bytes: self.job_memory_bytes,
            cpu_percent: self.cpu_percent,
        }
    }
}

#[derive(Clone)]
pub struct MutationWorkerClient {
    root: Arc<ScratchRoot>,
    command: Vec<String>,
    source_python: bool,
    limits: WorkerLimits,
}

#[derive(Debug)]
struct Failure {
    code: &'static str,
    message: String,
    traceback: String,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Failure {}

fn error(code: &'static str, message: impl Into<String>) -> anyhow::Error {
    Failure {
        code,
        message: message.into(),
        traceback: String::new(),
    }
    .into()
}

fn protocol(message: &str) -> anyhow::Error {
    error("worker_protocol", message)
}

fn cancelled() -> anyhow::Error {
    error("cancelled", "mutation worker cancelled")
}

fn timed_out() -> anyhow::Error {
    error("worker_timeout", "mutation worker timed out")
}

fn transport_error(e: anyhow::Error) -> anyhow::Error {
    if e.is::<Failure>() {
        e
    } else if e.is::<std::io::Error>() {
        error("worker_crash", "mutation worker transport failed")
    } else {
        protocol("mutation worker protocol failed")
    }
}

pub fn error_code(error: &anyhow::Error) -> &'static str {
    error
        .downcast_ref::<Failure>()
        .map_or("tool_error", |e| e.code)
}

pub fn traceback(error: &anyhow::Error) -> &str {
    error
        .downcast_ref::<Failure>()
        .map_or("", |e| e.traceback.as_str())
}

fn path_text(path: &Path) -> Result<String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| error("worker_unavailable", "invalid mutation worker path"))
}

impl MutationWorkerClient {
    pub fn source(app_root: &Path, root: &Path) -> Result<Self> {
        let python = app_root.join(if cfg!(windows) {
            "backend/.venv/Scripts/python.exe"
        } else {
            "backend/.venv/bin/python"
        });
        let script = app_root.join("backend/kernel_runtime/mutation_worker.py");
        if !script.is_file() {
            return Err(error(
                "worker_unavailable",
                "mutation worker script is missing",
            ));
        }
        let mut command = vec![path_text(&python)?];
        command.extend(["-I", "-B", "-u", "-X", "utf8"].map(str::to_owned));
        command.push(path_text(&script)?);
        Self::configured(root, command, true)
    }

    pub fn packaged(executable: &Path, root: &Path) -> Result<Self> {
        Self::new(
            root,
            vec![path_text(executable)?, "--mutation-worker".into()],
        )
    }

    pub fn new(root: &Path, command: Vec<String>) -> Result<Self> {
        Self::configured(root, command, false)
    }

    fn configured(root: &Path, command: Vec<String>, source_python: bool) -> Result<Self> {
        if command
            .first()
            .is_none_or(|exe| !Path::new(exe).is_absolute() || !Path::new(exe).is_file())
            || command.iter().any(|arg| arg.contains('\0'))
        {
            return Err(error(
                "worker_unavailable",
                "configured mutation worker is missing",
            ));
        }
        let root = Arc::new(ScratchRoot::pin(Directory::open(root, true)?)?);
        Ok(Self {
            root,
            command,
            source_python,
            limits: WorkerLimits::default(),
        })
    }

    pub fn with_limits(mut self, limits: WorkerLimits) -> Result<Self> {
        if limits.timeout.is_zero() || limits.max_frame_bytes == 0 || limits.cpu_percent > 100 {
            return Err(anyhow!("invalid mutation worker limits"));
        }
        self.limits = limits;
        Ok(self)
    }

    pub fn execution_status() -> Value {
        json!({
            "execution_mode":"same_user",
            "execution_grade":"same-user-separate-worker.v1",
            "worker_boundary":"separate-process-job.v1",
            "filesystem_access":"user","network_access":"user","process_access":"user"
        })
    }

    pub async fn run(
        &self,
        mut request: Value,
        proxy: ProxyHandler,
        cancel: &Cancellation,
    ) -> Result<Value> {
        if cancel.is_cancelled() {
            return Err(cancelled());
        }
        if !request.is_object() {
            return Err(protocol("mutation worker request must be an object"));
        }
        request["schema"] = WORKER_PROTOCOL.into();
        let input = process::frame(
            &mut request,
            self.limits.max_frame_bytes,
            "worker request is too large",
        )?;
        let allowed = request["proxy_contracts"]
            .as_object()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        drop(request);
        let owner = self.clone();
        let mut worker = timeout(
            Duration::from_secs(15),
            spawn_blocking(move || Worker::spawn(owner)),
        )
        .await
        .map_err(|_| timed_out())?
        .map_err(|_| error("worker_crash", "mutation worker launch failed"))?
        .map_err(transport_error)?;
        let scope = RunScope(Cancellation::default());
        let result = tokio::select! {
            biased;
            _=cancel.cancelled()=>Err(cancelled()),
            result=timeout(self.limits.timeout,exchange(&mut worker,input,allowed,proxy,&scope.0))=>{
                result.map_err(|_|timed_out()).and_then(|v|v.map_err(transport_error))
            }
        };
        drop(scope);
        let named = result.as_ref().map(process::named_pids).unwrap_or_default();
        let cleanup = spawn_blocking(move || worker.retire(named))
            .await
            .map_err(|_| error("worker_cleanup", "mutation worker retirement failed"))
            .and_then(|answer| answer);
        match (result, cleanup) {
            (Ok(_), Err(error)) => Err(error),
            (Err(error), _) => Err(error),
            (Ok(_), _) if cancel.is_cancelled() => Err(cancelled()),
            (Ok(value), _) => Ok(value),
        }
    }
}

struct RunScope(Cancellation);
impl Drop for RunScope {
    fn drop(&mut self) {
        self.0.cancel()
    }
}

async fn exchange(
    worker: &mut Worker,
    input: Vec<u8>,
    allowed: HashSet<String>,
    proxy: ProxyHandler,
    cancel: &Cancellation,
) -> Result<Value> {
    let mut requests = HashSet::new();
    worker.write(&input).await?;
    loop {
        let mut message = worker.read().await?;
        if message["schema"] != WORKER_PROTOCOL {
            return Err(protocol("worker protocol mismatch"));
        }
        match message["type"].as_str() {
            Some("proxy_call") => {
                let name = message["proxy"].as_str().unwrap_or_default();
                let id = message["request_id"].as_str().unwrap_or_default();
                if !allowed.contains(name)
                    || id.is_empty()
                    || id.len() > 256
                    || !requests.insert(id.to_owned())
                    || !message["arguments"].is_object()
                {
                    return Err(protocol("invalid or duplicate mutation proxy request"));
                }
                let id = id.to_owned();
                let call = ProxyCall {
                    proxy: name.to_owned(),
                    arguments: message["arguments"].take(),
                    request_id: id.clone(),
                };
                let mut reply = proxy(call, cancel.clone()).await?;
                if !reply["ok"].is_boolean() {
                    return Err(protocol("invalid mutation proxy response"));
                }
                reply["request_id"] = id.into();
                let bytes = process::frame(
                    &mut reply,
                    worker.limit,
                    "worker proxy response is too large",
                )?;
                worker.write(&bytes).await?;
                tokio::task::yield_now().await;
            }
            Some("result") if message["ok"] == true => {
                let data = message
                    .as_object_mut()
                    .ok_or_else(|| protocol("invalid mutation worker result"))?;
                data.extend(
                    MutationWorkerClient::execution_status()
                        .as_object()
                        .unwrap()
                        .clone(),
                );
                return Ok(message);
            }
            Some("result") if message["ok"] == false => {
                let error = &message["error"];
                return Err(Failure {
                    code: match error["code"].as_str() {
                        Some("candidate_contract_error") => "candidate_contract_error",
                        _ => "candidate_execution_error",
                    },
                    message: error["message"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or("candidate failed")
                        .to_owned(),
                    traceback: suffix(message["traceback"].as_str().unwrap_or_default(), 8000)
                        .to_owned(),
                }
                .into());
            }
            _ => return Err(protocol("unexpected worker message")),
        }
    }
}

fn suffix(text: &str, chars: usize) -> &str {
    let start = text
        .char_indices()
        .rev()
        .nth(chars - 1)
        .map_or(0, |(start, _)| start);
    &text[start..]
}
