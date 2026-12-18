use super::{field, Audio, AUDIO_LIMIT, JSON_LIMIT};
use crate::worker_gate::Gate;
use anyhow::{anyhow, ensure, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{oneshot, watch, Semaphore};
use variant1_execution_hosts::{
    bounded::{run_gated, Limits},
    inherited_environment, SpawnSpec, Transport,
};

pub(super) fn child_env() -> BTreeMap<String, String> {
    inherited_environment()
        .filter(|(key, _)| {
            let name = key.to_ascii_uppercase();
            !name.starts_with("VARIANT1_")
                && !name.starts_with("_PYI_")
                && !name.starts_with("PYINSTALLER_")
                && ![
                    "KEY",
                    "TOKEN",
                    "SECRET",
                    "CREDENTIAL",
                    "PASSWORD",
                    "PASSWD",
                    "GIT_CONFIG_",
                    "PROXY",
                ]
                .iter()
                .any(|s| name.contains(s))
        })
        .collect()
}

const ADAPTER: &str = include_str!("../../../../backend/kernel_runtime/speech_worker.py");

type Inventory = Option<BTreeSet<String>>;

pub(super) struct Engines {
    python: PathBuf,
    cwd: PathBuf,
    gate_root: Option<PathBuf>,
    discovery: Mutex<Option<watch::Sender<Inventory>>>,
    installed: watch::Receiver<Inventory>,
    stopping: watch::Receiver<bool>,
    inference: Arc<Semaphore>,
    metadata: Arc<Semaphore>,
}

impl Engines {
    pub fn open(
        python: &Path,
        cwd: &Path,
        stopping: watch::Receiver<bool>,
        gate_root: Option<PathBuf>,
    ) -> Result<Self> {
        ensure!(
            python.is_absolute() && python.is_file() && python.to_str().is_some(),
            "Speech Python must be an absolute executable path."
        );
        let (discovery, installed) = watch::channel(None);
        Ok(Self {
            python: python.into(),
            cwd: cwd.into(),
            gate_root,
            discovery: Mutex::new(Some(discovery)),
            installed,
            stopping,
            inference: Arc::new(Semaphore::new(1)),
            metadata: Arc::new(Semaphore::new(1)),
        })
    }

    pub fn discover(&self) -> Result<()> {
        let Some(discovery) = self
            .discovery
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .take()
        else {
            return Ok(());
        };
        let stopping = self.stopping.clone();
        if *stopping.borrow() {
            return Ok(());
        }
        let job = json!({"provider":"probe","modules":{"edge":"edge_tts","kokoro":"kokoro_onnx",
            "kittentts":"kittentts","neutts":"neutts","piper":"piper"}});
        let command = self.command()?;
        std::thread::Builder::new()
            .name("speech-probe".into())
            .spawn(move || {
                let modules =
                    Self::run(command, job, || discovery.is_closed() || *stopping.borrow())
                        .ok()
                        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                        .unwrap_or_default();
                discovery.send_replace(Some(modules));
            })?;
        Ok(())
    }

    fn command(&self) -> Result<(SpawnSpec, Option<Gate>)> {
        let mut env = child_env();
        env.insert("HF_HUB_OFFLINE".into(), "1".into());
        env.insert("TRANSFORMERS_OFFLINE".into(), "1".into());
        let mut argv = vec![self.python.display().to_string()];
        let gate = if let Some(root) = &self.gate_root {
            argv.push("--speech-worker".into());
            env.insert("PYINSTALLER_RESET_ENVIRONMENT".into(), "1".into());
            Some(Gate::prepare(root, &mut env)?)
        } else {
            crate::worker_gate::isolate_checkout_python(&mut env, &self.python, None);
            argv.extend(["-I".into(), "-B".into(), "-c".into(), ADAPTER.into()]);
            None
        };
        Ok((
            SpawnSpec {
                argv,
                env,
                cwd: self.cwd.display().to_string(),
                shell: false,
                transport: Transport::Pipe,
                cols: 0,
                rows: 0,
            },
            gate,
        ))
    }

    fn run(
        (command, gate): (SpawnSpec, Option<Gate>),
        job: Value,
        cancel: impl Fn() -> bool,
    ) -> Result<Vec<u8>> {
        let probe = job["provider"] == "probe";
        let limits = Limits {
            timeout: Duration::from_secs(if probe { 10 } else { 180 }),
            max_stdout_bytes: if probe || job["list"] == true {
                JSON_LIMIT
            } else {
                AUDIO_LIMIT
            },
            max_stderr_bytes: 1 << 20,
            terminate_on_overflow: true,
        };
        let result = run_gated(command, &serde_json::to_vec(&job)?, &limits, cancel, || {
            gate.as_ref().map_or(Ok(()), Gate::release)
        })
        .map_err(|_| anyhow!("Speech runtime launch failed."))?;
        ensure!(!result.timed_out, "Speech engine timed out.");
        ensure!(
            !result.output_limit_exceeded(),
            "Speech engine output exceeded limit."
        );
        ensure!(
            result.returncode == 0 && !result.cancelled && !result.stdout.is_empty(),
            "Speech engine failed to produce output."
        );
        Ok(result.stdout)
    }

    pub fn has(&self, id: &str) -> bool {
        self.installed
            .borrow()
            .as_ref()
            .is_some_and(|modules| modules.contains(id))
    }

    pub async fn ready(&self) {
        let _ = self.discover();
        self.wait_for_discovery().await;
    }

    pub async fn wait_for_discovery(&self) {
        if self
            .discovery
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .is_some()
        {
            return;
        }
        let mut installed = self.installed.clone();
        let _ = installed.wait_for(Option::is_some).await;
    }

    pub async fn drain(&self) -> Result<()> {
        self.wait_for_discovery().await;
        let _inference = self.inference.acquire().await?;
        let _metadata = self.metadata.acquire().await?;
        Ok(())
    }

    pub async fn request(&self, job: Value) -> Result<Vec<u8>> {
        let queue = if job["list"] == true {
            &self.metadata
        } else {
            &self.inference
        };
        let permit = queue.clone().acquire_owned().await?;
        let stopping = self.stopping.clone();
        ensure!(!*stopping.borrow(), "Speech service stopped.");
        let command = self.command()?;
        let (cancel, keep) = oneshot::channel::<()>();
        let answer = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            Self::run(command, job, move || {
                cancel.is_closed() || *stopping.borrow()
            })
        })
        .await?;
        drop(keep);
        answer
    }

    pub async fn synthesize(&self, job: Value) -> Result<Audio> {
        let provider = field(&job, "provider").to_owned();
        self.ready().await;
        ensure!(
            self.has(&provider),
            "{provider} speech engine is not installed."
        );
        let bytes = self.request(job).await?;
        let data = match provider.as_str() {
            "piper" | "edge" => bytes,
            _ => {
                ensure!(bytes.len() > 4, "Speech engine returned empty samples.");
                let rate = u32::from_le_bytes(bytes[..4].try_into()?);
                super::http::wav(&bytes[4..], rate)?
            }
        };
        Ok(Audio {
            data,
            mime_type: if provider == "edge" {
                "audio/mpeg"
            } else {
                "audio/wav"
            },
        })
    }
}
