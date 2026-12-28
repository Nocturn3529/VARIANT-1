//! Associate public transcript metadata by identity. Never reconcile rows by
//! displayed text alone: retries and adjacent replies can be identical.
use super::{Chat, Line, Value, VecDeque};

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) enum Save {
    #[default]
    Unknown,
    Saved,
    Warning,
    Unconfirmed,
}

#[derive(Clone, Default)]
pub(crate) struct Metadata {
    pub(crate) seconds: Option<i64>,
    pub(crate) origin: Option<&'static str>,
    pub(crate) delivery: Option<&'static str>,
    pub(crate) save: Save,
    // A prompt's ticket, or the run for an answer. Never rendered.
    identity: String,
    run_owner: Option<String>,
}

fn delivery(value: &Value) -> Option<&'static str> {
    match value.as_str()? {
        "steer" => Some("Steered"),
        "follow_up" => Some("Follow-up"),
        _ => None,
    }
}

fn goal(row: &Value) -> Option<&'static str> {
    (row["goal_event"]["event"] == "achieved").then_some("Goal achieved")
}

impl Metadata {
    pub(crate) fn run<'a>(&'a self, owner: &str) -> Option<&'a str> {
        self.run_owner
            .as_deref()
            .is_none_or(|s| s == owner)
            .then_some(self.identity.as_str())
            .filter(|s| super::evidence::valid_run(s))
    }

    pub(super) fn prompt(ticket: &str) -> Self {
        Self {
            identity: ticket.to_owned(),
            ..Self::default()
        }
    }

    pub(super) fn saved(row: &Value) -> Self {
        let prompt = row["role"] == "user";
        let at = row["ts"]
            .as_f64()
            .filter(|s| (0.0..253402300800.0).contains(s));
        let mut meta = Self {
            seconds: at.map(|s| s as i64),
            identity: row[if prompt { "ticket_id" } else { "run_id" }]
                .as_str()
                .filter(|s| s.len() <= 512)
                .unwrap_or_default()
                .into(),
            ..Self::default()
        };
        if prompt {
            let origin = &row["origin"];
            meta.origin = match (origin["kind"].as_str(), origin["event"].as_str()) {
                (Some("goal"), Some("submission")) => Some("Goal"),
                (Some("goal"), Some("continuation")) => Some("Continuing goal"),
                (Some("peer"), _) => Some("Peer"),
                _ => None,
            };
            meta.delivery = delivery(&row["delivery"]);
        } else {
            meta.origin = goal(row);
            meta.run_owner = row.get("run_chat_id").map(|v| {
                v.as_str()
                    .filter(|s| s.len() <= 512)
                    .unwrap_or_default()
                    .to_owned()
            });
            if row["node_id"].as_str().is_some_and(|id| !id.is_empty()) {
                meta.save = Save::Saved;
            }
        }
        meta
    }
}

// Only retain evidence for the recent conversation. Missing metadata must
// remain unknown on older pages, rather than inferring a delivery mode.
#[derive(Default)]
pub(super) struct Timeline {
    deliveries: VecDeque<(String, &'static str)>,
    issues: VecDeque<(String, Save)>,
}

impl Timeline {
    pub(super) fn confirmed(&mut self, run: &str, lines: &mut [Line]) {
        self.issues.retain(|(id, _)| id != run);
        if let Some(line) = lines
            .iter_mut()
            .rev()
            .find(|l| !l.user && l.meta.identity == run)
        {
            line.meta.save = Save::Saved;
        }
    }

    pub(super) fn annotate(&self, line: &mut Line) {
        let meta = &mut line.meta;
        if meta.identity.is_empty() {
            return;
        }
        if line.user {
            if meta.delivery.is_none() {
                meta.delivery = self
                    .deliveries
                    .iter()
                    .find(|(id, _)| *id == meta.identity)
                    .map(|(_, label)| *label);
            }
        } else if let Some((_, issue)) = self.issues.iter().find(|(id, _)| *id == meta.identity) {
            meta.save = *issue;
        }
    }

    pub(super) fn finished(&mut self, msg: &Value, run: &str) -> Metadata {
        let save = if msg["durable"] == false {
            Save::Unconfirmed
        } else if msg["persistence_warning"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
        {
            self.issues.push_front((run.to_owned(), Save::Warning));
            self.issues.truncate(128);
            Save::Warning
        } else if msg["durable"] == true {
            Save::Saved
        } else {
            Save::Unknown
        };
        Metadata {
            identity: run.into(),
            save,
            origin: goal(msg),
            ..Metadata::default()
        }
    }

    pub(super) fn uncertain(&mut self, msg: &Value, lines: &mut [Line]) {
        let Some(run) = msg["run_id"].as_str().filter(|id| !id.is_empty()) else {
            return;
        };
        self.issues.push_front((run.to_owned(), Save::Unconfirmed));
        self.issues.truncate(128);
        if let Some(line) = lines
            .last_mut()
            .filter(|l| !l.user && l.meta.identity == run)
        {
            line.meta.save = Save::Unconfirmed;
        }
    }
}

impl Chat {
    pub(super) fn observe_delivery(&mut self, msg: &Value) {
        let input = &msg["input"];
        let Some(ticket) = msg["id"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 96)
        else {
            return;
        };
        let Some(label) = delivery(&input["delivery"]) else {
            return;
        };
        if msg["state"] != "delivered"
            || msg["delivery"] != input["delivery"]
            || input["ticket_id"] != ticket
            || input["chat_id"] != msg["session_id"]
            || !self.pending.as_ref().is_some_and(|t| {
                !t.run.is_empty()
                    && !t.admission.is_empty()
                    && msg["run_id"] == t.run
                    && msg["admission_id"] == t.admission
            })
            || self.timeline.deliveries.iter().any(|(id, _)| id == ticket)
        {
            return;
        }
        self.timeline
            .deliveries
            .push_front((ticket.to_owned(), label));
        self.timeline.deliveries.truncate(128);
        for row in &mut self.lines {
            if row.user && row.meta.identity == ticket {
                self.timeline.annotate(row);
            }
        }
    }

    pub(super) fn bind_saved_turn(&mut self, msg: &Value) {
        let done = &self.completed;
        let Some(messages) = msg["messages"].as_array() else {
            return;
        };
        let user = &msg["user"];
        let assistant = &msg["assistant"];
        if self.pending.is_some()
            || done.run.is_empty()
            || done.admission.is_empty()
            || done.ticket.is_empty()
            || msg["run_id"] != done.run
            || msg["ticket_id"] != done.ticket
            || msg["admission_id"] != done.admission
            || msg["meta"]["id"] != msg["session_id"]
            || messages.first() != Some(user)
            || messages.last() != Some(assistant)
            || user["role"] != "user"
            || user["ticket_id"] != done.ticket
            || assistant["role"] != "assistant"
            || assistant["run_id"] != done.run
            || assistant
                .get("run_chat_id")
                .is_some_and(|id| id != &msg["session_id"])
            || assistant["content_omitted"] == true
            || !assistant["node_id"]
                .as_str()
                .is_some_and(|id| !id.is_empty())
            || messages
                .iter()
                .filter(|r| r["node_id"] == assistant["node_id"])
                .count()
                != 1
        {
            return;
        }
        let Some((line, preceding)) = self.lines.split_last_mut() else {
            return;
        };
        if line.user
            || line.omitted
            || line.meta.identity != done.run
            || assistant["text"] != line.text
            || line.meta.save == Save::Unconfirmed
        {
            return;
        }
        #[cfg(target_os = "macos")]
        {
            let node = crate::voice::reply::saved_node(assistant);
            if line.speech_node.is_some()
                || (node.is_some() && preceding.iter().any(|l| l.speech_node == node))
            {
                return;
            }
            line.speech_node = node;
        }
        let saved = Metadata::saved(assistant);
        line.meta.seconds = saved.seconds;
        line.meta.origin = saved.origin.or(line.meta.origin);
        if line.meta.save == Save::Unknown {
            line.meta.save = saved.save;
        }
        if let Some(prompt) = preceding
            .iter_mut()
            .rev()
            .find(|l| l.user && l.meta.identity == done.ticket)
            && user["text"] == prompt.text
        {
            prompt.meta = Metadata::saved(user);
            self.timeline.annotate(prompt);
        }
    }
}
