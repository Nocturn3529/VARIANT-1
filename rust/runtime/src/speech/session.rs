use super::{
    config::{config_key, provider, voice},
    fallback, field, route, Audio, Speech, AUDIO_LIMIT,
};
use anyhow::{anyhow, ensure, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::{collections::VecDeque, sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, oneshot, watch, Mutex},
    task::JoinHandle,
    time::timeout,
};

pub struct SpeechSession {
    speech: Speech,
    out: mpsc::Sender<Value>,
    closed: watch::Sender<bool>,
    transcript: Mutex<Slot>,
    preview: Mutex<Slot>,
    roster: Mutex<Option<JoinHandle<()>>>,
}

#[derive(Default)]
struct Slot {
    recent: VecDeque<String>,
    active: Option<Active>,
}

struct Active {
    session: String,
    request: String,
    cancel: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl Slot {
    fn admit(&mut self, request: &str) -> bool {
        if self.recent.iter().any(|item| item == request)
            || self
                .active
                .as_ref()
                .is_some_and(|a| a.request == request && !a.task.is_finished())
        {
            return false;
        }
        self.recent.push_back(request.into());
        if self.recent.len() > 32 {
            self.recent.pop_front();
        }
        true
    }

    async fn cancel(&mut self, request: &str, session: &str) -> bool {
        let Some(active) = &self.active else {
            return false;
        };
        if !request.is_empty() && request != active.request
            || !session.is_empty() && !active.session.is_empty() && session != active.session
        {
            return false;
        }
        let active = self.active.take().unwrap();
        let cancelled = active.cancel.send(()).is_ok();
        let _ = active.task.await;
        cancelled
    }
}

struct Work {
    request: String,
    session: String,
    input: Input,
}

enum Input {
    Preview {
        purpose: String,
        text: String,
        voice: String,
    },
    Recording {
        bytes: Vec<u8>,
        language: String,
    },
}

enum Output {
    Preview(Audio),
    Transcript(String),
}

fn mono_pcm(wav: &[u8]) -> bool {
    (46..=8 * 1024 * 1024).contains(&wav.len())
        && wav.len().is_multiple_of(2)
        && &wav[..4] == b"RIFF"
        && wav[4..8] == ((wav.len() - 8) as u32).to_le_bytes()
        && &wav[8..22] == b"WAVEfmt \x10\0\0\0\x01\0"
        && wav[22..24] == 1u16.to_le_bytes()
        && wav[24..28] == 16000u32.to_le_bytes()
        && wav[28..32] == 32000u32.to_le_bytes()
        && &wav[32..40] == b"\x02\0\x10\0data"
        && wav[40..44] == ((wav.len() - 44) as u32).to_le_bytes()
}

impl Work {
    fn new(msg: &Value, viewed: &str, preview: bool) -> Result<Self> {
        let supplied = field(msg, "session_id");
        let mut request = field(msg, "request_id").to_owned();
        if request.is_empty() {
            let mut nonce = [0; 16];
            getrandom::fill(&mut nonce).map_err(|_| anyhow!("Speech request ID unavailable."))?;
            let prefix = if preview { "tts" } else { "stt" };
            request = format!("{prefix}-{:032x}", u128::from_be_bytes(nonce));
        }
        ensure!(
            request.len() <= 4096 && supplied.len() <= 4096,
            "Speech request identity exceeded limit."
        );
        let mut session = supplied.to_owned();
        let input = if preview {
            let purpose = fallback(field(msg, "purpose"), "preview");
            let sample = fallback(field(msg, "text"), "Hello from VARIANT-1.");
            let text = if purpose == "chat" {
                session = fallback(supplied, viewed).into();
                sample.chars().take(12000).collect()
            } else {
                sample.to_owned()
            };
            Input::Preview {
                purpose: purpose.into(),
                text,
                voice: field(msg, "voice").into(),
            }
        } else {
            session = fallback(supplied, viewed).into();
            Input::Recording {
                bytes: vec![],
                language: field(msg, "language").into(),
            }
        };
        Ok(Self {
            request,
            session,
            input,
        })
    }

    fn validate(&mut self, msg: &Value, viewed: &str) -> Result<()> {
        match &mut self.input {
            Input::Preview { purpose, .. } => ensure!(
                purpose != "chat" || self.session == viewed,
                "chat changed before speech synthesis started"
            ),
            Input::Recording { bytes, .. } => {
                ensure!(
                    self.session == viewed,
                    "chat changed before transcription started"
                );
                let encoded = field(msg, "audio");
                ensure!(
                    encoded.len() <= AUDIO_LIMIT.div_ceil(3) * 4,
                    "Recording exceeded limit."
                );
                *bytes = STANDARD
                    .decode(encoded)
                    .map_err(|_| anyhow!("transcription failed: invalid base64 audio"))?;
            }
        }
        Ok(())
    }

    fn terminal(&self, result: Option<Result<Output>>) -> Value {
        let mut message = match &self.input {
            Input::Preview { purpose, .. } => {
                json!({"type":"tts:preview","request_id":self.request,
                "session_id":self.session,"purpose":purpose,"audio":"","mime_type":"audio/wav"})
            }
            Input::Recording { .. } => {
                let mut value = json!({"type":"transcript","request_id":self.request,"text":""});
                if !self.session.is_empty() {
                    value["session_id"] = self.session.clone().into();
                }
                value
            }
        };
        match result {
            Some(Ok(Output::Preview(audio))) => {
                message["audio"] = STANDARD.encode(audio.data).into();
                message["mime_type"] = audio.mime_type.into();
            }
            Some(Ok(Output::Transcript(text))) => message["text"] = text.into(),
            Some(Err(error)) => message["error"] = error.to_string().into(),
            None => message["cancelled"] = true.into(),
        }
        message
    }

    async fn run(&mut self, speech: &Speech, cfg: &Value) -> Result<Output> {
        match &mut self.input {
            Input::Preview { text, voice, .. } => speech
                .synthesize_snapshot(cfg, text, None, voice)
                .await
                .map(Output::Preview),
            Input::Recording { bytes, language } => speech
                .transcribe_snapshot(cfg, std::mem::take(bytes), Some(language))
                .await
                .map(Output::Transcript),
        }
    }
}

async fn send(out: &mpsc::Sender<Value>, message: Value) -> Result<()> {
    timeout(Duration::from_secs(5), out.send(message)).await??;
    Ok(())
}

async fn broadcast(speech: &Speech, out: &mpsc::Sender<Value>, message: Value) -> Result<()> {
    if !speech.host.broadcast(message.clone()) {
        send(out, message).await?;
    }
    Ok(())
}

async fn status(speech: &Speech, out: &mpsc::Sender<Value>) -> Result<()> {
    broadcast(speech, out, json!({"type":"engine","voice":speech.state()})).await
}

impl SpeechSession {
    pub(super) fn new(speech: Speech, out: mpsc::Sender<Value>) -> Self {
        Self {
            speech,
            out,
            closed: watch::channel(false).0,
            transcript: Mutex::default(),
            preview: Mutex::default(),
            roster: Mutex::default(),
        }
    }

    pub fn close(&self) {
        self.closed.send_replace(true);
    }

    pub async fn cancel_transcription(&self, chat: &str) -> bool {
        self.transcript.lock().await.cancel("", chat).await
    }

    pub async fn cancel(&self, chat: &str) -> bool {
        let (recording, preview) = tokio::join!(self.cancel_transcription(chat), async {
            self.preview.lock().await.cancel("", chat).await
        });
        recording || preview
    }

    pub const SAMPLE_TEXT: &'static str = "Hello from VARIANT-1.";

    pub async fn synthesize_sample(
        &self,
        config: &Value,
        authority: Arc<dyn super::SpeechHost>,
    ) -> Result<Audio> {
        self.synthesize_reviewed_reply(config, authority, Self::SAMPLE_TEXT)
            .await
    }

    pub async fn synthesize_reviewed_reply(
        &self,
        config: &Value,
        authority: Arc<dyn super::SpeechHost>,
        text: &str,
    ) -> Result<Audio> {
        ensure!(
            !text.is_empty() && text.trim() == text && text.chars().take(12001).count() <= 12000,
            "Invalid reviewed reply."
        );
        self.speech.running()?;
        let speech = self.speech.clone().with_host(authority);
        let mut closed = self.closed.subscribe();
        let mut stopped = speech.shared.stopping.subscribe();
        ensure!(
            !*closed.borrow() && !*stopped.borrow(),
            "Speech session closed."
        );
        tokio::select! {
            biased;
            _ = closed.changed() => Err(anyhow!("Speech session closed.")),
            _ = stopped.changed() => Err(anyhow!("Speech service stopped.")),
            result = speech.synthesize_snapshot(config, text, None, "") => result,
        }
    }

    pub async fn transcribe_reviewed(
        &self,
        msg: &Value,
        viewed: &str,
        config: Value,
        authority: Arc<dyn super::SpeechHost>,
    ) -> Result<()> {
        self.speech.running()?;
        ensure!(!*self.closed.borrow(), "Speech session closed.");
        let speech = self.speech.clone().with_host(authority);
        self.start(msg, viewed, false, Some((speech, config))).await
    }

    async fn start(
        &self,
        msg: &Value,
        viewed: &str,
        preview: bool,
        reviewed: Option<(Speech, Value)>,
    ) -> Result<()> {
        let mut work = Work::new(msg, viewed, preview)?;
        let mut slot = if preview {
            self.preview.lock().await
        } else {
            self.transcript.lock().await
        };
        if !slot.admit(&work.request) {
            return Ok(());
        }
        if let Err(err) = work.validate(msg, viewed) {
            return send(&self.out, work.terminal(Some(Err(err)))).await;
        }
        if reviewed.is_some()
            && !matches!(&work.input,Input::Recording { bytes,.. } if mono_pcm(bytes))
        {
            let error = anyhow!("Expected a mono 16 kHz PCM recording.");
            return send(&self.out, work.terminal(Some(Err(error)))).await;
        }
        slot.cancel("", "").await;
        let (speech, cfg) = reviewed.unwrap_or_else(|| (self.speech.clone(), self.speech.config()));
        let out = self.out.clone();
        let (cancel, cancelled) = oneshot::channel();
        let mut closed = self.closed.subscribe();
        let mut stopped = speech.shared.stopping.subscribe();
        let request = work.request.clone();
        let session = work.session.clone();
        let task = tokio::spawn(async move {
            if *closed.borrow() || *stopped.borrow() {
                return;
            }
            let interrupted = work.terminal(None);
            tokio::select! {
                biased;
                _ = closed.changed() => {}
                _ = stopped.changed() => {}
                _ = cancelled => {
                    let _ = send(&out, interrupted).await;
                }
                _ = async {
                    let result = work.run(&speech, &cfg).await;
                    if matches!(result, Ok(Output::Transcript(_))) {
                        let _ = status(&speech, &out).await;
                    }
                    let _ = send(&out, work.terminal(Some(result))).await;
                } => {}
            }
        });
        slot.active = Some(Active {
            request,
            session,
            cancel,
            task,
        });
        Ok(())
    }

    async fn roster(&self, refresh: bool) {
        let speech = self.speech.clone();
        let cfg = speech.config();
        let out = self.out.clone();
        let mut closed = self.closed.subscribe();
        let mut stopped = speech.shared.stopping.subscribe();
        let mut task = self.roster.lock().await;
        if let Some(previous) = task.take() {
            previous.abort();
        }
        *task = Some(tokio::spawn(async move {
            if *closed.borrow() || *stopped.borrow() {
                return;
            }
            let id = provider(&cfg, "tts");
            let key = config_key(&cfg);
            if !refresh && speech.engines.is_some() {
                tokio::select! {
                    biased;
                    _ = closed.changed() => return,
                    _ = stopped.changed() => return,
                    _ = speech.discover_engines() => {}
                }
                if *closed.borrow() || *stopped.borrow() || config_key(&speech.config()) != key {
                    return;
                }
                if send(&out, json!({"type":"engine","voice":speech.state()}))
                    .await
                    .is_err()
                    || *closed.borrow()
                    || *stopped.borrow()
                    || config_key(&speech.config()) != key
                {
                    return;
                }
            }
            let result = tokio::select! {
                biased;
                _ = closed.changed() => return,
                _ = stopped.changed() => return,
                answer = speech.voices(&cfg) => answer,
            };
            if *closed.borrow() || *stopped.borrow() || config_key(&speech.config()) != key {
                return;
            }
            let mut message = json!({"type":"tts:voices","route":route(&id),"provider":id,"config_key":key,"items":[]});
            match result {
                Ok(items) => {
                    message["items"] = items.into();
                    message["current"] = voice(&cfg, &id).into();
                }
                Err(err) => message["error"] = err.to_string().into(),
            }
            let _ = if refresh {
                broadcast(&speech, &out, message).await
            } else {
                send(&out, message).await
            };
        }));
    }

    async fn settings(&self, msg: &Value) -> Result<()> {
        let speech = self.speech.clone();
        let owned = msg.clone();
        let result = tokio::task::spawn_blocking(move || match field(&owned, "type") {
            "tts:set" => speech.set_config(field(&owned, "key"), &owned["value"]),
            kind => speech.set_credential(
                field(&owned, "capability"),
                field(&owned, "provider"),
                (kind == "speech:credential:set").then(|| field(&owned, "key")),
            ),
        })
        .await?;
        let request = field(msg, "request_id");
        if let Err(error) = result {
            return send(
                &self.out,
                json!({"type":"speech:rejected","request_id":request,"error":error.to_string()}),
            )
            .await;
        }
        if !request.is_empty() || msg["type"] != "tts:set" {
            send(
                &self.out,
                json!({"type":"speech:accepted","request_id":request}),
            )
            .await?;
        }
        if self.speech.needs_inventory() {
            self.speech.discover_engines().await?;
        }
        status(&self.speech, &self.out).await?;
        if msg["type"] == "tts:set"
            && matches!(field(msg, "key"), "tts_provider" | "voice" | "tts_options")
        {
            self.roster(true).await;
        }
        Ok(())
    }

    pub async fn dispatch(&self, viewed: &str, msg: &Value) -> Result<bool> {
        self.speech.running()?;
        ensure!(!*self.closed.borrow(), "Speech session closed.");
        let request = field(msg, "request_id");
        let session = field(msg, "session_id");
        match field(msg, "type") {
            "tts:set" | "speech:credential:set" | "speech:credential:clear" => {
                self.settings(msg).await?
            }
            "tts:voices" => self.roster(false).await,
            "tts:preview" => self.start(msg, viewed, true, None).await?,
            "voice:transcribe" => self.start(msg, viewed, false, None).await?,
            "tts:preview:cancel" => {
                self.preview.lock().await.cancel(request, session).await;
            }
            "voice:transcribe:cancel" => {
                self.transcript.lock().await.cancel(request, session).await;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

impl Drop for SpeechSession {
    fn drop(&mut self) {
        self.close();
    }
}
