use super::{Action, Panel, Pending, Query, Request, data, setup};
use crate::local_models::hex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

pub(super) const INVALID: &str =
    "Couldn’t verify the Grok session source. Refresh the bridge before reviewing it again.";
pub(super) const UNCONFIRMED: &str = "Couldn’t verify the session list. The Grok helper may have started. Refresh the bridge to try again.";

pub struct Review {
    token: Zeroizing<String>,
    pub executable: String,
    pub digest: String,
    pub home: String,
    pub cwd: String,
    pub until: Instant,
}

pub struct Row {
    pub id: String,
    pub title: String,
    pub cwd: String,
    pub updated_at: String,
}

#[derive(Default)]
pub struct Sessions {
    pub profile: String,
    pub review: Option<Review>,
    pub rows: Vec<Row>,
    pub page: usize,
    cursor: Option<Zeroizing<String>>,
    seen_cursors: HashSet<[u8; 32]>,
    seen_ids: HashSet<[u8; 32]>,
    seen_reviews: HashSet<[u8; 32]>,
}

fn field(value: &Value, limit: usize) -> Option<&str> {
    value.as_str().filter(|v| {
        *v == v.trim() && v.chars().take(limit + 1).count() <= limit && !v.chars().any(data::hidden)
    })
}

impl Row {
    fn read(raw: &Value) -> Option<Self> {
        let id = raw["session_id"].as_str()?;
        let cwd = field(&raw["cwd"], 4096)?;
        if raw.as_object()?.len() != 4
            || cwd.len() > 4096
            || !(1..=128).contains(&id.len())
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
        {
            return None;
        }
        let title = field(&raw["title"], 512)?;
        Some(Self {
            id: id.to_owned(),
            title: if title.is_empty() { id } else { title }.to_owned(),
            cwd: cwd.to_owned(),
            updated_at: field(&raw["updated_at"], 128)?.to_owned(),
        })
    }
}

impl Sessions {
    pub fn more(&self) -> bool {
        self.cursor.is_some()
    }

    fn preview(&mut self, result: &Value, started: Instant) -> Option<()> {
        let raw = &result["review"];
        let token = raw["review_id"].as_str().filter(|s| hex(s, 48))?;
        if result.as_object()?.len() != 1
            || raw.as_object()?.len() != 8
            || raw["schema"] != "variant1.grok-sessions.v1"
            || raw["expires_in_ms"].as_u64() != Some(60_000)
            || raw["profile_id"] != self.profile
            || !self.seen_reviews.insert(Sha256::digest(token).into())
        {
            return None;
        }
        self.review = Some(Review {
            token: Zeroizing::new(token.to_owned()),
            executable: setup::path(&raw["executable"])?,
            digest: raw["executable_sha256"]
                .as_str()
                .filter(|s| hex(s, 64))?
                .to_owned(),
            home: setup::path(&raw["home"])?,
            cwd: setup::path(&raw["cwd"])?,
            until: started + Duration::from_secs(60),
        });
        Some(())
    }

    fn receive_page(&mut self, result: &Value, chat: &str) -> Option<()> {
        let items = result["items"].as_array()?;
        if result.as_object()?.len() != 4
            || result["viewer_chat_id"] != chat
            || result["profile_id"] != self.profile
            || items.len() > 100
        {
            return None;
        }
        self.cursor = match result.get("cursor")? {
            Value::Null => None,
            raw => {
                let cursor = raw.as_str().filter(|s| hex(s, 48))?;
                if !self.seen_cursors.insert(Sha256::digest(cursor).into()) {
                    return None;
                }
                Some(Zeroizing::new(cursor.to_owned()))
            }
        };
        for item in items {
            let row = Row::read(item)?;
            if !self.seen_ids.insert(Sha256::digest(&row.id).into()) {
                return None;
            }
            self.rows.push(row);
        }
        self.page += 1;
        Some(())
    }
}

impl Panel {
    pub fn sessions_profile(&self) -> Option<&str> {
        let bridge = self.source_bridge()?;
        bridge.guarded_sessions.then_some(&bridge.profile)
    }

    pub(super) fn start_sessions(&mut self, now: Instant) -> Option<Value> {
        let profile = self.sessions_profile()?.to_owned();
        self.reset("");
        self.sessions = Some(Box::new(Sessions {
            profile,
            ..Default::default()
        }));
        self.session_action(Action::ReviewSessions, now)
    }

    pub(super) fn session_action(&mut self, action: Action, now: Instant) -> Option<Value> {
        if !self.source_controls || self.page != Query::Bridge {
            self.reset(INVALID);
            return None;
        }
        let state = self.sessions.as_mut()?;
        let mut pending = Pending::new(now);
        pending.until = now + Duration::from_secs(40);
        let mut command = json!({"type":"peers:grok:sessions","chat_id":self.chat,
            "request_id":pending.id});
        match action {
            Action::ReviewSessions if state.review.is_none() => {
                if state.page > 0 {
                    let cursor = state.cursor.take()?;
                    command["cursor"] = cursor.as_str().into();
                    state.rows.clear();
                }
                command["review"] = true.into();
                pending.request = Request::ReviewSessions(now);
            }
            Action::ListSessions => {
                let review = state.review.take()?;
                if now >= review.until {
                    self.reset(INVALID);
                    return None;
                }
                command["confirmed"] = true.into();
                command["review_id"] = review.token.as_str().into();
                command["expected_profile_id"] = state.profile.as_str().into();
                pending.request = Request::ListSessions;
            }
            Action::Cancel => {
                self.reset("Session review cancelled. Refresh to check Grok again.");
                return None;
            }
            Action::CloseSessions | Action::Refresh => return Some(self.read(now)),
            _ => return None,
        }
        self.pending = Some(pending);
        self.serial = self.serial.wrapping_add(1);
        Some(command)
    }

    pub(super) fn session_response(&mut self, request: Request, result: &Value) {
        let Some(state) = self.sessions.as_mut() else {
            self.reset(INVALID);
            return;
        };
        let (read, error) = match request {
            Request::ReviewSessions(started) => (state.preview(result, started), INVALID),
            Request::ListSessions => (state.receive_page(result, &self.chat), UNCONFIRMED),
            _ => (None, INVALID),
        };
        if read.is_none() {
            self.reset(error);
        } else {
            self.serial = self.serial.wrapping_add(1);
        }
    }
}
