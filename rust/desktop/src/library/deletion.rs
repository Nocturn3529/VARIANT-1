use super::*;
use crate::deck::Deck;
use std::collections::HashSet;

#[cfg(test)]
mod tests;

const TTL: Duration = Duration::from_secs(30);
const STALE: &str = "This review is no longer current. Refresh chats before reviewing again.";
const BUSY: &str = "Finish active work, close chat windows and resolve drafts, file edits or pending input in every affected chat.";
const UNKNOWN: &str =
    "Deletion is unconfirmed. Refresh chats to see what changed before taking any further action.";
const NAVIGATION: &str =
    "Deletion was confirmed, but the next chat could not be verified. Refresh chats to continue.";

#[derive(Clone, Copy, PartialEq)]
enum Failure {
    Busy,
    Stale,
    Unknown,
    Navigation,
}

impl Failure {
    fn message(self) -> &'static str {
        match self {
            Self::Busy => BUSY,
            Self::Stale => STALE,
            Self::Unknown => UNKNOWN,
            Self::Navigation => NAVIGATION,
        }
    }
}

fn visible(value: &str, limit: usize) -> bool {
    !value.trim().is_empty()
        && value.chars().count() <= limit
        && !value.chars().any(|c| c.is_control() || matches!(c, '\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
}

fn valid_id(id: &str) -> bool {
    id.trim() == id && visible(id, 256)
}

fn valid_list(msg: &Value, excluded: &[String]) -> bool {
    let Some(current) = msg["active_id"].as_str().filter(|id| valid_id(id)) else {
        return false;
    };
    let Some(rows) = msg["items"].as_array() else {
        return false;
    };
    let mut ids = HashSet::new();
    for row in rows {
        let Some(id) = row["id"].as_str() else {
            return false;
        };
        if id.is_empty() || !ids.insert(id) {
            return false;
        }
    }
    ids.contains(current) && !excluded.iter().any(|id| ids.contains(id.as_str()))
}

struct Request {
    epoch: u64,
    id: String,
    title: String,
    key: String,
    sent: Instant,
}

impl Request {
    fn matches(&self, msg: &Value, action: &str) -> bool {
        msg["type"] == "chat:delete:result"
            && msg["id"] == self.id
            && msg["request_id"] == self.key
            && msg["action"] == action
    }
}

#[derive(PartialEq)]
pub(crate) struct Review {
    token: String,
    pub title: String,
    pub branch: bool,
    pub affected: Vec<String>,
}

impl Review {
    fn read(msg: &Value, target: &Request) -> Option<Self> {
        let token = msg["review_id"].as_str()?;
        let items = msg["affected"].as_array()?;
        if !crate::local_models::hex(token, 48)
            || msg["title"] != target.title
            || !(1..=256).contains(&items.len())
        {
            return None;
        }
        let mut unique = HashSet::new();
        let mut affected = Vec::with_capacity(items.len());
        for item in items {
            let id = item.as_str()?;
            if !valid_id(id) || !unique.insert(id) {
                return None;
            }
            affected.push(id.to_owned());
        }
        let branch = match msg["scope"].as_str()? {
            "conversation" => false,
            "branch" => true,
            _ => return None,
        };
        unique.contains(target.id.as_str()).then(|| Self {
            token: token.into(),
            title: target.title.clone(),
            branch,
            affected,
        })
    }
}

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    Reviewing(Request),
    Ready(Request, Review),
    Confirming(Request, Review),
    Opening {
        next: String,
        affected: Vec<String>,
        listed: bool,
        cleanup: bool,
        since: Instant,
    },
    Problem,
    Refreshing(Instant),
}

#[derive(Default)]
pub(crate) struct Deletion {
    phase: Phase,
    warning: Option<Failure>,
}

impl Deletion {
    pub(crate) fn active(&self) -> bool {
        !matches!(self.phase, Phase::Idle)
    }

    pub(crate) fn committing(&self) -> bool {
        matches!(self.phase, Phase::Confirming(..) | Phase::Opening { .. })
    }

    pub(crate) fn opening(&self) -> bool {
        matches!(self.phase, Phase::Opening { .. })
    }

    pub(crate) fn blocks_navigation(&self) -> bool {
        self.committing()
            || self.warning == Some(Failure::Navigation)
            || matches!(self.phase, Phase::Refreshing(_))
    }

    pub(crate) fn review(&self) -> Option<&Review> {
        match &self.phase {
            Phase::Ready(_, proof) => Some(proof),
            _ => None,
        }
    }

    pub(crate) fn problem(&self) -> Option<&'static str> {
        match self.phase {
            Phase::Problem => self.warning(),
            _ => None,
        }
    }

    pub(crate) fn refresh_due(&self) -> bool {
        self.warning.is_some()
    }

    pub(crate) fn warning(&self) -> Option<&'static str> {
        self.warning.map(Failure::message)
    }

    pub(crate) fn back(&mut self) {
        if !self.committing() {
            self.phase = Phase::Idle;
        }
    }

    pub(crate) fn refresh(&mut self) -> Option<Value> {
        if !self.refresh_due() || self.committing() || matches!(self.phase, Phase::Refreshing(_)) {
            return None;
        }
        self.phase = Phase::Refreshing(Instant::now());
        Some(json!({"type":"chat:sessions"}))
    }

    fn fail(&mut self, reason: Failure) {
        self.phase = Phase::Problem;
        self.warning = Some(reason);
    }

    pub(crate) fn interrupt(&mut self) {
        match self.phase {
            Phase::Idle | Phase::Problem => {}
            Phase::Confirming(..) => self.fail(Failure::Unknown),
            Phase::Opening { .. } => self.fail(Failure::Navigation),
            Phase::Refreshing(_) => self.fail(self.warning.unwrap_or(Failure::Stale)),
            _ => self.fail(Failure::Stale),
        }
    }

    pub(crate) fn expire(&mut self, now: Instant) {
        let then = match &self.phase {
            Phase::Reviewing(req) | Phase::Ready(req, _) | Phase::Confirming(req, _) => req.sent,
            Phase::Opening { since, .. } | Phase::Refreshing(since) => *since,
            _ => return,
        };
        if now.saturating_duration_since(then) >= TTL {
            self.interrupt();
        }
    }

    pub(crate) fn failed(&mut self, cmd: &Value) -> bool {
        let matches = match &self.phase {
            Phase::Reviewing(r) | Phase::Confirming(r, _) => cmd["request_id"] == r.key,
            Phase::Refreshing(_) => cmd["type"] == "chat:sessions",
            _ => false,
        };
        if matches {
            self.interrupt();
        }
        matches
    }
}

impl Deck {
    fn listed_for_delete(&self, id: &str) -> Option<&Summary> {
        let mut matches = self.sessions.iter().filter(|s| s.id == id);
        let first = matches.next()?;
        matches.next().is_none().then_some(first)
    }

    fn delete_idle(&self, id: &str) -> bool {
        !self.questions.pending(id)
            && self.chats.get(id).is_none_or(|chat| {
                chat.pending.is_none()
                    && chat.draft.is_empty()
                    && !chat.has_rejected()
                    && chat.files.is_empty()
                    && chat.mentions.is_empty()
                    && chat.controls_idle()
                    && chat.controls.items.is_empty()
                    && !chat.mutation.writing()
            })
    }

    pub(crate) fn can_review_delete(&self) -> bool {
        self.session_delete_review
            && self.recovery.native
            && self.recovery.status().is_none()
            && self.ready()
            && !self.deletion.refresh_due()
            && valid_id(&self.active)
            && self.delete_idle(&self.active)
            && self
                .current()
                .is_some_and(|c| c.controls.ready() && !c.controls.waiting())
            && self.listed_for_delete(&self.active).is_some_and(|row| {
                visible(&row.title, 512)
                    && !row.archived
                    && self.library.edit.as_ref().is_some_and(|edit| {
                        !edit.busy()
                            && edit.original.id == row.id
                            && edit.original.title == row.title
                            && edit.title == row.title
                            && edit.root == row.root
                    })
            })
    }

    fn reconciled(&self, request: &Request, proof: &Review) -> bool {
        self.epoch == request.epoch
            && self.active == request.id
            && self.title() == request.title
            && proof
                .affected
                .iter()
                .all(|id| self.listed_for_delete(id).is_some() && self.delete_idle(id))
    }

    pub(crate) fn review_delete(&mut self, clear: bool) -> Option<Value> {
        if !clear || self.deletion.active() || !self.can_review_delete() {
            return None;
        }
        let request = Request {
            epoch: self.epoch,
            id: self.active.clone(),
            title: self.title().into(),
            key: Uuid::new_v4().to_string(),
            sent: Instant::now(),
        };
        let cmd = json!({"type":"chat:delete:review","id":request.id,"request_id":request.key});
        self.deletion.phase = Phase::Reviewing(request);
        Some(cmd)
    }

    pub(crate) fn check_delete(&mut self, clear: bool, now: Instant) {
        self.deletion.expire(now);
        if let Phase::Ready(req, proof) = &self.deletion.phase
            && (!clear || !self.can_review_delete() || !self.reconciled(req, proof))
        {
            self.deletion.fail(Failure::Busy);
        }
    }

    pub(crate) fn confirm_delete(&mut self, clear: bool, now: Instant) -> Option<Value> {
        self.check_delete(clear, now);
        self.deletion.review()?;
        let Phase::Ready(mut req, proof) = std::mem::take(&mut self.deletion.phase) else {
            return None;
        };
        req.key = Uuid::new_v4().to_string();
        req.sent = now;
        let cmd = json!({"type":"chat:delete:confirm","id":req.id,"request_id":req.key,
            "review_id":proof.token,"approved":true});
        self.deletion.phase = Phase::Confirming(req, proof);
        Some(cmd)
    }

    pub(crate) fn delete_result(&mut self, msg: &Value, now: Instant) -> Option<Vec<String>> {
        self.deletion.expire(now);
        let (request, action) = match &self.deletion.phase {
            Phase::Reviewing(req) => (req, "review"),
            Phase::Confirming(req, _) => (req, "confirm"),
            _ => return None,
        };
        if !request.matches(msg, action) || self.epoch != request.epoch {
            return None;
        }
        let fields = msg.as_object()?.len();
        if msg["ok"] == false && fields == 6 {
            match msg["reason_code"].as_str() {
                Some("unconfirmed") => self.deletion.fail(Failure::Unknown),
                Some("busy") => self.deletion.fail(Failure::Busy),
                Some("stale" | "unavailable") => self.deletion.fail(Failure::Stale),
                _ => self.deletion.interrupt(),
            }
            return None;
        }
        let Some(proof) = Review::read(msg, request).filter(|_| msg["ok"] == true) else {
            self.deletion.interrupt();
            return None;
        };
        if self.active != request.id || !self.session_delete_review || self.switching.is_some() {
            self.deletion.interrupt();
            return None;
        }
        match &self.deletion.phase {
            Phase::Reviewing(req)
                if fields == 10 && msg["expires_in_ms"].as_u64() == Some(30000) =>
            {
                if !self.can_review_delete() || !self.reconciled(req, &proof) {
                    self.deletion.fail(Failure::Busy);
                    return None;
                }
                let Phase::Reviewing(req) = std::mem::take(&mut self.deletion.phase) else {
                    return None;
                };
                self.deletion.phase = Phase::Ready(req, proof);
                None
            }
            Phase::Confirming(_, expected)
                if fields == 11
                    && *expected == proof
                    && msg["cleanup_pending"].is_boolean()
                    && msg["next_id"].as_str().is_some_and(|next| {
                        valid_id(next) && !proof.affected.iter().any(|id| id == next)
                    }) =>
            {
                self.retire_deleted(&proof.affected);
                self.deletion.phase = Phase::Opening {
                    next: msg["next_id"].as_str()?.into(),
                    affected: proof.affected.clone(),
                    listed: false,
                    cleanup: msg["cleanup_pending"] == true,
                    since: now,
                };
                Some(proof.affected)
            }
            _ => {
                self.deletion.interrupt();
                None
            }
        }
    }

    pub(crate) fn accept_delete_navigation(&mut self, msg: &Value, kind: &str) -> bool {
        if !matches!(kind, "chat:sessions" | "chat:session") {
            return true;
        }
        self.deletion.expire(Instant::now());
        if self.deletion.warning == Some(Failure::Navigation)
            && !matches!(self.deletion.phase, Phase::Refreshing(_))
        {
            return false;
        }
        match &mut self.deletion.phase {
            Phase::Opening {
                next,
                affected,
                listed,
                cleanup,
                ..
            } => {
                if !*listed
                    && kind == "chat:sessions"
                    && msg["active_id"] == *next
                    && valid_list(msg, affected)
                {
                    *listed = true;
                    return true;
                }
                if *listed
                    && kind == "chat:session"
                    && msg.get("navigation").is_none()
                    && self.active == *next
                    && msg["session"]["id"] == *next
                    && msg["session"]["messages"].is_array()
                {
                    self.notice = if *cleanup {
                        "Chat deleted. Related activity is still being cleaned up."
                    } else {
                        "Chat deleted."
                    }
                    .into();
                    self.deletion.phase = Phase::Idle;
                    return true;
                }
                self.deletion.fail(Failure::Navigation);
                false
            }
            Phase::Refreshing(_) => {
                if kind != "chat:sessions" {
                    return false;
                }
                if valid_list(msg, &[]) {
                    self.deletion = Deletion::default();
                    self.library.edit = None;
                    true
                } else {
                    self.deletion.interrupt();
                    false
                }
            }
            Phase::Confirming(..) => {
                self.deletion.interrupt();
                false
            }
            Phase::Ready(..) | Phase::Reviewing(_) => {
                self.deletion.interrupt();
                true
            }
            _ => true,
        }
    }
}
