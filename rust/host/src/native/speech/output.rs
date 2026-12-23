use super::{document, Digest32, Host, Session, Speech, SpeechPeer, SpeechRuntime, Value};
use std::sync::{atomic::Ordering, Arc};
use tokio::sync::watch;
use variant1_runtime::speech::SpokenReply;

pub(super) struct Playback {
    chat: String,
    run: String,
    admission: String,
    _lease: watch::Receiver<()>,
}

pub(in crate::native) struct Reply {
    chat: String,
    revision: Digest32,
    host: Arc<Host>,
    runtime: Speech,
    session: Arc<Session>,
    permit: watch::Sender<()>,
}

impl Session {
    pub(super) fn invalidate(&self, chat: Option<&str>, request: Option<&Value>) {
        let mut slot = self.output.lock().unwrap_or_else(|e| e.into_inner());
        slot.take_if(|p| {
            chat.is_none_or(|id| p.chat == id)
                && request
                    .is_none_or(|msg| msg["run_id"] == p.run && msg["admission_id"] == p.admission)
        });
    }
}

impl SpeechPeer {
    pub(in crate::native) fn stop_reply(&self, chat: &str, request: &Value) {
        self.0.invalidate(Some(chat), Some(request));
    }
}

impl SpeechRuntime {
    pub(in crate::native) fn supersede(&self, chat: &str) {
        for session in self.host.sessions() {
            session.invalidate(Some(chat), None);
        }
    }

    pub(in crate::native) fn reply(
        &self,
        peer: &SpeechPeer,
        chat: &str,
        run: &str,
        admission: &str,
    ) -> Option<Reply> {
        if self.runtime.config()["auto_tts"] != true {
            return None;
        }
        let revision = self.host.snapshot().ok()?.voice;
        let session = &peer.0;
        let mut slot = session.output.lock().ok()?;
        if session.closed.load(Ordering::SeqCst) || session.out.is_closed() {
            return None;
        }
        let (permit, lease) = watch::channel(());
        *slot = Some(Playback {
            chat: chat.into(),
            run: run.into(),
            admission: admission.into(),
            _lease: lease,
        });
        Some(Reply {
            chat: chat.into(),
            revision,
            host: self.host.clone(),
            runtime: self.runtime.clone(),
            session: session.clone(),
            permit,
        })
    }
}

impl Reply {
    fn current(&self) -> bool {
        !self.permit.is_closed()
            && !self.session.closed.load(Ordering::SeqCst)
            && !self.session.out.is_closed()
            && self
                .host
                .snapshot()
                .is_ok_and(|value| value.voice == self.revision)
    }

    async fn allowed(&self) -> bool {
        if !self.current() {
            return false;
        }
        let host = self.host.clone();
        let revision = self.revision;
        tokio::task::spawn_blocking(move || {
            document::inspect(&host.dir, |settings| {
                let active = host.snapshot()?;
                active.validate(settings)?;
                Ok(active.voice == revision && settings["voice"]["auto_tts"] == true)
            })
        })
        .await
        .is_ok_and(|r| r.unwrap_or(false))
            && self.current()
    }

    pub(in crate::native) async fn send(self, text: SpokenReply) {
        tokio::select! {
            biased;
            _ = self.permit.closed() => (),
            _ = self.deliver(text) => (),
        }
    }

    async fn deliver(&self, text: SpokenReply) {
        let Ok(Some(mut event)) = self
            .runtime
            .speak_if(&self.chat, text, || self.current(), self.allowed())
            .await
        else {
            return;
        };
        if !self.allowed().await {
            return;
        }
        let slot = self
            .session
            .output
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(binding) = slot.as_ref().filter(|_| self.current()) {
            event["run_id"] = binding.run.clone().into();
            event["admission_id"] = binding.admission.clone().into();
            let _ = self.session.out.try_send(event);
        }
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        let mut slot = self
            .session
            .output
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !self.permit.is_closed() {
            *slot = None;
        }
    }
}
