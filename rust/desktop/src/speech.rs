mod player;

use crate::deck::Deck;
use player::Sound;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

const UNKNOWN: &str = "Couldn’t confirm the speech setting. Refresh before changing it.";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(PartialEq, Eq)]
pub struct Voice {
    pub provider: String,
    pub enabled: bool,
    pub available: bool,
    key: String,
}

impl Voice {
    fn parse(tts: &Value) -> Option<Self> {
        let provider = tts["provider"].as_str()?.trim();
        let key = tts["config_key"].as_str()?;
        if provider.is_empty()
            || provider.len() > 64
            || !provider
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            || key.len() != 64
            || !key.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return None;
        }
        Some(Self {
            provider: provider.to_owned(),
            key: key.to_owned(),
            enabled: tts["enabled"].as_bool()?,
            available: tts["available"].as_bool()?,
        })
    }
}

enum Action {
    Read(Option<bool>),
    Save(bool),
}
struct Request {
    id: String,
    deadline: Instant,
    action: Action,
}

enum Phase {
    Submitted,
    Started,
    Done,
    Awaiting(Instant),
    Received(Vec<u8>),
    Playing(Sound),
}

struct Reply {
    chat: String,
    ticket: String,
    run: String,
    admission: String,
    phase: Phase,
}

impl Reply {
    fn bound(&self, msg: &Value) -> bool {
        msg["session_id"] == self.chat
            && msg["run_id"] == self.run
            && msg["admission_id"] == self.admission
            && !self.run.is_empty()
            && !self.admission.is_empty()
            && msg.get("chat_id").is_none_or(|s| s == &self.chat)
            && msg.get("ticket_id").is_none_or(|s| s == &self.ticket)
    }

    fn current(&self, deck: &Deck) -> bool {
        if deck.active != self.chat
            || deck.switching.is_some()
            || !deck.sessions.iter().any(|s| s.id == self.chat)
        {
            return false;
        }
        let Some(chat) = deck.current().filter(|c| c.loaded) else {
            return false;
        };
        match self.phase {
            Phase::Submitted | Phase::Started => chat.pending.as_ref().is_some_and(|p| {
                p.ticket == self.ticket
                    && !p.stopping
                    && (matches!(self.phase, Phase::Submitted)
                        || chat.active_turn(&self.run, &self.admission))
            }),
            _ => chat.pending.is_none(),
        }
    }

    fn observe(&mut self, deck: &Deck, msg: &Value, now: Instant) -> bool {
        let kind = msg["type"].as_str().unwrap_or_default();
        if kind == "chat:session:deleted" {
            return msg["session_id"] != self.chat && msg["id"] != self.chat;
        }
        if msg["session_id"] != self.chat {
            return true;
        }
        if kind == "start" {
            if !matches!(self.phase, Phase::Submitted)
                || msg["ticket_id"] != self.ticket
                || !self.current(deck)
            {
                return false;
            }
            self.run = msg["run_id"].as_str().unwrap_or_default().to_owned();
            self.admission = msg["admission_id"].as_str().unwrap_or_default().to_owned();
            self.phase = Phase::Started;
            return self.bound(msg);
        }
        if !self.bound(msg) {
            return true;
        }
        if crate::deck::settlement_unknown(msg) {
            return false;
        }
        let success =
            msg["ticket_id"] == self.ticket && msg["durable"] == true && msg["status"] == "ok";
        match kind {
            "done" => {
                if !matches!(self.phase, Phase::Started)
                    || !success
                    || msg["cancelled"] != false
                    || !self.current(deck)
                    || msg["text"]
                        .as_str()
                        .is_none_or(|text| text.trim().is_empty())
                {
                    return false;
                }
                self.phase = Phase::Done;
            }
            "run:settled" => {
                if !matches!(self.phase, Phase::Done)
                    || !success
                    || msg["cancelled"] == true
                    || !self.current(deck)
                {
                    return false;
                }
                self.phase = Phase::Awaiting(now + Duration::from_secs(90));
            }
            "speak" => {
                let Phase::Awaiting(deadline) = self.phase else {
                    return true;
                };
                if now >= deadline || !self.current(deck) {
                    return false;
                }
                let Some(audio) = player::decode(msg) else {
                    return false;
                };
                self.phase = Phase::Received(audio);
            }
            "cancelling" if msg["accepted"] == true => return false,
            _ => {}
        }
        true
    }
}

#[derive(Default)]
pub struct Speech {
    pub voice: Option<Voice>,
    pub notice: &'static str,
    epoch: u64,
    request: Option<Request>,
    reply: Option<Reply>,
}

impl Speech {
    pub fn connect(&mut self, epoch: u64, now: Instant) -> Value {
        *self = Self {
            epoch,
            ..Default::default()
        };
        self.request(Action::Read(None), now)
    }

    fn request(&mut self, action: Action, now: Instant) -> Value {
        let id = Uuid::new_v4().to_string();
        let command = match action {
            Action::Save(value) => {
                json!({"type":"tts:set","key":"auto_tts","value":value,"request_id":id})
            }
            Action::Read(_) => json!({"type":"config:get","request_id":id}),
        };
        self.request = Some(Request {
            id,
            action,
            deadline: now + REQUEST_TIMEOUT,
        });
        self.notice = "";
        command
    }

    pub fn refresh(&mut self, now: Instant) -> Option<Value> {
        (self.epoch > 0 && self.request.is_none()).then(|| self.request(Action::Read(None), now))
    }

    pub fn set(&mut self, enabled: bool, now: Instant) -> Option<Value> {
        let status = self.voice.as_ref()?;
        if self.epoch == 0
            || self.request.is_some()
            || status.enabled == enabled
            || (enabled && !status.available)
        {
            return None;
        }
        self.reply = None;
        Some(self.request(Action::Save(enabled), now))
    }

    pub fn busy(&self) -> bool {
        self.request.is_some()
    }

    fn available(&self) -> bool {
        self.epoch != 0
            && !self.busy()
            && self
                .voice
                .as_ref()
                .is_some_and(|v| v.enabled && v.available)
    }

    fn lose_status(&mut self) {
        self.voice = None;
        self.reply = None;
        self.notice = UNKNOWN;
        self.request = None;
    }

    fn matches(&self, msg: &Value) -> bool {
        self.request
            .as_ref()
            .is_some_and(|r| msg["request_id"] == r.id)
    }

    pub fn failed(&mut self, cmd: &Value) -> bool {
        if !self.matches(cmd) {
            return false;
        }
        self.lose_status();
        true
    }

    pub fn posted(&mut self, deck: &Deck, cmd: &Value) {
        match cmd["type"].as_str().unwrap_or_default() {
            "chat" if cmd.get("delivery").is_none() => {
                self.reply = None;
                if self.available()
                    && self.epoch == deck.epoch
                    && deck.switching.is_none()
                    && cmd["session_id"] == deck.active
                    && let Some(turn) = deck.current().and_then(|c| c.pending.as_ref())
                    && !turn.ticket.is_empty()
                    && cmd["ticket_id"] == turn.ticket
                    && turn.run.is_empty()
                {
                    self.reply = Some(Reply {
                        chat: deck.active.clone(),
                        ticket: turn.ticket.clone(),
                        run: String::new(),
                        admission: String::new(),
                        phase: Phase::Submitted,
                    });
                }
            }
            "cancel" | "chat:session:switch" | "chat:session:new" => self.reply = None,
            "chat:session:delete" if cmd["id"] == deck.active => self.reply = None,
            _ => {}
        }
    }

    pub fn receive(&mut self, deck: &Deck, msg: &Value, now: Instant) -> Option<Value> {
        if self.epoch == 0 || self.epoch != deck.epoch {
            return None;
        }
        let kind = msg["type"].as_str().unwrap_or_default();
        if self.matches(msg) {
            let request = self.request.take()?;
            if now < request.deadline {
                match (kind, request.action) {
                    ("speech:accepted", Action::Save(enabled)) => {
                        return Some(self.request(Action::Read(Some(enabled)), now));
                    }
                    ("config", Action::Read(expected)) => {
                        if let Some(voice) = Voice::parse(&msg["voice"]["tts"])
                            && expected.is_none_or(|value| value == voice.enabled)
                        {
                            if self.voice.as_ref() != Some(&voice) {
                                self.reply = None;
                            }
                            self.voice = Some(voice);
                            self.notice = "";
                            return None;
                        }
                    }
                    _ => {}
                }
            }
            self.lose_status();
            return None;
        }
        if matches!(kind, "engine" | "config")
            && msg["request_id"].as_str().is_none_or(str::is_empty)
            && self.voice.is_some()
            && msg["voice"].get("tts").is_some()
        {
            let voice = Voice::parse(&msg["voice"]["tts"]);
            if voice != self.voice {
                self.reply = None;
                if !self.busy() {
                    if voice.as_ref().is_some_and(|v| v.enabled) {
                        return self.refresh(now);
                    }
                    self.voice = voice;
                }
            }
        }
        if let Some(reply) = &mut self.reply
            && !reply.observe(deck, msg, now)
        {
            self.reply = None;
        }
        None
    }

    pub fn playing(&self) -> bool {
        self.reply
            .as_ref()
            .is_some_and(|r| matches!(r.phase, Phase::Playing(_)))
    }
    pub fn can_stop(&self) -> bool {
        self.reply.as_ref().is_some_and(|r| {
            matches!(
                r.phase,
                Phase::Awaiting(_) | Phase::Received(_) | Phase::Playing(_)
            )
        })
    }

    pub fn stop(&mut self) -> Option<Value> {
        if !self.can_stop() {
            return None;
        }
        let reply = self.reply.take()?;
        matches!(reply.phase, Phase::Awaiting(_)).then(|| {
            json!({"type":"cancel","session_id":reply.chat,
            "run_id":reply.run,"admission_id":reply.admission})
        })
    }

    pub fn tick(&mut self, deck: &Deck, now: Instant) {
        if self.epoch != deck.epoch {
            *self = Self::default();
            return;
        }
        if self.request.as_ref().is_some_and(|r| r.deadline <= now) {
            self.lose_status();
        }
        let Some(reply) = &mut self.reply else {
            return;
        };
        if !reply.current(deck) {
            self.reply = None;
            return;
        }
        match &mut reply.phase {
            Phase::Awaiting(deadline) if now >= *deadline => self.reply = None,
            Phase::Received(data) => {
                if let Some(sound) = Sound::start(std::mem::take(data)) {
                    reply.phase = Phase::Playing(sound);
                } else {
                    self.notice = "Couldn’t play the last spoken reply.";
                    self.reply = None;
                }
            }
            Phase::Playing(sound) if !sound.is_playing() => self.reply = None,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests;
