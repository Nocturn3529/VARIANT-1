pub(crate) mod calendar;
mod definition;
mod receipt;
use definition::Definition;
mod review;
pub use review::Review;

use crate::deck::{Deck, string};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use uuid::Uuid;

pub const FREQUENCIES: [(&str, &str); 5] = [
    ("daily", "Daily"),
    ("weekdays", "Weekdays"),
    ("weekly", "Weekly"),
    ("interval", "Interval"),
    ("cron", "Cron"),
];

pub const DAYS: [(&str, &str); 7] = [
    ("mon", "Monday"),
    ("tue", "Tuesday"),
    ("wed", "Wednesday"),
    ("thu", "Thursday"),
    ("fri", "Friday"),
    ("sat", "Saturday"),
    ("sun", "Sunday"),
];

fn uid() -> String {
    Uuid::new_v4().to_string()
}

fn model(route: &Value) -> String {
    let id = string(&route["model"]);
    let provider = if route["mode"] == "local" {
        "local"
    } else {
        route["provider"].as_str().unwrap_or_default()
    };
    if id.is_empty() || provider.is_empty() {
        return String::new();
    }
    let base = format!("{id} · {provider}");
    match route["reasoning_effort"].as_str().filter(|s| !s.is_empty()) {
        Some(e) => format!("{base} · {e}"),
        None => match route["reasoning_enabled"].as_bool() {
            Some(true) => format!("{base} · Reasoning on"),
            Some(false) => format!("{base} · Reasoning off"),
            None => base,
        },
    }
}

#[derive(Clone, PartialEq)]
pub struct Fields {
    pub name: String,
    pub prompt: String,
    pub frequency: String,
    pub time: String,
    pub day: String,
    pub seconds: String,
    pub cron: String,
    pub skip: bool,
}

impl Fields {
    fn read(row: &Value) -> Self {
        let tr = &row["trigger"];
        Self {
            name: string(&row["name"]),
            prompt: string(&row["prompt"]),
            frequency: string(&tr["type"]),
            time: tr["time"].as_str().unwrap_or("09:00").into(),
            day: tr["day"].as_str().unwrap_or("mon").to_ascii_lowercase(),
            seconds: match &tr["seconds"] {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                _ => "3600".into(),
            },
            cron: string(&tr["expr"]),
            skip: row["misfire_policy"] == "skip",
        }
    }
    pub fn supported(&self) -> bool {
        FREQUENCIES.iter().any(|(kind, _)| self.frequency == *kind)
    }
    fn trigger(&self) -> Result<Value, &'static str> {
        let kind = self.frequency.as_str();
        match kind {
            "interval" => {
                let seconds = self
                    .seconds
                    .trim()
                    .parse::<u64>()
                    .ok()
                    .filter(|s| *s >= 60)
                    .ok_or("Use a whole number of seconds, at least 60.")?;
                Ok(json!({"type":kind,"seconds":seconds}))
            }
            "cron" => {
                let expr = self.cron.trim();
                if expr.is_empty() || expr.len() > 1024 || !expr.is_ascii() {
                    return Err("Enter a cron expression, such as 0 9 * * 1-5.");
                }
                Ok(json!({"type":kind,"expr":expr}))
            }
            "daily" | "weekdays" | "weekly" => {
                let time = self.time.trim();
                let digits = |s: &str, max: u8| {
                    s.len() == 2
                        && s.bytes().all(|b| b.is_ascii_digit())
                        && s.parse::<u8>().is_ok_and(|n| n <= max)
                };
                if !time
                    .split_once(':')
                    .is_some_and(|(h, m)| digits(h, 23) && digits(m, 59))
                {
                    return Err("Use 24-hour time, such as 09:30 or 17:00.");
                }
                let mut result = json!({"type":kind,"time":time});
                if kind == "weekly" {
                    if !DAYS.iter().any(|(d, _)| self.day == *d) {
                        return Err("Choose a day of the week.");
                    }
                    result["day"] = json!(self.day);
                }
                Ok(result)
            }
            _ => Err("This trigger can only be viewed here."),
        }
    }
}

#[derive(Clone, PartialEq)]
pub struct Task {
    definition: Option<Definition>,
    webhook_text_editable: bool,
    pub id: String,
    pub fields: Fields,
    pub schedule: String,
    pub enabled: bool,
    pub model: String,
    pub invalid: bool,
    pub busy: bool,
    pub needs_review: bool,
    worker_snapshot: Option<[u8; 32]>,
    create_id: String,
}

impl Task {
    pub fn can_review(&self) -> bool {
        self.worker_snapshot.is_some()
    }

    pub fn can_edit_webhook(&self, deck: &Deck) -> bool {
        self.webhook_text_editable
            && self.fields.frequency == "webhook"
            && deck.recovery.native
            && self.editable(deck)
            && !self.invalid
            && !self.busy
    }

    fn parse(row: &Value) -> Option<Self> {
        let id = row["id"].as_str()?.trim();
        if id.is_empty() {
            return None;
        }
        let fields = Fields::read(row);
        Some(Self {
            definition: Definition::parse(row),
            webhook_text_editable: row["webhook_text_editable"] == true
                && row["name"].is_string()
                && row["prompt"].is_string()
                && row["enabled"].is_boolean(),
            id: id.into(),
            schedule: if fields.supported() {
                string(&row["schedule"])
            } else if fields.frequency == "webhook" {
                "Webhook".into()
            } else {
                "Other trigger".into()
            },
            fields,
            enabled: row["enabled"] == true,
            invalid: row["schedule_error"]
                .as_str()
                .is_some_and(|s| !s.is_empty()),
            model: model(&row["model_route"]),
            busy: row["runtime"]["busy"] == true,
            needs_review: row["enabled"] == false
                && row["runtime"]["worker_review_available"] == true,
            worker_snapshot: review::snapshot(row),
            create_id: string(&row["create_request_id"]),
        })
    }
}

pub struct Run {
    pub task: String,
    pub status: String,
    pub summary: String,
    pub finished: f64,
}

pub struct Editor {
    pub fields: Fields,
    pub original: Option<Task>,
    pub enable: bool,
    pub model: String,
    create_id: String,
    chat_id: String,
    route: Value,
}

impl Editor {
    fn save(&self, deck: &Deck) -> Result<Value, &'static str> {
        let f = &self.fields;
        if f.name.trim().is_empty() || f.prompt.trim().is_empty() {
            return Err("Enter a name and instructions.");
        }
        let policy = if f.skip { "skip" } else { "latest" };
        if let Some(task) = &self.original {
            let mut out = json!({"type":"automation:update","id":task.id});
            let before = &task.fields;
            if f.name != before.name {
                out["name"] = f.name.trim().into();
            }
            if f.prompt != before.prompt {
                out["prompt"] = json!(f.prompt);
            }
            if before.supported() {
                let trigger = f.trigger()?;
                if f.skip != before.skip {
                    out["misfire_policy"] = policy.into();
                }
                if before.trigger().as_ref() != Ok(&trigger) || task.invalid {
                    out["trigger"] = trigger;
                }
            } else {
                // A webhook edit is text only. Never rebuild a trigger from
                // display data, which intentionally omits the webhook secret.
                let mut allowed = before.clone();
                allowed.name.clone_from(&f.name);
                allowed.prompt.clone_from(&f.prompt);
                if !task.can_edit_webhook(deck) || &allowed != f {
                    return Err("This event trigger cannot be changed here.");
                }
            }
            if out.as_object().unwrap().len() == 2 {
                return Err("No changes to save.");
            }
            return Ok(out);
        }
        let trigger = f.trigger()?;
        if !deck.ready()
            || deck.active != self.chat_id
            || self.model.is_empty()
            || deck.current().is_none_or(|chat| chat.route != self.route)
        {
            return Err("Choose a model in the chat and reopen the form.");
        }
        Ok(
            json!({"type":"automation:add","name":f.name.trim(),"prompt":f.prompt,
            "create_request_id":self.create_id,"trigger":trigger,"enabled":self.enable,
            "misfire_policy":policy}),
        )
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Action {
    Run,
    Pause,
    Resume,
    Remove,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Self::Run => "Run now",
            Self::Pause => "Pause",
            Self::Resume => "Resume",
            Self::Remove => "Delete",
        }
    }
}

struct Pending {
    definition: Option<Definition>,
    native_run: Option<(String, u64)>,
    action: String,
    key: String,
    sent: Instant,
}

#[derive(Default)]
pub struct UtilityWindow {
    pub listed: bool,
    pub focus: bool,
}

#[derive(Default)]
pub struct Automations {
    pub receipts: Vec<receipt::Receipt>,
    // Only the in-window dialog blocks interaction with the root deck.
    pub open: bool,
    pub window: Option<UtilityWindow>,
    pub tasks: Vec<Task>,
    pub runs: Vec<Run>,
    pub latest: Option<HashMap<String, (String, f64)>>,
    pub history: bool,
    pub editor: Option<Editor>,
    pub confirm: Option<(Action, Task)>,
    pub review: Option<Review>,
    pub notice: &'static str,
    pub error: &'static str,
    pub loaded: bool,
    pending: Option<Pending>,
    refresh: bool,
}

impl Automations {
    pub fn visible(&self) -> bool {
        self.open || self.window.is_some()
    }
    pub fn detach(&mut self) {
        if self.open {
            self.open = false;
            self.window = Some(UtilityWindow::default());
        }
    }
    pub fn dock(&mut self) {
        if self.window.take().is_some() {
            self.open = true;
        }
    }
    pub fn open(&mut self) {
        if let Some(window) = &mut self.window {
            window.focus = true;
            return;
        }
        self.open = true;
        self.history = false;
        self.loaded = false;
        self.refresh = true;
        self.notice = "";
        self.error = "";
    }
    pub fn close(&mut self) {
        if self.editor.is_none() && self.confirm.is_none() {
            *self = Self {
                receipts: std::mem::take(&mut self.receipts),
                ..Default::default()
            };
        }
    }
    pub fn cancel(&mut self) {
        if self.review.take().is_some() {
            self.pending = None;
        }
        self.editor = None;
        self.confirm = None;
        self.error = "";
        self.notice = "";
    }
    pub fn edit(&mut self, task: Option<Task>, deck: &Deck) {
        self.cancel();
        let fields = task
            .as_ref()
            .map(|t| t.fields.clone())
            .unwrap_or_else(|| Fields::read(&json!({"trigger":{"type":"daily"}})));
        let route = deck.current().map(|c| c.route.clone()).unwrap_or_default();
        let label = task
            .as_ref()
            .map(|t| t.model.clone())
            .unwrap_or_else(|| model(&route));
        self.editor = Some(Editor {
            fields,
            original: task,
            model: label,
            route,
            enable: false,
            create_id: uid(),
            chat_id: deck.active.clone(),
        });
    }
    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }
    pub fn refresh(&mut self) {
        if self.review.is_some() {
            self.cancel();
        }
        self.error = "";
        self.notice = "";
        self.refresh = true;
    }
    fn request(&mut self, mut msg: Value) -> Value {
        let key = uid();
        msg["request_id"] = json!(key);
        self.pending = Some(Pending {
            definition: None,
            native_run: None,
            key,
            action: msg["type"]
                .as_str()
                .unwrap()
                .split_once(':')
                .unwrap()
                .1
                .into(),
            sent: Instant::now(),
        });
        msg
    }
    pub fn submit(&mut self, deck: &Deck) -> Option<Value> {
        if self.busy()
            || !self.loaded
            || self.refresh
            || deck.epoch == 0
            || !self.visible()
            || (self.confirm.is_none() && self.editor.is_none() && self.review.is_none())
        {
            return None;
        }
        self.error = "";
        self.notice = "";
        if self.review.is_some() {
            return self.confirm_worker(deck.epoch);
        }
        if !self.can_confirm(deck) {
            self.error = definition::CHANGED;
            return None;
        }
        let definition = match self.previous() {
            Some(task) if deck.recovery.native => Some(task.definition.clone()?),
            _ => None,
        };
        let cmd = if let Some(editor) = &self.editor {
            match editor.save(deck) {
                Ok(v) => v,
                Err(e) => {
                    self.error = e;
                    return None;
                }
            }
        } else {
            let (action, task) = self.confirm.as_ref()?;
            if !task.fields.supported() {
                return None;
            }
            match action {
                Action::Run if !task.busy && !task.needs_review && !self.has_receipt(&task.id) => {
                    json!({"type":"automation:run","id":task.id})
                }
                Action::Remove => json!({"type":"automation:remove","id":task.id}),
                Action::Pause if task.enabled => {
                    json!({"type":"automation:update","enabled":false,"id":task.id})
                }
                Action::Resume if !task.enabled && !task.invalid && !task.needs_review => {
                    json!({"type":"automation:update","enabled":true,"id":task.id})
                }
                _ => return None,
            }
        };
        let mut command = self.request(cmd);
        if command["type"] == "automation:run"
            && deck.recovery.native
            && let Some(p) = self.pending.as_mut()
        {
            p.native_run = Some((string(&command["id"]), deck.epoch));
        }
        if let Some(definition) = definition {
            definition.bind(&mut command, self.pending.as_mut()?);
        }
        Some(command)
    }
    pub fn tick(&mut self, online: bool) -> Option<Value> {
        self.check_review();
        if self
            .pending
            .as_ref()
            .is_some_and(|p| p.sent.elapsed() >= Duration::from_secs(12))
        {
            self.interrupted();
        }
        if !online || !self.visible() || self.busy() || !self.refresh {
            return None;
        }
        self.refresh = false;
        let command = if self.history {
            json!({"type":"automations:history","limit":100})
        } else {
            json!({"type":"automation:list","include_latest":true})
        };
        Some(self.request(command))
    }
    fn interrupted(&mut self) {
        if self.review.is_some() {
            self.dismiss_review("Review interrupted. Review the category again.");
            return;
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|p| p.definition.is_some() && p.action != "run")
        {
            self.retire_target();
            self.error = "Change unconfirmed. Refresh the list and check the saved schedule.";
            return;
        }
        let Some(request) = self.pending.take() else {
            return;
        };
        if self.run_interrupted(&request) {
            return;
        }
        match request.action.as_str() {
            "list" | "history" => self.error = "Could not refresh. Try again.",
            _ => {
                self.confirm = None;
                self.error = if request.action == "run" {
                    "Run unconfirmed. Check history before trying again."
                } else {
                    "Change unconfirmed. Check the saved schedule before trying again."
                };
                self.loaded = false;
                self.refresh = true;
            }
        }
    }
    pub fn offline(&mut self) {
        self.interrupted();
        if let Some(original) = self.editor.as_mut().and_then(|edit| edit.original.as_mut())
            && original.definition.take().is_some()
        {
            self.error = "Connection lost. Reopen the task before saving.";
        }
        if !self.receipts.is_empty() {
            self.error = "Lost the connection. Check Run history before starting another run.";
            self.receipts.clear();
        }
        self.confirm = None;
        self.loaded = false;
        self.refresh = true;
    }
    pub fn failed(&mut self, cmd: &Value) -> bool {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| cmd["request_id"] == p.key)
        {
            self.interrupted();
            return true;
        }
        false
    }
    pub fn receive(&mut self, msg: &Value) {
        let kind = msg["type"].as_str().unwrap_or_default();
        let key = msg["request_id"].as_str().unwrap_or_default();
        if self.handle_checked(msg, key) || self.run_response(msg, key) {
            return;
        }
        let pending = self.pending.as_ref();
        let matches = pending.is_some_and(|p| p.key == key);
        if kind == "automation:error"
            && matches
            && pending.is_some_and(|p| msg["action"] == p.action)
            && msg["error"] == "trial_profile"
        {
            self.pending = None;
            self.cancel();
            self.error = "Schedules are read-only in a trial profile.";
            return;
        }
        if kind == "automations" {
            if !self.visible() {
                return;
            }
            if key.is_empty() {
                if !self.loaded || (self.busy() && self.review.is_none()) {
                    return;
                }
            } else if !matches || pending.is_none_or(|p| p.action != "list") {
                return;
            }
            let Some(items) = msg["items"].as_array() else {
                return;
            };
            self.replace_list(items);
            self.latest = msg["latest_results"].as_object().map(|results| {
                self.tasks
                    .iter()
                    .filter_map(|task| {
                        let result = results.get(&task.id)?;
                        let finished = result["finished_at"].as_f64().filter(|time| *time > 0.)?;
                        Some((task.id.clone(), (string(&result["status"]), finished)))
                    })
                    .collect()
            });
            self.check_review();
            self.loaded = true;
            if !key.is_empty() {
                self.pending = None;
            }
            if self.editor.as_ref().is_some_and(|e| {
                e.original.is_none() && self.tasks.iter().any(|t| t.create_id == e.create_id)
            }) {
                self.cancel();
                self.notice = "Automation saved.";
            }
            return;
        }
        if self.review.is_some() {
            self.worker_reply(msg);
            return;
        }
        let Some(pending) = pending else {
            return;
        };
        if kind == "automations:history"
            && pending.action == "history"
            && (matches || key.is_empty())
        {
            let Some(rows) = msg["items"].as_array() else {
                return;
            };
            self.runs = rows
                .iter()
                .filter_map(|row| {
                    Some(Run {
                        task: row["automation_id"].as_str()?.into(),
                        status: string(&row["status"]),
                        summary: string(&row["summary"]),
                        finished: row["finished_at"].as_f64().unwrap_or_default(),
                    })
                })
                .collect();
            self.pending = None;
            return;
        }
        if !matches || msg["action"] != pending.action {
            return;
        }
        if kind == "automation:error" {
            if pending.action == "run" || msg["error"] == "automation_not_found" {
                self.confirm = None;
            }
            self.error = match msg["error"].as_str().unwrap_or_default() {
                "automation_not_found" => "This automation no longer exists.",
                "automation_create_conflict" => {
                    "This draft was saved earlier. Review it in the list."
                }
                "automation_run_unknown" => "Run unconfirmed. Check history before trying again.",
                "automation_executor_unavailable" => "The scheduler is unavailable.",
                "automation_model_route_unavailable" => "The selected model is unavailable.",
                reason if reason.to_lowercase().contains("cron") => "Check the cron expression.",
                _ => "Request failed. Check the schedule and model, then try again.",
            };
            self.pending = None;
            return;
        }
        if kind != "automation:accepted" {
            return;
        }
        let message = match pending.action.as_str() {
            "add"
                if self
                    .editor
                    .as_ref()
                    .is_some_and(|e| msg["create_request_id"] == e.create_id)
                    && msg["id"].as_str().is_some_and(|id| !id.is_empty()) =>
            {
                "Automation created."
            }
            "update" => "Changes saved.",
            "remove" => "Automation deleted.",
            "run"
                if self
                    .confirm
                    .as_ref()
                    .is_some_and(|(_, task)| msg["id"] == task.id)
                    && msg["job_id"].as_str().is_some_and(|id| !id.is_empty()) =>
            {
                "Run accepted. Check history for the result."
            }
            _ => return,
        };
        self.pending = None;
        self.cancel();
        self.notice = message;
        self.refresh = true;
    }
}

#[cfg(test)]
#[path = "automation_tests.rs"]
mod tests;
