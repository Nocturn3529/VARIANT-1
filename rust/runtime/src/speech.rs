mod assets;
mod catalog;
mod config;
mod engines;
mod http;
mod providers;
mod session;
mod whisper;

use anyhow::{bail, ensure, Context, Result};
use assets::Assets;
use config::{config_key, definition, options, provider, speed, voice};
pub use providers::SpokenReply;
use reqwest::{header::HeaderValue, Client, Request};
use serde_json::{json, Value};
pub use session::SpeechSession;
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::sync::{mpsc, watch};

const AUDIO_LIMIT: usize = 32 << 20;
const JSON_LIMIT: usize = 2 << 20;
const TEXT_LIMIT: usize = 1 << 20;

fn field<'a>(object: &'a Value, key: &str) -> &'a str {
    object[key].as_str().unwrap_or_default().trim()
}

fn fallback<'a>(text: &'a str, default: &'a str) -> &'a str {
    if text.is_empty() {
        default
    } else {
        text
    }
}

pub struct Audio {
    pub data: Vec<u8>,
    pub mime_type: &'static str,
}

pub struct SpeechTarget {
    pub capability: &'static str,
    pub provider: &'static str,
    pub trusted_base: &'static str,
    pub requested_base: String,
    pub shared_provider: Option<&'static str>,
}

impl SpeechTarget {
    pub fn new(capability: &str, provider: &str, voice: &Value) -> Result<Self> {
        const DENIED: &str = "This speech provider does not accept stored credentials.";
        let capability = match capability {
            "tts" => "tts",
            "stt" => "stt",
            _ => bail!(DENIED),
        };
        let row = definition(capability, provider).context(DENIED)?;
        let provider = field(row, "id");
        let trusted_base = match provider {
            "openai" => "https://api.openai.com/v1",
            "groq" => "https://api.groq.com/openai/v1",
            "mistral" => "https://api.mistral.ai/v1",
            "xai" => "https://api.x.ai/v1",
            "elevenlabs" => "https://api.elevenlabs.io",
            "deepinfra" => "https://api.deepinfra.com/v1/openai",
            "gemini" => "https://generativelanguage.googleapis.com/v1beta",
            "minimax" => "https://api.minimax.io/v1/t2a_v2",
            _ => bail!(DENIED),
        };
        let requested = match provider {
            "elevenlabs" | "xai" => trusted_base,
            _ => fallback(
                field(options(voice, capability, provider), "base_url"),
                trusted_base,
            ),
        }
        .trim_end_matches('/');
        config::validate_base(requested, provider)?;
        Ok(Self {
            capability,
            provider,
            trusted_base,
            requested_base: requested.into(),
            shared_provider: row["shared_provider"].as_str(),
        })
    }

    pub fn apply(&self, request: &mut Request, key: &str) -> Result<()> {
        ensure!(!key.trim().is_empty(), "Missing speech credential.");
        let (header, mut value) = match self.provider {
            "elevenlabs" => ("xi-api-key", HeaderValue::from_str(key)?),
            "gemini" => ("x-goog-api-key", HeaderValue::from_str(key)?),
            _ => (
                "authorization",
                HeaderValue::from_str(&format!("Bearer {key}"))?,
            ),
        };
        value.set_sensitive(true);
        request.headers_mut().insert(header, value);
        Ok(())
    }
}

pub trait SpeechHost: Send + Sync {
    fn save(&self, _voice: &Value) -> Result<()> {
        bail!("Speech settings unavailable.")
    }
    fn configured(&self, _target: &SpeechTarget) -> bool {
        false
    }
    fn credential(&self, _target: &SpeechTarget, _key: Option<&str>) -> Result<()> {
        bail!("Speech credential store unavailable.")
    }
    fn authorize(&self, _target: &SpeechTarget, _request: &mut Request) -> Result<()> {
        bail!("Speech credential unavailable.")
    }
    fn broadcast(&self, _event: Value) -> bool {
        false
    }
}

struct Unconfigured;
impl SpeechHost for Unconfigured {}

struct Shared {
    assets: Assets,
    config: RwLock<Value>,
    writer: Mutex<()>,
    client: Client,
    whisper: whisper::Whisper,
    stopping: watch::Sender<bool>,
}

#[derive(Clone)]
pub struct Speech {
    shared: Arc<Shared>,
    host: Arc<dyn SpeechHost>,
    engines: Option<Arc<engines::Engines>>,
}

impl Speech {
    pub fn new(app_root: &Path, data_root: &Path, voice: Value, whisper: Value) -> Result<Self> {
        let assets = Assets {
            app: std::path::absolute(app_root)?,
            root: std::path::absolute(data_root)?,
        };
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(90))
            .build()?;
        Ok(Self {
            shared: Arc::new(Shared {
                whisper: whisper::Whisper::new(assets.clone(), whisper),
                assets,
                client,
                config: RwLock::new(config::normalize(voice)),
                writer: Mutex::new(()),
                stopping: watch::channel(false).0,
            }),
            host: Arc::new(Unconfigured),
            engines: None,
        })
    }

    pub fn with_host(mut self, host: Arc<dyn SpeechHost>) -> Self {
        self.host = host;
        self
    }

    pub fn with_python(self, python: &Path) -> Result<Self> {
        self.with_engines(python, None)
    }

    pub fn with_worker(self, worker: &Path) -> Result<Self> {
        let root = self.shared.assets.root.join("data/speech");
        self.with_engines(worker, Some(root))
    }

    fn with_engines(mut self, python: &Path, gate: Option<std::path::PathBuf>) -> Result<Self> {
        let engines = engines::Engines::open(
            python,
            &self.shared.assets.app,
            self.shared.stopping.subscribe(),
            gate,
        )?;
        if self.needs_inventory() {
            engines.discover()?;
        }
        self.engines = Some(Arc::new(engines));
        Ok(self)
    }

    fn needs_inventory(&self) -> bool {
        let (model, voices) = self.shared.assets.kokoro();
        (model.is_file() && voices.is_file())
            || matches!(
                provider(&self.config(), "tts").as_str(),
                "edge" | "kittentts" | "neutts" | "piper"
            )
    }

    pub async fn wait_for_discovery(&self) {
        if let Some(engines) = &self.engines {
            engines.wait_for_discovery().await;
        }
    }

    pub async fn discover_engines(&self) -> Result<()> {
        self.running()?;
        if let Some(engines) = &self.engines {
            engines.ready().await;
        }
        self.running()
    }

    pub fn session(&self, out: mpsc::Sender<Value>) -> SpeechSession {
        SpeechSession::new(self.clone(), out)
    }

    pub async fn shutdown(&self) -> Result<()> {
        self.shared.stopping.send_replace(true);
        let (whisper, optional) = tokio::join!(self.shared.whisper.stop(), async {
            match &self.engines {
                Some(engines) => engines.drain().await,
                None => Ok(()),
            }
        });
        whisper.and(optional)
    }

    fn running(&self) -> Result<()> {
        ensure!(!*self.shared.stopping.borrow(), "Speech service stopped.");
        Ok(())
    }

    fn has_module(&self, id: &str) -> bool {
        self.engines.as_ref().is_some_and(|e| e.has(id))
    }

    fn rows(&self, cfg: &Value, capability: &str, local: bool) -> Vec<Value> {
        let definitions = catalog::definitions();
        let mut rows = Vec::new();
        for definition in definitions[capability].as_array().unwrap() {
            let id = field(definition, "id");
            if self.engines.is_none() && matches!(id, "piper" | "kittentts" | "neutts") {
                continue;
            }
            let configured = definition["auth"] == "none"
                || SpeechTarget::new(capability, id, cfg)
                    .is_ok_and(|target| self.host.configured(&target));
            let mut fields = options(cfg, capability, id)
                .as_object()
                .cloned()
                .unwrap_or_default();
            let base = fields
                .get("base_url")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim();
            let valid = base.is_empty() || config::validate_base(base, id).is_ok();
            let available = valid
                && match id {
                    "kokoro" => !base.is_empty() || local,
                    "local" => local,
                    "edge" | "neutts" | "kittentts" | "piper" => self.has_module(id),
                    _ => configured,
                };
            if !valid {
                fields.remove("base_url");
            }
            let mut row = definition.clone();
            row["env_vars"] = definition["env_vars"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into();
            row["configured"] = configured.into();
            row["available"] = available.into();
            row["config"] = fields.into();
            if capability == "tts" {
                row["voices"] = definitions["voices"][id]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .into();
            }
            rows.push(row);
        }
        rows
    }

    pub fn state(&self) -> Value {
        let cfg = self.config();
        let files = self.shared.whisper.files(&cfg);
        let local_stt = files.available();
        let (model, voices) = self.shared.assets.kokoro();
        let local_tts = model.is_file() && voices.is_file() && self.has_module("kokoro");
        let stt = provider(&cfg, "stt");
        let tts = provider(&cfg, "tts");
        let stt_rows = self.rows(&cfg, "stt", local_stt);
        let tts_rows = self.rows(&cfg, "tts", local_tts);
        let selected =
            |rows: &[Value], id: &str| rows.iter().any(|r| r["id"] == id && r["available"] == true);
        json!({
            "stt":{"route":if stt=="local"{"local"}else{"cloud"},"provider":stt,
                "available":selected(&stt_rows,&stt),"local_available":local_stt,"local_ready":self.shared.whisper.ready(&files),
                "drop_path":files.drop_dir,"binary_path":files.binary,"model_path":files.model,
                "required_runtime":assets::RUNTIME,"accepted_models":["*.bin"],"providers":stt_rows},
            "tts":{"route":route(&tts),"provider":tts,"config_key":config_key(&cfg),
                "available":selected(&tts_rows,&tts),"local_available":local_tts,
                "drop_path":self.shared.assets.drop_dir("kokoro"),"model_path":model,"voices_path":voices,
                "required_files":[assets::MODEL,assets::VOICES],"enabled":cfg["auto_tts"],"speed":speed(&cfg),
                "voice":voice(&cfg,&tts),"providers":tts_rows}
        })
    }
}

fn route(provider: &str) -> &'static str {
    match provider {
        "kokoro" | "piper" | "kittentts" | "neutts" => "local",
        _ => "cloud",
    }
}
