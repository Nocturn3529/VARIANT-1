use crate::library::project::Binding;
use crate::models::{Change, Choice, ModelKey, Pick, catalog};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};
use uuid::Uuid;

pub mod attachments;
pub(crate) mod budget;
pub(crate) mod children;
pub(crate) mod evidence;
pub(crate) mod history;
pub(crate) mod mentions;
pub(crate) mod notebook;
pub(crate) mod provider_recovery;
pub mod recovery;
mod summaries;
pub(crate) mod transcript;
use summaries::PublicSummary;
pub(crate) use summaries::ReasoningSource;

#[path = "turns.rs"]
pub mod turns;

pub fn string(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}
fn list(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}
fn nonce() -> String {
    Uuid::new_v4().to_string()
}

#[derive(Default, Clone)]
pub struct Summary {
    pub(crate) binding: Binding,
    pub(crate) updated_seconds: Option<u64>,
    pub(crate) project_revision: Option<i64>,
    pub id: String,
    pub title: String,
    pub project: String,
    pub pinned: bool,
    pub archived: bool,
    pub root: String,
}
#[derive(Default, Clone)]
pub struct Line {
    pub(crate) meta: transcript::Metadata,
    #[cfg(target_os = "macos")]
    pub(crate) speech_node: Option<String>,
    pub(crate) omitted: bool,
    pub chips: Vec<attachments::Chip>,
    pub user: bool,
    pub text: String,
    pub steps: Vec<Step>,
}

impl Line {
    fn history(row: &Value, route: &Value) -> Self {
        if row["content_omitted"] == true {
            return Self {
                omitted: true,
                user: row["role"] == "user",
                ..Self::default()
            };
        }
        let mut steps = Vec::new();
        if row["role"] == "assistant" {
            let supported = matches!(
                row["receipt"]["route"]
                    .as_str()
                    .or_else(|| route["mode"].as_str()),
                Some("cloud" | "local")
            );
            for step in list(&row["steps"]) {
                if step["kind"] == "tool" {
                    record_step(&mut steps, step);
                } else if supported {
                    PublicSummary::restore(&mut steps, step);
                }
            }
            if supported {
                for summary in list(&row["provider_summaries"]) {
                    PublicSummary::restore(&mut steps, summary);
                }
            }
        }
        Line {
            meta: transcript::Metadata::saved(row),
            #[cfg(target_os = "macos")]
            speech_node: crate::voice::reply::saved_node(row),
            omitted: false,
            chips: attachments::history(row),
            user: row["role"] == "user",
            text: string(&row["text"]),
            steps,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Running,
    Completed,
    Skipped,
    Cancelled,
    Failed,
    Unknown,
}

#[derive(Clone, Debug)]
pub enum Step {
    Tool(ToolStep),
    Summary(PublicSummary),
}

#[cfg(any(test, feature = "smoke"))]
impl Step {
    pub fn expect_tool(&self) -> &ToolStep {
        match self {
            Self::Tool(tool) => tool,
            Self::Summary(_) => panic!("Expected a tool call"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ToolStep {
    pub id: String,
    pub name: String,
    pub outcome: Outcome,
    pub duration: Option<u64>,
    pub preview: String,
}

fn record_step(steps: &mut Vec<Step>, item: &Value) {
    let Some(id) = ["call_id", "callId", "execution_id"]
        .iter()
        .find_map(|key| item[*key].as_str().filter(|value| !value.is_empty()))
    else {
        return;
    };
    let outcome = match item["status"].as_str().unwrap_or("") {
        _ if item["event"] == "tool:start" => Outcome::Running,
        "ok" | "done" | "completed" | "success" => Outcome::Completed,
        "skipped" => Outcome::Skipped,
        "cancelled" | "canceled" | "interrupted" => Outcome::Cancelled,
        "running" => Outcome::Running,
        "failed" | "error" | "timeout" | "timed_out" => Outcome::Failed,
        _ => Outcome::Unknown,
    };
    let duration = item["duration_ms"].as_u64();
    let preview = item["result_preview"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .chars()
        .take(800)
        .collect::<String>();
    if let Some(step) = steps.iter_mut().find_map(|entry| match entry {
        Step::Tool(s) if s.id == id => Some(s),
        _ => None,
    }) {
        step.duration = duration.or(step.duration);
        if !preview.is_empty() {
            step.preview = preview;
        }
        if step.outcome == Outcome::Running || step.outcome == Outcome::Unknown {
            step.outcome = outcome;
        }
        return;
    }
    let name = if item["tool"] == "ipython" {
        "Python".into()
    } else {
        item["title"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| item["label"].as_str())
            .or_else(|| item["tool"].as_str())
            .unwrap_or("Tool")
            .chars()
            .filter(|c| !c.is_control())
            .take(80)
            .collect()
    };
    steps.push(Step::Tool(ToolStep {
        id: id.to_owned(),
        name,
        outcome,
        duration,
        preview,
    }));
}

#[derive(Default)]
pub struct PendingTurn {
    pub chips: Vec<attachments::Chip>,
    pub(crate) files: attachments::Files,
    pub(crate) mentions: mentions::Draft,
    pub(crate) annotated: Option<String>,
    pub text: String,
    pub ticket: String,
    pub run: String,
    pub admission: String,
    pub reply: String,
    pub steps: Vec<Step>,
    pub stopping: bool,
}

impl PendingTurn {
    pub fn display_text(&self) -> &str {
        if let Some(display) = &self.annotated {
            return display;
        }
        let mut tokens = self.text.split_whitespace();
        let command = tokens.next().unwrap_or_default();
        if command.eq_ignore_ascii_case("/remember") {
            "/remember"
        } else if command.eq_ignore_ascii_case("/system-status") && tokens.next().is_some() {
            "/system-status [arguments omitted]"
        } else {
            &self.text
        }
    }

    fn accepts(&self, msg: &Value) -> bool {
        (self.ticket.is_empty()
            || msg["ticket_id"]
                .as_str()
                .is_none_or(|id| id.is_empty() || id == self.ticket))
            && (self.run.is_empty() || msg["run_id"].as_str().is_none_or(|id| id == self.run))
            && (self.admission.is_empty()
                || msg["admission_id"]
                    .as_str()
                    .is_none_or(|id| id == self.admission))
    }
}

#[derive(Default)]
struct FinishedTurn {
    run: String,
    admission: String,
    ticket: String,
}

impl FinishedTurn {
    fn matches(&self, msg: &Value) -> bool {
        msg["run_id"] == self.run
            && msg.get("admission_id").is_none_or(|v| v == &self.admission)
            && (self.ticket.is_empty() || msg.get("ticket_id").is_none_or(|v| v == &self.ticket))
    }
}

pub fn settlement_unknown(msg: &Value) -> bool {
    msg["type"] == "activity"
        && msg["event"] == "run:settlement_unknown"
        && msg["status"] == "unknown"
        && msg.get("durable").is_none_or(|v| v == false)
        && msg.get("settled").is_none_or(|v| v == false)
        && msg.get("chat_id").is_none_or(|v| v == &msg["session_id"])
        && ["session_id", "run_id", "admission_id"]
            .iter()
            .all(|key| msg[*key].as_str().is_some_and(|s| !s.is_empty()))
        && msg
            .get("ticket_id")
            .is_none_or(|v| v.as_str().is_some_and(|s| !s.is_empty()))
}

#[derive(Default)]
pub struct Chat {
    timeline: transcript::Timeline,
    pub(crate) rejected: attachments::HeldDrafts,
    pub(crate) binding: Binding,
    pub inline_attachments: bool,
    pub(crate) draft_mentions: bool,
    pub(crate) mentions: mentions::Draft,
    pub files: attachments::Files,
    pub lines: Vec<Line>,
    pub pending: Option<PendingTurn>,
    pub draft: String,
    pub route: Value,
    pub usage: crate::context::Usage,
    pub(crate) budget: budget::Budget,
    pub notice: String,
    pub mutation: crate::mutation::Mutation,
    pub controls: turns::Controls,
    pub goals: crate::goals::Goals,
    pub generation: Option<u64>,
    pub loaded: bool,
    pub history_unavailable: bool,
    completed: FinishedTurn,
    ended: VecDeque<String>,
}

impl Chat {
    pub fn active_turn(&self, run: &str, admission: &str) -> bool {
        self.pending.as_ref().is_some_and(|t| {
            !t.stopping && t.run == run && t.admission == admission && !self.ended.contains(&t.run)
        })
    }

    fn set_route(&mut self, route: &Value) -> bool {
        let changed = ["provider", "mode", "model"].iter().any(|key| {
            let before = self.route[*key].as_str();
            let after = route[*key].as_str();
            before != after && (*key != "mode" || (before.is_some() && after.is_some()))
        });
        if changed {
            self.usage = Default::default();
        }
        self.route = route.clone();
        changed
    }
    fn runtime(&mut self, owner: &str, snapshot: &Value, key: Option<&str>) {
        if snapshot.get("chat_id").is_some_and(|id| id != owner)
            || snapshot["active_run_id"]
                .as_str()
                .is_some_and(|id| self.ended.iter().any(|run| run == id))
        {
            return;
        }
        self.mutation.observe(owner, snapshot, key);
        self.controls.observe(snapshot);
        if key.is_none() {
            self.generation = snapshot["kernel"]["generation"]
                .as_u64()
                .or_else(|| snapshot["kernel_generation"].as_u64())
                .filter(|n| *n > 0);
        }
    }

    pub fn model_label(&self) -> String {
        let model = string(&self.route["model"]);
        if model.is_empty() {
            return "Choose model".into();
        }
        let label = model.rsplit('/').next().unwrap_or(&model);
        match self.route["reasoning_effort"].as_str() {
            Some(e) if !e.is_empty() => format!("{label} · {e}"),
            _ => match self.route["reasoning_enabled"].as_bool() {
                Some(true) => format!("{label} · Reasoning on"),
                Some(false) => format!("{label} · Reasoning off"),
                None => label.into(),
            },
        }
    }

    fn unconfirmed(&mut self, msg: &Value) -> bool {
        let run = string(&msg["run_id"]);
        if self.ended.contains(&run) {
            return false;
        }
        if let Some(turn) = &self.pending {
            if turn.run != run || msg["admission_id"] != turn.admission || !turn.accepts(msg) {
                return false;
            }
            self.pending = None;
            self.controls.bind(None);
            self.mutation.after_turn(Instant::now());
        } else if !self.completed.matches(msg) {
            return false;
        }
        self.budget.invalidate();
        self.ended.push_front(run);
        self.ended.truncate(128);
        self.timeline.uncertain(msg, &mut self.lines);
        self.completed = FinishedTurn::default();
        self.notice = "This turn ended. Its saved status could not be confirmed. Check chat history before sending it again.".into();
        true
    }

    fn recover(&mut self, reason: &str) {
        if let Some(turn) = self.pending.take() {
            self.notice = reason.to_owned();
            if self.has_draft()
                && (!turn.files.is_empty()
                    || !turn.mentions.is_empty()
                    || (!turn.text.is_empty()
                        && (!self.files.is_empty() || !self.mentions.is_empty())))
            {
                self.rejected.hold(turn);
                self.notice.push_str(" Kept the two drafts separate.");
                return;
            }
            if !turn.mentions.is_empty() && self.mentions.is_empty() {
                self.mentions = turn.mentions;
                self.mentions.invalidate();
                self.notice
                    .push_str(" Remove the old mentions and choose them again before sending.");
            }
            if !turn.files.is_empty() && self.files.is_empty() && self.draft.is_empty() {
                self.files = turn.files;
            } else if !turn.chips.is_empty() {
                self.notice
                    .push_str(" Reselect the files if you need to send them again.");
            }
            if !turn.text.is_empty() {
                if self.draft.is_empty() {
                    self.draft = turn.text
                } else if self.draft != turn.text {
                    self.draft.insert_str(0, "\n\n");
                    self.draft.insert_str(0, &turn.text);
                    self.notice
                        .push_str(" Restored the message above your new draft.");
                }
            }
        }
    }

    fn unreadable(&mut self) {
        self.budget.invalidate();
        self.history_unavailable = true;
        self.loaded = false;
    }

    fn hydrate(&mut self, s: &Value) -> bool {
        if !s["messages"].is_array() {
            self.unreadable();
            return false;
        }
        let mut current = string(&s["runtime"]["active_run_id"]);
        if !current.is_empty() && (self.ended.contains(&current) || current == self.completed.run) {
            if self.loaded {
                return false;
            }
            current.clear();
        }
        let lines = list(&s["messages"])
            .filter(|row| matches!(row["role"].as_str(), Some("user" | "assistant")))
            .map(|row| {
                let mut line = Line::history(row, &s["model_route"]);
                self.timeline.annotate(&mut line);
                line
            })
            .collect();
        if let Some(turn) = self.pending.as_mut() {
            let admitted = !turn.ticket.is_empty()
                && list(&s["messages"])
                    .any(|r| r["role"] == "user" && r["ticket_id"] == turn.ticket);
            let answered = !turn.run.is_empty()
                && list(&s["messages"])
                    .any(|r| r["role"] == "assistant" && r["run_id"] == turn.run);
            if admitted {
                turn.text.clear();
                turn.chips.clear();
                turn.files = Default::default();
                turn.mentions = Default::default();
                turn.annotated = None;
            }
            let reconcile = !self.loaded || self.ended.contains(&turn.run);
            if (answered && current != turn.run)
                || (reconcile && admitted && (current.is_empty() || self.ended.contains(&turn.run)))
            {
                self.pending = None;
            } else if reconcile && !admitted && (current.is_empty() || turn.run != current) {
                self.recover(
                    "Delivery could not be confirmed. Check your draft before sending again.",
                );
            } else if !current.is_empty()
                && (turn.run == current || (turn.run.is_empty() && admitted))
            {
                turn.run = current.clone();
                turn.admission = string(&s["runtime"]["active_admission_id"]);
                if !self.loaded {
                    turn.stopping = false;
                }
            }
        }
        if !current.is_empty() && self.pending.is_none() {
            let transcript = format!("turn:{current}");
            self.pending = Some(PendingTurn {
                ticket: list(&s["messages"])
                    .find(|m| m["role"] == "user" && m["transcript_id"] == transcript)
                    .map(|m| string(&m["ticket_id"]))
                    .unwrap_or_default(),
                run: current,
                admission: string(&s["runtime"]["active_admission_id"]),
                ..Default::default()
            });
        }
        self.lines = lines;
        self.binding = Binding::read(s);
        self.loaded = true;
        self.history_unavailable = false;
        self.controls.bind(self.pending.as_ref());
        self.set_route(&s["model_route"]);
        self.runtime(&string(&s["id"]), &s["runtime"], None);
        true
    }
}

#[derive(Default)]
pub struct Deck {
    pub(crate) notebook: notebook::Notebook,
    pub(crate) evidence: evidence::Evidence,
    pub(crate) turn_changes: bool,
    pub(crate) agents: children::Inspection,
    pub(crate) suggestions: provider_recovery::Suggestions,
    pub(crate) history: history::History,
    pub recovery: recovery::Recovery,
    pub library: crate::library::Library,
    pub questions: crate::questions::Questions,
    pub sessions: Vec<Summary>,
    pub chats: HashMap<String, Chat>,
    pub active: String,
    pub catalog: Vec<Choice>,
    pub catalog_revision: u64,
    pub(crate) catalog_loaded: bool,
    pub(crate) go_listing_needed: bool,
    pub notice: String,
    pub epoch: u64,
    pub(crate) web_search_choices: bool,
    pub(crate) searxng_review: bool,
    pub(crate) usage_summary: bool,
    pub(crate) performance_summary: bool,
    pub(crate) context_export: bool,
    #[cfg(any(target_os = "windows", target_os = "linux", test))]
    pub(crate) managed_browser: crate::managed_browser::Registration,
    pub(crate) service_key_review: bool,
    pub(crate) prewarm_review: bool,
    pub(crate) plugin_review: bool,
    pub(crate) plugin_queue: bool,
    pub(crate) kernel_release_review: bool,
    pub(crate) kernel_recent: bool,
    pub(crate) kernel_cell_review: bool,
    pub(crate) session_delete_review: bool,
    pub(crate) provider_recovery_edit: bool,
    pub(crate) automation_revision: bool,
    pub(crate) messaging_live: bool,
    pub(crate) mention_owner: bool,
    pub(crate) deletion: crate::library::deletion::Deletion,
    #[cfg(target_os = "macos")]
    pub(crate) speech_sample: bool,
    #[cfg(target_os = "macos")]
    pub(crate) speech_reply: bool,
    pub(crate) release_worker: Option<(String, u64, u64)>,
    client: String,
    origin: String,
    catalog_request: Option<(String, Instant)>,
    pub switching: Option<(String, Instant)>,
    pub setting: Option<Change>,
    pub default_model: Value,
    pub automatic_default: bool,
    pub local_model: String,
    pub applied: Option<ModelKey>,
    pub workers: HashMap<String, (u64, u64)>,
    inventory_request: Option<String>,
}

impl Deck {
    pub fn current(&self) -> Option<&Chat> {
        self.chats.get(&self.active)
    }
    pub fn title(&self) -> &str {
        self.sessions
            .iter()
            .find(|s| s.id == self.active)
            .map_or("New chat", |s| &s.title)
    }
    pub fn history_error(&self) -> Option<&'static str> {
        self.current().is_some_and(|c| c.history_unavailable).then_some(
            "Couldn’t read this chat’s history. Reload it to edit or send. Your draft stays here."
        )
    }
    pub fn reload_history(&self) -> Option<Value> {
        (self.epoch > 0 && self.switching.is_none() && self.history_error().is_some())
            .then(|| json!({"type":"chat:session:get","id":self.active}))
    }
    pub fn ready(&self) -> bool {
        self.epoch > 0
            && !self.deletion.blocks_navigation()
            && self.switching.is_none()
            && self.setting.is_none()
            && self
                .current()
                .is_some_and(|c| c.loaded && !c.mutation.writing())
    }
    pub fn can_toggle_mutation(&self) -> bool {
        self.ready()
            && !self.questions.pending(&self.active)
            && self.current().is_some_and(|c| {
                c.pending.is_none() && c.controls_idle() && c.mutation.can_toggle()
            })
    }
    pub fn toggle_mutation(&mut self) -> Option<Value> {
        if !self.can_toggle_mutation() {
            return None;
        }
        self.chats
            .get_mut(&self.active)?
            .mutation
            .toggle(&self.active, Instant::now())
    }
    pub fn refresh_runtime(&mut self) -> Vec<Value> {
        if !self.ready() {
            return Vec::new();
        }
        let chat = self.chats.get_mut(&self.active).unwrap();
        let mut cmds = vec![chat.usage.refresh(&self.active)];
        cmds.extend(chat.mutation.refresh(&self.active, Instant::now()));
        cmds
    }
    pub fn online(&mut self, epoch: u64) -> Value {
        self.notebook.disconnect();
        self.turn_changes = false;
        self.evidence.clear();
        if epoch != self.epoch {
            self.deletion.interrupt();
            self.context_export = false;
            self.session_delete_review = false;
            self.provider_recovery_edit = false;
            self.automation_revision = false;
            self.messaging_live = false;
            self.mention_owner = false;
            for chat in self.chats.values_mut() {
                chat.budget = Default::default();
                chat.draft_mentions = false;
                chat.mentions.invalidate();
                chat.rejected.reviewing = false;
            }
            self.invalidate_project_choices();
        }
        #[cfg(any(target_os = "windows", target_os = "linux", test))]
        self.managed_browser.reset();
        self.release_worker = None;
        self.suggestions.clear();
        self.agents.clear();
        self.history.clear();
        self.library.reset_search();
        self.recovery.reset();
        self.epoch = epoch;
        if self.client.is_empty() {
            self.client = nonce()
        }
        json!({"type":"chat:sessions"})
    }
    fn invalidate_choices(&mut self) {
        self.catalog_request = None;
        self.catalog.clear();
        self.catalog_loaded = false;
        self.go_listing_needed = false;
        self.local_model.clear();
    }
    fn clear_catalog(&mut self) {
        self.invalidate_choices();
        self.catalog_revision = self.catalog_revision.wrapping_add(1);
        self.default_model = Value::Null;
        self.automatic_default = false;
    }
    pub(crate) fn retire_deleted(&mut self, ids: &[String]) {
        self.notebook.deleted(ids);
        self.evidence.clear();
        self.sessions.retain(|s| !ids.contains(&s.id));
        for id in ids {
            self.workers.remove(id);
            self.questions.forget(id);
            if self.chats.get(id).is_some_and(|chat| {
                chat.draft.is_empty()
                    && !chat.has_rejected()
                    && chat.files.is_empty()
                    && chat.mentions.is_empty()
                    && chat.controls_idle()
                    && chat.pending.is_none()
            }) {
                self.chats.remove(id);
            }
        }
        self.active.clear();
        self.release_worker = None;
        self.inventory_request = None;
        self.library.edit = None;
        self.library.query.clear();
        self.library.reset_search();
        self.history.clear();
        self.recovery.reset();
        self.agents.clear();
        self.suggestions.clear();
        self.clear_catalog();
    }
    pub fn offline(&mut self) {
        self.notebook.disconnect();
        self.turn_changes = false;
        self.evidence.clear();
        #[cfg(any(target_os = "windows", target_os = "linux", test))]
        self.managed_browser.reset();
        self.suggestions.clear();
        self.agents.clear();
        self.web_search_choices = false;
        self.searxng_review = false;
        self.usage_summary = false;
        self.performance_summary = false;
        self.context_export = false;
        self.service_key_review = false;
        self.prewarm_review = false;
        self.plugin_review = false;
        self.plugin_queue = false;
        self.kernel_release_review = false;
        self.kernel_recent = false;
        self.kernel_cell_review = false;
        self.session_delete_review = false;
        self.provider_recovery_edit = false;
        self.automation_revision = false;
        self.messaging_live = false;
        self.mention_owner = false;
        self.deletion.interrupt();
        #[cfg(target_os = "macos")]
        {
            self.speech_sample = false;
            self.speech_reply = false;
        }
        self.release_worker = None;
        self.history.clear();
        self.recovery.reset();
        self.library.offline();
        self.questions.offline();
        self.epoch = 0;
        self.origin.clear();
        self.switching = None;
        if self.setting.take().is_some() {
            self.notice =
                "The model change was interrupted. Check the selection after reconnecting.".into();
        }
        self.applied = None;
        for c in self.chats.values_mut() {
            c.loaded = false;
            c.inline_attachments = false;
            c.draft_mentions = false;
            c.mentions.invalidate();
            c.rejected.reviewing = false;
            if let Some(pending) = &mut c.pending {
                pending.finalize_summaries(false);
            }
            c.budget = Default::default();
            c.usage.disconnect();
            c.goals.disconnect();
            c.controls.disconnect();
            if c.mutation.writing() {
                c.notice =
                    "Mutation update interrupted. Check the saved setting after reconnecting."
                        .into();
            }
            c.mutation = Default::default();
        }
        self.clear_catalog();
        self.inventory_request = None;
        self.workers.clear();
    }
    #[cfg(feature = "smoke")]
    pub(crate) fn checking_inventory(&self) -> bool {
        self.inventory_request.is_some()
    }
    pub fn inventory(&mut self) -> Option<Value> {
        if self.epoch == 0 {
            return None;
        }
        let id = nonce();
        self.inventory_request = Some(id.clone());
        Some(json!({"type":"kernel:inventory:get","request_id":id}))
    }
    pub fn navigate(&mut self, id: Option<&str>) -> Option<Value> {
        if self.epoch == 0
            || self.deletion.blocks_navigation()
            || self.switching.is_some()
            || self.setting.is_some()
            || id == Some(self.active.as_str())
        {
            return None;
        }
        self.deletion.interrupt();
        let key = nonce();
        self.recovery.reset();
        self.suggestions.clear();
        self.release_worker = None;
        self.agents.clear();
        self.history.invalidate();
        if let Some(chat) = self.chats.get_mut(&self.active) {
            chat.budget.invalidate();
        }
        self.switching = Some((key.clone(), Instant::now()));
        Some(match id {
            Some(id) => json!({"type":"chat:session:switch","id":id,"request_id":key}),
            None => json!({"type":"chat:session:new","request_id":key}),
        })
    }
    pub fn submit(&mut self) -> Option<Value> {
        if self.recovery.status().is_some() || !self.ready() || self.questions.pending(&self.active)
        {
            return None;
        }
        let ticket = self.ticket();
        let chat = self.chats.get_mut(&self.active)?;
        if crate::goals::shortcut(&chat.draft).is_some() {
            return self.submit_goal_draft();
        }
        if chat.pending.is_some() || !chat.controls_idle() || !chat.has_input() {
            return None;
        }
        if chat.rejected.full() {
            chat.notice = "Review your held drafts before sending another message.".into();
            return None;
        }
        if chat.draft.len() > 8 * 1024 * 1024 {
            chat.notice = "Shorten this message before sending.".into();
            return None;
        }
        let mut cmd = json!({"type":"chat","session_id":self.active,"client_id":self.client,"text":chat.draft,"ticket_id":ticket,"request_id":ticket});
        let annotated = match chat.mentions.prepare(
            &mut cmd,
            self.epoch,
            self.mention_owner && self.recovery.native && chat.draft_mentions,
        ) {
            Ok(display) => display,
            Err(message) => {
                chat.notice = message.into();
                return None;
            }
        };
        let files = match chat.files.take_for_send(&mut cmd) {
            Ok(files) => files,
            Err(reason) => {
                chat.notice = reason.into();
                return None;
            }
        };
        self.history.invalidate();
        self.suggestions.clear();
        self.release_worker = None;
        chat.budget.invalidate();
        chat.pending = Some(PendingTurn {
            chips: files.items().iter().map(|f| f.chip.clone()).collect(),
            files,
            mentions: std::mem::take(&mut chat.mentions),
            annotated,
            text: std::mem::take(&mut chat.draft),
            ticket,
            ..Default::default()
        });
        chat.notice.clear();
        if !self.origin.is_empty() {
            chat.controls.watch();
        }
        Some(cmd)
    }
    pub fn cancel(&mut self) -> Option<Value> {
        if !self.ready() {
            return None;
        }
        let turn = self.chats.get_mut(&self.active)?.pending.as_mut()?;
        if turn.run.is_empty() || turn.admission.is_empty() || turn.stopping {
            return None;
        }
        turn.stopping = true;
        turn.finalize_summaries(false);
        Some(
            json!({"type":"cancel","session_id":self.active,"run_id":turn.run,"admission_id":turn.admission}),
        )
    }
    pub fn select(&mut self, index: usize, pick: Pick) -> Option<Value> {
        if !self.ready()
            || !self.catalog_loaded
            || self.current()?.pending.is_some()
            || !self.current()?.controls_idle()
        {
            return None;
        }
        let choice = self.catalog.get(index)?;
        let route = &self.current()?.route;
        // Choosing the row intentionally switches accounts. Adjusting the
        // effort on a current row may only edit the existing account.
        let edit_effort = choice.account_binding.is_some()
            && choice.key.matches(route)
            && matches!(pick, Pick::Effort(_));
        let pick = if pick == Pick::Session && choice.key.matches(route) {
            if let Some(level) = route["reasoning_effort"]
                .as_str()
                .filter(|level| choice.efforts.iter().any(|v| v == level))
            {
                Pick::Effort(level.to_owned())
            } else if let Some(on) = route["reasoning_enabled"]
                .as_bool()
                .filter(|_| choice.toggle)
            {
                Pick::Toggle(on)
            } else {
                pick
            }
        } else {
            pick
        };
        let (mut change, mut cmd) = choice.request(&self.active, pick, &self.local_model)?;
        if edit_effort {
            change.operation = "reasoning:effort:set";
            cmd = json!({"type":change.operation,"id":self.active,"scope":"session",
                "request_id":change.request,"expected_account_binding":choice.account_binding,
                "effort":cmd["reasoning_effort"]});
        }
        self.setting = Some(change);
        self.notice.clear();
        Some(cmd)
    }
    pub fn failed_send(&mut self, cmd: &Value) {
        if self.notebook.failed(cmd) {
            return;
        }
        if self.evidence.failed(cmd) {
            return;
        }
        if self.deletion.failed(cmd) {
            return;
        }
        if self.agents.failed(cmd) || self.history.failed(cmd) || self.recovery.failed(cmd) {
            return;
        }
        if let Some(c) = cmd["session_id"]
            .as_str()
            .and_then(|id| self.chats.get_mut(id))
            && (c.controls.failed(cmd, &mut c.draft) || c.goals.failed(cmd))
        {
            return;
        }
        if let Some(c) = cmd["id"].as_str().and_then(|id| self.chats.get_mut(id)) {
            c.budget.failed(cmd);
            if c.mutation.failed(cmd) {
                return;
            }
        }
        if self.library.failed(cmd) {
            return;
        }
        self.questions.failed(cmd);
        match cmd["type"].as_str() {
            Some("chat") => {
                if let Some(c) = self.chats.get_mut(&string(&cmd["session_id"]))
                    && c.pending
                        .as_ref()
                        .is_some_and(|p| cmd["ticket_id"] == p.ticket)
                {
                    c.recover("Could not send this message.")
                }
            }
            Some("chat:session:new" | "chat:session:switch") => self.switching = None,
            Some("model:options") => {
                if cmd["id"] == self.active && self.matches_catalog_request(cmd) {
                    self.catalog_request = None;
                }
                return;
            }
            Some("mode:set" | "reasoning:effort:set") => {
                if !self
                    .setting
                    .as_ref()
                    .is_some_and(|s| cmd["request_id"] == s.request)
                {
                    return;
                }
                self.setting = None;
            }
            Some("cancel") => {
                if let Some(t) = self
                    .chats
                    .get_mut(&self.active)
                    .and_then(|c| c.pending.as_mut())
                {
                    t.stopping = false
                }
            }
            _ => {}
        }
        self.notice = "The connection is busy. Please retry.".into();
    }
    pub fn expire(&mut self) -> Option<Value> {
        let now = Instant::now();
        self.deletion.expire(now);
        self.agents.expire(now);
        self.evidence.expire(now);
        if let Some(chat) = self.chats.get_mut(&self.active) {
            chat.budget.expire(now);
        }
        if self
            .catalog_request
            .as_ref()
            .is_some_and(|(_, sent)| now.duration_since(*sent) >= Duration::from_secs(15))
        {
            self.catalog_request = None;
        }
        if let Some(read) = self.recovery.expire(&self.active, now) {
            return Some(read);
        }
        for (owner, c) in &mut self.chats {
            if let Some(cmd) = c
                .controls
                .tick(owner, c.pending.as_ref(), now)
                .or_else(|| c.goals.expire(owner, now))
            {
                return Some(cmd);
            }
            if let Some(cmd) = c.mutation.expire(owner, now) {
                return Some(cmd);
            }
        }
        if let Some(refresh) = self.questions.expire() {
            return Some(refresh);
        }
        if self
            .switching
            .as_ref()
            .is_some_and(|(_, start)| start.elapsed() > Duration::from_secs(15))
        {
            self.switching = None;
            self.notice = "Chat change was not confirmed. Refreshing the list.".into();
            return Some(json!({"type":"chat:sessions"}));
        }
        if self
            .setting
            .as_ref()
            .is_some_and(|change| change.expired(now))
        {
            self.setting = None;
            self.invalidate_choices();
            self.notice = "Model change was not confirmed. Checking the saved route.".into();
            return Some(json!({"type":"chat:session:get","id":self.active}));
        }
        None
    }
    pub fn refresh_models(&mut self) -> Value {
        self.invalidate_choices();
        let id = nonce();
        self.catalog_request = Some((id.clone(), Instant::now()));
        json!({"type":"model:options","id":self.active,"request_id":id})
    }
    pub fn models_loading(&self) -> bool {
        self.catalog_request.is_some()
    }
    fn matches_catalog_request(&self, msg: &Value) -> bool {
        self.catalog_request
            .as_ref()
            .is_some_and(|(key, _)| msg["request_id"] == *key)
    }
    fn refresh(&mut self) -> Vec<Value> {
        let options = self.refresh_models();
        let chat = self.chats.entry(self.active.clone()).or_default();
        let mut requests = vec![options, chat.usage.refresh(&self.active)];
        requests.extend(self.questions.refresh(&self.active));
        requests
    }
    pub fn ingest(&mut self, msg: Value) -> Vec<Value> {
        let kind = msg["type"].as_str().unwrap_or("");
        if !self.accept_delete_navigation(&msg, kind) {
            return vec![];
        }
        let id = string(&msg["session_id"]);
        if matches!(
            kind,
            "chat:project:notebook" | "chat:search:project:results"
        ) {
            self.receive_notebook(&msg, Instant::now());
            return vec![];
        }
        if kind == "error" && self.notebook.failed(&msg) {
            return vec![];
        }
        if kind == "chat:changes" {
            self.receive_evidence(&msg, Instant::now());
            return vec![];
        }
        if kind == "error" && self.evidence.failed(&msg) {
            return vec![];
        }
        if kind == "error"
            && (id.is_empty() || id == self.active)
            && let Some(chat) = self.chats.get_mut(&self.active)
        {
            chat.budget.failed(&msg);
        }
        if matches!(kind, "model:request_manifest" | "provider-recovery:offer") {
            if self.recovery.native
                && self.epoch != 0
                && self.switching.is_none()
                && self.active == id
                && let Some(chat) = self
                    .chats
                    .get(&id)
                    .filter(|c| c.loaded && !c.history_unavailable)
            {
                self.suggestions.receive(&msg, chat.pending.as_ref());
            }
            return vec![];
        }
        if kind.starts_with("children:") {
            if self.epoch != 0 && self.switching.is_none() && id == self.active {
                self.agents.receive(&msg, self.epoch, Instant::now());
            }
            return vec![];
        }
        if matches!(kind, "orphaned_task" | "chat:recovery" | "chat:recovered")
            || (kind == "chat:rejected" && msg.get("checkpoint_id").is_some())
        {
            return self.reply_event(&msg, Instant::now());
        }
        if self.history_event(&msg, kind, &id) {
            return vec![];
        }
        if matches!(kind, "chat:appended" | "chat:queue_progress")
            && self.epoch != 0
            && self.switching.is_none()
            && id == self.active
            && msg.get("chat_id").is_none_or(|chat| chat == &id)
            && let Some(chat) = self.chats.get_mut(&id).filter(|c| c.loaded)
        {
            if kind == "chat:appended" {
                chat.bind_saved_turn(&msg);
                return vec![];
            }
            chat.observe_delivery(&msg);
        }
        if let Some(commands) = self.ingest_controls(&id, kind, &msg) {
            return commands;
        }
        match kind {
            "chat:runtime"
            | "chat:runtime:mutation:set:done"
            | "chat:runtime:mutation:set:rejected" => {
                let owner = msg["id"].as_str().filter(|s| !s.is_empty()).unwrap_or(&id);
                if self.epoch == 0
                    || owner.is_empty()
                    || (!id.is_empty() && owner != id)
                    || msg.get("chat_id").is_some_and(|v| v != owner)
                {
                    return vec![];
                }
                if let Some(chat) = self.chats.get_mut(owner) {
                    if kind == "chat:runtime" {
                        let key = msg["request_id"].as_str().filter(|s| !s.is_empty());
                        if self.recovery.native && self.active == owner && self.switching.is_none()
                        {
                            chat.budget.finish(&msg, owner, Instant::now());
                        }
                        chat.runtime(owner, &msg["runtime"], key);
                    } else {
                        return chat
                            .mutation
                            .receipt(owner, &msg, Instant::now())
                            .into_iter()
                            .collect();
                    }
                }
            }
            "error" if self.questions.list_unavailable(&msg) => {}
            "clarification:request"
            | "clarification:closed"
            | "clarification:snapshot"
            | "clarification:response:ack" => {
                return self.questions.ingest(&msg).into_iter().collect();
            }
            "work:event"
                if msg["event"]["aggregate"]["kind"] == "interaction"
                    || msg["event"]["aggregate_kind"] == "interaction" =>
            {
                return self.questions.refresh(&self.active).into_iter().collect();
            }
            "kernel:inventory:result"
                if self
                    .inventory_request
                    .as_ref()
                    .is_some_and(|key| msg["request_id"] == *key) =>
            {
                self.inventory_request = None;
                self.release_worker = crate::continuity::release_candidate(self, &msg);
                self.workers = list(&msg["items"])
                    .filter_map(|item| {
                        let owner = item["chat_id"].as_str()?;
                        let pid = item["resources"]["process"]["pid"].as_u64()?;
                        let generation = item["generation"].as_u64()?;
                        (!owner.is_empty() && pid > 1 && generation > 0)
                            .then_some((owner.into(), (pid, generation)))
                    })
                    .collect();
            }
            "chat:search:results" | "chat:project:result" => {
                if let Some(result) = self.rebind_result(&msg) {
                    return result;
                }
                let Some(refresh) = self.library.ingest(&msg) else {
                    return vec![];
                };
                self.workers.remove(string(&refresh["id"]).as_str());
                return (refresh["id"] == self.active && self.switching.is_none())
                    .then_some(refresh)
                    .into_iter()
                    .collect();
            }
            "error" if self.library.failed(&msg) => {}
            "chat:sessions" => {
                self.sessions = list(&msg["items"])
                    .filter(|s| s["id"].as_str().is_some_and(|id| !id.is_empty()))
                    .map(Summary::from_list)
                    .collect();
                self.library.reconcile(&self.sessions);
                self.notebook.reconcile(&self.sessions);
                if self.switching.is_none()
                    && (!self.sessions.iter().any(|s| s.id == self.active)
                        || !self.current().is_some_and(|c| c.loaded))
                {
                    let target = if self.sessions.iter().any(|s| s.id == self.active) {
                        self.active.clone()
                    } else {
                        string(&msg["active_id"])
                    };
                    if !target.is_empty()
                        && (target != self.active || self.history_error().is_none())
                    {
                        if self.setting.as_ref().is_some_and(|s| s.owner != target) {
                            self.setting = None;
                        }
                        if target != self.active {
                            self.suggestions.clear();
                            self.agents.clear();
                            self.clear_catalog();
                            if let Some(chat) = self.chats.get_mut(&target) {
                                chat.budget = Default::default();
                                chat.loaded = false;
                                chat.inline_attachments = false;
                                chat.draft_mentions = false;
                            }
                        }
                        self.recovery.reset();
                        self.history.clear();
                        self.active = target;
                        self.evidence.clear();
                        if self.deletion.opening() {
                            return vec![];
                        }
                        return vec![json!({"type":"chat:session:get","id":self.active})];
                    }
                }
            }
            "chat:session" => {
                let s = &msg["session"];
                let session_id = string(&s["id"]);
                if session_id.is_empty() {
                    return vec![];
                }
                if !msg["navigation"].is_null() {
                    if !self.switching.as_ref().is_some_and(|(key, _)| {
                        msg["navigation"]["request_id"] == *key
                            && msg["navigation"]["effective_id"] == session_id
                    }) {
                        return vec![];
                    }
                    self.switching = None;
                    self.recovery.reset();
                    self.agents.clear();
                    self.suggestions.clear();
                    self.active = session_id.clone();
                    self.clear_catalog();
                    self.notice.clear();
                }
                if self.active == session_id || self.chats.contains_key(&session_id) {
                    let chat = self.chats.entry(session_id.clone()).or_default();
                    chat.inline_attachments =
                        self.recovery.native && msg["inline_attachments"] == true;
                    let hydrated = chat.hydrate(s);
                    if self.recovery.native
                        && self.epoch != 0
                        && self.active == session_id
                        && self.switching.is_none()
                    {
                        if !msg["navigation"].is_null() {
                            chat.budget = Default::default();
                        }
                        if hydrated
                            && chat.pending.is_none()
                            && ["session_id", "chat_id"]
                                .iter()
                                .all(|key| msg.get(*key).is_none_or(|v| v == &session_id))
                        {
                            chat.budget.opened(&session_id, &s["runtime"]);
                        } else {
                            chat.budget.invalidate();
                        }
                    }
                    chat.draft_mentions = hydrated
                        && self.mention_owner
                        && self.active == session_id
                        && chat.inline_attachments
                        && msg["draft_mentions"] == true;
                    if !chat.draft_mentions {
                        chat.mentions.invalidate();
                    }
                    if self.active == session_id {
                        self.history.clear();
                        self.notebook.bind(s, self.epoch, hydrated);
                        self.evidence
                            .bind(s, self.epoch, self.turn_changes && hydrated);
                        if !hydrated || chat.pending.is_some() && self.suggestions.visible.is_some()
                        {
                            self.suggestions.clear();
                        }
                        if chat.history_unavailable {
                            self.agents.clear();
                            self.recovery.reset();
                            self.clear_catalog();
                            return vec![];
                        }
                        if hydrated && self.recovery.native && chat.pending.is_none() {
                            self.history.bind(
                                self.epoch,
                                &session_id,
                                &msg["history_page"],
                                &s["messages"],
                            );
                        }
                        if self.recovery.status() != Some(recovery::Status::Saving) {
                            self.recovery.reset();
                        }
                        let mut requests = self.refresh();
                        requests.extend(self.refresh_control_state());
                        return requests;
                    }
                }
            }
            "chat:new:result" | "chat:switch:result" if msg["status"] == "rejected" => {
                if self
                    .switching
                    .as_ref()
                    .is_some_and(|(key, _)| msg["request_id"] == *key)
                {
                    self.notice = if kind == "chat:switch:result"
                        && msg["error"] == "session_unavailable"
                    {
                        "Couldn’t open the selected chat. Your current chat is still open.".into()
                    } else {
                        string(&msg["error"])
                    };
                    self.switching = None;
                }
            }
            "error"
                if (id.is_empty() || id == self.active) && self.matches_catalog_request(&msg) =>
            {
                self.catalog_request = None;
            }
            "model:options" | "model:options:error"
                if id == self.active && self.matches_catalog_request(&msg) =>
            {
                self.catalog_request = None;
                if kind == "model:options"
                    && msg["providers"].is_array()
                    && msg
                        .get("current")
                        .is_some_and(|route| route.is_object() || route.is_null())
                {
                    self.catalog = catalog(&msg);
                    self.go_listing_needed = msg["go_listing_needed"] == true
                        && !self.catalog.iter().any(|m| {
                            m.key.provider == "opencode-go" && m.disabled_reason.is_none()
                        });
                    self.catalog_loaded = true;
                    self.catalog_revision = self.catalog_revision.wrapping_add(1);
                    self.default_model = msg["default"].clone();
                    self.automatic_default = msg["default_source"] == "fallback";
                    self.local_model = string(&msg["local_model"]);
                    let chat = self.chats.entry(id.clone()).or_default();
                    if chat.set_route(&msg["current"]) {
                        return vec![chat.usage.refresh(&id)];
                    }
                }
            }
            "session:settings:ack" | "mode:ack"
                if self.setting.as_ref().is_some_and(|change| {
                    change.owner == self.active
                        && msg["request_id"] == change.request
                        && if change.future {
                            kind == "mode:ack"
                        } else {
                            kind == "session:settings:ack"
                                && change.owner == id
                                && msg["operation"] == change.operation
                        }
                }) =>
            {
                let change = self.setting.take().unwrap();
                if msg["status"] == "applied" && change.target.matches(&msg["route"]) {
                    if change.future {
                        self.default_model = msg["route"].clone();
                        self.automatic_default = false;
                    } else {
                        let chat = self.chats.entry(id).or_default();
                        chat.set_route(&msg["route"]);
                        if msg["context_compacted"] == true {
                            chat.usage = Default::default();
                            chat.notice =
                                "Older replies were summarized for this model. Your full chat is saved.".into();
                        }
                        self.applied = Some(change.target);
                    }
                } else {
                    self.notice = match msg["error"].as_str() {
                        Some("session_busy") => {
                            "Wait for the current turn to finish before switching."
                        }
                        Some("model_unavailable") => {
                            "This model is unavailable. Select another model."
                        }
                        Some("unsupported_reasoning_effort") => {
                            "Check the selected account and model before changing reasoning."
                        }
                        Some(message) if !message.is_empty() => message,
                        _ => "Could not confirm the selected model.",
                    }
                    .into();
                }
                let mut refresh = self.refresh();
                if !change.future
                    && let Some(chat) = self.chats.get_mut(&self.active)
                    && chat.mutation.visible()
                {
                    refresh.extend(chat.mutation.refresh(&self.active, Instant::now()));
                }
                return refresh;
            }
            "chat:context" if !id.is_empty() => {
                if self.epoch != 0
                    && ["id", "chat_id"]
                        .iter()
                        .all(|k| msg.get(*k).is_none_or(|v| v == &id))
                    && let Some(chat) = self.chats.get_mut(&id)
                {
                    chat.usage.receive(&msg, &chat.route);
                }
            }
            "error" | "chat:session:error" if id.is_empty() => {
                self.notice = string(&msg["error"]);
            }
            "chat:session:error" if id == self.active => {
                self.suggestions.clear();
                self.agents.clear();
                self.clear_catalog();
                self.recovery.reset();
                if msg["error"] == "session_unavailable" {
                    self.chats.entry(id).or_default().unreadable();
                    return vec![];
                }
                self.notice = string(&msg["error"]);
                if let Some(chat) = self.chats.get_mut(&id) {
                    chat.loaded = false;
                }
            }
            _ if !id.is_empty() => {
                let Some(chat) = self.chats.get_mut(&id) else {
                    return vec![];
                };
                if chat
                    .pending
                    .as_ref()
                    .is_some_and(|turn| !turn.accepts(&msg))
                {
                    return vec![];
                }
                if settlement_unknown(&msg) {
                    if self.epoch != 0
                        && chat.unconfirmed(&msg)
                        && id == self.active
                        && self.switching.is_none()
                    {
                        self.recovery.unknown();
                    }
                    return vec![];
                }
                if kind == "done"
                    && msg["durable"] == false
                    && (msg.get("chat_id").is_some_and(|v| v != &id)
                        || chat.pending.as_ref().is_none_or(|t| {
                            t.admission.is_empty()
                                || msg["admission_id"] != t.admission
                                || (!t.ticket.is_empty() && msg["ticket_id"] != t.ticket)
                        }))
                {
                    return vec![];
                }
                if kind == "run:settled" {
                    let run = string(&msg["run_id"]);
                    if run.is_empty()
                        || chat.ended.contains(&run)
                        || chat.pending.as_ref().is_some_and(|t| t.run.is_empty())
                        || (chat.pending.is_none()
                            && !chat.completed.run.is_empty()
                            && !chat.completed.matches(&msg))
                    {
                        return vec![];
                    }
                    chat.budget.invalidate();
                    chat.ended.push_front(run);
                    chat.ended.truncate(128);
                    chat.completed = FinishedTurn::default();
                    if id != self.active || self.switching.is_some() {
                        return vec![json!({"type":"chat:sessions"})];
                    }
                    let mut requests = vec![
                        json!({"type":"chat:session:get","id":id}),
                        json!({"type":"chat:sessions"}),
                    ];
                    requests.extend(chat.mutation.refresh(&id, Instant::now()));
                    return requests;
                }
                let Some(turn) = chat.pending.as_mut() else {
                    return vec![];
                };
                match kind {
                    "start" => {
                        if id == self.active {
                            self.suggestions.clear();
                        }
                        chat.budget.invalidate();
                        turn.run = string(&msg["run_id"]);
                        turn.files = Default::default();
                        turn.admission = string(&msg["admission_id"]);
                        if !self.origin.is_empty() {
                            chat.controls.bind(Some(turn));
                            chat.controls.watch();
                        }
                    }
                    "thinking"
                        if self.epoch > 0
                            && chat.loaded
                            && matches!(chat.route["mode"].as_str(), Some("cloud" | "local"))
                            && !chat.ended.contains(&turn.run) =>
                    {
                        turn.summary(&msg);
                    }
                    "activity"
                        if !turn.run.is_empty()
                            && msg["run_id"] == turn.run
                            && matches!(
                                msg["event"].as_str(),
                                Some("tool:start" | "tool:result")
                            ) =>
                    {
                        record_step(&mut turn.steps, &msg);
                    }
                    "token" if !turn.run.is_empty() && msg["run_id"] == turn.run => turn
                        .reply
                        .push_str(msg["token"].as_str().unwrap_or_default()),
                    "done" if !turn.run.is_empty() && msg["run_id"] == turn.run => {
                        if id == self.active {
                            self.suggestions.finish(&msg, turn);
                        }
                        turn.finalize_summaries(
                            msg["status"] == "ok"
                                && msg["durable"] != false
                                && msg["cancelled"] != true
                                && !turn.stopping,
                        );
                        let reply = msg["text"].as_str().unwrap_or(&turn.reply);
                        if !turn.display_text().is_empty() || !turn.chips.is_empty() {
                            chat.lines.push(Line {
                                meta: transcript::Metadata::prompt(&turn.ticket),
                                #[cfg(target_os = "macos")]
                                speech_node: None,
                                omitted: false,
                                chips: std::mem::take(&mut turn.chips),
                                user: true,
                                text: turn.display_text().into(),
                                steps: Vec::new(),
                            });
                        }
                        if !reply.is_empty() || !turn.steps.is_empty() {
                            for step in &mut turn.steps {
                                if let Step::Tool(step) = step
                                    && step.outcome == Outcome::Running
                                {
                                    step.outcome = Outcome::Unknown
                                }
                            }
                            chat.lines.push(Line {
                                meta: chat.timeline.finished(&msg, &turn.run),
                                #[cfg(target_os = "macos")]
                                speech_node: None,
                                omitted: false,
                                chips: Vec::new(),
                                user: false,
                                text: reply.into(),
                                steps: std::mem::take(&mut turn.steps),
                            });
                        }
                        if !chat.ended.contains(&turn.run) {
                            chat.completed = FinishedTurn {
                                run: std::mem::take(&mut turn.run),
                                admission: std::mem::take(&mut turn.admission),
                                ticket: std::mem::take(&mut turn.ticket),
                            };
                            chat.mutation.after_turn(Instant::now());
                        }
                        chat.budget.invalidate();
                        chat.pending = None;
                        chat.controls.bind(None);
                        if msg["durable"] == false
                            && chat.unconfirmed(&msg)
                            && id == self.active
                            && self.switching.is_none()
                        {
                            self.recovery.unknown();
                        }
                        // A saved transcript can still lack its checkpoint or ticket receipt.
                        if let Some(warning) = msg["persistence_warning"].as_str().filter(|s| {
                            s.len() <= 256
                                && !s.trim().is_empty()
                                && !s.chars().any(char::is_control)
                        }) {
                            if !chat.notice.is_empty() {
                                chat.notice.push(' ');
                            }
                            chat.notice.push_str(warning);
                        }
                    }
                    "cancelling" if msg["accepted"] == false => {
                        turn.stopping = false;
                        chat.notice = "Stop was not accepted.".into()
                    }
                    "chat:rejected" | "chat:queue_rejected" | "error"
                        if (!turn.ticket.is_empty() && msg["ticket_id"] == turn.ticket)
                            || (!turn.run.is_empty() && msg["run_id"] == turn.run) =>
                    {
                        if kind == "chat:rejected"
                            && msg["error"] == "transcript_commit_required"
                            && id == self.active
                            && self.switching.is_none()
                        {
                            self.recovery.unknown();
                        }
                        if kind == "chat:rejected" && msg["error"] == "history_unavailable" {
                            chat.unreadable();
                            chat.recover(
                                "Message declined. Review the restored draft before sending.",
                            );
                            return vec![];
                        }
                        if kind == "chat:rejected"
                            && msg["error"] == "draft_mention_changed"
                            && !turn.mentions.is_empty()
                        {
                            chat.recover("A mention changed. Your message was not sent.");
                            return vec![];
                        }
                        if kind == "chat:rejected"
                            && self.recovery.native
                            && let Some(notice) = chat.budget.refused(&msg["error"])
                        {
                            chat.recover(&format!("{notice} Check Context usage."));
                            return vec![];
                        }
                        let guidance = match (kind, msg["error"].as_str()) {
                            ("chat:rejected", Some("legacy_transcript_commit_required")) => {
                                turns::LEGACY_SAVE
                            }
                            ("chat:rejected", Some("legacy_resume_requires_python")) => {
                                turns::LEGACY_RESUME
                            }
                            _ => msg["text"]
                                .as_str()
                                .or_else(|| msg["error"].as_str())
                                .unwrap_or("Message was not accepted."),
                        };
                        chat.recover(guidance)
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        vec![]
    }
}

#[cfg(test)]
#[path = "deck_tests.rs"]
mod tests;
