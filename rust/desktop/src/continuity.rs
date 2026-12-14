pub(crate) mod recent;
mod release;
mod restore;
use crate::{deck::Deck, tool_catalog::idle};
pub(crate) use release::release_candidate;
pub(crate) use restore::Preview;
use restore::{Candidate, Restore};
use serde_json::{Value, json};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use uuid::Uuid;
use zeroize::Zeroizing;

const TIMEOUT: Duration = Duration::from_secs(15);
const INVALID: &str = "Couldn’t verify this chat’s settings. Refresh to check again.";
const UNCERTAIN: &str =
    "The change wasn’t confirmed. Check the current settings before trying again.";
const EXPIRED: &str = "Review expired. Refresh to check the current settings.";
const UNVERIFIED: &str = "continuity_policy_unverified_change";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Setting {
    Off,
    Save,
    Restore,
}

impl Setting {
    fn parse(value: &Value) -> Option<Self> {
        match (
            value["checkpoint_enabled"].as_bool()?,
            value["restore_on_boot"].as_bool()?,
        ) {
            (false, false) => Some(Self::Off),
            (true, false) => Some(Self::Save),
            (true, true) => Some(Self::Restore),
            (false, true) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Defaults,
    Set(Setting),
    Recover,
}

struct Proof {
    generation: u64,
    token: Zeroizing<String>,
    deadline: Instant,
    expires: u64,
}

fn unix_ms() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_millis()
        .try_into()
        .ok()
}

impl Proof {
    fn read(raw: &Value, revision: u64, now: Instant) -> Option<Self> {
        if raw["expected_revision"] != revision || raw["reason"] != UNVERIFIED {
            return None;
        }
        let expires = raw["expires_at_ms"].as_u64()?;
        let left = expires.checked_sub(unix_ms()?)?;
        if !(1..=120_000).contains(&left) {
            return None;
        }
        let token = raw["proof"].as_str().filter(|s| {
            !s.is_empty() && s.len() <= 64 && s.bytes().all(|c| c.is_ascii_graphic())
        })?;
        Some(Self {
            generation: raw["generation"].as_u64()?,
            token: Zeroizing::new(token.to_owned()),
            deadline: now + Duration::from_millis(left),
            expires,
        })
    }

    fn valid(&self, now: Instant) -> bool {
        now < self.deadline && unix_ms().is_some_and(|ms| ms < self.expires)
    }
}

pub struct Policy {
    pub defaults: Setting,
    pub effective: Setting,
    pub inherited: bool,
    pub blocked: bool,
    pub revision: u64,
    recovery: Option<Proof>,
    candidate: Option<Candidate>,
}

impl Policy {
    fn parse(owner: &str, result: &Value, now: Instant) -> Option<Self> {
        let policy = &result["policy"];
        if result["schema"] != "variant1.kernel-continuity.v1"
            || result["runtime_chat_id"] != owner
            || policy["schema"] != "variant1.kernel-continuity-policy-state.v1"
            || policy["runtime_chat_id"] != owner
        {
            return None;
        }
        let defaults = Setting::parse(&policy["defaults"])?;
        let effective = Setting::parse(&policy["effective"])?;
        let saved = policy.get("override")?;
        let mut revision = 0;
        if !saved.is_null() {
            if saved["runtime_chat_id"] != owner
                || saved["schema"] != "variant1.kernel-continuity-policy.v1"
            {
                return None;
            }
            if let Some(r) = saved.get("revision") {
                revision = r.as_u64().filter(|n| *n > 0 && *n < u64::MAX)?;
            }
        }
        let inherited = policy["source"] == "global_default";
        let blocked = policy["source"] == "global_fallback";
        let mut recovery = None;
        if blocked {
            if saved["mode"] != "unavailable" || effective != Setting::Off {
                return None;
            }
            if saved["reason"] == UNVERIFIED {
                recovery = Proof::read(&policy["recovery"], revision, now);
            }
        } else if !policy["recovery"].is_null() {
            return None;
        } else if inherited {
            if effective != defaults
                || (!saved.is_null() && (saved["mode"] != "inherit" || revision == 0))
            {
                return None;
            }
        } else if policy["source"] != "chat_override"
            || saved["mode"] != "override"
            || revision == 0
            || Setting::parse(saved)? != effective
        {
            return None;
        }
        Some(Self {
            defaults,
            effective,
            inherited,
            blocked,
            revision,
            recovery,
            candidate: Candidate::parse(&result["restore_candidate"]),
        })
    }

    pub fn offers(&self, change: Change) -> bool {
        match change {
            Change::Recover => self.blocked && self.recovery.is_some(),
            Change::Defaults => !self.blocked && !self.inherited,
            Change::Set(choice) => !self.blocked && (self.inherited || choice != self.effective),
        }
    }

    fn confirms(&self, expected: Change, previous: u64) -> bool {
        !self.blocked
            && previous.checked_add(1) == Some(self.revision)
            && match expected {
                Change::Defaults => self.inherited,
                Change::Set(choice) => !self.inherited && self.effective == choice,
                Change::Recover => !self.inherited && self.effective == Setting::Off,
            }
    }
}

fn generation(owner: &str, runtime: &Value) -> Option<u64> {
    let run = runtime.get("active_run_id")?;
    if runtime["chat_id"] != owner || runtime["busy"] != false || !(run.is_null() || run == "") {
        return None;
    }
    let kernel = &runtime["kernel"];
    if kernel.get("queued_cells").is_some_and(|n| n != 0)
        || runtime
            .get("configuration_pending")
            .is_some_and(|flag| flag != false)
    {
        return None;
    }
    match (kernel["state"].as_str()?, kernel["generation"].as_u64()?) {
        ("absent", 0) => Some(0),
        ("ready", n) if n > 0 => Some(n),
        _ => None,
    }
}

struct Read {
    id: String,
    runtime: String,
    policy: Option<Policy>,
    generation: Option<u64>,
    until: Instant,
}

struct Write {
    id: String,
    action: Change,
    revision: u64,
    until: Instant,
}

#[derive(Default)]
pub struct Continuity {
    owner: String,
    epoch: u64,
    generation: Option<u64>,
    read: Option<Read>,
    write: Option<Write>,
    review: Option<(Change, Instant)>,
    restore: Restore,
    release: Option<release::Release>,
    pub outcome: Option<restore::Outcome>,
    reload: bool,
    pub policy: Option<Policy>,
    pub note: &'static str,
}

impl Continuity {
    pub fn waiting(&self) -> bool {
        self.read.is_some()
            || self.write.is_some()
            || self.restore.request().is_some()
            || self.release_waiting()
    }
    pub fn writing(&self) -> bool {
        self.write.is_some() || self.restoring() || self.closing_worker()
    }
    pub fn reviewing(&self) -> Option<Change> {
        self.review.map(|p| p.0)
    }
    pub fn cancel(&mut self) {
        if self.release_preview().is_some() {
            self.release = None;
        }
        self.review = None;
        if self.preview().is_some() {
            self.restore = Restore::Idle;
        }
    }
    pub fn active(&self, deck: &Deck) -> bool {
        self.epoch > 0 && self.epoch == deck.epoch && self.owner == deck.active && deck.ready()
    }

    fn invalidate(&mut self, note: &'static str) {
        self.release = None;
        self.review = None;
        self.read = None;
        self.write = None;
        self.restore = Restore::Idle;
        self.policy = None;
        self.generation = None;
        self.note = note;
        self.reload = false;
    }

    pub fn update(&mut self, deck: &mut Deck, visible: bool, now: Instant) -> Vec<Value> {
        if !self.active(deck) || !visible {
            if self.writing()
                && let Some(chat) = deck.chats.get_mut(&self.owner)
            {
                chat.notice = if self.closing_worker() {
                    release::UNCERTAIN
                } else if self.restoring() {
                    restore::UNKNOWN
                } else {
                    UNCERTAIN
                }
                .into();
            }
            *self = Self::default();
            if !visible || !deck.ready() {
                return Vec::new();
            }
            self.epoch = deck.epoch;
            self.owner = deck.active.clone();
            self.reload = true;
        }
        if let Some(note) = self.release_issue(deck, now) {
            self.invalidate(note);
        } else if let Some(note) = self.restore.timeout(now) {
            self.invalidate(note);
        } else if self.write.as_ref().is_some_and(|w| now >= w.until) {
            self.invalidate(UNCERTAIN);
            self.reload = true;
        } else if self.read.as_ref().is_some_and(|r| now >= r.until) {
            self.invalidate(INVALID);
        } else if self
            .policy
            .as_ref()
            .and_then(|p| p.recovery.as_ref())
            .is_some_and(|p| !p.valid(now))
        {
            self.invalidate(EXPIRED);
        } else if self.review.is_some_and(|(_, until)| now >= until) {
            self.review = None;
            self.note = "Confirmation expired. Review the settings again.";
        }
        if !idle(deck) && !self.writing() {
            self.outcome = None;
            self.invalidate("");
            self.reload = true;
        } else if self.reload && idle(deck) {
            self.reload = false;
            let id = Uuid::new_v4().to_string();
            let runtime = Uuid::new_v4().to_string();
            let commands = vec![
                json!({"type":"kernel:continuity:get","chat_id":self.owner,"request_id":id}),
                json!({"type":"chat:runtime:get","id":self.owner,"request_id":runtime}),
            ];
            self.read = Some(Read {
                id,
                runtime,
                policy: None,
                generation: None,
                until: now + TIMEOUT,
            });
            return commands;
        }
        Vec::new()
    }

    pub fn refresh(&mut self) {
        if !self.waiting() {
            self.outcome = None;
            self.invalidate("");
            self.reload = true;
        }
    }

    fn allowed(&self, deck: &Deck, change: Change, now: Instant) -> bool {
        self.active(deck)
            && self.release.is_none()
            && idle(deck)
            && !self.waiting()
            && self.preview().is_none()
            && self.generation.is_some()
            && self.policy.as_ref().is_some_and(|p| {
                p.offers(change)
                    && p.recovery
                        .as_ref()
                        .is_none_or(|r| r.valid(now) && Some(r.generation) == self.generation)
            })
    }

    pub fn review(&mut self, deck: &Deck, change: Change, now: Instant) {
        if self.review.is_none() && self.allowed(deck, change, now) {
            self.note = "";
            self.outcome = None;
            self.review = Some((change, now + Duration::from_secs(30)));
        }
    }

    pub fn confirm(&mut self, deck: &Deck, now: Instant) -> Option<Value> {
        let (action, until) = self.review.take()?;
        if now >= until || !self.allowed(deck, action, now) {
            return None;
        }
        let policy = self.policy.take()?;
        let revision = policy.revision;
        let id = Uuid::new_v4().to_string();
        let mut message = json!({"type":"kernel:continuity:set","chat_id":self.owner,"request_id":id,
            "generation":self.generation.take()?,"expected_revision":revision});
        if action == Change::Defaults {
            message["inherit_defaults"] = true.into();
        } else {
            message["checkpoint_enabled"] =
                matches!(action, Change::Set(Setting::Save | Setting::Restore)).into();
            message["restore_on_boot"] = (action == Change::Set(Setting::Restore)).into();
            if action == Change::Recover {
                message["recovery_proof"] = policy.recovery?.token.as_str().into();
            }
        }
        self.write = Some(Write {
            id,
            action,
            revision,
            until: now + TIMEOUT,
        });
        Some(message)
    }

    fn matches(&self, id: &str) -> bool {
        self.read
            .as_ref()
            .is_some_and(|r| r.runtime == id || r.id == id)
            || self.write.as_ref().is_some_and(|w| w.id == id)
            || self.restore.request() == Some(id)
    }

    pub fn failed(&mut self, message: &Value) -> bool {
        if self.release_failed(message) {
            return true;
        }
        if !message["request_id"]
            .as_str()
            .is_some_and(|s| self.matches(s))
        {
            return false;
        }
        self.invalidate(if self.restoring() {
            restore::UNKNOWN
        } else if self.writing() {
            UNCERTAIN
        } else {
            INVALID
        });
        true
    }

    pub fn receive(&mut self, deck: &Deck, message: &Value, now: Instant) -> bool {
        if !self.active(deck) {
            return false;
        }
        let key = message["request_id"].as_str().unwrap_or_default();
        if !self.matches(key) {
            if !self.restoring()
                && message["type"] == "chat:runtime"
                && message["id"] == self.owner
                && let Some(current) = self
                    .generation
                    .or_else(|| self.read.as_ref().and_then(|r| r.generation))
                && generation(&self.owner, &message["runtime"]) != Some(current)
            {
                self.invalidate(if self.closing_worker() {
                    release::UNCERTAIN
                } else {
                    INVALID
                });
            }
            return false;
        }
        let valid = message["type"] == "kernel:accepted"
            && message["schema"] == "variant1.kernel-command.v1"
            && message["chat_id"] == self.owner
            && message.get("session_id").is_none_or(|v| v == &self.owner);
        if self.restore.request().is_some() {
            self.receive_restore(deck, message, valid, now);
            return true;
        }
        if let Some(write) = self.write.take() {
            let success = valid
                && message["operation"] == "continuity.set"
                && now < write.until
                && Policy::parse(&self.owner, &message["result"], now)
                    .is_some_and(|p| p.confirms(write.action, write.revision));
            self.invalidate(if success {
                if write.action == Change::Recover {
                    "Reset this chat’s settings. Checkpoints and automatic restore are off."
                } else {
                    "Python settings saved for this chat."
                }
            } else if message["type"] == "kernel:rejected"
                && message["schema"] == "variant1.kernel-command.v1"
                && message["operation"] == "continuity.set"
                && message["chat_id"] == self.owner
                && message["reason_code"] == "continuity_policy_stale"
                && message["may_have_applied"] != true
            {
                "The settings changed. Review them again before saving."
            } else {
                UNCERTAIN
            });
            self.reload = true;
            return true;
        }
        let mut read = self.read.take().unwrap();
        if !idle(deck) || now >= read.until {
            self.invalidate(INVALID);
            return true;
        }
        if read.runtime == key
            && message["type"] == "chat:runtime"
            && message["id"] == self.owner
            && message.get("session_id").is_none_or(|v| v == &self.owner)
            && read.generation.is_none()
        {
            read.generation = generation(&self.owner, &message["runtime"]);
            if read.generation.is_none() {
                self.invalidate(INVALID);
                return true;
            }
        } else if read.id == key
            && valid
            && message["operation"] == "continuity.get"
            && read.policy.is_none()
        {
            read.policy = Policy::parse(&self.owner, &message["result"], now);
            if read.policy.is_none() {
                self.invalidate(INVALID);
                return true;
            }
        } else {
            self.invalidate(INVALID);
            return true;
        }
        if let (Some(generation), Some(policy)) = (read.generation, read.policy.as_ref()) {
            if policy
                .recovery
                .as_ref()
                .is_some_and(|p| p.generation != generation || !p.valid(now))
            {
                self.invalidate(INVALID);
            } else {
                if self
                    .outcome
                    .as_ref()
                    .is_some_and(|r| r.generation != generation)
                {
                    self.outcome = None;
                }
                self.generation = Some(generation);
                self.policy = read.policy;
            }
        } else {
            self.read = Some(read);
        }
        true
    }
}

#[cfg(test)]
#[path = "continuity_tests.rs"]
mod tests;
