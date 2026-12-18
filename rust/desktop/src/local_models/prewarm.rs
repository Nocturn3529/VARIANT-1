use super::{Library, hex, path};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;
use zeroize::Zeroizing;

#[cfg(test)]
mod tests;

const SCHEMA: &str = "variant1.prewarm-review.v1";
const STALE: &str =
    "The local model or its startup setting may have changed. Review startup again.";
const UNKNOWN: &str =
    "The startup change could not be confirmed. Check the setting before trying again.";
const UNAVAILABLE: &str =
    "Prewarming is off. Configure an app-managed llama.cpp engine and a local model to use it.";
const EXPIRED: &str = "The startup review expired. Open Startup again to check the current files.";

pub(crate) struct Review {
    pub enabled: bool,
    pub model: String,
    pub projector: String,
    pub binary: String,
    pub expires: Instant,
    proof: Zeroizing<String>,
}

fn location(value: &Value) -> Option<String> {
    let text = value.as_str()?;
    (text.is_empty() || path(text)).then(|| text.to_owned())
}

impl Review {
    fn read(data: &Value, start: Instant) -> Option<State> {
        if data.as_object()?.len() != 9 {
            return None;
        }
        let enabled = data["enabled"].as_bool()?;
        let model = location(&data["model"])?;
        let projector = location(&data["projector"])?;
        let binary = location(&data["binary"])?;
        let id = data["review_id"].as_str()?;
        let ttl = data["remaining_ms"].as_u64()?;
        let empty = model.is_empty() && binary.is_empty() && projector.is_empty();
        let complete = !model.is_empty() && !binary.is_empty();
        match (enabled, data["action"].as_str()?) {
            (false, "unavailable") if empty && id.is_empty() && ttl == 0 => {
                return Some(State::Notice(UNAVAILABLE));
            }
            (false, "enable") if complete => {}
            (true, "disable") if complete || empty => {}
            _ => return None,
        }
        if !hex(id, 32) || !(1..=120_000).contains(&ttl) {
            return None;
        }
        Some(State::Review(Review {
            enabled,
            model,
            projector,
            binary,
            expires: start + Duration::from_millis(ttl),
            proof: Zeroizing::new(id.into()),
        }))
    }
}
pub(crate) enum State {
    Reading {
        request: String,
        start: Instant,
    },
    Review(Review),
    Saving {
        request: String,
        start: Instant,
        proof: Zeroizing<String>,
        enabled: bool,
        approved: bool,
    },
    Notice(&'static str),
    Complete(&'static str),
}

impl State {
    pub fn tick(&mut self, now: Instant) {
        let notice = match self {
            Self::Review(review) if now >= review.expires => EXPIRED,
            Self::Reading { start, .. }
                if now.duration_since(*start) >= Duration::from_secs(20) =>
            {
                STALE
            }
            Self::Saving {
                start, approved, ..
            } if now.duration_since(*start) >= Duration::from_secs(20) => {
                if *approved {
                    UNKNOWN
                } else {
                    STALE
                }
            }
            _ => return,
        };
        *self = Self::Notice(notice);
    }

    pub fn changed(&mut self) {
        if matches!(self, Self::Reading { .. } | Self::Review(_)) {
            *self = Self::Notice(STALE)
        }
    }

    pub fn decide(&mut self, approved: bool, now: Instant) -> Option<Value> {
        self.tick(now);
        let Self::Review(review) = self else {
            return None;
        };
        let enabled = !review.enabled;
        let request = Uuid::new_v4().to_string();
        let proof = std::mem::take(&mut review.proof);
        let cmd = json!({"type":"local:prewarm:confirm","request_id":request,"review_id":proof.as_str(),"approved":approved,"enabled":enabled});
        *self = Self::Saving {
            request,
            start: now,
            proof,
            enabled,
            approved,
        };
        Some(cmd)
    }

    fn matches(&self, msg: &Value) -> bool {
        match self {
            Self::Reading { request, .. } | Self::Saving { request, .. } => {
                msg["request_id"] == request.as_str()
            }
            _ => false,
        }
    }
    pub(super) fn failed(&mut self, msg: &Value) -> bool {
        if !self.matches(msg) {
            return false;
        }
        *self = if matches!(self, Self::Saving { approved: true, .. }) {
            Self::Notice(UNKNOWN)
        } else {
            Self::Notice(STALE)
        };
        true
    }

    pub fn receive(&mut self, msg: &Value, now: Instant) {
        self.tick(now);
        if !self.matches(msg) || msg["type"] != "local:prewarm:result" {
            return;
        }
        let expected = if matches!(self, Self::Reading { .. }) {
            "review"
        } else {
            "confirm"
        };
        if msg["operation"] != expected {
            self.failed(msg);
            return;
        }
        if msg["ok"] == false && msg["error"] == "prewarm_changed" {
            *self = Self::Notice(STALE);
            return;
        }
        let data = &msg["result"];
        if msg["ok"] != true || data["schema"] != SCHEMA || data["next_launch_only"] != true {
            self.failed(msg);
            return;
        }
        match self {
            Self::Reading { start, .. } => {
                *self = Review::read(data, *start).unwrap_or(Self::Notice(STALE));
                self.tick(now);
            }
            Self::Saving {
                proof,
                enabled,
                approved,
                ..
            } => {
                let saved = if *approved { *enabled } else { !*enabled };
                let valid = data.as_object().is_some_and(|o| o.len() == 5)
                    && data["review_id"] == proof.as_str()
                    && data["changed"] == *approved
                    && data["enabled"] == saved;
                if !valid {
                    *self = Self::Notice(if *approved { UNKNOWN } else { STALE });
                    return;
                }
                *self = Self::Complete(match (*approved, saved) {
                    (false, _) => "Review cancelled. The startup setting was left unchanged.",
                    (true, true) => {
                        "Prewarming is on for future regular launches. This session is unchanged."
                    }
                    (true, false) => {
                        "Prewarming is off for future regular launches. This session is unchanged."
                    }
                });
            }
            _ => {}
        }
    }
}

impl Library {
    pub fn review_startup(&mut self, now: Instant) -> Option<Value> {
        if !self.startup_supported
            || self.engine.is_some()
            || self.busy()
            || self.review().is_some()
            || self.data.as_ref().is_none_or(|data| data.switching)
            || self.hub.as_ref().is_some_and(|p| {
                p.page != super::hub::Page::Installed || p.reviewing().is_some() || p.blocked
            })
        {
            return None;
        }
        let request = Uuid::new_v4().to_string();
        self.notice = None;
        let cmd = json!({"type":"local:prewarm:review","request_id":request});
        self.startup = Some(Box::new(State::Reading {
            request,
            start: now,
        }));
        Some(cmd)
    }
}
