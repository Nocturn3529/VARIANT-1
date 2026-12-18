use super::{
    Action, Panel, Pending, Query, Request,
    sessions::{Review, Source, session_id},
};
use crate::local_models::hex;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

pub(super) const INVALID: &str = "Couldn’t verify the launch. Check the Grok adapter and working directory, then refresh the bridge.";
pub(super) const UNCERTAIN: &str = "Launch wasn’t confirmed. Open Terminal and choose Refresh to check for a running session before trying again.";

pub(super) struct Target {
    profile: String,
    session: String,
    title: String,
    source: Option<Source>,
}

pub enum Launch {
    Review {
        review: Review,
        profile: String,
        session: String,
        title: String,
    },
    Started {
        session: String,
        terminal: String,
        binding: String,
    },
}

impl Launch {
    pub fn deadline(&self) -> Option<Instant> {
        match self {
            Self::Review { review, .. } => Some(review.until),
            Self::Started { .. } => None,
        }
    }

    fn read(result: &Value, target: Target, started: Instant) -> Option<Self> {
        let raw = &result["review"];
        let action = if target.source.is_some() {
            "resume"
        } else {
            "new"
        };
        if result.as_object()?.len() != 1
            || raw.as_object()?.len() != 11
            || raw["schema"] != "variant1.grok-launch.v1"
            || raw["action"] != action
            || raw["session_id"] != target.session
            || raw["title"] != target.title
        {
            return None;
        }
        let review = Review::read(raw, &target.profile, started)?;
        if target.source.is_some_and(|source| source != review.source) {
            return None;
        }
        Some(Self::Review {
            review,
            profile: target.profile,
            session: target.session,
            title: target.title,
        })
    }

    fn receipt(result: &Value, chat: &str, profile: &str, expected: &str) -> Option<Self> {
        let session = session_id(&result["session_id"]).filter(|s| !s.starts_with('-'))?;
        let binding = result["binding_id"].as_str()?;
        let terminal = result["terminal_id"].as_str()?;
        if result.as_object()?.len() != 7
            || result["viewer_chat_id"] != chat
            || result["profile_id"] != profile
            || result["status"] != "launched"
            || (!expected.is_empty() && session != expected)
            || result["peer_id"] != format!("grok:{session}")
            || !hex(binding.strip_prefix("grok_binding_")?, 24)
            || !hex(terminal.strip_prefix("term_")?, 32)
        {
            return None;
        }
        Some(Self::Started {
            session: session.into(),
            terminal: terminal.into(),
            binding: binding.into(),
        })
    }
}

impl Panel {
    pub fn launch_profile(&self) -> Option<&str> {
        let bridge = self.source_bridge()?;
        bridge.guarded_launch.then_some(&bridge.profile)
    }

    pub(super) fn review_launch(&mut self, index: Option<usize>, now: Instant) -> Option<Value> {
        let mut pending = Pending::new(now);
        let mut command = json!({"type":"peers:grok:launch","chat_id":self.chat,
            "request_id":pending.id,"review":true});
        let target = if let Some(index) = index {
            let page = self.sessions.as_ref()?;
            let (row, source) = page.resumable(index)?;
            command["session_id"] = row.id.as_str().into();
            Target {
                profile: page.profile.clone(),
                session: row.id.clone(),
                title: row.title.clone(),
                source: Some(source.clone()),
            }
        } else {
            Target {
                profile: self.launch_profile()?.to_owned(),
                session: String::new(),
                title: String::new(),
                source: None,
            }
        };
        pending.request = Request::ReviewLaunch {
            target: Box::new(target),
            started: now,
        };
        pending.until = now + Duration::from_secs(40);
        self.reset("");
        self.pending = Some(pending);
        Some(command)
    }

    pub(super) fn launch_action(&mut self, action: Action, now: Instant) -> Option<Value> {
        match action {
            Action::Cancel => {
                self.reset("Launch cancelled. Refresh to check Grok again.");
                return None;
            }
            Action::Refresh => return Some(self.read(now)),
            Action::ConfirmLaunch => (),
            _ => return None,
        }
        let Launch::Review {
            review,
            profile,
            session,
            ..
        } = self.launch.as_deref()?
        else {
            return None;
        };
        if !self.source_controls || self.page != Query::Bridge || now >= review.until {
            self.reset(INVALID);
            return None;
        }
        let mut pending = Pending::new(now);
        let command = json!({"type":"peers:grok:launch","chat_id":self.chat,
            "request_id":pending.id,"confirmed":true,"review_id":review.token.as_str(),
            "expected_profile_id":profile});
        pending.request = Request::ApplyLaunch {
            profile: profile.clone(),
            session: session.clone(),
        };
        pending.until = now + Duration::from_secs(40);
        self.reset("");
        self.pending = Some(pending);
        Some(command)
    }

    pub(super) fn launch_response(&mut self, request: Request, result: &Value) {
        let (stage, error) = match request {
            Request::ReviewLaunch { target, started } => {
                (Launch::read(result, *target, started), INVALID)
            }
            Request::ApplyLaunch { profile, session } => (
                Launch::receipt(result, &self.chat, &profile, &session),
                UNCERTAIN,
            ),
            _ => (None, INVALID),
        };
        if let Some(stage) = stage {
            self.launch = Some(Box::new(stage));
            self.serial = self.serial.wrapping_add(1);
        } else {
            self.reset(error);
        }
    }
}
