use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

const VERIFY: &str =
    "Couldn’t confirm the saved Mutation setting. Use Refresh chat in Chats and windows.";
const CHANGED: &str = "Mutation changed elsewhere. Check the saved setting before trying again.";

struct Authority {
    revision: u64,
    enabled: bool,
    effective: bool,
    available: bool,
    busy: bool,
    reason: String,
}

impl Authority {
    fn parse(owner: &str, runtime: &Value) -> Option<Self> {
        if !matches!(
            runtime["action_surface"].as_str(),
            Some(
                "trusted-local.v1"
                    | "astb.trusted-local.v1"
                    | "astb-static.trusted-local.v1"
                    | "astb-mutable.trusted-local.v1"
            )
        ) || runtime.get("chat_id").is_some_and(|c| c != owner)
        {
            return None;
        }
        let busy = runtime["busy"] == true
            || runtime["active_run_id"]
                .as_str()
                .is_some_and(|id| !id.is_empty())
            || matches!(
                runtime["kernel"]["state"].as_str(),
                Some("starting" | "busy")
            );
        Some(Self {
            revision: runtime["mutation_authority_revision"].as_u64()?,
            enabled: runtime["mutation_enabled"].as_bool()?,
            effective: runtime["mutation_effective_enabled"] == true,
            busy,
            available: !busy
                && runtime["mutation_toggle_available"] == true
                && runtime["mutation_toggle_locked"] == false,
            reason: runtime["mutation_toggle_reason"]
                .as_str()
                .unwrap_or_default()
                .chars()
                .filter(|c| !c.is_control())
                .take(220)
                .collect(),
        })
    }
}

struct Write {
    request: String,
    revision: u64,
    enabled: bool,
    deadline: Instant,
}

struct Read {
    request: String,
    expected: Option<bool>,
    deadline: Instant,
}

#[derive(Default)]
pub struct Mutation {
    authority: Option<Authority>,
    write: Option<Write>,
    read: Option<Read>,
    follow_up: Option<Instant>,
    stale: bool,
    pub notice: &'static str,
}

impl Mutation {
    pub fn visible(&self) -> bool {
        self.authority.is_some() || self.stale
    }

    pub fn writing(&self) -> bool {
        self.write.is_some() || self.read.as_ref().is_some_and(|r| r.expected.is_some())
    }

    pub fn waiting(&self) -> bool {
        self.write.is_some() || self.read.is_some() || self.follow_up.is_some()
    }

    pub fn can_toggle(&self) -> bool {
        !self.stale && !self.waiting() && self.authority.as_ref().is_some_and(|a| a.available)
    }

    pub fn enabled(&self) -> bool {
        !self.stale && self.authority.as_ref().is_some_and(|a| a.enabled)
    }

    pub fn label(&self) -> &'static str {
        if self.write.is_some() {
            "Mutation · Saving…"
        } else if self.read.is_some() || self.follow_up.is_some() {
            "Mutation · Checking…"
        } else if self.stale {
            "Mutation · Unknown"
        } else if self.enabled() {
            if self.authority.as_ref().is_some_and(|a| a.effective) {
                "Mutation on"
            } else {
                "Mutation on · Inactive"
            }
        } else {
            "Mutation off"
        }
    }

    pub fn hint(&self, turn: bool) -> &str {
        if self.writing() {
            return "Checking the saved setting for this chat.";
        }
        if turn {
            return "Finish or stop the active turn to change tool authoring.";
        }
        if self.stale || self.authority.is_none() {
            return "Use Refresh chat in Chats and windows to check Mutation.";
        }
        let authority = self.authority.as_ref().unwrap();
        if authority.busy || self.waiting() {
            "Waiting for the host to confirm the chat is idle."
        } else if !authority.available {
            if authority.reason.is_empty() {
                "Mutation is unavailable for this chat."
            } else {
                &authority.reason
            }
        } else if authority.enabled && !authority.effective {
            "Tool authoring is enabled but currently unavailable. Click to turn it off."
        } else if authority.enabled {
            "Turn off tool authoring in this chat. Activated tools remain available."
        } else {
            "Allow the agent to create and update tools in this chat."
        }
    }

    pub fn toggle(&mut self, owner: &str, now: Instant) -> Option<Value> {
        if !self.can_toggle() {
            return None;
        }
        let saved = self.authority.as_ref()?;
        let change = Write {
            request: Uuid::new_v4().to_string(),
            enabled: !saved.enabled,
            revision: saved.revision,
            deadline: now + Duration::from_secs(8),
        };
        let cmd = json!({"type":"chat:runtime:mutation:set","id":owner,
            "enabled":change.enabled,"expected_revision":change.revision,"request_id":change.request});
        self.notice = "";
        self.write = Some(change);
        Some(cmd)
    }

    fn check(&mut self, owner: &str, expected: Option<bool>, now: Instant) -> Value {
        let request = Uuid::new_v4().to_string();
        self.follow_up = None;
        self.read = Some(Read {
            request: request.clone(),
            expected,
            deadline: now + Duration::from_secs(5),
        });
        json!({"type":"chat:runtime:get","id":owner,"request_id":request})
    }

    pub fn refresh(&mut self, owner: &str, now: Instant) -> Option<Value> {
        if self.writing() {
            return None;
        }
        Some(self.check(owner, None, now))
    }

    pub fn after_turn(&mut self, now: Instant) {
        if !self.writing() && self.visible() {
            self.read = None;
            self.follow_up = Some(now + Duration::from_millis(1500));
        }
    }

    fn unconfirmed(&mut self) {
        self.stale = true;
        self.write = None;
        self.read = None;
        self.follow_up = None;
        self.notice = VERIFY;
    }

    pub fn failed(&mut self, cmd: &Value) -> bool {
        if self
            .write
            .as_ref()
            .is_some_and(|p| cmd["request_id"] == p.request)
            || self
                .read
                .as_ref()
                .is_some_and(|p| cmd["request_id"] == p.request)
        {
            self.unconfirmed();
            return true;
        }
        false
    }

    pub fn expire(&mut self, owner: &str, now: Instant) -> Option<Value> {
        if self.write.as_ref().is_some_and(|w| w.deadline <= now) {
            let expired = self.write.take()?;
            return Some(self.check(owner, Some(expired.enabled), now));
        }
        if self.read.as_ref().is_some_and(|r| r.deadline <= now) {
            self.unconfirmed();
        }
        if self.follow_up.is_some_and(|t| t <= now) {
            return self.refresh(owner, now);
        }
        None
    }

    pub fn observe(&mut self, owner: &str, runtime: &Value, key: Option<&str>) {
        let checked = key.is_some();
        if checked && self.read.as_ref().map(|r| r.request.as_str()) != key {
            return;
        }
        let Some(snapshot) = Authority::parse(owner, runtime) else {
            if checked {
                self.unconfirmed();
            } else if self.visible() {
                self.stale = true;
            }
            return;
        };
        if let Some(known) = &self.authority
            && (snapshot.revision < known.revision
                || (snapshot.revision == known.revision && snapshot.enabled != known.enabled))
        {
            if checked {
                self.unconfirmed();
            }
            return;
        }
        let mut confirmed = checked;
        if let Some(p) = &self.write
            && snapshot.revision > p.revision
        {
            self.notice = if p.enabled == snapshot.enabled {
                ""
            } else {
                CHANGED
            };
            self.write = None;
            confirmed = true;
        }
        if checked {
            if let Some(expected) = self.read.take().and_then(|r| r.expected) {
                self.notice = if snapshot.enabled == expected {
                    ""
                } else {
                    CHANGED
                };
            }
            self.follow_up = None;
        }
        if confirmed || !self.writing() {
            self.stale = false;
            if self.notice == VERIFY {
                self.notice = "";
            }
        }
        self.authority = Some(snapshot);
    }

    pub fn receipt(&mut self, owner: &str, msg: &Value, now: Instant) -> Option<Value> {
        let change = self.write.as_ref()?;
        if msg["request_id"] != change.request {
            return None;
        }
        let change = self.write.take()?;
        if msg["type"] == "chat:runtime:mutation:set:rejected" {
            self.notice = "Mutation wasn’t changed. Check the current setting for this chat.";
            return Some(self.check(owner, None, now));
        }
        if let Some(saved) = self.authority.as_mut()
            && let Some(revision) = msg["authority_revision"].as_u64()
            && let Some(effective) = msg["effective_enabled"].as_bool()
            && revision > change.revision
            && revision >= saved.revision
            && msg["enabled"] == change.enabled
        {
            saved.enabled = change.enabled;
            saved.effective = effective;
            saved.revision = revision;
            self.stale = false;
            return None;
        }
        Some(self.check(owner, Some(change.enabled), now))
    }
}
