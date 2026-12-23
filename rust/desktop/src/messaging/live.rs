mod receipt;
#[cfg(test)]
mod tests;

use super::{Panel, hex};
use receipt::{Queue, Response, Rules};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;
use zeroize::Zeroizing;

const WAIT: Duration = Duration::from_secs(30);
const UNKNOWN: &str =
    "The connection change is unconfirmed. Read the connection again before taking another action.";
const UNAVAILABLE: &str =
    "Couldn’t verify this connection. Check the account and sender rules, then read it again.";
const EXPIRED: &str = "The connection review expired. Read the connection again.";

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum Adapter {
    Telegram,
    Discord,
}

impl Adapter {
    pub fn title(self) -> &'static str {
        match self {
            Self::Telegram => "Telegram",
            Self::Discord => "Discord",
        }
    }
    fn wire(self) -> &'static str {
        match self {
            Self::Telegram => "telegram",
            Self::Discord => "discord",
        }
    }
    pub fn valid_id(self, value: &str, rooms: bool) -> bool {
        if value.len() > 20 {
            return false;
        }
        match self {
            Self::Telegram => value
                .parse::<i64>()
                .is_ok_and(|n| n != 0 && (rooms || n > 0) && value == n.to_string()),
            Self::Discord => value
                .parse::<u64>()
                .is_ok_and(|n| n > 0 && value == n.to_string()),
        }
    }
}

pub enum Choice {
    Read(Adapter),
    UseId,
    Back,
    Confirm,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Direction {
    Start,
    Stop,
}

impl Direction {
    fn wire(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
        }
    }
}

#[derive(PartialEq, Eq)]
struct Identity {
    direction: Direction,
    bot_id: String,
    connection_id: String,
    review_id: Zeroizing<String>,
}

pub struct Start {
    pub prior_identity: bool,
    pub rules: Rules,
    pub queue: Queue,
}

pub struct Review {
    pub adapter: Adapter,
    identity: Identity,
    pub phase: &'static str,
    pub start: Option<Box<Start>>,
    pub deadline: Instant,
}
impl Review {
    pub fn bot_id(&self) -> &str {
        &self.identity.bot_id
    }
}

enum Intent {
    Read(String),
    Decide(Identity),
}

pub struct Pending {
    id: String,
    adapter: Adapter,
    since: Instant,
    intent: Intent,
}

impl Pending {
    pub fn deciding(&self) -> bool {
        matches!(self.intent, Intent::Decide(_))
    }
    fn message(&self) -> Value {
        match &self.intent {
            Intent::Read(bot_id) => {
                json!({"type":"messaging:live:review","client_request_id":self.id,
                "adapter":self.adapter.wire(),"bot_id":bot_id})
            }
            Intent::Decide(binding) => {
                json!({"type":"messaging:live:decide","client_request_id":self.id,
                "adapter":self.adapter.wire(),"action":binding.direction.wire(),"bot_id":binding.bot_id,
                "connection_id":binding.connection_id,"review_id":binding.review_id.as_str(),"approved":true})
            }
        }
    }
}

#[derive(Default)]
pub enum State {
    #[default]
    Idle,
    Waiting(Pending),
    NeedId(Adapter, String),
    Review(Review),
}

impl State {
    pub fn idle(&self) -> bool {
        matches!(self, Self::Idle)
    }
    pub fn waiting(&self) -> bool {
        matches!(self, Self::Waiting(_))
    }
    pub fn deciding(&self) -> bool {
        matches!(self, Self::Waiting(p) if p.deciding())
    }
    pub(super) fn matched(&self, v: &Value) -> bool {
        matches!(self,Self::Waiting(p) if v["client_request_id"]==p.id)
    }
    pub(super) fn expired(&self, now: Instant) -> Option<&'static str> {
        match self {
            Self::Waiting(p) if now >= p.since + WAIT => {
                Some(if p.deciding() { UNKNOWN } else { UNAVAILABLE })
            }
            Self::Review(r) if now >= r.deadline => Some(EXPIRED),
            _ => None,
        }
    }
    pub(super) fn failure(&self) -> &'static str {
        if self.deciding() {
            UNKNOWN
        } else {
            UNAVAILABLE
        }
    }
}

pub(crate) fn project(frame: Value) -> Option<Value> {
    let id = frame["client_request_id"].as_str()?;
    if !Uuid::parse_str(id).is_ok_and(|uuid| uuid.get_version_num() == 4 && uuid.to_string() == id)
    {
        return None;
    }
    if receipt::parse(&frame).is_none() {
        return Some(json!({"type":"messaging:live:result","client_request_id":id}));
    }
    Some(frame)
}

impl Panel {
    pub fn enable_live(&mut self, viewer: &str) {
        if !viewer.is_empty() && self.epoch != 0 {
            self.live_owner = Some(viewer.into());
        }
    }
    pub fn live_current(&self, viewer: &str, epoch: u64) -> bool {
        epoch != 0 && epoch == self.epoch && self.live_owner.as_deref() == Some(viewer)
    }
    pub fn live_request(&self, cmd: &Value) -> bool {
        matches!(&self.live,State::Waiting(p) if p.message()==*cmd)
    }
    pub(super) fn connection(&mut self, choice: Choice, now: Instant) -> Option<Value> {
        self.live_owner.as_ref()?;
        if self.review.is_some()
            || self.selected_policy.is_some()
            || self.setup.as_ref().is_some_and(|s| s.form.is_some())
        {
            return None;
        }
        let (adapter, intent) = match (&self.live, choice) {
            (State::Idle, Choice::Read(adapter)) => (adapter, Intent::Read(String::new())),
            (State::NeedId(adapter, id), Choice::UseId) if adapter.valid_id(id, false) => {
                (*adapter, Intent::Read(id.clone()))
            }
            (State::Review(_), Choice::Confirm) => {
                let State::Review(review) = std::mem::take(&mut self.live) else {
                    return None;
                };
                (review.adapter, Intent::Decide(review.identity))
            }
            (State::Review(_) | State::NeedId(..), Choice::Back) => {
                self.clear("Connection review closed. Refresh to return to messaging settings.");
                return None;
            }
            _ => return None,
        };
        self.clear("");
        let pending = Pending {
            id: Uuid::new_v4().to_string(),
            adapter,
            since: now,
            intent,
        };
        let message = pending.message();
        self.live = State::Waiting(pending);
        Some(message)
    }

    pub(super) fn receive_live(&mut self, v: &Value, now: Instant) {
        if !self.live.matched(v) {
            return;
        }
        let failure = self.live.failure();
        let State::Waiting(pending) = std::mem::take(&mut self.live) else {
            return;
        };
        self.clear(failure);
        let Some((adapter, response)) = receipt::parse(v) else {
            return;
        };
        if pending.adapter != adapter {
            return;
        }
        match (&pending.intent, response) {
            (Intent::Read(id), Response::NeedId) if id.is_empty() => {
                self.notice = "";
                self.live = State::NeedId(adapter, String::new());
            }
            (Intent::Read(id), Response::Review(identity, duration, start, phase)) => {
                let deadline = pending.since + duration;
                if now >= deadline {
                    self.notice = EXPIRED;
                    return;
                }
                if id.is_empty() {
                    if start.as_ref().is_some_and(|s| !s.prior_identity) {
                        return;
                    }
                } else if id != &identity.bot_id
                    || !start.as_ref().is_some_and(|s| !s.prior_identity)
                {
                    return;
                }
                self.notice = "";
                self.live = State::Review(Review {
                    adapter,
                    identity,
                    phase,
                    start,
                    deadline,
                });
            }
            (Intent::Decide(expected), Response::Decision(actual, notice))
                if expected == &actual =>
            {
                self.notice = notice;
            }
            _ => (),
        }
    }
}
