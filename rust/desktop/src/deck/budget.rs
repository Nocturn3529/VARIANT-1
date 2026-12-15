use super::Deck;
use serde_json::{Map, Value};
use std::time::{Duration, Instant};

const FIELDS: [&str; 4] = ["tokens", "provider_calls", "cost_usd", "wall_time_s"];
const PAUSED: &str = "paused_budget_exhausted";

#[derive(Debug, PartialEq)]
pub(crate) struct Counter {
    pub label: &'static str,
    pub used: Option<f64>,
    pub limit: Option<f64>,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Status {
    Clear,
    Reached,
    Held,
    Child,
}

#[derive(Default, Debug, PartialEq)]
pub(crate) enum Budget {
    #[default]
    Initial,
    Stale,
    Checking(String, Instant),
    Unavailable,
    Invalid,
    Recorded(Status, Vec<Counter>),
}

fn counters(value: &Value) -> Option<&Map<String, Value>> {
    value.as_object().filter(|fields| {
        fields.len() <= 256
            && fields.iter().all(|(key, value)| {
                !key.is_empty()
                    && key.len() <= 128
                    && key.trim() == key
                    && !key.chars().any(char::is_control)
                    && value.as_f64().is_some_and(|n| n.is_finite() && n >= 0.)
            })
    })
}

impl Budget {
    fn parse(owner: &str, runtime: &Value) -> Self {
        if runtime["chat_id"] != owner {
            return Self::Unavailable;
        }
        if runtime["budget_blocker"] == "invalid_session_budget" {
            return Self::Invalid;
        }
        if runtime["busy"] != false
            || !runtime.get("active_run_id").is_some_and(Value::is_null)
            || !runtime
                .get("active_admission_id")
                .is_some_and(Value::is_null)
        {
            return Self::Unavailable;
        }
        let (Some(used), Some(limits)) = (
            counters(&runtime["budget_used"]),
            counters(&runtime["budget_limits"]),
        ) else {
            return Self::Unavailable;
        };
        if limits
            .iter()
            .any(|(key, value)| !FIELDS.contains(&key.as_str()) && value.as_f64() != Some(0.))
        {
            return Self::Unavailable;
        }

        let mut rows = Vec::new();
        let mut reached = false;
        let labels = [
            "Tokens",
            "Provider calls",
            "Cost (USD)",
            "Wall time (seconds)",
        ];
        for (key, label) in FIELDS.into_iter().zip(labels) {
            let used = used.get(key).and_then(Value::as_f64);
            let limit = limits.get(key).and_then(Value::as_f64).filter(|v| *v > 0.);
            if used.is_some() || limit.is_some() {
                reached |= used.zip(limit).is_some_and(|(u, l)| u >= l);
                rows.push(Counter { label, used, limit });
            }
        }
        let state = runtime["continuation_state"].as_str();
        let status = match runtime.get("budget_blocker") {
            Some(Value::Null) if state == Some("ready") && !reached => Status::Clear,
            Some(reason) if reason == PAUSED => match state {
                Some("ready" | PAUSED) if reached => Status::Reached,
                Some(PAUSED) => Status::Held,
                Some("ready") if rows.iter().any(|r| r.limit.is_some()) => Status::Child,
                _ => return Self::Unavailable,
            },
            _ => return Self::Unavailable,
        };
        Self::Recorded(status, rows)
    }

    pub(crate) fn refused(&mut self, code: &Value) -> Option<&'static str> {
        let notice = match code.as_str()? {
            PAUSED => {
                "The session budget is on hold. This chat may have reached its limit or be waiting for usage from a child task."
            }
            "invalid_session_budget" => {
                "This chat’s saved session budget is invalid. Review the budget before continuing."
            }
            _ => return None,
        };
        self.invalidate();
        Some(notice)
    }

    pub(crate) fn invalidate(&mut self) {
        *self = Self::Stale;
    }

    pub(super) fn opened(&mut self, owner: &str, runtime: &Value) {
        if matches!(self, Self::Stale) {
            return;
        }
        let next = Self::parse(owner, runtime);
        match self {
            Self::Initial => *self = next,
            Self::Checking(..) if matches!(next, Self::Recorded(Status::Clear, _)) => {}
            _ if *self != next => self.invalidate(),
            _ => {}
        }
    }

    pub(super) fn failed(&mut self, msg: &Value) {
        if matches!(self, Self::Checking(key, _) if msg["request_id"] == key.as_str()) {
            *self = Self::Unavailable;
        }
    }

    pub(super) fn finish(&mut self, msg: &Value, owner: &str, now: Instant) {
        let Self::Checking(request, until) = self else {
            return;
        };
        if msg["request_id"] != request.as_str() {
            return;
        }
        *self = if now < *until
            && msg["type"] == "chat:runtime"
            && msg["id"] == owner
            && msg["session_id"] == owner
            && msg.get("chat_id").is_none_or(|id| id == owner)
        {
            Self::parse(owner, &msg["runtime"])
        } else {
            Self::Unavailable
        };
    }

    pub(super) fn expire(&mut self, now: Instant) {
        if matches!(self, Self::Checking(_, until) if now >= *until) {
            *self = Self::Unavailable;
        }
    }
}

impl Deck {
    pub(crate) fn refresh_details(&mut self) -> Vec<Value> {
        let commands = self.refresh_runtime();
        if self.recovery.native
            && let Some(command) = commands
                .iter()
                .find(|cmd| cmd["type"] == "chat:runtime:get")
            && let Some(request) = command["request_id"].as_str()
            && let Some(chat) = self.chats.get_mut(&self.active)
            && chat.pending.is_none()
        {
            chat.budget = Budget::Checking(request.into(), Instant::now() + Duration::from_secs(5));
        }
        commands
    }
}

#[cfg(test)]
mod tests;
