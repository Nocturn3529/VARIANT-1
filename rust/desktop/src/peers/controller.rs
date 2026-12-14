use super::{
    Action, Panel, Pending, Query, Request,
    sessions::{Review, session_id},
};
use crate::local_models::hex;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

pub(super) const INVALID: &str =
    "Couldn’t verify the live Grok session. Refresh the bridge before reviewing access.";
pub(super) const UNCERTAIN: &str =
    "Grok connection status is unconfirmed. Refresh the bridge before another decision.";

pub(super) enum Control {
    Connect(Zeroizing<String>),
    Disconnect(Zeroizing<String>),
}

impl Control {
    pub(super) fn read(row: &Value) -> Option<Self> {
        session_id(&row["session_id"]).filter(|id| !id.starts_with('-'))?;
        let proof = row["review_id"].as_str().filter(|s| hex(s, 64))?;
        match row["controller_connected"].as_bool()? {
            true => {
                let id = row["controller_id"].as_str().filter(|s| hex(s, 48))?;
                Some(Self::Disconnect(Zeroizing::new(id.to_owned())))
            }
            false if row.get("controller_id").is_none() => {
                Some(Self::Connect(Zeroizing::new(proof.to_owned())))
            }
            false => None,
        }
    }

    pub(super) fn attached(&self) -> bool {
        matches!(self, Self::Disconnect(_))
    }
}

pub struct Target {
    pub profile: String,
    pub session: String,
    pub epoch: u64,
}

impl Target {
    pub(super) fn binding(&self) -> String {
        format!("session_{}", self.session)
    }

    pub(super) fn matches(&self, raw: &Value) -> bool {
        raw["profile_id"] == self.profile
            && raw["session_id"] == self.session
            && raw["binding_id"] == self.binding()
            && raw["connection_epoch"].as_u64() == Some(self.epoch)
    }
}

enum Decision {
    Connect { review: Review, leader_pid: u64 },
    Disconnect(Zeroizing<String>),
}

pub struct Controller {
    pub target: Target,
    pub until: Instant,
    decision: Decision,
}

impl Controller {
    fn read(result: &Value, target: Target, started: Instant) -> Option<Self> {
        let raw = &result["review"];
        if result.as_object()?.len() != 1
            || raw.as_object()?.len() != 12
            || raw["schema"] != "variant1.grok-connect.v1"
            || !target.matches(raw)
        {
            return None;
        }
        let leader_pid = raw["leader_pid"]
            .as_u64()
            .filter(|v| (1..=i32::MAX as u64).contains(v))?;
        let review = Review::read(raw, &target.profile, started)?;
        Some(Self {
            target,
            until: review.until,
            decision: Decision::Connect { review, leader_pid },
        })
    }

    pub fn review(&self) -> Option<(&Review, u64)> {
        match &self.decision {
            Decision::Connect { review, leader_pid } => Some((review, *leader_pid)),
            Decision::Disconnect(_) => None,
        }
    }
}

impl Panel {
    pub fn controller_connected(&self, index: usize) -> Option<bool> {
        Some(
            self.source_bridge()?
                .rows
                .get(index)?
                .control
                .as_ref()?
                .attached(),
        )
    }

    pub(super) fn review_controller(&mut self, index: usize, now: Instant) -> Option<Value> {
        let bridge = self.source_bridge()?;
        let row = bridge.rows.get(index)?;
        let target = Target {
            profile: bridge.profile.clone(),
            session: row.peer.strip_prefix("grok:")?.to_owned(),
            epoch: row.epoch,
        };
        let until = self.bridge_until?;
        match row.control.as_ref()? {
            Control::Disconnect(id) => {
                let decision = Decision::Disconnect(id.clone());
                self.reset("");
                self.controller = Some(Box::new(Controller {
                    target,
                    decision,
                    until,
                }));
                None
            }
            Control::Connect(proof) => {
                let mut pending = Pending::new(now);
                let cmd = json!({"type":"peers:grok:connect","chat_id":self.chat,
                    "request_id":pending.id,"review":true,"binding_id":target.binding(),
                    "expected_connection_epoch":target.epoch,"expected_profile_id":target.profile,
                    "expected_review_id":proof.as_str()});
                pending.request = Request::ReviewController {
                    target,
                    started: now,
                };
                pending.until = now + Duration::from_secs(40);
                self.reset("");
                self.pending = Some(pending);
                Some(cmd)
            }
        }
    }

    pub(super) fn controller_action(&mut self, action: Action, now: Instant) -> Option<Value> {
        let state = self.controller.as_deref()?;
        if !self.source_controls || self.page != Query::Bridge || now >= state.until {
            self.reset(INVALID);
            return None;
        }
        let mut pending = Pending::new(now);
        let mut cmd = json!({"type":"peers:grok:connect","chat_id":self.chat,
            "request_id":pending.id,"expected_profile_id":state.target.profile});
        let connected = match (action, &state.decision) {
            (Action::Connect, Decision::Connect { review, .. }) => {
                cmd["confirmed"] = true.into();
                cmd["review_id"] = review.token.as_str().into();
                true
            }
            (Action::Disconnect, Decision::Disconnect(id)) => {
                cmd["disconnect"] = true.into();
                cmd["binding_id"] = state.target.binding().into();
                cmd["expected_connection_epoch"] = state.target.epoch.into();
                cmd["expected_controller_id"] = id.as_str().into();
                false
            }
            (Action::Cancel, _) => {
                self.reset("Connection review cancelled. Refresh the bridge to check Grok again.");
                return None;
            }
            (Action::Refresh, _) => return Some(self.read(now)),
            _ => return None,
        };
        pending.request = Request::ApplyController {
            target: self.controller.take()?.target,
            connected,
        };
        pending.until = now + Duration::from_secs(40);
        self.reset("");
        self.pending = Some(pending);
        Some(cmd)
    }

    pub(super) fn controller_response(&mut self, request: Request, result: &Value) {
        match request {
            Request::ReviewController { target, started } => {
                if let Some(plan) = Controller::read(result, target, started) {
                    self.controller = Some(Box::new(plan));
                    self.serial = self.serial.wrapping_add(1);
                } else {
                    self.reset(INVALID);
                }
            }
            Request::ApplyController { target, connected } => {
                let valid = result.as_object().is_some_and(|row| row.len() == 6)
                    && result["viewer_chat_id"] == self.chat
                    && result["connected"] == connected
                    && target.matches(result);
                self.reset(if !valid {
                    UNCERTAIN
                } else if connected {
                    "This chat is connected to the live Grok session. Refresh the bridge to check status or disconnect."
                } else {
                    "This chat is disconnected from Grok. Refresh the bridge to check status."
                });
            }
            _ => self.reset(INVALID),
        }
    }
}
