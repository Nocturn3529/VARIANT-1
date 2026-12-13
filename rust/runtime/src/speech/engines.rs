use super::{field, Audio, AUDIO_LIMIT, JSON_LIMIT};
use anyhow::{anyhow, ensure, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{oneshot, watch, Semaphore};
use variant1_execution_hosts::{
    bounded::{run_bounded, Limits},
    inherited_environment, SpawnSpec, Transport,
};

pub(super) fn child_env() -> BTreeMap<String, String> {
    inherited_environment()
        .filter(|(key, _)| {
            let name = key.to_ascii_uppercase();
            !name.starts_with("VARIANT1_")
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

const ADAPTER: &str = r#"
import importlib.util, io, json, os, struct, sys, wave
out = os.fdopen(os.dup(1), "wb")
os.dup2(2, 1)
job = json.load(sys.stdin.buffer)
engine = job["provider"]
if engine == "probe":
    out.write(json.dumps([k for k,v in job["modules"].items() if importlib.util.find_spec(v)]).encode())
    sys.exit(0)

text, voice, speed, model = (job[k] for k in ("text", "voice", "speed", "model"))
rate = 24000
if engine == "edge":
    import asyncio, edge_tts
    async def run():
        source = edge_tts.Communicate(text, voice=voice, rate=f"{round((speed-1)*100):+d}%")
        async for part in source.stream():
            if part.get("type") == "audio":
                out.write(part["data"])
    asyncio.run(run())
    sys.exit(0)
if engine == "piper":
    from piper import PiperVoice
    source = PiperVoice.load(model)
    data = io.BytesIO()
    with wave.open(data, "wb") as stream:
        try:
            from piper import SynthesisConfig
        except ImportError:
            source.synthesize_wav(text,stream)
        else:
            source.synthesize_wav(text,stream,syn_config=SynthesisConfig(length_scale=1.0/speed))
    out.write(data.getvalue())
    sys.exit(0)
if engine == "kokoro":
    from kokoro_onnx import Kokoro
    source = Kokoro(model,job["voices"])
    names = sorted(map(str,source.get_voices() or []))
    if job["list"]:
        out.write(json.dumps(names).encode())
        sys.exit(0)
    if names and voice not in names:
        voice = "af_nova" if "af_nova" in names else names[0]
    samples, rate = source.create(text,voice=voice,speed=speed,lang="en-us")
elif engine == "kittentts":
    from kittentts import KittenTTS
    samples = KittenTTS(model).generate(text,voice=voice,speed=speed,clean_text=job["clean"])
elif engine == "neutts":
    from neutts import NeuTTS
    from pathlib import Path
    device = job["device"]
    source = NeuTTS(backbone_repo=model,backbone_device="gpu" if device=="cuda" else device,
                    codec_repo="neuphonic/neucodec",codec_device=device)
    ref = Path(job["ref_text"]).read_text(encoding="utf-8").strip()
    samples = source.infer(text,source.encode_reference(job["ref_audio"]),ref)
else:
    raise ValueError("unknown speech engine")
import numpy as np
samples = np.asarray(samples,dtype=np.float32).reshape(-1)
out.write(struct.pack("<I",int(rate or 24000)))
out.write((np.clip(samples,-1,1)*32767).astype("<i2").tobytes())
"#;

pub(super) struct Engines {
    python: PathBuf,
    cwd: PathBuf,
    installed: watch::Receiver<Option<BTreeSet<String>>>,
    stopping: watch::Receiver<bool>,
    inference: Arc<Semaphore>,
    metadata: Arc<Semaphore>,
}

impl Engines {
    pub fn open(python: &Path, cwd: &Path, stopping: watch::Receiver<bool>) -> Result<Self> {
        ensure!(
            python.is_absolute() && python.is_file() && python.to_str().is_some(),
            "Speech Python must be an absolute executable path."
        );
        let (discovery, installed) = watch::channel(None);
        let engines = Self {
            python: python.into(),
            cwd: cwd.into(),
            installed,
            stopping: stopping.clone(),
            inference: Arc::new(Semaphore::new(1)),
            metadata: Arc::new(Semaphore::new(1)),
        };
        let job = json!({"provider":"probe","modules":{"edge":"edge_tts","kokoro":"kokoro_onnx",
            "kittentts":"kittentts","neutts":"neutts","piper":"piper"}});
        let command = engines.command();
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
        Ok(engines)
    }

    fn command(&self) -> SpawnSpec {
        let mut env = child_env();
        env.insert("HF_HUB_OFFLINE".into(), "1".into());
        env.insert("TRANSFORMERS_OFFLINE".into(), "1".into());
        SpawnSpec {
            argv: vec![
                self.python.display().to_string(),
                "-I".into(),
                "-B".into(),
                "-c".into(),
                ADAPTER.into(),
            ],
            env,
            cwd: self.cwd.display().to_string(),
            shell: false,
            transport: Transport::Pipe,
            cols: 0,
            rows: 0,
        }
    }

    fn run(command: SpawnSpec, job: Value, cancel: impl Fn() -> bool) -> Result<Vec<u8>> {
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
        let result = run_bounded(command, &serde_json::to_vec(&job)?, &limits, cancel)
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
        let mut installed = self.installed.clone();
        let _ = installed.wait_for(Option::is_some).await;
    }

    pub async fn drain(&self) -> Result<()> {
        self.ready().await;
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
        let command = self.command();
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
