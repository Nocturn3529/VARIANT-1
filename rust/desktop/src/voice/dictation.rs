use super::{Deck, Duration, Instant, Panel, Provider, Stage, Uuid, Value, Zeroizing, json};
use base64::{Engine, engine::general_purpose::STANDARD};

#[cfg(not(any(test, feature = "smoke")))]
mod input;
#[cfg(any(test, feature = "smoke"))]
mod input {
    use super::*;
    pub(super) struct Capture;
    impl Capture {
        pub(super) fn start() -> Result<Self, &'static str> {
            Ok(Self)
        }
        pub(super) fn peaks(&self) -> Option<Peaks> {
            None
        }
        pub(super) fn complete(&self) -> bool {
            false
        }
        pub(super) fn finish(self) -> Option<Clip> {
            Clip::from_pcm(Zeroizing::new(vec![0; RATE * 2]))
        }
    }
}
use input::Capture;

const RATE: usize = 16_000;
const MAX_SECONDS: u64 = 120;
const BYTE_LIMIT: usize = MAX_SECONDS as usize * RATE * 2;
const WAIT: Duration = Duration::from_secs(120);
const STALE: &str = "The review expired. Close this window and start a new recording.";
const LOST: &str = "Couldn’t confirm the transcription. Your draft hasn’t changed.";

pub(crate) type Peaks = [u16; 48];

// The newest 2.4 seconds only. Each bar covers 50 ms of mono 16-bit PCM.
#[cfg(any(test, not(feature = "smoke")))]
fn recent_peaks(data: &[u8]) -> Peaks {
    let mut peaks = [0; 48];
    let (samples, _) = data.as_chunks::<2>();
    for (out, chunk) in peaks.iter_mut().rev().zip(samples.rchunks(RATE / 20)) {
        *out = chunk
            .iter()
            .map(|&p| i16::from_le_bytes(p).unsigned_abs())
            .max()
            .unwrap_or(0);
    }
    peaks
}

#[test]
fn meter_preserves_silence_and_limits_the_history_to_the_current_window() {
    let mut data = vec![0; RATE / 10 * 50];
    assert_eq!(recent_peaks(&data), [0; 48]);
    data[0..2].copy_from_slice(&i16::MAX.to_le_bytes());
    let end = data.len();
    data[end - 2..].copy_from_slice(&i16::MIN.to_le_bytes());
    data[end - 1602..end - 1600].copy_from_slice(&(-900i16).to_le_bytes());
    let levels = recent_peaks(&data);
    assert_eq!(levels[..46], [0; 46]);
    assert_eq!(levels[46..], [900, 32768]);
    data.push(255);
    assert_eq!(recent_peaks(&data), levels);
}

pub struct Clip(Zeroizing<Vec<u8>>);

impl Clip {
    fn from_pcm(pcm: Zeroizing<Vec<u8>>) -> Option<Self> {
        (!pcm.is_empty() && pcm.len() <= BYTE_LIMIT && pcm.len().is_multiple_of(2))
            .then_some(Self(pcm))
    }
    pub fn seconds(&self) -> f32 {
        self.0.len() as f32 / (RATE * 2) as f32
    }
    fn encoded(&self) -> String {
        let len = self.0.len() as u32;
        let rate = RATE as u32;
        let mut data = Zeroizing::new(Vec::with_capacity(self.0.len() + 44));
        data.extend(b"RIFF");
        data.extend((36 + len).to_le_bytes());
        data.extend(b"WAVEfmt ");
        data.extend(16u32.to_le_bytes());
        data.extend(1u16.to_le_bytes());
        data.extend(1u16.to_le_bytes());
        data.extend(rate.to_le_bytes());
        data.extend((rate * 2).to_le_bytes());
        data.extend(2u16.to_le_bytes());
        data.extend(16u16.to_le_bytes());
        data.extend(b"data");
        data.extend(len.to_le_bytes());
        data.extend(self.0.as_slice());
        STANDARD.encode(&*data)
    }
}

pub enum Phase {
    Loading,
    Ready,
    Recording(Instant),
    Review(Clip),
    Pending { request: String, until: Instant },
    Transcript(Zeroizing<String>),
    Failed(&'static str),
}

pub struct Dictation {
    review: Box<Panel>,
    pub phase: Phase,
    pub notice: &'static str,
    capture: Option<Capture>,
}

impl Dictation {
    pub fn open(deck: &Deck, now: Instant) -> (Self, Value) {
        let (review, request) = Panel::open(deck, now);
        (
            Self {
                review,
                phase: Phase::Loading,
                notice: "",
                capture: None,
            },
            request,
        )
    }

    pub(crate) fn peaks(&self) -> Option<Peaks> {
        if !matches!(self.phase, Phase::Recording(_)) {
            return None;
        }
        self.capture.as_ref()?.peaks()
    }

    pub fn provider(&self) -> Option<&Provider> {
        self.review.state()?.stt.active().filter(|p| p.available)
    }

    pub fn bound(&self, d: &Deck) -> bool {
        self.review.epoch == d.epoch
            && self.review.chat == d.active
            && d.ready()
            && d.current().is_some_and(|c| c.pending.is_none())
    }

    fn fail(&mut self, reason: &'static str) {
        self.capture = None;
        self.review.fail();
        self.phase = Phase::Failed(reason);
    }

    pub fn failed(&mut self, msg: &Value) -> bool {
        if let Phase::Pending { request, .. } = &self.phase {
            if msg["request_id"] == *request {
                self.fail(LOST);
                return true;
            }
        } else if self.review.failed(msg) {
            self.fail(super::UNAVAILABLE);
            return true;
        }
        false
    }

    pub fn receive(&mut self, d: &Deck, msg: &mut Value, now: Instant) {
        if !self.bound(d) || msg["session_id"] != self.review.chat {
            return;
        }
        match &self.phase {
            Phase::Loading
                if msg["type"] == "speech:settings" && msg["request_id"] == self.review.request =>
            {
                self.review.receive(d, msg, now);
                if self.provider().is_some() {
                    self.phase = Phase::Ready;
                } else if self.review.state().is_none() {
                    self.fail(super::UNAVAILABLE);
                } else {
                    self.fail(
                        "Choose an available transcription provider in Settings → Voice first.",
                    );
                }
            }
            Phase::Pending { request, until }
                if msg["type"] == "transcript" && msg["request_id"] == *request =>
            {
                let Value::String(text) = msg["text"].take() else {
                    self.fail(LOST);
                    return;
                };
                let text = Zeroizing::new(text);
                if now >= *until
                    || msg.get("error").is_some()
                    || msg.get("cancelled").is_some_and(|c| c != false)
                    || text.len() > 100_000
                    || text.trim().is_empty()
                    || text
                        .chars()
                        .any(|c| c.is_control() && !matches!(c, '\n' | '\t' | '\r'))
                {
                    self.fail(LOST);
                } else {
                    self.phase = Phase::Transcript(text);
                }
            }
            _ => {}
        }
    }

    pub fn start(&mut self, d: &Deck, now: Instant) {
        if !matches!(self.phase, Phase::Ready) || !self.bound(d) || self.provider().is_none() {
            return;
        }
        if now + Duration::from_secs(MAX_SECONDS) >= self.review.deadline {
            self.fail(STALE);
            return;
        }
        match Capture::start() {
            Ok(capture) => {
                self.notice = "";
                self.capture = Some(capture);
                self.phase = Phase::Recording(now)
            }
            Err(reason) => self.notice = reason,
        }
    }

    pub fn stop(&mut self) {
        if !matches!(self.phase, Phase::Recording(_)) {
            return;
        }
        if let Some(clip) = self.capture.take().and_then(Capture::finish) {
            self.phase = Phase::Review(clip);
        } else {
            self.fail("Couldn’t capture any audio. Check the microphone and try again.");
        }
    }

    pub fn transcribe(&mut self, d: &Deck, now: Instant) -> Option<Value> {
        if !self.bound(d) || self.provider().is_none() || self.review.revision.is_empty() {
            return None;
        }
        if now >= self.review.deadline {
            self.fail(STALE);
            return None;
        }
        let Phase::Review(clip) = &self.phase else {
            return None;
        };
        let request = Uuid::new_v4().to_string();
        let revision = std::mem::take(&mut self.review.revision);
        let mut command = json!({"type":"voice:transcribe","session_id":self.review.chat,"request_id":request,
            "expected_revision":revision.as_str(),"approved":true});
        command["audio"] = Value::String(clip.encoded());
        self.phase = Phase::Pending {
            request,
            until: now + WAIT,
        };
        Some(command)
    }

    pub fn tick(&mut self, d: &Deck, now: Instant) -> Option<Value> {
        if !self.bound(d) {
            return self.cancel(d);
        }
        match self.phase {
            Phase::Pending { until, .. } if now >= until => {
                let command = self.cancel(d);
                self.fail(LOST);
                return command;
            }
            Phase::Pending { .. } | Phase::Transcript(_) | Phase::Failed(_) => {}
            Phase::Loading => {
                if !self.review.tick(d, now) || matches!(self.review.stage, Stage::Failed) {
                    self.fail(super::UNAVAILABLE);
                }
            }
            _ if now >= self.review.deadline => self.fail(STALE),
            Phase::Recording(start)
                if now.duration_since(start).as_secs() >= MAX_SECONDS
                    || self.capture.as_ref().is_some_and(Capture::complete) =>
            {
                self.stop()
            }
            _ => {}
        }
        None
    }

    pub fn cancel(&mut self, d: &Deck) -> Option<Value> {
        let command = match &self.phase {
            Phase::Pending { request, .. } if d.epoch == self.review.epoch && d.epoch != 0 => Some(
                json!({"type":"voice:transcribe:cancel","session_id":self.review.chat,"request_id":request}),
            ),
            _ => None,
        };
        self.fail("Cancelled.");
        command
    }

    pub fn insert(&mut self, d: &mut Deck) -> bool {
        if !self.bound(d) {
            return false;
        }
        let Phase::Transcript(text) = &self.phase else {
            return false;
        };
        let Some(c) = d.chats.get_mut(&self.review.chat) else {
            return false;
        };
        if !c.draft.is_empty() && !c.draft.ends_with(char::is_whitespace) {
            c.draft.push(' ');
        }
        c.draft.push_str(text.trim());
        self.phase = Phase::Failed("Added to draft.");
        true
    }
}
