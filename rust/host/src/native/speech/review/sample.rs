mod reply;

use super::super::{clock, Access};
use super::{field, send, Host, Review, Session, SpeechHost, SpeechTarget, Ticket, STALE};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use reqwest::Request;
use serde_json::{json, Value};
use std::sync::{atomic::Ordering, Arc, Weak};
use std::time::{Duration, Instant};
use tokio::{sync::oneshot, time::timeout};
use variant1_runtime::speech::{Audio, SpeechSession};

const LIMIT: usize = 4 << 20;
const REPLY_LIMIT: usize = 11 << 20;

pub(super) fn offer(voice: &Value, config: &Value, access: Option<&Access>) -> Option<Value> {
    let tts = &voice["tts"];
    let id = tts["provider"].as_str()?;
    let row = tts["providers"]
        .as_array()?
        .iter()
        .find(|row| row["id"] == id)?;
    if row["available"] != true || row["voice"] != tts["voice"] || field(tts, "voice").is_empty() {
        return None;
    }
    let credential = match id {
        "piper" | "kokoro" => "none",
        _ => {
            let target = SpeechTarget::new("tts", id, config).ok()?;
            let access = access?;
            let now = clock().ok()?;
            let (name, shared) = access.candidate(&target, now).ok()?;
            if shared
                || row["destination"] != target.requested_base
                || access.pools.summary(&name, now).ok()?.stored != 1
            {
                return None;
            }
            "dedicated"
        }
    };
    Some(
        json!({"schema":"variant1.speech-sample.v1","text":SpeechSession::SAMPLE_TEXT,
        "provider":id,"voice":tts["voice"],"speed":tts["speed"],
        "destination":row["destination"],"credential":credential}),
    )
}

pub(super) struct Playback {
    request: String,
    ticket: Arc<Ticket>,
    _stop: oneshot::Sender<()>,
}

impl Playback {
    fn matches(&self, msg: &Value) -> bool {
        self.request == msg["request_id"]
            && self.ticket.id == msg["expected_revision"]
            && self.ticket.session == msg["session_id"]
            && match &self.ticket.reply {
                Some((node, hash)) => {
                    msg["type"] == "speech:reply:cancel"
                        && msg["node_id"] == *node
                        && msg["text_sha256"] == *hash
                }
                None => msg["type"] == "speech:sample:cancel",
            }
    }
}

struct Authorization {
    host: Arc<Host>,
    ticket: Arc<Ticket>,
    owner: Weak<Session>,
}

impl SpeechHost for Authorization {
    fn authorize(&self, target: &SpeechTarget, request: &mut Request) -> Result<()> {
        let choice = self.ticket.sample.as_ref().context(STALE)?;
        let owner = self.owner.upgrade().context(STALE)?;
        ensure!(
            target.capability == "tts"
                && choice["provider"] == target.provider
                && choice["destination"] == target.requested_base
                && choice["credential"] == "dedicated"
                && owner.holds_sample(&self.ticket),
            STALE
        );
        self.host
            .authorize_checked(target, request, Some(self.ticket.settings))?;
        ensure!(owner.holds_sample(&self.ticket), STALE);
        Ok(())
    }
}

impl Review {
    fn sample_decision(&self, input: &Value, scope: &Weak<()>) -> Result<Option<Ticket>> {
        let ticket = self.consume(input)?;
        ensure!(
            input.as_object().is_some_and(|o| o.len() == 6)
                && input["type"] == "speech:sample"
                && input["expected_revision"] == ticket.id
                && input["request_id"] != ticket.request
                && ticket.scope.ptr_eq(scope)
                && ticket.sample.is_some()
                && ticket.sample.as_ref() == input.get("sample"),
            STALE
        );
        Ok(input["approved"]
            .as_bool()
            .context(STALE)?
            .then_some(ticket))
    }
}

fn receipt(msg: &Value, status: &str) -> Value {
    if msg["type"] == "speech:reply" || msg["type"] == "speech:reply:cancel" {
        return reply::receipt(msg, status);
    }
    json!({"type":"speech:sampled","request_id":field(msg,"request_id"),
        "session_id":field(msg,"session_id"),"expected_revision":field(msg,"expected_revision"),
        "ok":status!="unavailable","status":status})
}

fn audio_receipt(msg: &Value, audio: Audio) -> Result<Value> {
    let bytes = &audio.data;
    let valid = match audio.mime_type {
        "audio/wav" => bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WAVE"),
        "audio/mpeg" => {
            bytes.starts_with(b"ID3") || matches!(bytes.as_slice(),[255,b,..] if b&0xe0==0xe0)
        }
        _ => false,
    };
    ensure!(valid, STALE);
    if msg["type"] == "speech:reply" {
        if bytes.len() > REPLY_LIMIT {
            let mut refused = receipt(msg, "unavailable");
            refused["status"] = "too_large".into();
            return Ok(refused);
        }
    } else {
        ensure!(bytes.len() <= LIMIT, STALE);
    }
    let mut message = receipt(msg, "ready");
    message["mime_type"] = audio.mime_type.into();
    message["audio"] = STANDARD.encode(bytes).into();
    Ok(message)
}

impl Session {
    fn holds_sample(&self, ticket: &Arc<Ticket>) -> bool {
        !self.closed.load(Ordering::SeqCst)
            && !self.out.is_closed()
            && ticket.scope.strong_count() != 0
            && ticket.expires > Instant::now()
            && self.review.playing.lock().is_ok_and(|slot| {
                slot.as_ref()
                    .is_some_and(|p| Arc::ptr_eq(ticket, &p.ticket))
            })
    }

    async fn generate_sample(
        self: &Arc<Self>,
        ticket: &Arc<Ticket>,
        msg: &Value,
        text: Option<&str>,
    ) -> Result<Value> {
        let owner = self.clone();
        let proof = ticket.clone();
        let config = tokio::task::spawn_blocking(move || {
            owner.review.speech.inspect_config(|config| {
                owner.review.confirm(config, &proof)?;
                Ok(config.clone())
            })
        })
        .await??;
        ensure!(self.holds_sample(ticket), STALE);
        let authority = Authorization {
            host: self.review.host.clone(),
            ticket: ticket.clone(),
            owner: Arc::downgrade(self),
        };
        let audio = match (&ticket.reply, text) {
            (Some(_), Some(text)) => {
                self.session
                    .synthesize_reviewed_reply(&config, Arc::new(authority), text.trim())
                    .await?
            }
            (None, None) => {
                self.session
                    .synthesize_sample(&config, Arc::new(authority))
                    .await?
            }
            _ => anyhow::bail!(STALE),
        };
        audio_receipt(msg, audio)
    }

    async fn play(
        self: Arc<Self>,
        ticket: Arc<Ticket>,
        msg: Value,
        stop: oneshot::Receiver<()>,
        text: Option<zeroize::Zeroizing<String>>,
    ) {
        let response = tokio::select! {
            biased;
            _=stop => return,
            result=timeout(Duration::from_secs(60),self.generate_sample(&ticket,&msg,text.as_ref().map(|s|s.as_str())))=>
                result.ok().and_then(Result::ok).unwrap_or_else(||receipt(&msg,"unavailable")),
        };
        self.deliver_sample(ticket, response).await;
    }

    async fn deliver_sample(&self, ticket: Arc<Ticket>, response: Value) {
        let permit = timeout(Duration::from_secs(5), self.out.reserve()).await;
        let mut active = self
            .review
            .playing
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let current = active.take_if(|p| Arc::ptr_eq(&ticket, &p.ticket));
        if current.is_some()
            && ticket.scope.strong_count() != 0
            && !self.closed.load(Ordering::SeqCst)
        {
            if let Ok(Ok(permit)) = permit {
                permit.send(response);
            }
        }
    }

    pub(super) async fn sample(
        self: &Arc<Self>,
        msg: &Value,
        scope: Option<Weak<()>>,
    ) -> Result<()> {
        let id = field(msg, "request_id");
        let scope = scope.filter(|s| {
            s.strong_count() != 0 && id.len() <= 128 && id.bytes().all(|b| b.is_ascii_graphic())
        });
        if msg["type"] == "speech:sample:cancel" {
            let matched = msg.as_object().is_some_and(|fields| fields.len() == 4)
                && self
                    .review
                    .playing
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take_if(|item| {
                        scope.as_ref().is_some_and(|s| item.ticket.scope.ptr_eq(s))
                            && item.matches(msg)
                    })
                    .is_some();
            if matched {
                send(&self.out, receipt(msg, "cancelled")).await?;
            }
            return Ok(());
        }
        let result = scope
            .context(STALE)
            .and_then(|scope| self.review.sample_decision(msg, &scope));
        let status = match result {
            Ok(Some(ticket)) => {
                let (cancel, stop) = oneshot::channel();
                let ticket = Arc::new(ticket);
                let playing = Playback {
                    ticket: ticket.clone(),
                    request: id.into(),
                    _stop: cancel,
                };
                *self
                    .review
                    .playing
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(playing);
                tokio::spawn(self.clone().play(ticket, msg.clone(), stop, None));
                return Ok(());
            }
            Ok(None) => "declined",
            Err(_) => "unavailable",
        };
        send(&self.out, receipt(msg, status)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::speech::tests::Fixture;

    #[tokio::test]
    async fn changed_keys_or_a_lost_window_prevent_authorization_after_approval() -> Result<()> {
        let fixture = Fixture::new()?;
        let settings = json!({"voice":{"tts_provider":"openai"},
            "cloud":{"keys":{"service-tts-openai":fixture.seal("synthetic-service-key")?}}});
        fixture.save(&settings)?;
        let service = fixture.available()?;
        let (sender, mut inbox) = tokio::sync::mpsc::channel(1);
        let peer = service.session(sender);
        let session = &peer.0;
        let scope = Arc::new(());
        let view = Arc::downgrade(&scope);
        let (revision, state) = session.review.issue("demo", "read", view.clone(), true)?;
        assert_eq!(state["sample"]["credential"], "dedicated");
        let msg = json!({"type":"speech:sample","request_id":"play","expected_revision":revision,
            "session_id":"demo","approved":true,"sample":state["sample"]});
        let ticket = Arc::new(session.review.sample_decision(&msg, &view)?.unwrap());
        let (stop, _done) = oneshot::channel();
        *session.review.playing.lock().unwrap() = Some(Playback {
            request: "play".into(),
            ticket: ticket.clone(),
            _stop: stop,
        });
        let auth = Authorization {
            ticket,
            owner: Arc::downgrade(session),
            host: session.review.host.clone(),
        };
        let target = SpeechTarget::new("tts", "openai", &settings["voice"])?;
        let mut request = Request::new(
            reqwest::Method::POST,
            reqwest::Url::parse("https://api.openai.com/v1/audio/speech")?,
        );
        auth.authorize(&target, &mut request)?;
        assert!(request.headers().contains_key("authorization"));
        request.headers_mut().clear();
        let mut other = settings.clone();
        other["cloud"]["keys"]["service-tts-openai"] = fixture.seal("other-synthetic-key")?.into();
        fixture.save(&other)?;
        assert!(auth.authorize(&target, &mut request).is_err());
        assert!(request.headers().is_empty());
        fixture.save(&settings)?;
        session.out.try_send(json!({"queued": true})).unwrap();
        let wait = session.deliver_sample(auth.ticket.clone(), json!({"audio": "mock"}));
        tokio::pin!(wait);
        assert!(futures_util::poll!(wait.as_mut()).is_pending());
        drop(scope);
        assert_eq!(inbox.recv().await, Some(json!({"queued": true})));
        wait.await;
        assert!(inbox.try_recv().is_err());
        assert!(auth.authorize(&target, &mut request).is_err());
        assert!(request.headers().is_empty());
        service.shutdown().await
    }
}
