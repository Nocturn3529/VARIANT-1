use crate::deck::Deck;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

mod display;
#[cfg(test)]
pub(crate) mod tests;

const SCHEMA: &str = "variant1.managed-only.v1";
const TIMEOUT: Duration = Duration::from_secs(12);

fn selection() -> Value {
    json!({"mode":"managed","headed":false,"record_sessions":false})
}

struct Request {
    command: Value,
    deadline: Instant,
}

impl Request {
    fn new(mut command: Value, now: Instant) -> Self {
        command["request_id"] = json!(Uuid::new_v4().to_string());
        Self {
            command,
            deadline: now + TIMEOUT,
        }
    }

    fn matches(&self, msg: &Value) -> bool {
        msg["request_id"] == self.command["request_id"]
    }
}

#[derive(Default)]
pub(crate) struct Registration {
    ready: bool,
    revoke: bool,
    waiting: Option<Request>,
}

impl Registration {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn register(&mut self, revoke: bool, now: Instant) -> Option<Value> {
        if self.ready || self.waiting.is_some() {
            return None;
        }
        let request = Request::new(
            json!({"type":"browser:host:register-managed","schema":SCHEMA}),
            now,
        );
        let command = request.command.clone();
        self.revoke = revoke;
        self.waiting = Some(request);
        Some(command)
    }

    pub fn ready(&self) -> bool {
        self.ready
    }

    /// Only registration is safe to repeat. The connection owns this timer
    /// and reset drops it along with the prior connection's capabilities.
    pub fn retry(&mut self, now: Instant) -> Option<Value> {
        if now < self.waiting.as_ref()?.deadline {
            return None;
        }
        self.waiting = None;
        self.register(self.revoke, now)
    }

    pub fn permits(&self, command: &Value, now: Instant) -> bool {
        self.waiting
            .as_ref()
            .is_some_and(|r| now < r.deadline && r.command == *command)
    }

    pub fn receive(&mut self, msg: &Value, now: Instant) -> bool {
        let Some(r) = self.waiting.as_ref().filter(|r| r.matches(msg)) else {
            return false;
        };
        if now >= r.deadline {
            // The event queue may drain before the timer runs. Leave the
            // expired request in place for retry, without accepting its reply.
            return true;
        }
        self.ready = *msg
            == json!({"type":"browser:host:registered","request_id":msg["request_id"],
                              "available":true,"embedded":false,"schema":SCHEMA,"active_runs":[]});
        self.waiting = None;
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Unavailable,
    Required(i64),
    Approved(i64, &'static str),
    Revoked,
}

fn installed(msg: &Value) -> Option<bool> {
    let catalog = &msg["catalog"];
    if msg.get("chat_id").is_some()
        || msg["browsers"] != json!([])
        || catalog["managed_only"] != true
        || catalog["fields"] != json!([])
        || catalog["external_confirmation_required"] != true
    {
        return None;
    }
    match catalog["modes"].as_array()?.as_slice() {
        [] => Some(false),
        [mode] if mode == "managed" => Some(true),
        _ => None,
    }
}

fn status(msg: &Value, available: bool) -> Option<Status> {
    let revision = msg["revision"]
        .as_i64()
        .filter(|n| *n >= 0 && *n < i64::MAX)?;
    let source = msg["selection_source"].as_str()?;
    if !matches!(source, "chat" | "default")
        || msg.get("pending_operation_id").is_some()
        || !matches!(
            msg["selection"]["mode"].as_str()?,
            "managed" | "embedded" | "cdp" | "personal" | "cloud"
        )
    {
        return None;
    }
    if msg["state"] == "selection_required"
        && msg.get("approved_for_process").is_none_or(|v| v == false)
    {
        return Some(if available {
            Status::Required(revision)
        } else {
            Status::Unavailable
        });
    }
    if source != "chat" || msg["approved_for_process"] != true || msg["selection"] != selection() {
        return None;
    }
    let summary = match msg["state"].as_str()? {
        "idle" => "Approved for this launch. The browser hasn’t started.",
        "ready" => "Connected",
        "connecting" => "Connecting…",
        "connection_failed" => "Couldn’t connect",
        "login_required" => "Sign-in required",
        _ => return None,
    };
    Some(Status::Approved(
        revision,
        if available {
            summary
        } else {
            "The managed browser is unavailable. This chat still has approval."
        },
    ))
}

enum Step {
    Settings,
    State { installed: bool },
    Save { revision: i64 },
    Revoke { revision: i64 },
}

pub(crate) struct Panel {
    chat: String,
    epoch: u64,
    waiting: Option<(Step, Request)>,
    current: Option<Status>,
    reviewing: bool,
}

impl Panel {
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    pub fn saving(&self) -> bool {
        matches!(
            &self.waiting,
            Some((Step::Save { .. } | Step::Revoke { .. }, _))
        )
    }

    #[cfg(all(feature = "smoke", any(target_os = "windows", target_os = "linux")))]
    pub fn smoke_step(&self) -> &'static str {
        match (&self.waiting, &self.current, self.reviewing) {
            (Some((Step::Settings | Step::State { .. }, _)), _, _) => "waiting",
            (None, Some(Status::Required(0)), true) => "review",
            (None, Some(Status::Required(0)), false) => "required",
            (None, Some(Status::Unavailable), _) => "missing",
            _ => "unexpected",
        }
    }

    pub fn open(deck: &Deck, now: Instant) -> Option<(Box<Self>, Value)> {
        let mut panel = Box::new(Self {
            chat: deck.active.clone(),
            epoch: deck.epoch,
            waiting: None,
            current: None,
            reviewing: false,
        });
        let cmd = panel.request(deck, Step::Settings, now)?;
        Some((panel, cmd))
    }

    pub fn valid(&self, deck: &Deck) -> bool {
        deck.managed_browser.ready()
            && deck.ready()
            && deck.history_error().is_none()
            && !self.chat.is_empty()
            && self.chat == deck.active
            && self.epoch == deck.epoch
    }

    pub fn preview_revision(&self, deck: &Deck) -> Option<u64> {
        if self.reviewing || self.waiting.is_some() || !self.idle(deck) {
            return None;
        }
        match self.current {
            Some(Status::Approved(revision, _)) if (1..1 << 53).contains(&revision) => {
                Some(revision as u64)
            }
            _ => None,
        }
    }

    fn idle(&self, deck: &Deck) -> bool {
        self.valid(deck)
            && deck
                .current()
                .is_some_and(|c| c.pending.is_none() && c.controls_idle())
            && deck.recovery.status().is_none()
            && !deck.questions.pending(&self.chat)
    }

    fn request(&mut self, deck: &Deck, step: Step, now: Instant) -> Option<Value> {
        if self.waiting.is_some() || !self.valid(deck) {
            return None;
        }
        let command = match step {
            Step::Settings => json!({"type":"browser:settings:get"}),
            Step::State { .. } => json!({"type":"browser:state:get","chat_id":self.chat}),
            Step::Save { revision } | Step::Revoke { revision } => {
                if !self.reviewing || !self.idle(deck) {
                    return None;
                }
                let kind = match (&step, self.current) {
                    (Step::Save { .. }, Some(Status::Required(current))) if current == revision => {
                        "browser:selection:set"
                    }
                    (Step::Revoke { .. }, Some(Status::Approved(current, _)))
                        if current == revision && deck.managed_browser.revoke =>
                    {
                        "browser:selection:revoke"
                    }
                    _ => return None,
                };
                json!({"type":kind,"scope":"chat","chat_id":self.chat,
                      "expected_revision":revision,"selection":selection(),"confirmed":true})
            }
        };
        let r = Request::new(command, now);
        let result = r.command.clone();
        self.waiting = Some((step, r));
        self.current = None;
        self.reviewing = false;
        Some(result)
    }

    pub fn permits(&self, deck: &Deck, command: &Value, now: Instant) -> bool {
        self.valid(deck)
            && self.waiting.as_ref().is_some_and(|(step, r)| {
                r.command == *command
                    && now < r.deadline
                    && (!matches!(step, Step::Revoke { .. }) || deck.managed_browser.revoke)
                    && (!matches!(step, Step::Save { .. } | Step::Revoke { .. }) || self.idle(deck))
            })
    }

    pub fn expects(&self, msg: &Value) -> bool {
        self.waiting.as_ref().is_some_and(|(_, r)| r.matches(msg))
    }

    fn receipt(&self, msg: &Value, revision: i64, approved: bool) -> bool {
        msg["chat_id"] == self.chat
            && msg["ok"] == true
            && msg["scope"] == "chat"
            && msg["revision"] == revision
            && msg["approved_for_process"] == approved
            && msg["selection"] == selection()
            && msg.get("trace").is_none()
    }

    pub fn receive(&mut self, deck: &Deck, msg: &Value, now: Instant) -> Option<Value> {
        if !self.expects(msg) {
            return None;
        }
        let (step, r) = self.waiting.take()?;
        if !self.valid(deck)
            || now >= r.deadline
            || msg.get("error").is_some()
            || msg.get("ok").is_some_and(|v| v != true)
        {
            return None;
        }
        match (step, msg["type"].as_str()?) {
            (Step::Settings, "browser:settings") => {
                return self.request(
                    deck,
                    Step::State {
                        installed: installed(msg)?,
                    },
                    now,
                );
            }
            (Step::State { installed }, "browser:state") if msg["chat_id"] == self.chat => {
                self.current = status(msg, installed);
            }
            (Step::Save { revision }, "browser:selection:result")
                if self.receipt(msg, revision + 1, true) =>
            {
                self.current = Some(Status::Approved(revision + 1, "Approved for this launch."));
            }
            (Step::Revoke { revision }, "browser:selection:revoked")
                if self.receipt(msg, revision, false) =>
            {
                self.current = Some(Status::Revoked);
            }
            _ => (),
        }
        None
    }
}

#[cfg(test)]
mod registration_tests {
    use super::*;

    fn ack(command: &Value) -> Value {
        json!({"type":"browser:host:registered","request_id":command["request_id"],
            "available":true,"embedded":false,"schema":SCHEMA,"active_runs":[]})
    }

    #[test]
    fn only_expired_registration_retries_and_only_current_id_can_enable_it() {
        for late_arrival in [false, true] {
            let mut reg = Registration::default();
            let now = Instant::now();
            let deadline = now + TIMEOUT;
            let first = reg.register(true, now).unwrap();
            assert!(reg.retry(deadline - Duration::from_millis(1)).is_none());
            if late_arrival {
                assert!(reg.receive(&ack(&first), deadline));
            }
            assert!(!reg.permits(&first, deadline));
            let next = reg.retry(deadline).unwrap();
            assert_ne!(next["request_id"], first["request_id"]);
            assert_eq!(
                next,
                json!({"type":"browser:host:register-managed",
                "request_id":next["request_id"],"schema":SCHEMA})
            );
            assert!(reg.revoke);
            assert!(reg.retry(deadline).is_none());
            assert!(!reg.receive(&ack(&first), deadline));
            assert!(!reg.ready());
            assert!(reg.permits(&next, deadline));
            assert!(reg.receive(&ack(&next), deadline));
            assert!(reg.ready());
            assert!(reg.retry(deadline + TIMEOUT).is_none());
        }
    }

    #[test]
    fn reset_and_on_time_refusal_cancel_registration_retry() {
        for disconnected in [false, true] {
            let mut reg = Registration::default();
            let now = Instant::now();
            let request = reg.register(false, now).unwrap();
            if disconnected {
                reg.reset();
            } else {
                assert!(reg.receive(
                    &json!({"type":"error","request_id":request["request_id"]}),
                    now
                ));
            }
            assert!(reg.retry(now + TIMEOUT).is_none());
            assert!(!reg.receive(&ack(&request), now + TIMEOUT));
            assert!(!reg.ready());
        }
    }
}
