mod credentials;
mod display;
mod options;
mod sample;

use super::{
    document, field, send, stamp, Digest32, Host, Session, Speech, SpeechHost, SpeechTarget,
};
use anyhow::{ensure, Context, Result};
use reqwest::Request;
use serde_json::{json, Value};
use std::{
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};

const STALE: &str = "Review the current speech settings and try again.";
const TRANSCRIBE: &str = "voice:transcribe";
const READ: &str = "speech:settings:get";
const CREDENTIAL: &str = "speech:credential:save";

struct Ticket {
    id: String,
    request: String,
    scope: Weak<()>,
    session: String,
    expires: Instant,
    settings: Digest32,
    projection: Digest32,
    sample: Option<Value>,
    editor: Option<Value>,
    reply: Option<(String, String)>,
}

pub(super) struct Review {
    speech: Speech,
    host: Arc<Host>,
    current: Mutex<Option<Ticket>>,
    playing: Mutex<Option<sample::Playback>>,
}

struct Recorded {
    host: Arc<Host>,
    reviewed: Digest32,
}

impl SpeechHost for Recorded {
    fn authorize(&self, target: &SpeechTarget, request: &mut Request) -> Result<()> {
        ensure!(target.capability == "stt", STALE);
        self.host
            .authorize_checked(target, request, Some(self.reviewed))
    }
}

impl Review {
    pub(super) fn new(speech: Speech, host: Arc<Host>) -> Self {
        Self {
            speech,
            host,
            current: Mutex::default(),
            playing: Mutex::default(),
        }
    }

    pub(super) fn clear(&self) {
        self.current
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        self.playing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
    }

    fn inspect(&self, config: &Value) -> Result<(Digest32, Value)> {
        let _guard = self
            .host
            .writer
            .lock()
            .map_err(|_| anyhow::anyhow!(STALE))?;
        let settings = document::load(&self.host.dir)?;
        let snapshot = self.host.snapshot()?;
        snapshot.validate(&settings)?;
        let mut voice = display::voice(&self.speech, config)?;
        voice["credentials"] =
            credentials::listing(&voice, config, &settings, snapshot.access.as_deref());
        if let Some(choice) = sample::offer(&voice, config, snapshot.access.as_deref()) {
            voice["sample"] = choice;
        }
        Ok((stamp(&settings)?, voice))
    }

    fn issue(
        &self,
        chat: &str,
        request: &str,
        scope: Weak<()>,
        allow_sample: bool,
    ) -> Result<(String, Value)> {
        self.issue_for(chat, request, scope, allow_sample, None, None)
    }

    fn issue_for(
        &self,
        chat: &str,
        request: &str,
        scope: Weak<()>,
        allow_sample: bool,
        reply: Option<(String, String)>,
        editor: Option<&Value>,
    ) -> Result<(String, Value)> {
        self.clear();
        self.speech.inspect_config(|config| {
            let (settings, mut voice) = self.inspect(config)?;
            let projection = stamp(&voice)?;
            let editor = if let Some(target) = editor {
                ensure!(allow_sample && reply.is_none(), STALE);
                let edit = options::offer(&voice, config, target)?;
                voice["editor"] = edit.clone();
                Some(edit)
            } else {
                None
            };
            if allow_sample && reply.is_none() {
                voice["provider_options"] = true.into();
            }
            if !allow_sample || editor.is_some() {
                if let Some(fields) = voice.as_object_mut() {
                    fields.remove("sample");
                }
            }
            let mut bytes = [0u8; 32];
            getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!(STALE))?;
            let id: String = bytes.iter().map(|v| format!("{v:02x}")).collect();
            let ticket = Ticket {
                id: id.clone(),
                request: request.into(),
                scope,
                session: chat.to_owned(),
                expires: Instant::now() + Duration::from_secs(300),
                settings,
                projection,
                editor,
                sample: voice.get("sample").cloned(),
                reply,
            };
            *self.current.lock().map_err(|_| anyhow::anyhow!(STALE))? = Some(ticket);
            Ok((id, voice))
        })
    }

    fn take(&self, msg: &Value) -> Result<Ticket> {
        let ticket = self.consume(msg)?;
        ensure!(msg["approved"] == true, STALE);
        Ok(ticket)
    }

    fn consume(&self, msg: &Value) -> Result<Ticket> {
        let ticket = self
            .current
            .lock()
            .map_err(|_| anyhow::anyhow!(STALE))?
            .take_if(|t| {
                t.id == field(msg, "expected_revision") && t.session == field(msg, "session_id")
            })
            .context(STALE)?;
        ensure!(
            ticket.expires > Instant::now()
                && ticket.scope.strong_count() != 0
                && ticket.reply.is_some() == (msg["type"] == "speech:reply")
                && ticket.editor.is_some()
                    == (msg["type"] == "speech:settings:set"
                        && matches!(field(msg, "key"), "stt_options" | "tts_options")),
            STALE
        );
        Ok(ticket)
    }

    fn confirm(&self, config: &Value, ticket: &Ticket) -> Result<Value> {
        let (settings, voice) = self.inspect(config)?;
        ensure!(
            ticket.settings == settings
                && ticket.projection == stamp(&voice)?
                && ticket.expires > Instant::now()
                && ticket.scope.strong_count() != 0,
            STALE
        );
        Ok(voice)
    }

    fn apply(&self, msg: &Value, scope: &Weak<()>) -> Result<()> {
        let ticket = self.take(msg)?;
        let key = field(msg, "key");
        let value = &msg["value"];
        ensure!(
            msg.as_object().is_some_and(|o| o.len() == 7)
                && ticket.scope.ptr_eq(scope)
                && msg["request_id"] != ticket.request
                && matches!(
                    key,
                    "tts_provider"
                        | "stt_provider"
                        | "voice"
                        | "speed"
                        | "auto_tts"
                        | "stt_options"
                        | "tts_options"
                ),
            STALE
        );
        ensure!(
            self.speech.set_config_with(key, value, |before, next| {
                let voice = self.confirm(before, &ticket)?;
                if let Some(editor) = &ticket.editor {
                    options::validate(&voice, editor, key, value)?;
                } else {
                    display::validate(&voice, key, value)?;
                }
                self.host.save_checked(next, Some(ticket.settings))
            })?,
            STALE
        );
        self.host
            .broadcast(json!({"type":"engine","voice":self.speech.state()}));
        Ok(())
    }

    fn recording(&self, msg: &Value) -> Result<(Value, Arc<Recorded>)> {
        let ticket = self.take(msg)?;
        let language = msg
            .get("language")
            .map_or(Some(""), Value::as_str)
            .context(STALE)?;
        ensure!(
            msg.as_object().is_some_and(|o| o.keys().all(|k| matches!(
                k.as_str(),
                "type"
                    | "session_id"
                    | "request_id"
                    | "audio"
                    | "language"
                    | "approved"
                    | "expected_revision"
            ))) && language.len() <= 32
                && language
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-')
                && (1..=11184812).contains(&field(msg, "audio").len()),
            STALE
        );
        self.speech.inspect_config(|config| {
            let state = self.confirm(config, &ticket)?;
            ensure!(state["stt"]["available"] == true, STALE);
            Ok((
                config.clone(),
                Arc::new(Recorded {
                    host: self.host.clone(),
                    reviewed: ticket.settings,
                }),
            ))
        })
    }
}

impl Session {
    pub(super) async fn control(
        self: &Arc<Self>,
        viewed: &str,
        scope: Option<Weak<()>>,
        msg: &Value,
        allow_sample: bool,
    ) -> Result<()> {
        let kind = field(msg, "type");
        let request = field(msg, "request_id");
        let chat = field(msg, "session_id");
        let event = match kind {
            READ => "speech:settings",
            CREDENTIAL => "speech:credential:saved",
            TRANSCRIBE => "transcript",
            _ => "speech:settings:saved",
        };
        let mut response = json!({"type":event,"session_id":chat,"request_id":request});
        let valid = !chat.is_empty()
            && chat == viewed
            && msg["session_id"] == chat
            && msg["request_id"] == request
            && !request.is_empty()
            && request.len() <= 200
            && request.trim() == request
            && !request.chars().any(char::is_control);
        if matches!(kind, "speech:sample" | "speech:sample:cancel") {
            return self
                .sample(msg, scope.filter(|_| valid && allow_sample))
                .await;
        }
        if let Some(scope) = scope.filter(|_| valid) {
            let owner = self.clone();
            let input = msg.clone();
            if kind == TRANSCRIBE {
                let approved =
                    tokio::task::spawn_blocking(move || owner.review.recording(&input)).await?;
                if let Ok((config, authority)) = approved {
                    return self
                        .session
                        .transcribe_reviewed(msg, viewed, config, authority)
                        .await;
                }
            } else if kind == CREDENTIAL {
                let saved =
                    tokio::task::spawn_blocking(move || owner.review.credential(input, &scope))
                        .await?;
                if saved.is_ok() {
                    response["ok"] = true.into();
                    for key in ["operation", "capability", "provider", "destination"] {
                        response[key] = msg[key].clone();
                    }
                    return send(&self.out, response).await;
                }
            } else if kind != READ
                || (input.as_object().is_some_and(|o| {
                    o.len() == 3 || allow_sample && o.len() == 4 && o.contains_key("editor")
                }) && owner.review.speech.discover_engines().await.is_ok())
            {
                let result = tokio::task::spawn_blocking(move || -> Result<_> {
                    if field(&input, "type") == READ {
                        let chat = field(&input, "session_id");
                        let request = field(&input, "request_id");
                        let pair = if let Some(editor) = input.get("editor") {
                            owner.review.issue_for(
                                chat,
                                request,
                                scope,
                                allow_sample,
                                None,
                                Some(editor),
                            )?
                        } else {
                            owner.review.issue(chat, request, scope, allow_sample)?
                        };
                        Ok(Some(pair))
                    } else {
                        owner.review.apply(&input, &scope)?;
                        Ok(None)
                    }
                })
                .await?;
                if let Ok(read) = result {
                    response["ok"] = true.into();
                    if let Some((revision, voice)) = read {
                        response["revision"] = revision.into();
                        response["voice"] = voice;
                    }
                    return send(&self.out, response).await;
                }
            }
        }
        response["error"] = STALE.into();
        if kind == TRANSCRIBE {
            response["text"] = "".into();
        } else {
            response["ok"] = false.into();
        }
        send(&self.out, response).await
    }
}

#[cfg(test)]
mod tests {
    use super::super::{tests::Fixture, SpeechRuntime};
    use super::*;

    fn review(speech: &SpeechRuntime) -> Review {
        Review::new(speech.runtime.clone(), speech.host.clone())
    }

    #[tokio::test]
    async fn expired_and_superseded_approvals_never_authorize_a_change() -> Result<()> {
        let f = Fixture::new()?;
        f.save(&json!({"voice":{}}))?;
        let service = f.available()?;
        let review = review(&service);
        let listener = Arc::new(());
        let (old, _) = review.issue("A", "old", Arc::downgrade(&listener), false)?;
        let (current, _) = review.issue("A", "current", Arc::downgrade(&listener), false)?;
        let mut msg = json!({"expected_revision":old,"approved":true,"session_id":"A"});
        assert!(review.take(&msg).is_err());
        review.current.lock().unwrap().as_mut().unwrap().expires = Instant::now();
        msg["expected_revision"] = current.into();
        assert!(review.take(&msg).is_err());
        assert!(review.current.lock().unwrap().is_none());
        service.shutdown().await
    }

    #[tokio::test]
    async fn a_changed_document_after_approval_prevents_signing_recorded_audio() -> Result<()> {
        let f = Fixture::new()?;
        let mut settings = json!({"voice":{"stt_provider":"openai"},
            "cloud":{"keys":{"service-stt-openai":f.seal("synthetic-audio-key")?}}});
        f.save(&settings)?;
        let service = f.available()?;
        let review = review(&service);
        let listener = Arc::new(());
        let (id, _) = review.issue("A", "check", Arc::downgrade(&listener), false)?;
        let (config, signer) = review.recording(&json!({"expected_revision":id,
            "session_id":"A","approved":true,"audio":"sample"}))?;
        let target = SpeechTarget::new("stt", "openai", &config)?;
        let mut request = Request::new(
            reqwest::Method::POST,
            reqwest::Url::parse("https://api.openai.com/v1/audio/transcriptions")?,
        );
        signer.authorize(&target, &mut request)?;
        assert!(request.headers().contains_key("authorization"));
        request.headers_mut().clear();
        settings["other_setting"] = true.into();
        f.save(&settings)?;
        assert!(signer.authorize(&target, &mut request).is_err());
        assert!(request.headers().is_empty());
        service.shutdown().await
    }
}
