pub mod credentials;
#[cfg(target_os = "macos")]
pub mod dictation;
pub mod options;
#[cfg(target_os = "macos")]
pub(crate) mod reply;
#[cfg(target_os = "macos")]
pub(crate) mod sample;

use crate::deck::Deck;
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;
use zeroize::Zeroizing;

const TIMEOUT: Duration = Duration::from_secs(15);
const REVIEW_WINDOW: Duration = Duration::from_secs(300);
const EXPIRED: &str = "These settings expired. Refresh to review them again.";
const UNCONFIRMED: &str = "Couldn’t verify the change. Refresh to check the current settings.";
const UNAVAILABLE: &str = "Voice settings are unavailable. Refresh to try again.";

#[derive(Deserialize)]
pub struct Provider {
    pub id: String,
    pub name: String,
    kind: String,
    pub destination: String,
    pub configured: bool,
    pub available: bool,
    pub voices: Vec<String>,
    pub voice: String,
}

fn label(text: &str) -> bool {
    text.len() <= 160
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._- ".contains(&b))
}

fn local_endpoint(raw: &str) -> bool {
    let Ok(u) = url::Url::parse(raw) else {
        return false;
    };
    matches!(u.scheme(), "http" | "https")
        && u.username().is_empty()
        && u.password().is_none()
        && u.query().is_none()
        && u.fragment().is_none()
        && matches!(u.path(), "/" | "/v1" | "/api/v1")
        && u.port() != Some(0)
        && (matches!(u.host(), Some(url::Host::Ipv4(ip)) if ip.is_loopback())
            || matches!(u.host(),Some(url::Host::Ipv6(ip)) if ip.is_loopback()))
        && u.as_str().trim_end_matches('/') == raw
}

impl Provider {
    fn destination_valid(&self) -> bool {
        if self.destination.is_empty() {
            return !self.available;
        }
        if self.kind == "local" {
            return self.destination == "local"
                && matches!(
                    self.id.as_str(),
                    "local" | "kokoro" | "kittentts" | "neutts" | "piper"
                );
        }
        match self.id.as_str() {
            "edge" => self.destination == "Microsoft Edge",
            "kokoro" => local_endpoint(&self.destination),
            _ => credentials::fixed(&self.id)
                .is_some_and(|base| self.destination == base || local_endpoint(&self.destination)),
        }
    }

    fn valid(&self) -> bool {
        !self.id.is_empty()
            && self.id.len() <= 64
            && self
                .id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(&b))
            && !self.name.trim().is_empty()
            && label(&self.name)
            && label(&self.voice)
            && matches!(self.kind.as_str(), "local" | "cloud")
            && self.destination_valid()
            && self.voices.len() <= 512
            && self
                .voices
                .iter()
                .all(|name| !name.trim().is_empty() && label(name))
    }

    pub fn endpoint(&self) -> &str {
        match self.destination.as_str() {
            "" => "Unavailable",
            "local" => "On this computer",
            destination => destination,
        }
    }

    pub fn external(&self) -> bool {
        self.kind == "cloud" && !self.destination.is_empty() && !local_endpoint(&self.destination)
    }
}

#[derive(Deserialize)]
pub struct Channel {
    pub provider: String,
    pub available: bool,
    pub providers: Vec<Provider>,
}

impl Channel {
    pub fn lookup(&self, id: &str) -> Option<&Provider> {
        self.providers.iter().find(|p| p.id == id)
    }

    pub fn active(&self) -> Option<&Provider> {
        self.lookup(&self.provider)
    }

    fn valid(&self) -> bool {
        let mut ids = std::collections::HashSet::new();
        label(&self.provider)
            && self.providers.len() <= 64
            && self
                .providers
                .iter()
                .all(|p| p.valid() && ids.insert(&p.id))
            && self.available == self.active().is_some_and(|p| p.available)
    }
}

#[derive(Deserialize)]
pub struct Playback {
    #[serde(flatten)]
    pub channel: Channel,
    pub enabled: bool,
    pub voice: String,
    pub speed: f64,
}

#[derive(Deserialize)]
pub struct Settings {
    #[cfg(target_os = "macos")]
    #[serde(skip)]
    sample: Option<Value>,
    #[serde(default)]
    pub provider_options: bool,
    pub editor: Option<options::Options>,
    pub stt: Channel,
    pub tts: Playback,
    #[serde(skip)]
    pub credentials: Option<credentials::Listing>,
}

impl Settings {
    fn parse(value: &Value) -> Option<Self> {
        let mut v: Self = serde_json::from_value(value.clone()).ok()?;
        v.credentials = credentials::Listing::parse(&value["credentials"], &v);
        (v.tts.channel.valid()
            && v.stt.valid()
            && v.editor.as_ref().is_none_or(|o| o.valid(&v))
            && label(&v.tts.voice)
            && (0.25..=4.).contains(&v.tts.speed))
        .then_some(v)
    }
}

#[derive(Clone, PartialEq)]
pub enum Change {
    Auto(bool),
    Speed(f64),
    Voice(String),
    Speaker(String),
    Transcriber(String),
    Credential(credentials::Edit),
    Options(options::Options),
}

impl Change {
    fn fields(&self) -> Option<(&'static str, Value)> {
        Some(match self {
            Self::Auto(on) => ("auto_tts", json!(on)),
            Self::Speed(rate) => ("speed", json!(rate)),
            Self::Voice(name) => ("voice", json!(name)),
            Self::Speaker(id) => ("tts_provider", json!(id)),
            Self::Transcriber(id) => ("stt_provider", json!(id)),
            Self::Credential(_) => return None,
            Self::Options(edit) => edit.command(),
        })
    }

    fn applied(&self, s: &Settings) -> bool {
        match self {
            Self::Auto(on) => s.tts.enabled == *on,
            Self::Speed(speed) => s.tts.speed == *speed,
            Self::Voice(name) => s.tts.voice == *name,
            Self::Speaker(id) => s.tts.channel.provider == *id,
            Self::Transcriber(id) => s.stt.provider == *id,
            Self::Credential(edit) => edit.applied(s),
            Self::Options(edit) => edit.applied(s),
        }
    }

    pub fn allowed(&self, s: &Settings) -> bool {
        if s.editor.is_some() != matches!(self, Self::Options(_))
            || (!matches!(self, Self::Credential(_)) && self.applied(s))
        {
            return false;
        }
        match self {
            Self::Auto(on) => !*on || s.tts.channel.available,
            Self::Speed(rate) => (0.25..=4.).contains(rate),
            Self::Voice(name) => s
                .tts
                .channel
                .active()
                .is_some_and(|p| p.available && p.voices.contains(name)),
            Self::Speaker(id) => s.tts.channel.lookup(id).is_some_and(|p| p.available),
            Self::Transcriber(id) => s.stt.lookup(id).is_some_and(|p| p.available),
            Self::Credential(edit) => edit.allowed(s),
            Self::Options(edit) => edit.allowed(s),
        }
    }
}

enum Stage {
    #[cfg(target_os = "macos")]
    Sample(sample::Step),
    Loading(Option<Change>),
    Ready,
    Review(Change),
    Saving(Change),
    Failed,
}

pub struct Panel {
    epoch: u64,
    chat: String,
    request: String,
    deadline: Instant,
    revision: Zeroizing<String>,
    stage: Stage,
    state: Option<Settings>,
    pub speed: f64,
    pub show_keys: bool,
    pub show_options: bool,
    target: Option<options::Target>,
    pub draft: Option<options::Options>,
    pub key: Zeroizing<String>,
    pub notice: &'static str,
}

impl Panel {
    pub fn open(deck: &Deck, now: Instant) -> (Box<Self>, Value) {
        let mut panel = Box::new(Self {
            epoch: deck.epoch,
            chat: deck.active.clone(),
            request: String::new(),
            deadline: now,
            revision: Zeroizing::default(),
            stage: Stage::Failed,
            state: None,
            speed: 1.,
            show_keys: false,
            show_options: false,
            target: None,
            draft: None,
            key: Zeroizing::default(),
            notice: "",
        });
        let request = panel.read(now, None);
        (panel, request)
    }

    fn request(&mut self, now: Instant) {
        self.key = Zeroizing::default();
        self.revision = Zeroizing::default();
        self.request = Uuid::new_v4().to_string();
        self.deadline = now + TIMEOUT;
        self.state = None;
        self.draft = None;
        self.notice = "";
    }

    fn read(&mut self, now: Instant, verify: Option<Change>) -> Value {
        self.request(now);
        self.stage = Stage::Loading(verify);
        self.query(
            json!({"type":"speech:settings:get","request_id":self.request,"session_id":self.chat}),
        )
    }

    pub fn busy(&self) -> bool {
        #[cfg(target_os = "macos")]
        if matches!(self.stage, Stage::Sample(_)) {
            return true;
        }
        matches!(self.stage, Stage::Loading(_) | Stage::Saving(_))
    }

    pub fn saving(&self) -> bool {
        matches!(self.stage, Stage::Saving(_))
    }

    pub fn refresh(&mut self, now: Instant) -> Option<Value> {
        (!self.busy()).then(|| self.read(now, None))
    }

    pub fn state(&self) -> Option<&Settings> {
        self.state.as_ref()
    }

    pub fn review(&self) -> Option<&Change> {
        if let Stage::Review(ch) = &self.stage {
            Some(ch)
        } else {
            None
        }
    }

    pub fn propose(&mut self, change: Change) {
        if matches!(self.stage, Stage::Ready) && self.state().is_some_and(|s| change.allowed(s)) {
            self.notice = "";
            self.stage = Stage::Review(change);
        }
    }

    pub fn cancel(&mut self) {
        self.key = Zeroizing::default();
        if self.review().is_some() {
            self.stage = Stage::Ready;
        }
    }

    pub fn confirm(&mut self, deck: &Deck, now: Instant) -> Option<Value> {
        if !self.tick(deck, now) || self.revision.is_empty() {
            return None;
        }
        let change = self.review()?.clone();
        if !change.allowed(self.state()?) {
            return None;
        }
        let mut command = if let Change::Credential(edit) = &change {
            if !edit.ready(&self.key) {
                return None;
            }
            let mut command = edit.fields();
            command["type"] = "speech:credential:save".into();
            if !edit.clear {
                command["key"] = Value::String(std::mem::take(&mut *self.key));
            }
            command
        } else {
            let (key, value) = change.fields()?;
            json!({"type":"speech:settings:set","key":key,"value":value})
        };
        let revision = std::mem::take(&mut self.revision);
        self.request(now);
        self.stage = Stage::Saving(change);
        command["request_id"] = self.request.as_str().into();
        command["session_id"] = self.chat.as_str().into();
        command["expected_revision"] = revision.as_str().into();
        command["approved"] = true.into();
        Some(command)
    }

    fn fail(&mut self) {
        self.key = Zeroizing::default();
        self.notice = match self.stage {
            #[cfg(target_os = "macos")]
            Stage::Sample(_) => sample::UNAVAILABLE,
            Stage::Saving(_) | Stage::Loading(Some(_)) => UNCONFIRMED,
            Stage::Loading(None) => UNAVAILABLE,
            _ => EXPIRED,
        };
        self.target = None;
        self.stage = Stage::Failed;
        self.revision = Zeroizing::default();
        self.state = None;
        self.draft = None;
        self.request.clear();
    }

    pub fn tick(&mut self, deck: &Deck, now: Instant) -> bool {
        if !deck.ready() || self.epoch != deck.epoch || self.chat != deck.active {
            self.fail();
            return false;
        }
        if !matches!(self.stage, Stage::Failed) && now >= self.deadline {
            self.fail();
        }
        true
    }

    pub fn failed(&mut self, msg: &Value) -> bool {
        if self.busy() && msg["request_id"] == self.request {
            self.fail();
            true
        } else {
            false
        }
    }

    pub fn receive(&mut self, deck: &Deck, msg: &Value, now: Instant) -> Option<Value> {
        if !self.tick(deck, now)
            || !self.busy()
            || msg["session_id"] != self.chat
            || msg["request_id"] != self.request
        {
            return None;
        }
        if msg["ok"] != true {
            self.fail();
            return None;
        }
        match (&self.stage, msg["type"].as_str()) {
            (Stage::Saving(change @ Change::Credential(edit)), Some("speech:credential:saved"))
                if edit.accepts(msg) =>
            {
                return Some(self.read(now, Some(change.clone())));
            }
            (Stage::Saving(change), Some("speech:settings:saved"))
                if !matches!(change, Change::Credential(_)) =>
            {
                return Some(self.read(now, Some(change.clone())));
            }
            (Stage::Loading(expected), Some("speech:settings")) => {
                let Some(rev) = msg["revision"].as_str().filter(|v| {
                    v.len() == 64
                        && v.bytes()
                            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
                }) else {
                    self.fail();
                    return None;
                };
                let Some(settings) = Settings::parse(&msg["voice"]) else {
                    self.fail();
                    return None;
                };
                if settings.editor.as_ref().map(options::Options::target) != self.target {
                    self.fail();
                    return None;
                }
                self.draft = settings.editor.clone();
                self.show_options &= settings.provider_options;
                self.notice = match expected {
                    Some(change) if !change.applied(&settings) => UNCONFIRMED,
                    Some(Change::Credential(edit)) if edit.clear => "Dedicated speech key cleared.",
                    Some(Change::Credential(_)) => "Dedicated speech key saved.",
                    Some(_) => "Voice setting saved.",
                    None => "",
                };
                self.revision = Zeroizing::new(rev.into());
                self.show_keys &= settings.credentials.is_some();
                self.deadline += REVIEW_WINDOW - TIMEOUT;
                self.request.clear();
                self.stage = Stage::Ready;
                self.speed = settings.tts.speed;
                self.state = Some(settings);
                #[cfg(target_os = "macos")]
                if deck.speech_sample
                    && let Some(state) = self.state.as_mut()
                {
                    state.sample = sample::offer(state, &msg["voice"]["sample"]);
                }
            }
            _ => self.fail(),
        }
        None
    }
}

#[cfg(test)]
mod tests;
