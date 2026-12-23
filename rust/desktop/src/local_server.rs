use crate::deck::Deck;
use crate::local_models::hex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;
use zeroize::Zeroize;

const READ_ERROR: &str = "Couldn’t verify the server settings. Refresh to check again.";
const UNKNOWN: &str =
    "The server change wasn’t confirmed. Refresh to check this chat before trying again.";
const STALE: &str =
    "The server review expired or the chat changed. Refresh to check the current settings.";
const UNAVAILABLE: &str = "No supported server is configured for this profile.";

fn server_hint(reason: &Value) -> &'static str {
    match reason.as_str() {
        Some("local_mode_required") => "Enable local models and select local mode in this profile.",
        Some("runtime_not_selected") => {
            "Select a server runtime and save its model and address in this profile."
        }
        Some("model_required") => {
            "Use the exact model ID listed by the server, including the organization if shown."
        }
        Some("context_size_invalid") => {
            "Set a context size the model supports, from 2,048 to 1,048,576 tokens."
        }
        Some("endpoint_invalid") => {
            "Use http://127.0.0.1:PORT with the server’s port number. The only optional path is /v1."
        }
        Some("anonymous_only") => {
            "Choose a local server that accepts connections without an API key."
        }
        Some("unsupported_settings") => {
            "Check that the selected runtime supports this model and the saved server settings."
        }
        _ => UNAVAILABLE,
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Review {
    schema: String,
    review_id: String,
    pub runtime_id: String,
    pub endpoint: String,
    pub model: String,
    pub context_size: u32,
    expires_in_ms: u64,
}

impl Drop for Review {
    fn drop(&mut self) {
        self.review_id.zeroize();
    }
}

impl Review {
    fn valid(&self) -> bool {
        self.schema == "variant1.local-attachment.v1"
            && hex(&self.review_id, 48)
            && matches!(
                self.runtime_id.as_str(),
                "mlx" | "vllm" | "sglang" | "openai_compatible"
            )
            && self.expires_in_ms == 30000
            && (2048..=1048576).contains(&self.context_size)
            && (1..=256).contains(&self.model.len())
            && self
                .model
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._:/+-".contains(&b))
            && self
                .model
                .split(['/', ':'])
                .all(|s| !matches!(s, "" | "." | ".."))
            && self
                .endpoint
                .strip_prefix("http://127.0.0.1:")
                .and_then(|s| s.strip_suffix("/v1"))
                .is_some_and(|port| {
                    port.parse::<u16>()
                        .is_ok_and(|p| p > 0 && port == p.to_string())
                })
    }
}

pub enum Stage {
    Reading,
    Unavailable(&'static str),
    Offer {
        review: Review,
        attached: bool,
        confirming: bool,
    },
    Applying {
        connect: bool,
        model: String,
    },
    Saved {
        attached: bool,
    },
    Notice(&'static str),
}

pub struct Panel {
    owner: String,
    epoch: u64,
    request: String,
    started: Instant,
    route: Value,
    reconcile: bool,
    pub stage: Stage,
}

pub enum Action {
    Refresh,
    Review,
    Confirm,
    Cancel,
}

fn same_model(route: &Value, model: &str) -> bool {
    route["mode"] == "local" && route["provider"] == "local" && route["model"] == model
}

impl Panel {
    pub fn open(deck: &Deck, now: Instant) -> Option<(Box<Self>, Value)> {
        if !deck.ready() || deck.active.is_empty() {
            return None;
        }
        let mut panel = Box::new(Self {
            owner: deck.active.clone(),
            epoch: deck.epoch,
            request: String::new(),
            started: now,
            route: Value::Null,
            reconcile: false,
            stage: Stage::Reading,
        });
        let command = panel.read(deck, now);
        Some((panel, command))
    }

    fn read(&mut self, deck: &Deck, now: Instant) -> Value {
        self.started = now;
        self.request = Uuid::new_v4().to_string();
        self.route = deck.current().map_or(Value::Null, |c| c.route.clone());
        self.stage = Stage::Reading;
        json!({"type":"inference:attachment:get","request_id":self.request,"chat_id":self.owner})
    }

    pub fn active(&self, deck: &Deck) -> bool {
        self.epoch != 0 && deck.epoch == self.epoch && deck.active == self.owner && deck.ready()
    }

    pub fn reviewing(&self) -> bool {
        matches!(
            self.stage,
            Stage::Offer {
                confirming: true,
                ..
            }
        )
    }
    pub fn watching(&self) -> bool {
        matches!(
            self.stage,
            Stage::Offer { .. } | Stage::Applying { .. } | Stage::Reading
        )
    }
    pub fn saving(&self) -> bool {
        matches!(self.stage, Stage::Applying { .. })
    }

    pub fn idle(&self, deck: &Deck) -> bool {
        self.active(deck)
            && deck.recovery.status().is_none()
            && !deck.questions.pending(&self.owner)
            && deck.current().is_some_and(|c| {
                c.pending.is_none() && c.controls_idle() && c.controls.items.is_empty()
            })
    }

    pub fn expires(&self) -> Instant {
        self.started + Duration::from_secs(30)
    }

    pub fn take_uncertainty(&mut self) -> Option<&'static str> {
        std::mem::take(&mut self.reconcile).then_some(UNKNOWN)
    }

    fn invalidate(&mut self) {
        self.reconcile = self.saving();
        self.stage = Stage::Notice(if self.saving() { UNKNOWN } else { READ_ERROR });
        self.request.clear();
    }

    pub fn tick(&mut self, deck: &Deck, now: Instant) {
        let owner = self.active(deck);
        if !owner {
            self.epoch = 0;
            self.request.clear();
            self.stage = Stage::Notice(STALE);
            return;
        }
        match &self.stage {
            Stage::Reading | Stage::Applying { .. }
                if now >= self.started + Duration::from_secs(15) =>
            {
                self.invalidate()
            }
            Stage::Offer { confirming, .. }
                if now >= self.expires()
                    || deck.current().is_none_or(|c| c.route != self.route)
                    || (*confirming && !self.idle(deck)) =>
            {
                self.stage = Stage::Notice(STALE)
            }
            _ => (),
        }
    }

    pub fn act(&mut self, deck: &Deck, action: Action, now: Instant) -> Option<Value> {
        self.tick(deck, now);
        if !self.active(deck) || self.saving() || matches!(self.stage, Stage::Reading) {
            return None;
        }
        if matches!(action, Action::Refresh) {
            return Some(self.read(deck, now));
        }
        let idle = self.idle(deck);
        let Stage::Offer {
            review,
            attached,
            confirming,
        } = &mut self.stage
        else {
            return None;
        };
        match action {
            Action::Review if idle && !*confirming => *confirming = true,
            Action::Cancel if *confirming => {
                self.stage =
                    Stage::Notice("Review cancelled. Refresh when you’re ready to review again.")
            }
            Action::Confirm if idle && *confirming => {
                let connect = !*attached;
                let kind = if connect {
                    "inference:attachment:connect"
                } else {
                    "inference:attachment:disconnect"
                };
                self.request = Uuid::new_v4().to_string();
                let command = json!({"type":kind,"chat_id":self.owner,"request_id":self.request,"confirmed":true,"review":review});
                self.started = now;
                self.stage = Stage::Applying {
                    connect,
                    model: review.model.clone(),
                };
                return Some(command);
            }
            _ => (),
        }
        None
    }

    pub fn failed(&mut self, message: &Value) -> bool {
        if !self.request.is_empty() && message["request_id"] == self.request {
            self.invalidate();
            return true;
        }
        false
    }

    pub fn receive(&mut self, deck: &Deck, msg: &Value, now: Instant) -> bool {
        self.tick(deck, now);
        if self.request.is_empty() || msg["request_id"] != self.request {
            return false;
        }
        let operation = match self.stage {
            Stage::Reading => "get",
            Stage::Applying { connect: true, .. } => "connect",
            Stage::Applying { connect: false, .. } => "disconnect",
            _ => return false,
        };
        self.request.clear();
        if msg["type"] != "inference:attachment"
            || msg["chat_id"] != self.owner
            || msg["operation"] != operation
            || msg.get("session_id").is_some_and(|id| id != &self.owner)
        {
            self.invalidate();
            return false;
        }
        if msg["ok"] != true {
            if msg["ok"] == false && msg["retryable"] == false {
                self.reconcile = self.saving();
                self.stage = Stage::Notice(if self.saving() {
                    "The host couldn’t confirm this change. Check the server and refresh before another review."
                } else {
                    READ_ERROR
                });
            } else {
                self.invalidate();
            }
            return false;
        }
        if msg.get("error").is_some() {
            self.invalidate();
            return false;
        }
        let (Some(available), Some(attached), Some(route)) = (
            msg["available"].as_bool(),
            msg["attached"].as_bool(),
            msg.get("route"),
        ) else {
            self.invalidate();
            return false;
        };
        if let Stage::Applying { connect, model } = &self.stage {
            if attached != *connect
                || !available
                || msg.get("review").is_some()
                || route.as_object().is_none_or(|o| o.len() != 3)
                || !same_model(route, model)
            {
                self.invalidate();
                return false;
            }
            self.stage = Stage::Saved { attached };
            return true;
        }
        self.stage =
            Self::offer(msg, route, available, attached).unwrap_or(Stage::Notice(READ_ERROR));
        self.tick(deck, now);
        false
    }

    fn offer(msg: &Value, route: &Value, available: bool, attached: bool) -> Option<Stage> {
        if !route.is_null() && !route.is_object() {
            return None;
        }
        if !available {
            return (!attached && msg.get("review").is_none())
                .then(|| Stage::Unavailable(server_hint(&msg["unavailable_reason"])));
        }
        let review = Review::deserialize(msg.get("review")?).ok()?;
        if !review.valid() || (attached && !same_model(route, &review.model)) {
            return None;
        }
        Some(Stage::Offer {
            review,
            attached,
            confirming: false,
        })
    }
}

#[cfg(test)]
pub(crate) mod tests;
