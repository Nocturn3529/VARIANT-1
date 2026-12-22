use crate::deck::string;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub(crate) fn shortcut(text: &str) -> Option<&str> {
    let rest = text.trim_start().strip_prefix("/goal")?;
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then(|| rest.trim())
}

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub enum Status {
    Active,
    Paused,
    Blocked,
    Budget,
    Usage,
    Complete,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Self::Active => "Active",
            Self::Paused => "Paused",
            Self::Blocked => "Blocked",
            Self::Budget => "Budget reached",
            Self::Usage => "Provider limit",
            Self::Complete => "Complete",
        }
    }
}

pub struct Goal {
    id: String,
    version: u64,
    pub objective: String,
    pub status: Status,
    pub used: u64,
    pub budget: Option<u64>,
    pub reason: String,
}

impl Goal {
    fn parse(owner: &str, row: &Value) -> Option<Self> {
        let status = match row["status"].as_str()? {
            "active" => Status::Active,
            "paused" => Status::Paused,
            "blocked" => Status::Blocked,
            "budget_limited" => Status::Budget,
            "usage_limited" => Status::Usage,
            "complete" => Status::Complete,
            _ => return None,
        };
        let id = string(&row["goal_id"]);
        let version = row["version"].as_u64()?;
        let objective = string(&row["objective"]);
        if row["session_id"] != owner
            || id.is_empty()
            || version == 0
            || objective.trim().is_empty()
        {
            return None;
        }
        Some(Self {
            id,
            version,
            status,
            objective,
            used: row["tokens_used"].as_u64().unwrap_or_default(),
            budget: row["token_budget"].as_u64().filter(|b| *b > 0),
            reason: string(&row["status_reason"]).chars().take(320).collect(),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Submit,
    Replace,
    Pause,
    Resume,
    Edit,
    Clear,
}

impl Action {
    fn submits(self) -> bool {
        matches!(self, Self::Submit | Self::Replace)
    }
    fn changes_objective(self) -> bool {
        self.submits() || self == Self::Edit
    }
}

struct Request {
    key: String,
    action: Option<Action>,
    expires: Instant,
}

#[derive(Default)]
pub struct Goals {
    pub current: Option<Goal>,
    pub synced: bool,
    pub objective: String,
    pub budget: String,
    pub editor: Option<Action>,
    confirm: Option<(Action, String, u64)>,
    pending: Option<Request>,
    composer: Option<String>,
    pub error: &'static str,
}

impl Goals {
    pub fn draft_edited(&mut self) {
        self.composer = None;
    }

    pub fn compose(&mut self, draft: &str) -> Result<Option<Action>, &'static str> {
        let objective = shortcut(draft).ok_or("Enter /goal followed by an objective.")?;
        if !self.synced || self.waiting() {
            return Err("Check the current goal in Chat goal before trying again.");
        }
        if self.editor.is_some() || !self.objective.is_empty() || !self.budget.is_empty() {
            return Err("Finish your existing goal draft in Chat goal first.");
        }
        if draft.len() > 8 * 1024 * 1024 || objective.chars().count() > 32_000 {
            return Err("Enter an objective of up to 32,000 characters.");
        }
        if self.current.is_some() {
            self.begin(Action::Replace);
        }
        self.objective = objective.into();
        self.composer = Some(draft.to_owned());
        Ok((self.current.is_none() && !objective.is_empty()).then_some(Action::Submit))
    }

    pub fn waiting(&self) -> bool {
        self.pending.is_some()
    }

    pub fn writing(&self) -> bool {
        self.pending.as_ref().is_some_and(|r| r.action.is_some())
    }

    pub fn disconnect(&mut self) {
        self.composer = None;
        if self.writing() {
            self.error = "Connection lost. Check the current goal before trying again.";
        }
        self.synced = false;
        self.confirm = None;
        self.editor = None;
        self.pending = None;
    }

    fn request(&mut self, owner: &str, action: Option<Action>, now: Instant) -> Value {
        let key = Uuid::new_v4().to_string();
        self.pending = Some(Request {
            key: key.clone(),
            action,
            expires: now + Duration::from_secs(10),
        });
        json!({"type":"goal:current:get","session_id":owner,"request_id":key})
    }

    pub fn refresh(&mut self, owner: &str, now: Instant) -> Option<Value> {
        if self.waiting() {
            return None;
        }
        Some(self.request(owner, None, now))
    }

    pub fn expire(&mut self, owner: &str, now: Instant) -> Option<Value> {
        if self.pending.as_ref().is_some_and(|q| q.expires <= now) {
            let writing = self.writing();
            self.disconnect();
            self.error = "Goal status wasn’t confirmed. Check the saved goal before retrying.";
            if writing {
                return self.refresh(owner, now);
            }
        }
        None
    }

    pub fn failed(&mut self, msg: &Value) -> bool {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| msg["request_id"] == p.key)
        {
            self.disconnect();
            self.error = "Couldn’t confirm the goal. Refresh its status.";
            return true;
        }
        false
    }

    pub fn begin(&mut self, action: Action) {
        let Some(g) = &self.current else { return };
        if !self.synced
            || self.waiting()
            || (action == Action::Edit && g.status == Status::Complete)
        {
            return;
        }
        self.confirm = Some((action, g.id.clone(), g.version));
        self.composer = None;
        self.editor = Some(action);
        self.error = "";
        if action == Action::Edit {
            self.objective = g.objective.clone();
        } else {
            self.objective.clear();
            self.budget.clear();
        }
    }

    pub fn cancel_edit(&mut self) {
        self.composer = None;
        self.confirm = None;
        self.editor = None;
        self.objective.clear();
        self.budget.clear();
        self.error = "";
    }

    pub fn command(
        &mut self,
        owner: &str,
        action: Action,
        idle: bool,
        now: Instant,
    ) -> Option<Value> {
        if !self.synced || self.waiting() || (!idle && action != Action::Pause) {
            return None;
        }
        match (action, &self.current) {
            (Action::Submit, None) => {}
            (Action::Pause, Some(g)) if g.status == Status::Active => {}
            (Action::Resume, Some(g))
                if matches!(g.status, Status::Paused | Status::Blocked | Status::Usage) => {}
            (Action::Edit, Some(g)) if g.status == Status::Complete => return None,
            (Action::Clear | Action::Edit | Action::Replace, Some(g)) => {
                if !self
                    .confirm
                    .as_ref()
                    .is_some_and(|(a, id, v)| *a == action && id == &g.id && *v == g.version)
                {
                    self.error = "This goal changed. Review it before making changes.";
                    return None;
                }
            }
            _ => return None,
        }
        let objective = self.objective.trim().to_owned();
        if action.changes_objective()
            && (objective.is_empty() || objective.chars().count() > 32_000)
        {
            self.error = "Enter an objective of up to 32,000 characters.";
            return None;
        }
        let mut budget = None;
        if action.submits() && !self.budget.trim().is_empty() {
            budget = self.budget.trim().parse::<i64>().ok().filter(|n| *n > 0);
            if budget.is_none() {
                self.error = "Enter a positive whole number for the token budget.";
                return None;
            }
        }
        self.error = "";
        let mut cmd = self.request(owner, Some(action), now);
        if action.submits() {
            cmd["type"] = "goal:submit".into();
            if let Some(n) = budget {
                cmd["token_budget"] = n.into()
            }
            if let Some(g) = &self.current {
                cmd["expected_goal_id"] = g.id.clone().into();
                cmd["replace"] = true.into();
            }
        } else {
            let g = self.current.as_ref()?;
            cmd["type"] = "goal:control".into();
            cmd["action"] = match action {
                Action::Edit => "edit",
                Action::Pause => "pause",
                Action::Resume => "resume",
                Action::Clear => "clear",
                _ => return None,
            }
            .into();
            cmd["goal_id"] = g.id.clone().into();
            cmd["expected_version"] = g.version.into();
        }
        if action.changes_objective() {
            cmd["objective"] = objective.into()
        }
        Some(cmd)
    }

    fn install(&mut self, next: Option<Goal>) -> bool {
        if let (Some(old), Some(new)) = (&self.current, &next)
            && old.id == new.id
            && old.version > new.version
        {
            return false;
        }
        if self.confirm.as_ref().is_some_and(|(_, id, version)| {
            next.as_ref()
                .is_none_or(|g| &g.id != id || *version != g.version)
        }) {
            self.confirm = None;
            self.editor = None;
            self.composer = None;
        }
        self.current = next;
        true
    }

    pub(crate) fn receive(
        &mut self,
        owner: &str,
        msg: &Value,
        now: Instant,
        budget: &mut crate::deck::budget::Budget,
        draft: &mut String,
    ) -> Option<Value> {
        if msg["session_id"] != owner {
            return None;
        }
        if msg["type"] == "goal:updated" {
            let new = Goal::parse(owner, &msg["goal"]);
            if let (Some(last), Some(g)) = (&self.current, &new)
                && last.id == g.id
            {
                self.install(new);
                return None;
            }
            if msg["goal"].is_null() && self.current.is_none() {
                return None;
            }
            return self.refresh(owner, now);
        }
        let request = self.pending.as_ref()?;
        if msg["request_id"] != request.key {
            return None;
        }
        let action = request.action;
        let op = match action {
            None => "current",
            Some(Action::Submit | Action::Replace) => "submit",
            Some(_) => "control",
        };
        if msg.get("operation").is_some_and(|actual| actual != op) {
            return None;
        }
        if msg["type"] == "goal:rejected" {
            self.pending = None;
            if matches!(
                action,
                Some(Action::Submit | Action::Replace | Action::Edit | Action::Resume)
            ) && let Some(notice) = budget.refused(&msg["reason_code"])
            {
                self.error = notice;
                return None;
            }
            self.synced = false;
            self.error = if action.is_some() {
                "Goal change was rejected. Check the latest status."
            } else {
                "Goal status is unavailable."
            };
            return action.and_then(|_| self.refresh(owner, now));
        }
        let kind = if action.is_some() {
            "goal:accepted"
        } else {
            "goal:current"
        };
        if msg["type"] != kind {
            return None;
        }
        let row = msg.get("result")?.get("goal")?;
        let submitted = action.is_some_and(Action::submits) && self.composer.is_some();
        if submitted
            && (row["objective"] != self.objective.trim()
                || row.get("request_id").is_some_and(|id| id != &request.key))
        {
            return None;
        }
        let goal = if row.is_null() {
            None
        } else {
            Some(Goal::parse(owner, row)?)
        };
        if let Some(action) = action {
            match (action, &goal) {
                (Action::Clear, None) => {}
                (Action::Submit | Action::Replace, Some(_)) => {}
                (Action::Pause | Action::Resume | Action::Edit, Some(next))
                    if self.current.as_ref().is_some_and(|g| g.id == next.id) => {}
                _ => return None,
            }
        }
        self.pending = None;
        let clear_draft = submitted && self.composer.as_ref() == Some(draft);
        if !self.install(goal) {
            if action.is_some() {
                return self.refresh(owner, now);
            }
            return None;
        }
        self.synced = true;
        if action.is_some() {
            if clear_draft {
                draft.clear();
            }
            self.cancel_edit();
        }
        None
    }
}
