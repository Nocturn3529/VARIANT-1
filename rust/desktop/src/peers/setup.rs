use super::{Panel, Pending, Query, Request, data};
use crate::local_models::hex;
use serde_json::{Value, json};
use std::{
    path::{Component, Path},
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

pub(super) const INVALID: &str = "Couldn’t verify Grok setup. Refresh to check again.";
pub(super) const UNCERTAIN: &str =
    "Grok setup wasn’t confirmed. Check your Grok installation before reviewing setup again.";

pub struct Setup {
    token: Zeroizing<String>,
    pub profile: String,
    pub previous: String,
    pub executable: String,
    pub digest: String,
    pub adapter_path: String,
    pub bridge: String,
    pub discovery: String,
    pub confirm_label: &'static str,
    pub until: Instant,
}

pub(super) fn path(field: &Value) -> Option<String> {
    let text = field.as_str()?;
    let path = Path::new(text);
    (text.len() <= 4096
        && path.is_absolute()
        && path.file_name().is_some()
        && !text.chars().any(data::hidden)
        && !path.components().any(|c| matches!(c, Component::ParentDir))
        && !text.split(std::path::is_separator).any(|s| s == "."))
    .then(|| text.to_owned())
}

impl Setup {
    fn read(raw: &Value, profile: String, started: Instant) -> Option<Self> {
        if raw.as_object()?.len() != 11
            || raw["schema"] != "variant1.grok-setup.v1"
            || raw["expires_in_ms"].as_u64() != Some(60_000)
            || raw["profile_id"] != profile
        {
            return None;
        }
        let token = raw["review_id"].as_str().filter(|s| hex(s, 48))?;
        let previous = raw["previous_profile_id"].as_str()?;
        let confirm_label = match raw["action"].as_str()? {
            "install" if previous.is_empty() => "Install adapter",
            "repair" if previous == profile => "Repair adapter",
            "switch" if previous != profile && hex(previous, 32) => "Switch profile",
            _ => return None,
        };
        Some(Self {
            token: Zeroizing::new(token.to_owned()),
            profile,
            previous: previous.to_owned(),
            executable: path(&raw["executable"])?,
            digest: raw["executable_sha256"]
                .as_str()
                .filter(|s| hex(s, 64))?
                .to_owned(),
            adapter_path: path(&raw["adapter_path"])?,
            bridge: path(&raw["bridge_executable"])?,
            discovery: path(&raw["discovery_dir"])?,
            confirm_label,
            until: started + Duration::from_secs(60),
        })
    }
}

impl Panel {
    pub fn setup_profile(&self) -> Option<&str> {
        let bridge = self.source_bridge()?;
        bridge.guarded_setup.then_some(&bridge.profile)
    }

    pub fn setup_review(&self) -> Option<&Setup> {
        self.setup.as_ref()
    }

    pub(super) fn request_setup(&mut self, now: Instant) -> Option<Value> {
        let profile = self.setup_profile()?.to_owned();
        let mut pending = Pending::new(now);
        let command = json!({"type":"peers:grok:setup","chat_id":self.chat,
            "request_id":pending.id,"review":true});
        pending.request = Request::ReviewSetup {
            profile,
            started: now,
        };
        self.reset("");
        self.pending = Some(pending);
        Some(command)
    }

    pub(super) fn confirm_setup(&mut self, now: Instant) -> Option<Value> {
        let review = self.setup.take()?;
        if !self.source_controls || self.page != Query::Bridge || now >= review.until {
            self.reset(INVALID);
            return None;
        }
        let mut pending = Pending::new(now);
        let command = json!({"type":"peers:grok:setup","chat_id":self.chat,
            "request_id":pending.id,"confirmed":true,"review_id":review.token.as_str(),
            "expected_profile_id":review.profile,"replace_profile_id":review.previous});
        pending.request = Request::ApplySetup(review.profile);
        pending.until = now + Duration::from_secs(40);
        self.reset("");
        self.pending = Some(pending);
        Some(command)
    }

    pub(super) fn setup_response(
        &mut self,
        request: Request,
        result: &Value,
        now: Instant,
    ) -> Option<Value> {
        match request {
            Request::ReviewSetup { profile, started } => {
                if result.as_object().is_some_and(|r| r.len() == 1)
                    && let Some(review) = Setup::read(&result["review"], profile, started)
                {
                    self.setup = Some(review);
                    self.serial = self.serial.wrapping_add(1);
                } else {
                    self.reset(INVALID);
                }
            }
            Request::ApplySetup(profile) => {
                if result["installed"] == true
                    && result["adapter"] == "grok-peer-bridge"
                    && result["profile_id"] == profile
                    && result["viewer_chat_id"] == self.chat
                {
                    let refresh = self.read(now);
                    self.notice = "Grok adapter configured for this profile.";
                    return Some(refresh);
                }
                self.reset(UNCERTAIN);
            }
            _ => self.reset(INVALID),
        }
        None
    }
}
