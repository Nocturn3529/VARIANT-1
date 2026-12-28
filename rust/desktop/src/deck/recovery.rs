use super::{Deck, nonce};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(15);
const LIFETIME: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Transcript,
    Settlement,
    Confirmation,
}

struct Task {
    owner: String,
    run: String,
    admission: String,
    ticket: String,
    checkpoint: String,
    updated: f64,
    phase: Phase,
}

fn identity(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|v| {
            !v.is_empty() && v.len() <= 512 && *v == v.trim() && !v.chars().any(char::is_control)
        })
        .map(str::to_owned)
}

impl Task {
    fn parse(frame: &Value, owner: &str) -> Option<Self> {
        let checkpoint = frame["checkpoint_id"].as_str()?;
        let updated = frame["updated_at"].as_f64()?;
        if frame["schema"] != "variant1.reply-recovery.v1"
            || frame["kind"] != "finish_reply"
            || frame["session_id"] != owner
            || frame["goal"] != "Finish saving the existing reply."
            || checkpoint.len() != 64
            || !checkpoint
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            || !updated.is_finite()
            || updated <= 0.
            || frame.get("chat_id").is_some_and(|id| id != owner)
            || !frame.as_object()?.keys().all(|k| {
                matches!(
                    k.as_str(),
                    "schema"
                        | "type"
                        | "kind"
                        | "session_id"
                        | "task_id"
                        | "admission_id"
                        | "ticket_id"
                        | "checkpoint_id"
                        | "updated_at"
                        | "status"
                        | "goal"
                )
            })
        {
            return None;
        }
        let phase = match frame["status"].as_str()? {
            "awaiting_transcript" => Phase::Transcript,
            "awaiting_settlement" => Phase::Settlement,
            "awaiting_confirmation" => Phase::Confirmation,
            _ => return None,
        };
        Some(Self {
            owner: owner.into(),
            run: identity(&frame["task_id"])?,
            admission: identity(&frame["admission_id"])?,
            ticket: identity(&frame["ticket_id"])?,
            checkpoint: checkpoint.into(),
            updated,
            phase,
        })
    }

    fn matches(&self, msg: &Value) -> bool {
        msg["session_id"] == self.owner
            && msg["task_id"] == self.run
            && msg["ticket_id"] == self.ticket
            && msg["admission_id"] == self.admission
            && msg["checkpoint_id"] == self.checkpoint
    }

    fn same_reply(&self, next: &Self) -> bool {
        self.owner == next.owner
            && self.run == next.run
            && self.admission == next.admission
            && self.ticket == next.ticket
            && self.phase == next.phase
            && self.updated == next.updated
    }
}

#[derive(Default)]
enum State {
    #[default]
    Idle,
    Offered(Task),
    Unconfirmed,
    Checking {
        request: String,
        client: String,
        previous: Option<Task>,
        deadline: Instant,
    },
    Review {
        task: Task,
        deadline: Instant,
    },
    Saving {
        request: String,
        client: String,
        task: Task,
        deadline: Instant,
    },
}

#[derive(Default)]
pub struct Recovery {
    pub native: bool,
    state: State,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Offered,
    Unconfirmed,
    Checking,
    Review(Phase),
    Saving,
}

impl Recovery {
    pub fn status(&self) -> Option<Status> {
        Some(match &self.state {
            State::Idle => return None,
            State::Offered(_) => Status::Offered,
            State::Unconfirmed => Status::Unconfirmed,
            State::Review { task, .. } => Status::Review(task.phase),
            State::Checking { .. } => Status::Checking,
            State::Saving { .. } => Status::Saving,
        })
    }

    pub fn confirmation_only(&self) -> bool {
        matches!(&self.state, State::Offered(task) | State::Saving {task,..} | State::Review {task,..} if task.phase == Phase::Confirmation)
    }

    pub fn waiting(&self) -> bool {
        matches!(
            self.state,
            State::Checking { .. } | State::Review { .. } | State::Saving { .. }
        )
    }

    pub(super) fn reset(&mut self) {
        self.state = State::Idle;
    }

    pub(super) fn unknown(&mut self) {
        if self.native && matches!(self.state, State::Idle) {
            self.state = State::Unconfirmed;
        }
    }

    pub(super) fn failed(&mut self, cmd: &Value) -> bool {
        if cmd["type"] != "chat:recovery:get" && !(cmd["type"] == "chat" && cmd["resume"] == true) {
            return false;
        }
        if let State::Checking { request, .. } | State::Saving { request, .. } = &self.state
            && cmd["request_id"] == *request
        {
            self.state = State::Unconfirmed;
        }
        true
    }

    fn read(&mut self, owner: &str, previous: Option<Task>, now: Instant) -> Value {
        let request = nonce();
        let client = nonce();
        let cmd = json!({"type":"chat:recovery:get","request_id":request,"client_id":client,"session_id":owner});
        self.state = State::Checking {
            request,
            client,
            previous,
            deadline: now + TIMEOUT,
        };
        cmd
    }

    pub fn cancel(&mut self) {
        if matches!(self.state, State::Review { .. })
            && let State::Review { task, .. } = std::mem::take(&mut self.state)
        {
            self.state = State::Offered(task);
        }
    }

    pub(super) fn expire(&mut self, owner: &str, now: Instant) -> Option<Value> {
        match &self.state {
            State::Checking { deadline, .. } | State::Review { deadline, .. }
                if now >= *deadline =>
            {
                self.state = State::Unconfirmed
            }
            State::Saving { deadline, .. } if now >= *deadline => {
                return Some(self.read(owner, None, now));
            }
            _ => {}
        }
        None
    }
}

impl Deck {
    pub fn can_review_reply(&self) -> bool {
        self.recovery.native
            && self.ready()
            && !self.questions.pending(&self.active)
            && self
                .current()
                .is_some_and(|chat| chat.pending.is_none() && chat.controls_idle())
    }

    pub fn review_reply(&mut self, now: Instant) -> Option<Value> {
        if !self.can_review_reply() {
            return None;
        }
        let previous = match std::mem::take(&mut self.recovery.state) {
            State::Offered(task) if task.owner == self.active => Some(task),
            State::Unconfirmed => None,
            other => {
                self.recovery.state = other;
                return None;
            }
        };
        Some(self.recovery.read(&self.active, previous, now))
    }

    pub fn finish_reply(&mut self, now: Instant) -> Option<Value> {
        if !self.can_review_reply() || !matches!(self.recovery.state, State::Review { .. }) {
            return None;
        }
        let State::Review { task, deadline } = std::mem::take(&mut self.recovery.state) else {
            return None;
        };
        if task.owner != self.active || now >= deadline {
            self.recovery.state = State::Unconfirmed;
            return None;
        }
        let request = nonce();
        let client = nonce();
        let command = json!({"type":"chat","text":"","resume":true,"confirmed":true,"session_id":task.owner,
            "request_id":request,"client_id":client,"task_id":task.run,"ticket_id":task.ticket,
            "admission_id":task.admission,"checkpoint_id":task.checkpoint});
        self.recovery.state = State::Saving {
            task,
            request,
            client,
            deadline: now + TIMEOUT,
        };
        Some(command)
    }

    pub(super) fn reply_event(&mut self, msg: &Value, now: Instant) -> Vec<Value> {
        let owner = &self.active;
        if !self.recovery.native
            || self.epoch == 0
            || self.switching.is_some()
            || owner.is_empty()
            || msg["session_id"] != *owner
            || msg.get("chat_id").is_some_and(|v| v != owner)
        {
            return vec![];
        }
        let Some(chat) = self
            .chats
            .get_mut(owner)
            .filter(|c| c.loaded && c.pending.is_none())
        else {
            return vec![];
        };
        let state = &mut self.recovery.state;
        match msg["type"].as_str() {
            Some("orphaned_task")
                if !matches!(state, State::Saving { .. } | State::Checking { .. }) =>
            {
                if let Some(task) = Task::parse(msg, owner) {
                    *state = State::Offered(task);
                }
            }
            Some("chat:recovery") => {
                let State::Checking {
                    request,
                    client,
                    previous,
                    deadline,
                } = state
                else {
                    return vec![];
                };
                if msg["request_id"] != *request || msg["client_id"] != *client {
                    return vec![];
                }
                if now >= *deadline || msg.get("error").is_some() {
                    *state = State::Unconfirmed;
                } else if msg.get("task") == Some(&Value::Null) {
                    *state = State::Idle;
                    chat.notice="No reply is waiting to be saved. Check the conversation before sending again.".into();
                    return vec![json!({"type":"chat:session:get","id":owner})];
                } else if let Some(task) = Task::parse(&msg["task"], owner) {
                    *state = if previous.as_ref().is_some_and(|old| old.same_reply(&task)) {
                        State::Review {
                            task,
                            deadline: now + LIFETIME,
                        }
                    } else {
                        State::Offered(task)
                    };
                } else {
                    *state = State::Unconfirmed;
                }
            }
            Some("chat:recovered" | "chat:rejected") => {
                let State::Saving {
                    task,
                    request,
                    client,
                    deadline,
                } = state
                else {
                    return vec![];
                };
                if msg["request_id"] != *request
                    || msg["client_id"] != *client
                    || !task.matches(msg)
                {
                    return vec![];
                }
                if now < *deadline
                    && msg["type"] == "chat:recovered"
                    && msg["settled"] == true
                    && msg.get("error").is_none()
                {
                    chat.timeline.confirmed(&task.run, &mut chat.lines);
                    chat.notice = if task.phase == Phase::Confirmation {
                        "Completion status refreshed."
                    } else {
                        "Reply saved."
                    }
                    .into();
                    *state = State::Idle;
                    return vec![
                        json!({"type":"chat:session:get","id":owner}),
                        json!({"type":"chat:sessions"}),
                    ];
                }
                chat.notice = "Checking the reply’s status again.".into();
                return vec![self.recovery.read(owner, None, now)];
            }
            _ => {}
        }
        vec![]
    }
}
#[cfg(test)]
mod tests;
