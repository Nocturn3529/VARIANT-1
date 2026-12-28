use super::*;
use crate::goals;

#[path = "turns/pinned.rs"]
mod pinned;

const CHECKING: &str = "The change wasn’t confirmed. Checking the current turn.";
const UNAVAILABLE: &str = "Turn status unavailable. Open the message queue and refresh status.";
const INTERRUPTED: &str = "Connection interrupted. Checking the queue before accepting more input.";

#[derive(Default, Debug, PartialEq, Eq, Clone, Copy)]
pub enum Pause {
    #[default]
    Running,
    Pausing,
    Paused,
}

#[derive(PartialEq, Eq)]
pub struct Item {
    pub ticket: String,
    pub text: String,
    pub state: String,
    pub follow_up: bool,
}

impl Item {
    fn parse(owner: &str, row: &Value) -> Option<Self> {
        if row["chat_id"] != owner {
            return None;
        }
        let ticket = string(&row["ticket_id"]);
        if ticket.is_empty() || ticket.len() > 96 {
            return None;
        }
        let state = string(&row["state"]);
        if !matches!(
            state.as_str(),
            "queued" | "resume_queued" | "selected" | "preparing" | "parked"
        ) {
            return None;
        }
        let follow_up = match row["delivery"].as_str()? {
            "follow_up" => true,
            "steer" => false,
            _ => return None,
        };
        Some(Self {
            ticket,
            text: row["text"].as_str()?.to_owned(),
            state,
            follow_up,
        })
    }

    pub fn removable(&self) -> bool {
        matches!(self.state.as_str(), "queued" | "resume_queued" | "parked")
    }
}

#[derive(Debug)]
pub enum Action {
    Pause,
    Resume,
    Steer,
    FollowUp,
    Remove(String),
    Continue(String),
}

struct Write {
    key: String,
    epoch: u64,
    revision: Option<u64>,
    action: Action,
    expires: Instant,
}

struct Unconfirmed {
    ticket: String,
    text: String,
    run: String,
    admission: String,
}

impl Unconfirmed {
    fn matches(&self, msg: &Value) -> bool {
        msg["ticket_id"] == self.ticket
            && msg.get("request_id").is_none_or(|id| id == &self.ticket)
            && msg.get("run_id").is_none_or(|id| id == &self.run)
            && msg
                .get("admission_id")
                .is_none_or(|id| id == &self.admission)
    }
}

struct Read {
    key: String,
    ticket: String,
    run: String,
    admission: String,
    expires: Instant,
}

impl Read {
    fn command(&self, owner: &str) -> Value {
        let mut cmd = json!({"type":"chat:execution:get","session_id":owner,"request_id":self.key});
        if !self.ticket.is_empty() {
            cmd["ticket_id"] = self.ticket.clone().into()
        }
        if !self.run.is_empty() {
            cmd["run_id"] = self.run.clone().into();
            cmd["admission_id"] = self.admission.clone().into();
        }
        cmd
    }
}

#[derive(Default)]
pub struct Controls {
    pub items: Vec<Item>,
    revision: Option<u64>,
    pub synced: bool,
    write: Option<Write>,
    read: Option<Read>,
    input: Option<Unconfirmed>,
    // Continue reuses a parked ticket, so never restore it as a new draft.
    resuming: Option<String>,
    check_at: Option<Instant>,
    pub pause: Pause,
    run: String,
    admission: String,
    pause_revision: u64,
    delivered: VecDeque<String>,
    pub error: &'static str,
}

impl Controls {
    pub fn watch(&mut self) {
        self.check_at = Some(Instant::now() + Duration::from_secs(8));
    }

    pub fn held(&self) -> bool {
        self.write.is_some() || self.input.is_some() || self.resuming.is_some()
    }

    pub fn ready(&self) -> bool {
        self.synced && !self.held()
    }

    pub(crate) fn queue_revision(&self) -> Option<u64> {
        self.revision
    }

    pub fn uncertain(&self) -> bool {
        self.input.is_some() && self.write.is_none() && self.read.is_none()
    }

    pub fn checking(&self) -> bool {
        self.read.is_some() || self.write.is_some()
    }

    pub fn pending_text(&self) -> Option<&str> {
        self.input.as_ref().map(|pending| pending.text.as_str())
    }

    pub fn resuming(&self) -> bool {
        self.resuming.is_some()
    }

    pub fn restore_uncertain(&mut self, draft: &mut String) {
        if self.uncertain() {
            self.recover(draft);
            self.error = "Draft restored. Check the chat for a previous delivery before sending.";
        }
    }

    pub fn waiting(&self) -> bool {
        self.write.is_some() || self.read.is_some() || self.check_at.is_some()
    }

    pub fn disconnect(&mut self) {
        if self.held() {
            self.error = INTERRUPTED
        }
        self.lose_ack();
        self.read = None;
        self.check_at = None;
        self.synced = false;
    }

    fn lose_ack(&mut self) {
        if let Some(Write {
            action: Action::Continue(ticket),
            ..
        }) = self.write.take()
        {
            self.resuming = Some(ticket);
        }
    }

    pub fn bind(&mut self, turn: Option<&PendingTurn>) {
        let run = turn.map_or("", |t| t.run.as_str());
        let admission = turn.map_or("", |t| t.admission.as_str());
        if run == self.run && admission == self.admission {
            return;
        }
        self.run = run.into();
        self.admission = admission.into();
        self.pause = Pause::Running;
        self.pause_revision = 0;
        self.delivered.clear();
        self.read = None;
        self.check_at = (self.input.is_some() || self.resuming.is_some()).then(Instant::now);
        if self
            .write
            .as_ref()
            .is_some_and(|w| matches!(w.action, Action::Pause | Action::Resume))
        {
            self.write = None;
        }
    }

    fn active(&self, msg: &Value) -> bool {
        !self.run.is_empty()
            && !self.admission.is_empty()
            && msg["run_id"] == self.run
            && msg["admission_id"] == self.admission
    }

    fn set_pause(&mut self, state: &Value, revision: &Value) {
        let Some(rev) = revision.as_u64().filter(|v| *v >= self.pause_revision) else {
            return;
        };
        let next = match state.as_str() {
            Some("running") => Pause::Running,
            Some("pausing") => Pause::Pausing,
            Some("paused") => Pause::Paused,
            _ => return,
        };
        if rev == self.pause_revision && next != self.pause {
            return;
        }
        self.pause = next;
        self.pause_revision = rev;
    }

    pub fn observe(&mut self, runtime: &Value) {
        if !self.run.is_empty()
            && runtime["active_run_id"] == self.run
            && runtime["active_admission_id"] == self.admission
        {
            self.set_pause(&runtime["pause_state"], &runtime["pause_revision"]);
        }
    }

    fn snapshot(&mut self, owner: &str, row: &Value) -> bool {
        if row["session_id"] != owner
            || row.get("chat_id").is_some_and(|id| id != owner)
            || row["schema"] != "variant1.input-queue.v1"
        {
            return false;
        }
        let Some(rev) = row["revision"].as_u64() else {
            return false;
        };
        if self.revision.is_some_and(|v| v > rev) {
            return false;
        }
        let Some(rows) = row["items"].as_array() else {
            return false;
        };
        let mut ids = std::collections::HashSet::new();
        let mut items = Vec::with_capacity(rows.len());
        for value in rows {
            let Some(item) = Item::parse(owner, value) else {
                return false;
            };
            if !ids.insert(item.ticket.clone()) {
                return false;
            }
            items.push(item);
        }
        if self.revision == Some(rev) && items != self.items {
            return false;
        }
        self.items = items;
        self.revision = Some(rev);
        self.synced = true;
        if self.input.as_ref().is_some_and(|i| ids.contains(&i.ticket)) {
            self.confirm_input();
        }
        true
    }

    fn confirm_input(&mut self) {
        self.input = None;
        if self
            .write
            .as_ref()
            .is_some_and(|w| matches!(w.action, Action::FollowUp | Action::Steer))
        {
            self.write = None;
        }
        self.error = "";
    }

    fn recover(&mut self, draft: &mut String) {
        if let Some(input) = self.input.take() {
            if draft.is_empty() {
                *draft = input.text
            } else if *draft != input.text {
                draft.insert_str(0, &format!("{}\n\n", input.text));
            }
        }
        self.write = None;
        self.error = "The instruction wasn’t accepted. Its text is back in the composer.";
    }

    fn query(&mut self, owner: &str, turn: Option<&PendingTurn>, now: Instant) -> Value {
        let ticket = self
            .input
            .as_ref()
            .map(|p| p.ticket.clone())
            .or_else(|| self.resuming.clone())
            .or_else(|| turn.map(|p| p.ticket.clone()))
            .unwrap_or_default();
        let read = Read {
            key: nonce(),
            ticket,
            run: self.run.clone(),
            admission: self.admission.clone(),
            expires: now + Duration::from_secs(8),
        };
        let cmd = read.command(owner);
        self.read = Some(read);
        self.check_at = None;
        cmd
    }

    pub fn refresh(
        &mut self,
        owner: &str,
        turn: Option<&PendingTurn>,
        now: Instant,
    ) -> Option<Value> {
        self.bind(turn);
        if self.read.is_some() || self.write.is_some() {
            return None;
        }
        Some(self.query(owner, turn, now))
    }

    pub fn tick(&mut self, owner: &str, turn: Option<&PendingTurn>, now: Instant) -> Option<Value> {
        if self.write.as_ref().is_some_and(|w| now >= w.expires) {
            self.lose_ack();
            self.synced = false;
            self.error = CHECKING;
            return Some(self.query(owner, turn, now));
        }
        if self.read.as_ref().is_some_and(|r| now >= r.expires) {
            self.read = None;
            self.synced = false;
            self.error = UNAVAILABLE;
        }
        if self.check_at.is_some_and(|t| t <= now) {
            return self.refresh(owner, turn, now);
        }
        None
    }

    pub fn failed(&mut self, cmd: &Value, draft: &mut String) -> bool {
        if self
            .write
            .as_ref()
            .is_some_and(|w| cmd["request_id"] == w.key)
        {
            if self.input.is_some() {
                self.recover(draft)
            } else {
                self.write = None;
                self.error = "The change wasn’t sent. Try again."
            }
            return true;
        }
        if self
            .read
            .as_ref()
            .is_some_and(|r| cmd["request_id"] == r.key)
        {
            self.read = None;
            self.synced = false;
            self.error = UNAVAILABLE;
            return true;
        }
        false
    }
}

impl Deck {
    pub fn bind_origin(&mut self, origin: &str) {
        self.origin = if !origin.is_empty()
            && origin.len() <= 59
            && origin
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        {
            origin.into()
        } else {
            String::new()
        };
    }

    pub fn supports_turn_controls(&self) -> bool {
        !self.origin.is_empty()
    }

    pub fn ticket(&self) -> String {
        if self.supports_turn_controls() {
            format!("{}.{}", self.origin, nonce())
        } else {
            nonce()
        }
    }

    pub fn goal_action(&mut self, action: goals::Action) -> Option<Value> {
        if !self.ready() || !self.supports_turn_controls() || self.questions.pending(&self.active) {
            return None;
        }
        let chat = self.chats.get_mut(&self.active)?;
        let idle =
            chat.pending.is_none() && chat.controls.items.is_empty() && chat.controls.ready();
        chat.goals
            .command(&self.active, action, idle, Instant::now())
    }

    pub(super) fn submit_goal_draft(&mut self) -> Option<Value> {
        let supported = self.supports_turn_controls();
        let chat = self.chats.get_mut(&self.active)?;
        let action = if !supported {
            Err("This connection doesn’t support goals. Your draft is still here.")
        } else if chat.pending.is_some()
            || !chat.controls.ready()
            || !chat.controls.items.is_empty()
        {
            Err("Finish this turn and empty the queue before starting a goal.")
        } else if !chat.files.is_empty() || !chat.mentions.is_empty() {
            Err(
                "Send attachments and mentions in a separate message. Your goal draft is still here.",
            )
        } else {
            chat.goals.compose(&chat.draft)
        };
        match action {
            Ok(action) => {
                chat.notice.clear();
                action.and_then(|a| self.goal_action(a))
            }
            Err(reason) => {
                chat.notice = reason.into();
                None
            }
        }
    }

    pub fn turn_action(&mut self, action: Action) -> Option<Value> {
        if !self.ready() || !self.supports_turn_controls() || self.questions.pending(&self.active) {
            return None;
        }
        let key = self.ticket();
        let chat = self.chats.get_mut(&self.active)?;
        let state = &mut chat.controls;
        if !state.ready() || chat.goals.writing() {
            return None;
        }
        let mut cmd = json!({"session_id":self.active,"request_id":key});
        match &action {
            Action::Remove(ticket) | Action::Continue(ticket) => {
                let row = state.items.iter().find(|i| &i.ticket == ticket)?;
                if matches!(action, Action::Remove(_)) && row.removable() {
                    cmd["type"] = "chat:queue:remove".into();
                } else if matches!(action, Action::Continue(_))
                    && row.state == "parked"
                    && chat.pending.is_none()
                {
                    cmd["type"] = "chat:queue:continue".into();
                } else {
                    return None;
                }
                cmd["ticket_id"] = ticket.clone().into();
                cmd["expected_revision"] = state.revision?.into();
            }
            _ => {
                let turn = chat.pending.as_ref()?;
                if turn.stopping
                    || turn.run.is_empty()
                    || turn.admission.is_empty()
                    || chat.ended.contains(&turn.run)
                {
                    return None;
                }
                cmd["run_id"] = turn.run.clone().into();
                cmd["admission_id"] = turn.admission.clone().into();
                match action {
                    Action::Pause if state.pause == Pause::Running => {
                        cmd["type"] = "chat:pause".into()
                    }
                    Action::Resume if state.pause != Pause::Running => {
                        cmd["type"] = "chat:resume".into()
                    }
                    Action::Steer | Action::FollowUp => {
                        if goals::shortcut(&chat.draft).is_some() {
                            chat.notice = "Finish this turn before starting a goal.".into();
                            return None;
                        }
                        if !chat.files.is_empty()
                            || !chat.mentions.is_empty()
                            || chat.draft.trim().is_empty()
                        {
                            return None;
                        }
                        if chat.draft.len() > 8 * 1024 * 1024 {
                            chat.notice = "Shorten this instruction before sending.".into();
                            return None;
                        }
                        let text = std::mem::take(&mut chat.draft);
                        cmd["type"] = "chat".into();
                        cmd["ticket_id"] = key.clone().into();
                        cmd["client_id"] = self.client.clone().into();
                        cmd["text"] = text.trim().into();
                        cmd["delivery"] = if matches!(action, Action::Steer) {
                            "steer"
                        } else {
                            "follow_up"
                        }
                        .into();
                        state.input = Some(Unconfirmed {
                            ticket: key.clone(),
                            text,
                            run: turn.run.clone(),
                            admission: turn.admission.clone(),
                        });
                    }
                    _ => return None,
                }
            }
        }
        state.read = None;
        state.error = "";
        state.write = Some(Write {
            key,
            epoch: self.epoch,
            revision: state.revision,
            action,
            expires: Instant::now() + Duration::from_secs(8),
        });
        Some(cmd)
    }
}

pub(crate) const LEGACY_SAVE: &str = "Choose “Review reply” then “Finish saving” if available. \
    An older profile may lack trial changes. Keep both profiles. \
    Compare history and check delivery before retrying.";
pub(crate) const LEGACY_RESUME: &str = "This task can’t resume here. \
    An older profile may lack trial changes. Keep both profiles. \
    Compare history and check delivery before retrying. Use a new message for new work.";

fn queue_rejection(
    action: &Action,
    error: &Value,
    budget: &mut super::budget::Budget,
) -> &'static str {
    const CHANGED: &str = "The queue changed. Review it before trying again.";
    if !matches!(action, Action::Continue(_)) {
        return CHANGED;
    }
    if let Some(notice) = budget.refused(error) {
        return notice;
    }
    match error.as_str() {
        Some("catalog_update_required") => {
            "Continue was blocked. Use Review tools → Update catalog, then choose Continue again."
        }
        Some("catalog_repair_required") => {
            "Continue was blocked. Use Review tools → Repair catalog, then choose Continue again."
        }
        Some("transcript_commit_required") => "Finish saving the previous reply before continuing.",
        Some("legacy_transcript_commit_required") => LEGACY_SAVE,
        Some("model_selection_required") => {
            "Choose an available model for this chat before continuing."
        }
        Some("local_attachment_required") => {
            "Reconnect this chat under Settings → Models → Existing server."
        }
        Some("ticket_not_available") => {
            "Delivery is uncertain. Check chat history before sending anything again."
        }
        _ => CHANGED,
    }
}

impl Chat {
    pub fn refresh_controls(&mut self, owner: &str) -> Vec<Value> {
        let now = Instant::now();
        self.controls
            .refresh(owner, self.pending.as_ref(), now)
            .into_iter()
            .chain(self.goals.refresh(owner, now))
            .collect()
    }

    pub fn controls_waiting(&self) -> bool {
        self.controls.waiting() || self.goals.waiting()
    }

    pub fn controls_idle(&self) -> bool {
        !self.controls.held() && !self.goals.writing()
    }

    fn execution(&mut self, owner: &str, msg: &Value) -> Option<Value> {
        let state = &mut self.controls;
        let read = state.read.as_ref()?;
        if msg["request_id"] != read.key
            || read.run != state.run
            || read.admission != state.admission
            || msg.get("observed_run_id").is_some_and(|v| v != &read.run)
            || msg
                .get("observed_admission_id")
                .is_some_and(|v| v != &read.admission)
            || (!read.ticket.is_empty() && msg["ticket_id"] != read.ticket)
        {
            return None;
        }
        let read = state.read.take()?;
        if !msg["error"].is_null() || !state.snapshot(owner, &msg["queue"]) {
            if self.pending.is_some() || state.held() {
                state.watch();
            }
            if !state.synced {
                state.error = UNAVAILABLE
            }
            return None;
        }
        if msg["pause"]["session_id"] == owner && state.active(&msg["pause"]) {
            state.set_pause(&msg["pause"]["state"], &msg["pause"]["pause_revision"]);
        }
        if matches!(state.error, CHECKING | UNAVAILABLE | INTERRUPTED) {
            state.error = "";
        }
        let submission = &msg["submission"];
        let status = if !read.ticket.is_empty()
            && submission["ticket_id"] == read.ticket
            && submission.get("chat_id").is_none_or(|id| id == owner)
            && submission.get("session_id").is_none_or(|id| id == owner)
        {
            submission["status"].as_str().unwrap_or_default()
        } else {
            ""
        };
        if state
            .input
            .as_ref()
            .is_some_and(|p| p.ticket == read.ticket)
        {
            match status {
                "queued" | "admitted" | "settled" => state.confirm_input(),
                "absent" | "rejected" => state.recover(&mut self.draft),
                _ => {
                    state.watch();
                    state.error =
                        "Delivery is uncertain. Refresh the turn before sending more instructions."
                }
            }
        }
        if state.resuming.as_deref() == Some(read.ticket.as_str()) {
            let still_held = state
                .items
                .iter()
                .any(|item| item.ticket == read.ticket && item.state == "parked");
            state.resuming = None;
            if still_held {
                state.error = "The message is still on hold. Choose Continue when ready.";
            } else {
                // A start or finish can overtake a lost Continue receipt.
                // Hydrate the real transcript without resubmitting the ticket.
                return Some(json!({"type":"chat:session:get","id":owner}));
            }
        }
        let same_ticket = self
            .pending
            .as_ref()
            .is_some_and(|t| t.ticket == read.ticket && !read.ticket.is_empty());
        let settled = !read.run.is_empty()
            && msg["settlement"]["run_id"] == read.run
            && msg["settlement"]["admission_id"] == read.admission;
        if same_ticket && matches!(status, "absent" | "rejected") && read.run.is_empty() {
            self.recover("The message was not accepted. Check your draft.");
        } else if settled || (same_ticket && matches!(status, "settled" | "queued")) {
            self.pending = None;
            if !read.run.is_empty() {
                self.ended.push_front(read.run);
                self.ended.truncate(128);
            }
            state.bind(None);
            return Some(json!({"type":"chat:session:get","id":owner}));
        } else if self.pending.is_some() {
            state.check_at = Some(Instant::now() + Duration::from_secs(8));
            if read.run.is_empty()
                && same_ticket
                && status == "admitted"
                && msg["active_run_id"]
                    .as_str()
                    .is_some_and(|id| !id.is_empty())
            {
                return Some(json!({"type":"chat:session:get","id":owner}));
            }
        }
        None
    }

    fn queue_event(&mut self, owner: &str, kind: &str, msg: &Value) -> Option<Value> {
        if kind == "chat:execution" {
            return self.execution(owner, msg);
        }
        let state = &mut self.controls;
        if let Some(queue) = msg.get("queue").filter(|value| !value.is_null())
            && (queue["session_id"] != owner || queue.get("chat_id").is_some_and(|id| id != owner))
        {
            return None;
        }
        let matched = state
            .write
            .as_ref()
            .is_some_and(|w| msg["request_id"] == w.key);
        let session = || json!({"type":"chat:session:get","id":owner});
        match kind {
            "chat:pause_state" => {
                if !state.active(msg) {
                    return None;
                }
                if matched
                    && msg["accepted"].is_boolean()
                    && state
                        .write
                        .as_ref()
                        .is_some_and(|w| matches!(w.action, Action::Pause | Action::Resume))
                {
                    state.write = None;
                    if msg["accepted"] == false {
                        state.error = "The turn changed. Check its current status."
                    }
                }
                state.set_pause(&msg["state"], &msg["pause_revision"]);
            }
            "chat:queue_snapshot" => {
                state.snapshot(owner, msg);
            }
            "chat:queue_result" => {
                let action = &state.write.as_ref()?.action;
                let operation = match action {
                    Action::Remove(_) => "remove",
                    Action::Continue(_) => "continue",
                    _ => return None,
                };
                if !matched || msg["operation"] != operation || !msg["accepted"].is_boolean() {
                    return None;
                }
                let write = state.write.take()?;
                let synced = state.snapshot(owner, &msg["queue"]);
                if msg["accepted"] != true {
                    state.error = queue_rejection(&write.action, &msg["error"], &mut self.budget);
                } else if let Action::Continue(ticket) = write.action
                    && self.pending.is_none()
                {
                    self.budget.invalidate();
                    self.pending = Some(PendingTurn {
                        ticket,
                        ..Default::default()
                    });
                    state.check_at = Some(Instant::now() + Duration::from_secs(5));
                }
                if !synced {
                    return state.refresh(owner, self.pending.as_ref(), Instant::now());
                }
            }
            "chat:queued" => {
                if self.pending.as_ref().is_some_and(|t| {
                    t.run.is_empty() && !t.ticket.is_empty() && msg["ticket_id"] == t.ticket
                }) {
                    self.pending = None;
                    state.snapshot(owner, &msg["queue"]);
                    return Some(session());
                }
                if !state.active(msg) {
                    return None;
                }
                if let Some(p) = &state.input
                    && msg["ticket_id"] == p.ticket
                {
                    if !p.matches(msg) {
                        return None;
                    }
                    state.confirm_input();
                }
                if !state.snapshot(owner, &msg["queue"]) {
                    return state.refresh(owner, self.pending.as_ref(), Instant::now());
                }
            }
            "chat:queue_progress" => {
                if !state.active(msg)
                    || msg["input"]["chat_id"] != owner
                    || msg["input"]["ticket_id"] != msg["id"]
                {
                    return None;
                }
                state.snapshot(owner, &msg["queue"]);
                let ticket = string(&msg["id"]);
                if msg["state"] == "delivered"
                    && !ticket.is_empty()
                    && !state.delivered.contains(&ticket)
                {
                    if state.input.as_ref().is_some_and(|p| p.ticket == ticket) {
                        state.confirm_input();
                    }
                    state.delivered.push_front(ticket);
                    state.delivered.truncate(128);
                    if let Some(turn) = self.pending.as_mut() {
                        turn.reply.clear()
                    }
                    return Some(session());
                }
            }
            "chat:queue_settled" => {
                return state.refresh(owner, self.pending.as_ref(), Instant::now());
            }
            _ => {}
        }
        None
    }
}

impl Deck {
    pub fn refresh_control_state(&mut self) -> Vec<Value> {
        if self.epoch == 0 || !self.supports_turn_controls() {
            return vec![];
        }
        self.chats
            .get_mut(&self.active)
            .map_or_else(Vec::new, |c| c.refresh_controls(&self.active))
    }

    pub(super) fn ingest_controls(
        &mut self,
        owner: &str,
        kind: &str,
        msg: &Value,
    ) -> Option<Vec<Value>> {
        if !self.supports_turn_controls() || self.epoch == 0 || owner.is_empty() {
            return None;
        }
        if msg.get("chat_id").is_some_and(|v| v != owner) {
            return Some(vec![]);
        }
        let chat = self.chats.get_mut(owner)?;
        let mut commands = Vec::new();
        match kind {
            "goal:updated" | "goal:accepted" | "goal:current" | "goal:rejected" => {
                commands.extend(chat.goals.receive(
                    owner,
                    msg,
                    Instant::now(),
                    &mut chat.budget,
                    &mut chat.draft,
                ));
            }
            "chat:queue_snapshot"
            | "chat:queue_result"
            | "chat:queue_progress"
            | "chat:queue_settled"
            | "chat:pause_state"
            | "chat:queued"
            | "chat:execution" => {
                commands.extend(chat.queue_event(owner, kind, msg));
            }
            "chat:queue_rejected" | "chat:rejected"
                if chat.controls.input.as_ref().is_some_and(|p| p.matches(msg)) =>
            {
                chat.controls.recover(&mut chat.draft);
            }
            "start" => {
                if chat.ended.iter().any(|run| msg["run_id"] == *run) {
                    return Some(vec![]);
                }
                if chat.pending.is_none() {
                    let id = string(&msg["ticket_id"]);
                    if !id.is_empty()
                        && (id.starts_with("goal-")
                            || matches!(
                                msg["source"].as_str(),
                                Some("goal" | "goal:submit" | "goal:continue")
                            ))
                        && chat
                            .goals
                            .current
                            .as_ref()
                            .is_some_and(|g| g.status == goals::Status::Active)
                        && msg["run_id"].as_str().is_some_and(|r| !r.is_empty())
                        && msg["admission_id"].as_str().is_some_and(|r| !r.is_empty())
                    {
                        chat.budget.invalidate();
                        chat.pending = Some(PendingTurn {
                            ticket: id,
                            run: string(&msg["run_id"]),
                            admission: string(&msg["admission_id"]),
                            ..Default::default()
                        });
                        chat.controls.bind(chat.pending.as_ref());
                        chat.controls.check_at = Some(Instant::now() + Duration::from_secs(8));
                        commands.push(json!({"type":"chat:session:get","id":owner}));
                    }
                } else {
                    return None;
                }
            }
            "error" => {
                if chat
                    .controls
                    .write
                    .as_ref()
                    .is_some_and(|w| msg["request_id"] == w.key)
                {
                    chat.controls.lose_ack();
                    chat.controls.synced = false;
                    chat.controls.error = CHECKING;
                    commands.extend(chat.controls.refresh(
                        owner,
                        chat.pending.as_ref(),
                        Instant::now(),
                    ));
                } else if !chat.goals.failed(msg) && !chat.controls.failed(msg, &mut chat.draft) {
                    return None;
                }
            }
            _ => return None,
        }
        Some(commands)
    }
}
