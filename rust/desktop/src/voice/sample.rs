use super::{
    Deck, Duration, Instant, Panel, Settings, Stage, Uuid, Value, Zeroizing, credentials, json,
    local_endpoint,
};
use crate::speech::{Sound, decode_sample};

pub const TEXT: &str = "Hello from VARIANT-1.";
pub(super) const UNAVAILABLE: &str =
    "Couldn’t verify this voice sample. Refresh Voice before trying again.";
const STOPPED: &str = "Sample stopped. Refresh Voice to review another sample.";
const CANCELLED: &str =
    "Sample cancelled here. A submitted request may still have reached the provider.";
const DECLINED: &str = "Sample declined. Refresh Voice to review another sample.";
const DONE: &str = "Sample finished. Refresh Voice to review another sample.";
const TIMEOUT: Duration = Duration::from_secs(70);

pub(super) fn offer(settings: &Settings, raw: &Value) -> Option<Value> {
    let t = &settings.tts;
    let p = t.channel.active()?;
    if !t.channel.available
        || !p.available
        || p.voice.trim().is_empty()
        || t.voice != p.voice
        || raw["speed"].as_f64()? != t.speed
    {
        return None;
    }
    let key = match p.id.as_str() {
        "piper" if p.destination == "local" => "none",
        "kokoro" if p.destination == "local" || local_endpoint(&p.destination) => "none",
        "openai" | "mistral" | "xai" | "elevenlabs" | "deepinfra" | "gemini" | "minimax"
            if credentials::fixed(&p.id) == Some(p.destination.as_str())
                || local_endpoint(&p.destination) =>
        {
            "dedicated"
        }
        _ => return None,
    };
    let exact = json!({"schema":"variant1.speech-sample.v1","text":TEXT,"provider":p.id,"voice":t.voice,
           "speed":raw["speed"],"destination":p.destination,"credential":key});
    (*raw == exact).then_some(exact)
}

pub(crate) enum Step {
    Review,
    Waiting { approved: bool },
    Cancelling,
    Ready(Zeroizing<Vec<u8>>),
    Playing(Sound),
}

impl Panel {
    pub fn sample_step(&self) -> Option<&Step> {
        if let Stage::Sample(step) = &self.stage {
            Some(step)
        } else {
            None
        }
    }

    pub fn sample_available(&self, deck: &Deck) -> bool {
        deck.speech_sample
            && deck.ready()
            && deck.epoch == self.epoch
            && deck.active == self.chat
            && matches!(self.stage, Stage::Ready)
            && !self.show_keys
            && self.key.is_empty()
            && self
                .state()
                .is_some_and(|s| s.sample.is_some() && self.speed == s.tts.speed)
    }

    pub fn review_sample(&mut self, deck: &Deck, now: Instant) {
        if self.tick(deck, now) && self.sample_available(deck) {
            self.notice = "";
            self.stage = Stage::Sample(Step::Review);
        }
    }

    pub fn decide_sample(&mut self, deck: &Deck, approved: bool, now: Instant) -> Option<Value> {
        if !self.tick(deck, now)
            || !deck.speech_sample
            || !matches!(self.sample_step(), Some(Step::Review))
        {
            return None;
        }
        let sample = self.state.as_mut()?.sample.take()?;
        self.request = Uuid::new_v4().to_string();
        self.deadline = now + TIMEOUT;
        self.stage = Stage::Sample(Step::Waiting { approved });
        Some(
            json!({"type":"speech:sample","session_id":self.chat,"request_id":self.request,
            "expected_revision":self.revision.as_str(),"approved":approved,"sample":sample}),
        )
    }

    pub fn stop_sample(&mut self, deck: &Deck, now: Instant) -> Option<Value> {
        if !self.tick(deck, now) || !deck.speech_sample {
            return None;
        }
        match self.sample_step()? {
            Step::Waiting { approved: true } => {
                self.stage = Stage::Sample(Step::Cancelling);
                Some(
                    json!({"type":"speech:sample:cancel","session_id":self.chat,"request_id":self.request,
                    "expected_revision":self.revision.as_str()}),
                )
            }
            Step::Ready(_) | Step::Playing(_) => {
                self.finish_sample(STOPPED);
                None
            }
            _ => None,
        }
    }

    fn finish_sample(&mut self, notice: &'static str) {
        self.fail();
        self.notice = notice;
    }

    pub fn drop_sample(&mut self) {
        if self.sample_step().is_some() {
            self.finish_sample(UNAVAILABLE);
        } else if let Some(s) = self.state.as_mut() {
            s.sample = None;
        }
    }

    pub fn sampled(&mut self, deck: &Deck, msg: &Value, now: Instant) {
        if !self.tick(deck, now)
            || !matches!(
                self.sample_step(),
                Some(Step::Waiting { .. } | Step::Cancelling)
            )
            || msg["request_id"] != self.request
        {
            return;
        }
        if !deck.speech_sample
            || msg["session_id"] != self.chat
            || msg["expected_revision"] != self.revision.as_str()
            || msg["type"] != "speech:sampled"
            || msg["ok"] != true
        {
            self.finish_sample(UNAVAILABLE);
            return;
        }
        let count = msg.as_object().map_or(0, |v| v.len());
        match (self.sample_step(), msg["status"].as_str(), count) {
            (Some(Step::Waiting { approved: true }), Some("ready"), 8) => {
                let Some(audio) = decode_sample(msg) else {
                    self.finish_sample(UNAVAILABLE);
                    return;
                };
                self.request.clear();
                self.revision = Zeroizing::default();
                self.stage = Stage::Sample(Step::Ready(Zeroizing::new(audio)));
            }
            (Some(Step::Waiting { approved: false }), Some("declined"), 6) => {
                self.finish_sample(DECLINED)
            }
            (Some(Step::Cancelling), Some("ready"), 8)
            | (Some(Step::Cancelling), Some("cancelled"), 6)
            | (Some(Step::Waiting { approved: true }), Some("cancelled"), 6) => {
                self.finish_sample(CANCELLED)
            }
            _ => self.finish_sample(UNAVAILABLE),
        }
    }

    pub fn play_sample(&mut self, deck: &Deck, now: Instant) {
        if !self.tick(deck, now) || !deck.speech_sample {
            self.drop_sample();
            return;
        }
        match &mut self.stage {
            Stage::Sample(Step::Ready(data)) => {
                if let Some(sound) = Sound::start(std::mem::take(&mut **data)) {
                    self.deadline = now + TIMEOUT;
                    self.stage = Stage::Sample(Step::Playing(sound));
                } else {
                    self.finish_sample(UNAVAILABLE);
                }
            }
            Stage::Sample(Step::Playing(sound)) if !sound.is_playing() => self.finish_sample(DONE),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests;
