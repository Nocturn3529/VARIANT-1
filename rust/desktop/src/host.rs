pub(crate) mod activation;
#[path = "bundle.rs"]
mod bundle;
pub(crate) mod compare;
mod drain;
mod greeting;
mod handshake;
mod trial;
#[cfg(any(target_os = "macos", test))]
pub(crate) use trial::process_serial;

use serde::Deserialize;
use std::{
    env, fs, io,
    net::{Ipv4Addr, SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};
use tungstenite::WebSocket;
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Runtime {
    Python,
    Adapter,
    Native,
}

impl Runtime {
    fn startup_error(self, code: Option<i32>, previous: bool) -> &'static str {
        #[cfg(unix)]
        if self == Self::Native && code == Some(77) {
            return "Check the profile folder and its config folder. Your account must own both. The group and other users must have no write access.";
        }
        if self == Self::Native && code == Some(78) {
            return "Chat, work and agent checkpoints need separate database files inside this profile without links. Check VARIANT1_CONVERSATION_DB, VARIANT1_WORK_DB, VARIANT1_AGENT_SNAPSHOT_DB and VARIANT1_AGENT_SNAPSHOT_DIR.";
        }
        if previous {
            return "The previous connection could not be safely replaced. Check that the other app and host have exited, then reopen the app.";
        }
        "The host exited during startup"
    }

    fn select(rust: bool, mode: &str) -> Result<Self, String> {
        match (rust, mode) {
            (false, "") => Ok(Self::Python),
            (true, "" | "adapter") => Ok(Self::Adapter),
            (true, "native" | "native-trial") => Ok(Self::Native),
            (false, _) => Err("Set VARIANT1_RUST_HOST to select a Rust host mode".into()),
            _ => Err("Set VARIANT1_RUST_HOST_MODE to adapter, native or native-trial".into()),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Python => "Python host",
            Self::Adapter => "Rust host with Python adapter",
            Self::Native => "Rust host with native services",
        }
    }

    fn matches(self, state: &serde_json::Value) -> bool {
        let rust = state["host_runtime"] == "rust";
        match self {
            Self::Python => !rust,
            Self::Adapter => rust && state["service_runtime"] == "adapter",
            Self::Native => rust && state["service_runtime"] == "native",
        }
    }
}

#[derive(Clone)]
pub struct Config {
    trial: bool,
    pub root: PathBuf,
    pub data: PathBuf,
    pub runtime: Runtime,
    executable: Option<PathBuf>,
}

impl Config {
    #[cfg(target_os = "macos")]
    pub(crate) fn standard_bundle(&self) -> bool {
        cfg!(feature = "bundled")
            && !cfg!(feature = "smoke")
            && self.runtime == Runtime::Native
            && !self.trial
            && env::var_os("VARIANT1_NATIVE_DATA_DIR").is_none()
            && trial::native_profile().is_ok_and(|path| self.data == path)
    }

    pub fn load() -> Result<Self, String> {
        let selected = env::var_os("VARIANT1_NATIVE_DATA_DIR");
        let requested = trial::requested(
            &env::args_os().skip(1).collect::<Vec<_>>(),
            selected.as_deref(),
            cfg!(feature = "bundled"),
        )?;
        let packaged_trial = requested.is_some();
        let data = match requested.or_else(|| selected.map(PathBuf::from)) {
            Some(path) => path,
            None => trial::native_profile()?,
        };
        if !data.is_absolute() {
            return Err("Use an absolute directory for the native profile".into());
        }
        if cfg!(feature = "bundled") {
            if packaged_trial {
                trial::validate(&data, None)?;
            }
            let desktop = env::current_exe().map_err(|_| "Could not locate the native desktop")?;
            let (root, host) = bundle::resolve(
                &desktop,
                &data,
                cfg!(target_os = "macos"),
                env::consts::EXE_SUFFIX,
            )?;
            return Ok(Self {
                trial: packaged_trial,
                root,
                data,
                runtime: Runtime::Native,
                executable: Some(host),
            });
        }
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .map_err(|_| "Could not locate the source checkout")?;
        #[cfg(feature = "smoke")]
        let root = if env::var("VARIANT1_NATIVE_SMOKE").as_deref() == Ok("1") {
            env::current_dir().map_err(|_| "Cannot access isolated checkout")?
        } else {
            root
        };
        let executable = env::var_os("VARIANT1_RUST_HOST").map(PathBuf::from);
        let mode = env::var("VARIANT1_RUST_HOST_MODE").unwrap_or_default();
        let runtime = Runtime::select(executable.is_some(), &mode)?;
        let trial = mode == "native-trial";
        if trial {
            if env::var_os("VARIANT1_NATIVE_DATA_DIR").is_none() || !trial::existing_copy(&data) {
                return Err("Choose an existing trial copy with VARIANT1_NATIVE_DATA_DIR.".into());
            }
            trial::validate(&data, Some(&root))?;
        }
        if executable
            .as_ref()
            .is_some_and(|p| !p.is_absolute() || !p.is_file())
        {
            return Err("Use an absolute path to the Rust host".into());
        }
        Ok(Self {
            trial,
            root,
            data,
            runtime,
            executable,
        })
    }

    pub fn is_rust(&self) -> bool {
        self.executable.is_some()
    }
}

#[derive(Deserialize, PartialEq)]
struct Record {
    pid: u32,
    ui_pid: u32,
    process_started_at: f64,
    port: u16,
    token: String,
    version: String,
    instance_id: String,
}

impl Record {
    fn matches_launch(&self, instance: &str, version: &str) -> bool {
        self.pid > 1
            && self.ui_pid == std::process::id()
            && self.process_started_at.is_finite()
            && self.process_started_at > 0.0
            && self.port > 0
            && self.instance_id == instance
            && self.version == version
            && (16..=512).contains(&self.token.len())
            && self
                .token
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c))
    }

    fn healthy(&self, agent: &ureq::Agent, runtime: Runtime, trial: bool) -> bool {
        let url = format!("http://127.0.0.1:{}/health", self.port);
        let Ok(mut response) = agent.get(url).call() else {
            return false;
        };
        if response.status() != 200 {
            return false;
        }
        let Ok(body) = response
            .body_mut()
            .with_config()
            .limit(64 * 1024)
            .read_to_string()
        else {
            return false;
        };
        let Ok(state) = serde_json::from_str::<serde_json::Value>(&body) else {
            return false;
        };
        state["status"] == "ok"
            && state["ready"] != false
            && state["version"] == self.version
            && state["instance_id"] == self.instance_id
            && runtime.matches(&state)
            && trial_matches(&state, trial)
    }
}

fn trial_matches(state: &serde_json::Value, requested: bool) -> bool {
    let work = &state["work"];
    if requested {
        work["trial_profile"] == true
            && work["scheduler_running"] == false
            && work["ready"] == false
    } else {
        work["trial_profile"] != true
    }
}

pub(crate) type Connection = (WebSocket<TcpStream>, greeting::Greeting);

pub struct Host {
    trial: bool,
    child: Child,
    #[cfg(all(windows, not(feature = "bundled")))]
    python_launcher: Option<PathBuf>,
    #[cfg(all(windows, not(feature = "bundled")))]
    server: Option<variant1_workbench_files::windows::VenvChild>,
    instance: String,
    path: PathBuf,
    version: String,
    runtime: Runtime,
    agent: ureq::Agent,
    record: Option<Record>,
    _lock: fs::File,
}

impl Host {
    pub fn launch(config: &Config, stopped: &AtomicBool) -> Result<Self, String> {
        let data = &config.data;
        let lock = handshake::lock(data)?;
        let path = data.join("backend.json");
        let previous = handshake::previous(&path, config.is_rust())?;
        let instance = Uuid::new_v4().simple().to_string();
        let version = serde_json::from_slice::<serde_json::Value>(
            &fs::read(config.root.join("package.json"))
                .map_err(|_| "Missing application metadata")?,
        )
        .ok()
        .and_then(|v| v["version"].as_str().map(str::to_owned))
        .ok_or("Missing application version")?;
        let mut command = if let Some(executable) = &config.executable {
            let mut host = Command::new(executable);
            host.arg("--app-root").arg(&config.root);
            host
        } else if cfg!(feature = "bundled") {
            return Err("Missing bundled Rust host".into());
        } else {
            let interpreter = if cfg!(windows) {
                "backend/.venv/Scripts/python.exe"
            } else {
                "backend/.venv/bin/python"
            };
            let mut python = Command::new(config.root.join(interpreter));
            variant1_workbench_files::profile::isolate_python_service(&mut python);
            python.arg(config.root.join("backend/server.py"));
            python
        };
        if config.runtime != Runtime::Native {
            command.env_remove("VARIANT1_RUST_GOOGLE_OAUTH_CLIENT");
        }
        if config.runtime != Runtime::Native || config.trial || cfg!(feature = "bundled") {
            command
                .env_remove("VARIANT1_RUST_GROK_HOME")
                .env_remove("VARIANT1_RUST_GROK_EXECUTABLE");
        }
        if cfg!(feature = "bundled") {
            bundle::configure(&mut command, env::vars_os());
            if config.trial {
                command
                    .arg("--trial-profile")
                    .arg(data)
                    .env_remove("VARIANT1_SECRETSTORE_KEY");
            }
        } else {
            command.env_remove("VARIANT1_RUST_PACKAGED");
            if config.trial {
                variant1_workbench_files::profile::isolate_trial(&mut command);
                command.env("VARIANT1_RUST_HOST_MODE", "native-trial");
            }
            let node = config.root.join(if cfg!(windows) {
                "runtimes/node/node.exe"
            } else {
                "runtimes/node/bin/node"
            });
            if node.is_file() {
                command.env("VARIANT1_NODE_EXECUTABLE", node);
            }
        }
        if let Some(digest) = previous.as_ref() {
            command.arg("--recover-record").arg(digest);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        let child = command
            .arg("--port-file")
            .arg(&path)
            .current_dir(&config.root)
            .env("VARIANT1_DATA_DIR", data)
            .env("VARIANT1_UI_PID", std::process::id().to_string())
            .env("VARIANT1_BACKEND_INSTANCE_ID", &instance)
            .env("PYTHONUTF8", "1")
            .env("PYTHONIOENCODING", "utf-8")
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .env_remove("VARIANT1_LLM_CONFIG")
            .env_remove("VARIANT1_RUST_HOST")
            .env_remove("VARIANT1_NATIVE_DATA_DIR")
            .env_remove("VARIANT1_NATIVE_SMOKE")
            .env_remove("VARIANT1_NATIVE_RESTORE")
            .env_remove("VARIANT1_NATIVE_WEB_PROBE")
            .env_remove("VARIANT1_NATIVE_TOOL_PROBE")
            .env_remove("VARIANT1_NATIVE_MANAGE")
            .env_remove("VARIANT1_NATIVE_CATALOG")
            .env_remove("VARIANT1_NATIVE_AUTOMATIONS")
            .env_remove("VARIANT1_NATIVE_DESKTOP_STATUS")
            .env_remove("VARIANT1_NATIVE_RUNTIME")
            .env_remove("VARIANT1_NATIVE_TURNS")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Could not launch the selected host. {e}"))?;
        let agent = ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(2)))
            .build()
            .into();
        let mut host = Host {
            trial: config.trial,
            child,
            #[cfg(all(windows, not(feature = "bundled")))]
            python_launcher: (config.runtime == Runtime::Python && !config.is_rust())
                .then(|| PathBuf::from(command.get_program())),
            #[cfg(all(windows, not(feature = "bundled")))]
            server: None,
            instance,
            path,
            version,
            runtime: config.runtime,
            agent,
            record: None,
            _lock: lock,
        };
        let start = Instant::now();
        while !stopped.load(Ordering::Acquire) && start.elapsed() < Duration::from_secs(45) {
            match host.child.try_wait() {
                Ok(None) => {}
                Ok(Some(status)) => {
                    return Err(host
                        .runtime
                        .startup_error(status.code(), previous.is_some())
                        .into());
                }
                Err(_) => return Err("Could not check the host process during startup".into()),
            }
            host.pin_record();
            if host.verified().is_some() {
                return Ok(host);
            }
            thread::sleep(Duration::from_millis(60));
        }
        Err("Host startup could not be confirmed".into())
    }

    fn read_record(&self) -> Option<Record> {
        let data = handshake::read(&self.path).ok()?;
        serde_json::from_slice(&data).ok()
    }

    fn pin_record(&mut self) {
        if self.record.is_some() {
            return;
        }
        let Some(record) = self
            .read_record()
            .filter(|r| r.matches_launch(&self.instance, &self.version))
        else {
            return;
        };
        if record.pid != self.child.id() {
            #[cfg(not(all(windows, not(feature = "bundled"))))]
            return;
            #[cfg(all(windows, not(feature = "bundled")))]
            {
                let Some(server) = self.python_launcher.as_ref().and_then(|path| {
                    variant1_workbench_files::windows::venv_child(self.child.id(), record.pid, path)
                }) else {
                    return;
                };
                self.server = Some(server);
            }
        }
        self.record = Some(record);
    }

    fn matching_record(&self) -> Option<&Record> {
        let record = self.record.as_ref()?;
        (self.read_record()? == *record).then_some(record)
    }

    fn removable(&self) -> bool {
        #[cfg(all(windows, not(feature = "bundled")))]
        if self.server.as_ref().is_some_and(|server| !server.exited()) {
            return false;
        }
        self.matching_record().is_some()
    }

    pub fn running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn live_record(&self) -> Option<&Record> {
        #[cfg(all(windows, not(feature = "bundled")))]
        if self.server.as_ref().is_some_and(|server| !server.is_live()) {
            return None;
        }
        self.matching_record()
    }

    fn verified(&self) -> Option<&Record> {
        if !self
            .live_record()?
            .healthy(&self.agent, self.runtime, self.trial)
        {
            return None;
        }
        self.live_record()
    }

    pub fn connect(&self, pinned: Option<&str>) -> Option<Connection> {
        let record = self.verified()?;
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, record.port));
        let timeout = Some(Duration::from_secs(3));
        let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).ok()?;
        stream.set_nodelay(true).ok()?;
        stream.set_write_timeout(timeout).ok()?;
        stream.set_read_timeout(timeout).ok()?;
        let mut url = format!("ws://{addr}/ws?token={}", record.token);
        if let Some(chat) = pinned {
            if self.runtime != Runtime::Native
                || chat.is_empty()
                || chat.trim() != chat
                || chat.chars().any(char::is_control)
            {
                return None;
            }
            let query = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("view_role", "detached_chat")
                .append_pair("view_chat_id", chat)
                .append_pair("view_handoff", "1")
                .finish();
            url.push('&');
            url.push_str(&query);
        }
        let (socket, _) = tungstenite::client(url.as_str(), stream).ok()?;
        socket
            .get_ref()
            .set_read_timeout(Some(Duration::from_millis(32)))
            .ok()?;
        Some((
            socket,
            greeting::Greeting::new(record, self.runtime, self.trial, pinned),
        ))
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        if self.running() {
            self.pin_record();
            if let Some(record) = self.verified() {
                let grace = self
                    .agent
                    .post(format!("http://127.0.0.1:{}/shutdown", record.port))
                    .header("Authorization", format!("Bearer {}", record.token))
                    .send_empty()
                    .map(|response| drain::grace(self.runtime, &response))
                    .unwrap_or(drain::DEFAULT);
                let start = Instant::now();
                while self.running() && start.elapsed() < grace {
                    thread::sleep(Duration::from_millis(45));
                }
            }
            if self.running() {
                let _ = self.child.kill();
            }
        }
        if self.child.wait().is_ok() && self.removable() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub fn timed_out(e: &tungstenite::Error) -> bool {
    matches!(e,tungstenite::Error::Io(err) if matches!(err.kind(),io::ErrorKind::WouldBlock|io::ErrorKind::TimedOut))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_trial_requires_an_explicitly_paused_scheduler() {
        let mut state = serde_json::json!({"work":{"trial_profile":true,"scheduler_running":false,"ready":false}});
        assert!(super::trial_matches(&state, true));
        assert!(!super::trial_matches(&state, false));
        for field in ["scheduler_running", "ready"] {
            state["work"][field] = true.into();
            assert!(!super::trial_matches(&state, true));
            state["work"][field] = false.into();
        }
        state["work"]["trial_profile"] = serde_json::Value::Null;
        assert!(!super::trial_matches(&state, true));
        assert!(super::trial_matches(&state, false));
        assert!(matches!(
            Runtime::select(true, "native-trial"),
            Ok(Runtime::Native)
        ));
        assert!(Runtime::select(false, "native-trial").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn folder_permissions_take_priority_only_on_native_permission_refusal() {
        for previous in [true, false] {
            let message = Runtime::Native.startup_error(Some(77), previous);
            assert!(message.contains("profile folder") && message.contains("config folder"));
            assert!(!message.contains("previous connection"));
            for runtime in [Runtime::Python, Runtime::Adapter] {
                assert_ne!(runtime.startup_error(Some(77), previous), message);
            }
            for code in [None, Some(1), Some(78)] {
                assert_ne!(Runtime::Native.startup_error(code, previous), message);
            }
        }
    }

    #[test]
    fn database_guidance_requires_the_native_startup_code() {
        for previous in [true, false] {
            let message = Runtime::Native.startup_error(Some(78), previous);
            assert!(
                message.contains("VARIANT1_CONVERSATION_DB")
                    && message.contains("VARIANT1_WORK_DB")
                    && message.contains("VARIANT1_AGENT_SNAPSHOT_DB")
                    && message.contains("VARIANT1_AGENT_SNAPSHOT_DIR")
            );
            for runtime in [Runtime::Python, Runtime::Adapter] {
                assert_ne!(runtime.startup_error(Some(78), previous), message);
            }
            assert_eq!(
                Runtime::Native
                    .startup_error(None, previous)
                    .contains("previous connection"),
                previous
            );
        }
    }
    #[test]
    fn explicit_service_mode_must_match_the_health_response() {
        let python = serde_json::json!({"status":"ok"});
        let native = serde_json::json!({"host_runtime":"rust","service_runtime":"native"});
        let adapter = serde_json::json!({"host_runtime":"rust","service_runtime":"adapter"});
        assert!(Runtime::select(false, "native").is_err());
        assert!(Runtime::select(true, "unknown").is_err());
        for (mode, expected, other) in [
            ("native", &native, &adapter),
            ("adapter", &adapter, &native),
            ("", &adapter, &native),
        ] {
            let selected = Runtime::select(true, mode).unwrap();
            assert!(selected.matches(expected));
            assert!(!selected.matches(other));
            assert!(!selected.matches(&python));
        }
    }
    #[test]
    fn rejects_foreign_owner_and_invalid_credentials() {
        let mut r = Record {
            pid: 123,
            ui_pid: std::process::id(),
            process_started_at: 123.0,
            instance_id: "launch".into(),
            version: "1".into(),
            port: 1337,
            token: "abcde12345abcde12345".into(),
        };
        assert!(r.matches_launch("launch", "1"));
        assert!(!r.matches_launch("old", "1"));
        assert!(!r.matches_launch("launch", "2"));
        r.pid = 1;
        assert!(!r.matches_launch("launch", "1"));
        r.pid = 123;
        r.ui_pid = 1;
        assert!(!r.matches_launch("launch", "1"));
        r.ui_pid = std::process::id();
        r.token.push('&');
        assert!(!r.matches_launch("launch", "1"));
    }

    #[test]
    fn only_the_pinned_server_record_can_be_reused_or_removed() {
        use serde_json::json;
        let file = tempfile::NamedTempFile::new().unwrap();
        let mut child = Command::new(env::current_exe().unwrap())
            .arg("--list")
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        child.wait().unwrap();
        let mut host = Host {
            trial: false,
            child,
            #[cfg(all(windows, not(feature = "bundled")))]
            python_launcher: None,
            #[cfg(all(windows, not(feature = "bundled")))]
            server: None,
            instance: "launch".into(),
            path: file.path().into(),
            version: "1".into(),
            runtime: Runtime::Native,
            agent: ureq::Agent::new_with_defaults(),
            record: None,
            _lock: tempfile::tempfile().unwrap(),
        };
        let mut payload = json!({"pid":pid+1,"ui_pid":std::process::id(),"process_started_at":12.5,
            "instance_id":"launch","version":"1","port":1337,"token":"a".repeat(32)});
        let write =
            |v: &serde_json::Value| fs::write(file.path(), serde_json::to_vec(v).unwrap()).unwrap();
        write(&payload);
        host.pin_record();
        assert!(host.live_record().is_none() && !host.removable());
        payload["pid"] = pid.into();
        write(&payload);
        host.pin_record();
        assert!(host.live_record().is_some() && host.removable());
        for (key, val) in [
            ("pid", json!(pid + 1)),
            ("ui_pid", json!(std::process::id() + 1)),
            ("process_started_at", json!(12.51)),
            ("instance_id", json!("other")),
            ("version", json!("2")),
            ("port", json!(1338)),
            ("token", json!("b".repeat(32))),
        ] {
            let mut changed = payload.clone();
            changed[key] = val;
            write(&changed);
            host.pin_record();
            assert!(host.live_record().is_none() && !host.removable(), "{key}");
        }
        drop(host);
        assert!(file.path().is_file());
    }
}
