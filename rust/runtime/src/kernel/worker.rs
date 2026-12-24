pub(super) mod scratch;

use super::{digest, random, CellRequest, KernelConfig, Monitor, PROTOCOL};
use crate::bridge::{BridgeConfig, BridgeServer, Cancellation, InvokeFuture, InvokeHandler};
use anyhow::{bail, ensure, Context, Result};
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE},
    Engine,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, Notify};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};
use variant1_execution_hosts::{Process, SpawnSpec, Stream, Transport};
use variant1_kernel_supervisor::bridge::parse_payload;
use variant1_kernel_supervisor::repl::{parse_frame, Direction, DEFAULT_MAX_FRAME_BYTES};

#[derive(Default)]
struct Dispatch(Mutex<Option<Arc<dyn InvokeHandler>>>);

impl InvokeHandler for Dispatch {
    fn control_candidate(&self, request: &Value) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|handler| handler.control_candidate(request))
    }

    fn invoke(&self, request: Value, cancel: Cancellation) -> InvokeFuture {
        let handler = self.0.lock().unwrap_or_else(|e| e.into_inner()).clone();
        match handler {
            Some(handler) => handler.invoke(request, cancel),
            None => Box::pin(async { bail!("no admitted cell owns this tool request") }),
        }
    }
}

#[cfg(unix)]
fn packaged_paths(base: &Path, inherited: Option<&str>) -> Vec<std::path::PathBuf> {
    let mut paths = Vec::new();
    if base.is_absolute() && !base.as_os_str().as_encoded_bytes().contains(&b':') {
        paths.push(base.to_owned());
    }
    if let Some(path) = inherited {
        paths.extend(std::env::split_paths(path).filter(|p| p.is_absolute()));
    }
    if paths.is_empty() {
        paths.extend(std::env::split_paths("/usr/bin:/bin"));
    }
    paths
}

fn worker_environment(
    config: &KernelConfig,
    variables: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> Result<BTreeMap<String, String>> {
    let mut env: BTreeMap<_, _> = variant1_execution_hosts::filter_environment(variables).collect();
    if let [worker] = config.command.as_slice() {
        let base = Path::new(worker)
            .parent()
            .context("missing worker directory")?;
        #[cfg(unix)]
        let paths = packaged_paths(base, env.get("PATH").map(String::as_str));
        #[cfg(windows)]
        let paths = {
            let root = env
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("SystemRoot"))
                .map_or_else(|| Path::new(r"C:\Windows"), |(_, v)| Path::new(v));
            ensure!(root.is_absolute(), "invalid Windows system root");
            let paths = [base.to_owned(), root.join("System32"), root.to_owned()];
            env.retain(|key, _| !key.eq_ignore_ascii_case("PATH"));
            paths
        };
        let value = std::env::join_paths(paths)?
            .into_string()
            .map_err(|_| anyhow::anyhow!("invalid worker PATH"))?;
        env.insert("PATH".into(), value);
        env.insert("PYINSTALLER_RESET_ENVIRONMENT".into(), "1".into());
    }
    Ok(env)
}

fn interpreter_live(child: &Process, pid: u32) -> bool {
    pid > 1
        && matches!(child.try_wait(), Ok(None))
        && (pid == child.pid()
            || (cfg!(windows)
                && child
                    .active_process_ids()
                    .is_ok_and(|ids| ids.contains(&pid))))
}

pub(super) fn profile(name: &str) -> Result<Value> {
    let mut packages = json!({"psutil":"6.1.1"});
    match name {
        "core.v1" => (),
        "data.v1" => {
            let extra = json!({
                "duckdb":"1.5.5", "matplotlib":"3.11.1", "numpy":"2.5.1", "pandas":"3.0.5",
                "plotly":"6.9.0", "pyarrow":"25.0.0", "safetensors":"0.8.0"
            });
            packages
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
        }
        _ => bail!("unknown kernel runtime profile"),
    }
    let mut profile = json!({
        "schema":"variant1.kernel-runtime-profile.v1", "profile_id":name,
        "python_major_minor":"3.13", "repl_protocol":PROTOCOL, "revision":2, "packages":packages,
    });
    profile["digest"] = json!(digest(&profile)?);
    Ok(profile)
}

fn namespace(request: &CellRequest, profile: &Value) -> Result<Value> {
    let mut document = request.namespace.clone();
    ensure!(
        document["capabilities"].is_array(),
        "capability list is missing"
    );
    document["generation"] = json!(request.generation);
    document["runtime_profile"] = profile.clone();
    Ok(document)
}

fn read(process: &Process, stream: Stream, buffer: &mut [u8]) -> Result<Option<usize>> {
    match process.read(stream, buffer) {
        Ok(n) => Ok(Some(n)),
        Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

async fn receive_loop(
    child: &Process,
    sender: &mpsc::Sender<Result<Value>>,
    diagnostics: &Mutex<Vec<u8>>,
    monitor: &Monitor,
    wake: &Notify,
) -> Result<()> {
    let mut buffer = vec![0; 65536];
    let mut frame = Vec::new();
    let mut stderr = true;
    let mut delay = 1;
    loop {
        let mut activity = false;
        if stderr {
            if let Some(n) = read(child, Stream::Stderr, &mut buffer)? {
                stderr = n != 0;
                activity = true;
                let mut log = diagnostics.lock().unwrap_or_else(|e| e.into_inner());
                log.extend_from_slice(&buffer[..n]);
                let discard = log.len().saturating_sub(16384);
                log.drain(..discard);
            }
        }
        if let Some(n) = read(child, Stream::Stdout, &mut buffer)? {
            ensure!(n != 0, "kernel event pipe closed");
            activity = true;
            for part in buffer[..n].split_inclusive(|c| *c == b'\n') {
                ensure!(
                    frame.len() + part.len() <= DEFAULT_MAX_FRAME_BYTES + 1,
                    "oversized kernel event"
                );
                frame.extend_from_slice(part);
                if !part.ends_with(b"\n") {
                    continue;
                }
                let parsed = parse_frame(&frame, Direction::Event, DEFAULT_MAX_FRAME_BYTES)?;
                let event = parse_payload(&frame)?;
                if !monitor.accept(&event)
                    && (!parsed.id.is_empty() || parsed.kind == "ready")
                    && sender.send(Ok(event)).await.is_err()
                {
                    return Ok(());
                }
                if frame.capacity() > 1024 * 1024 {
                    frame = Vec::new();
                } else {
                    frame.clear();
                }
            }
        }
        if !activity {
            tokio::select! {
                _ = wake.notified() => delay = 1,
                _ = sleep(Duration::from_millis(delay)) => delay = (delay * 2).min(10),
            }
        } else {
            delay = 1;
            tokio::task::yield_now().await;
        }
    }
}

pub(super) struct Worker {
    pub context: super::capsules::CapsuleContext,
    pub(super) python_version: String,
    pub(super) implicit_environment: bool,
    pub capsule_timeout: Duration,
    pub pending_control: bool,
    pub monitor: Arc<Monitor>,
    child: Arc<Process>,
    events: mpsc::Receiver<Result<Value>>,
    diagnostics: Arc<Mutex<Vec<u8>>>,
    reader: JoinHandle<()>,
    wake: Arc<Notify>,
    dispatch: Arc<Dispatch>,
    pub bridge: BridgeServer,
    pub pid: u32,
    pub binding: String,
    document_hash: String,
    pub profile: Value,
    pub permit: Option<tokio::sync::OwnedSemaphorePermit>,
    #[cfg(target_os = "macos")]
    fonts: Option<super::fonts::FontCache>,
    directory: scratch::Generation,
}

impl Worker {
    pub async fn start(
        config: &KernelConfig,
        req: &CellRequest,
        binding: String,
        directory: scratch::Generation,
    ) -> Result<(Self, String)> {
        let profile = profile(&config.profile)?;
        let document = namespace(req, &profile)?;
        let document_hash = digest(&document)?;
        let context = req.capsule_context(config)?;
        let secret = random::<32>()?;
        let nonce = URL_SAFE.encode(random::<24>()?);
        let token = URL_SAFE.encode(random::<32>()?);
        let dispatch = Arc::new(Dispatch::default());
        let mut bridge_config = BridgeConfig::new(secret.to_vec(), nonce.clone(), req.generation);
        bridge_config.max_frame_bytes = config.max_bridge_bytes;
        bridge_config.max_in_flight = config.fanout;
        bridge_config.wait_heartbeat = config.bridge_timeout / 3;
        let bridge = BridgeServer::start(bridge_config, dispatch.clone()).await?;
        let descriptors = directory.path().join("capabilities.json");
        let gate = directory.path().join("parent-owned.gate");
        directory.publish("capabilities.json", &serde_json::to_vec(&document)?)?;
        let mut env = worker_environment(config, std::env::vars_os())?;
        for (key, value) in [
            (
                "VARIANT1_KERNEL_GATE_FILE",
                gate.to_str().context("invalid gate path")?.into(),
            ),
            ("VARIANT1_KERNEL_GATE_TOKEN", token.clone()),
            (
                "VARIANT1_KERNEL_GATE_TIMEOUT_S",
                config.boot_timeout.as_secs_f64().to_string(),
            ),
            (
                "VARIANT1_KERNEL_BRIDGE_HOST",
                bridge.endpoint().ip().to_string(),
            ),
            (
                "VARIANT1_KERNEL_BRIDGE_PORT",
                bridge.endpoint().port().to_string(),
            ),
            ("VARIANT1_KERNEL_BRIDGE_SECRET", URL_SAFE.encode(secret)),
            ("VARIANT1_KERNEL_NONCE", nonce.clone()),
            ("VARIANT1_KERNEL_GENERATION", req.generation.to_string()),
            (
                "VARIANT1_KERNEL_DESCRIPTORS",
                descriptors
                    .to_str()
                    .context("invalid descriptor path")?
                    .into(),
            ),
            (
                "VARIANT1_KERNEL_BRIDGE_TIMEOUT_S",
                config.bridge_timeout.as_secs_f64().to_string(),
            ),
            (
                "VARIANT1_KERNEL_BRIDGE_MAX_BYTES",
                config.max_bridge_bytes.to_string(),
            ),
            (
                "VARIANT1_KERNEL_BRIDGE_ASYNC_CONCURRENCY",
                config.fanout.to_string(),
            ),
            (
                "VARIANT1_KERNEL_STREAM_CHUNK_BYTES",
                config.worker_stream_chunk_bytes.to_string(),
            ),
            (
                "VARIANT1_KERNEL_STREAM_CELL_BYTES",
                config.worker_stream_cell_bytes.to_string(),
            ),
            (
                "VARIANT1_KERNEL_RICH_MESSAGE_BYTES",
                config.worker_rich_message_bytes.to_string(),
            ),
            (
                "VARIANT1_REPL_MAX_FRAME_BYTES",
                DEFAULT_MAX_FRAME_BYTES.to_string(),
            ),
            (
                "VARIANT1_KERNEL_RUNTIME_PROFILE",
                STANDARD.encode(serde_json::to_vec(&profile)?),
            ),
            ("VARIANT1_BACKEND_INSTANCE_ID", config.instance_id.clone()),
            ("VARIANT1_KERNEL_PARENT_PID", std::process::id().to_string()),
            ("PYTHONNOUSERSITE", "1".into()),
            ("PYTHONUNBUFFERED", "1".into()),
            ("PYTHONUTF8", "1".into()),
            ("PYTHONIOENCODING", "utf-8".into()),
        ] {
            env.insert(key.to_owned(), value);
        }
        #[cfg(target_os = "macos")]
        let fonts = super::fonts::FontCache::attach(
            config,
            &req.chat_id,
            &binding,
            directory.path(),
            &mut env,
        );
        let spec = SpawnSpec {
            argv: config.command.clone(),
            cwd: req.cwd.to_str().context("invalid workspace path")?.into(),
            env,
            shell: false,
            transport: Transport::Pipe,
            cols: 0,
            rows: 0,
        };
        directory.check()?;
        let limits = config.job_limits;
        let child = Arc::new(
            tokio::task::spawn_blocking(move || Process::spawn_with_limits(spec, limits)).await??,
        );
        directory.publish("parent-owned.gate", token.as_bytes())?;
        let pid = child.pid();
        let (sender, events) = mpsc::channel(4);
        let diagnostics = Arc::<Mutex<Vec<u8>>>::default();
        let log = diagnostics.clone();
        let monitor = Monitor::new(&child, req)?;
        let observer = monitor.clone();
        let pipe = child.clone();
        let wake = Arc::new(Notify::new());
        let signal = wake.clone();
        let reader = tokio::spawn(async move {
            if let Err(error) = receive_loop(&pipe, &sender, &log, &observer, &signal).await {
                let _ = sender.send(Err(error)).await;
            }
        });
        let worker = Self {
            context,
            python_version: String::new(),
            implicit_environment: req.namespace["session"]["environment_digest"]
                .as_str()
                .is_none_or(str::is_empty),
            capsule_timeout: if config.cell_timeout.is_zero() {
                Duration::from_secs(60)
            } else {
                config
                    .cell_timeout
                    .clamp(Duration::from_secs(2), Duration::from_secs(60))
            },
            pending_control: false,
            monitor,
            child,
            events,
            reader,
            wake,
            dispatch,
            bridge,
            pid,
            binding,
            diagnostics,
            profile,
            document_hash,
            permit: None,
            #[cfg(target_os = "macos")]
            fonts,
            directory,
        };
        Ok((worker, nonce))
    }

    pub(super) async fn ready(&mut self, generation: u64, nonce: &str) -> Result<()> {
        let ready = self.receive().await?;
        let interpreter = ready["pid"]
            .as_u64()
            .and_then(|pid| u32::try_from(pid).ok())
            .context("invalid interpreter PID")?;
        let version = ready["python_version"]
            .as_str()
            .context("missing interpreter version")?;
        let (major_minor, patch) = version
            .rsplit_once('.')
            .context("invalid interpreter version")?;
        ensure!(
            ready["type"] == "ready"
                && interpreter_live(&self.child, interpreter)
                && major_minor == self.profile["python_major_minor"]
                && patch.parse::<u16>().is_ok_and(|n| n.to_string() == patch)
                && ready["generation"] == generation
                && ready["nonce"] == nonce
                && ready["runtime_profile_digest"] == self.profile["digest"]
                && self.bridge.handshaken(),
            "worker readiness identity or handshake failed"
        );
        self.pid = interpreter;
        self.python_version = version.to_owned();
        Ok(())
    }

    pub(super) fn check_scratch(&self) -> Result<()> {
        self.directory.check()
    }

    pub fn live(&self) -> bool {
        !self.pending_control
            && !self.reader.is_finished()
            && interpreter_live(&self.child, self.pid)
    }

    pub async fn receive(&mut self) -> Result<Value> {
        match self.events.recv().await {
            Some(Ok(event)) => Ok(event),
            error => {
                let log = self.diagnostics.lock().unwrap_or_else(|e| e.into_inner());
                let message = String::from_utf8_lossy(&log);
                let cause = error
                    .and_then(Result::err)
                    .unwrap_or_else(|| anyhow::anyhow!("kernel event reader ended"));
                Err(cause.context(format!("kernel disconnected {message}")))
            }
        }
    }

    pub async fn send(&self, id: &str, kind: &str, fields: Value) -> Result<()> {
        self.send_tracked(id, kind, fields, &mut false).await
    }

    pub(super) async fn send_tracked(
        &self,
        id: &str,
        kind: &str,
        mut fields: Value,
        submitted: &mut bool,
    ) -> Result<()> {
        ensure!(fields.is_object(), "invalid kernel frame fields");
        fields["schema"] = json!(PROTOCOL);
        fields["type"] = json!(kind);
        fields["id"] = json!(id);
        let mut raw = serde_json::to_vec(&fields)?;
        raw.push(b'\n');
        parse_frame(&raw, Direction::Request, DEFAULT_MAX_FRAME_BYTES)?;
        let mut remaining = raw.as_slice();
        while !remaining.is_empty() {
            let part = &remaining[..remaining.len().min(65536)];
            match self.child.write(part) {
                Ok(0) => bail!("kernel input pipe closed"),
                Ok(n) => {
                    *submitted = true;
                    remaining = &remaining[n..];
                }
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                    sleep(Duration::from_millis(1)).await;
                }
                Err(e) => return Err(e.into()),
            }
        }
        self.wake.notify_one();
        Ok(())
    }

    pub async fn prepare(
        &mut self,
        request: &CellRequest,
        handler: Arc<dyn InvokeHandler>,
    ) -> Result<()> {
        let document = namespace(request, &self.profile)?;
        let hash = digest(&document)?;
        let changed = self.document_hash != hash;
        if changed {
            self.control("mount", json!({"document":document})).await?;
            self.document_hash = hash;
        }
        self.monitor.sync(changed);
        self.bridge
            .register_execution(&request.execution_id, &request.outer_tool_call_id)
            .await?;
        *self.dispatch.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(handler);
        Ok(())
    }

    pub async fn finish(&self, id: &str, grace: Duration) -> bool {
        self.dispatch
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        self.bridge.cancel_execution(id, grace).await
    }

    pub async fn control(&mut self, operation: &str, fields: Value) -> Result<Value> {
        let id = format!("control-{}", super::unique()?);
        self.send(&id, operation, fields).await?;
        loop {
            let event = self.receive().await?;
            if event["id"] != id || event["type"] != "done" {
                continue;
            }
            ensure!(
                event["status"] == "ok",
                "worker {operation} failed: {}",
                event["error"]
            );
            return Ok(event["result"].clone());
        }
    }

    pub(super) async fn quiesce(&mut self) -> Result<()> {
        let bridge = self.bridge.close().await;
        self.reader.abort();
        let owner = self.child.clone();
        tokio::task::spawn_blocking(move || {
            owner.terminate(true)?;
            let start = std::time::Instant::now();
            while owner.try_wait()?.is_none() || owner.active_process_count()? != 0 {
                ensure!(
                    start.elapsed() < Duration::from_secs(3),
                    "kernel processes still running"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        bridge?;
        let _ = (&mut self.reader).await;
        Ok(())
    }

    pub async fn close(mut self, orderly: bool, grace: Duration) -> Result<()> {
        let bridge = self.bridge.close().await;
        if orderly && self.live() {
            let _ = timeout(grace, async {
                self.control("shutdown", json!({})).await?;
                while self.child.try_wait()?.is_none() {
                    sleep(Duration::from_millis(5)).await;
                }
                Ok::<_, anyhow::Error>(())
            })
            .await;
        }
        self.reader.abort();
        let _ = (&mut self.reader).await;
        let owner = self.child.clone();
        #[cfg(target_os = "macos")]
        let fonts = self.fonts.take().filter(|_| orderly);
        tokio::task::spawn_blocking(move || {
            owner.terminate(true)?;
            #[cfg(target_os = "macos")]
            if let Some(fonts) = fonts {
                let _ = fonts.save();
            }
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        bridge
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

#[cfg(all(test, unix))]
#[test]
fn packaged_path_omits_unrepresentable_directories_and_empty_components() {
    let path = |base: &str, inherited: Option<&str>| {
        std::env::join_paths(packaged_paths(Path::new(base), inherited)).unwrap()
    };
    let safe = "/App 東京/bin";
    let moved = "/App: 東京/bin";
    assert_eq!(path(safe, None), safe);
    assert_eq!(
        path(safe, Some(":/a:.:relative::/b:")),
        "/App 東京/bin:/a:/b"
    );
    assert_eq!(path(moved, Some(":/a:.:relative::/b:")), "/a:/b");
    for empty in [None, Some(""), Some("::")] {
        assert_eq!(path(moved, empty), "/usr/bin:/bin");
    }
}

#[test]
fn source_cli_and_bundled_kernel_share_the_same_ambient_boundary() -> Result<()> {
    let root = tempfile::tempdir()?;
    let app = root.path();
    let python = app.join(if cfg!(windows) {
        "worker/.venv/Scripts/python.exe"
    } else {
        "worker/.venv/bin/python"
    });
    let main = app.join("worker/kernel_runtime/worker_main.py");
    for path in [&python, &main] {
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(path, "fixture")?;
    }
    let source = KernelConfig::source(app, app, "fixture")?;
    let mut custom = source.clone();
    custom.command = vec![python.display().to_string(), "-c".into(), "pass".into()];
    let bundled = KernelConfig::packaged(&std::env::current_exe()?, app, "fixture")?;
    for config in [source, custom, bundled] {
        let vars = [
            ("LANG".into(), "C".into()),
            ("HOME".into(), app.as_os_str().to_owned()),
            ("PATH".into(), std::env::join_paths([Path::new("."), app])?),
            ("PYTHONHOME".into(), "private-marker".into()),
            ("PYTHONEXECUTABLE".into(), "private-marker".into()),
            ("PYTHONSTARTUP".into(), "private-marker".into()),
            ("__PYVENV_LAUNCHER__".into(), "private-marker".into()),
            ("DATABASE_URL".into(), "private-marker".into()),
            ("LD_PRELOAD".into(), "private-marker".into()),
            ("DYLD_INSERT_LIBRARIES".into(), "private-marker".into()),
            ("_PYI_APPLICATION_HOME_DIR".into(), "private-marker".into()),
            (
                "VARIANT1_KERNEL_BRIDGE_SECRET".into(),
                "private-marker".into(),
            ),
            ("OTHER".into(), "private-marker".into()),
        ];
        let env = worker_environment(&config, vars)?;
        assert!(!env.values().any(|value| value.contains("private-marker")));
        assert_eq!(env["LANG"], "C");
        assert_eq!(Path::new(&env["HOME"]), app);
        assert!(std::env::split_paths(&env["PATH"]).all(|path| path.is_absolute()));
        assert_eq!(
            env.contains_key("PYINSTALLER_RESET_ENVIRONMENT"),
            config.command.len() == 1
        );
    }
    Ok(())
}
