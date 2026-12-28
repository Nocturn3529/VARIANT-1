use super::*;
mod monitor;
pub(super) use monitor::Monitor;
use std::{collections::VecDeque, time::Instant};

const CAPACITY: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EventKind {
    Connected,
    Disconnected,
    Failed,
    ChatOpened,
    ChatCreated,
    ChatUnavailable,
    CatalogReady,
    ModelChanged,
    ModelRejected,
    BrowserRegistered,
    SettingsSaved,
    SettingsRefused,
    Declined,
    Started,
    Thinking,
    Streaming,
    ToolStarted,
    ToolFinished,
    ToolFailed,
    ToolUnconfirmed,
    Delivered,
    Stopping,
    Finished,
    Cancelled,
    Interrupted,
    Unconfirmed,
    SaveWarning,
}

impl EventKind {
    fn label(self) -> &'static str {
        match self {
            Self::Connected => "Connected to the host",
            Self::Disconnected => "Disconnected from the host",
            Self::Failed => "Host connection failed",
            Self::ChatOpened => "Chat opened",
            Self::ChatCreated => "Chat created",
            Self::ChatUnavailable => "Chat unavailable",
            Self::CatalogReady => "Model list refreshed",
            Self::ModelChanged => "Model selection saved",
            Self::ModelRejected => "Model change declined",
            Self::BrowserRegistered => "Browser registered with the host",
            Self::SettingsSaved => "Voice settings saved",
            Self::SettingsRefused => "Voice settings change declined",
            Self::Declined => "Message declined",
            Self::Started => "Reply started",
            Self::Thinking => "Reasoning update received",
            Self::Streaming => "Reply streaming",
            Self::ToolStarted => "Tool started",
            Self::ToolFinished => "Tool finished",
            Self::ToolFailed => "Tool failed",
            Self::ToolUnconfirmed => "Tool outcome unconfirmed",
            Self::Delivered => "Queued input delivered",
            Self::Stopping => "Stop requested",
            Self::Finished => "Reply finished",
            Self::Cancelled => "Reply cancelled",
            Self::Interrupted => "Reply interrupted",
            Self::Unconfirmed => "Reply outcome unconfirmed",
            Self::SaveWarning => "Reply persistence warning",
        }
    }

    // Observe typed events before their owning panel consumes them. Never
    // retain identifiers, model or tool names, user text, paths or errors.
    fn session(deck: &Deck, frame: &Value) -> Option<Self> {
        let kind = frame["type"].as_str()?;
        if let Some((expected, _)) = &deck.switching {
            return match kind {
                "chat:session"
                    if frame["navigation"]["request_id"] == *expected
                        && frame["session"]["id"]
                            .as_str()
                            .is_some_and(|s| !s.is_empty())
                        && frame["navigation"]["effective_id"] == frame["session"]["id"] =>
                {
                    match frame["navigation"]["status"].as_str()? {
                        "created" => Some(Self::ChatCreated),
                        "switched" | "fallback" => Some(Self::ChatOpened),
                        _ => None,
                    }
                }
                "chat:switch:result" | "chat:new:result"
                    if frame["request_id"] == *expected && frame["status"] == "rejected" =>
                {
                    Some(Self::ChatUnavailable)
                }
                _ => None,
            };
        }
        if ["session_id", "chat_id"]
            .iter()
            .any(|key| frame.get(*key).is_some_and(|id| id != &deck.active))
        {
            return None;
        }
        match kind {
            "browser:host:registered"
                if frame["available"] == true
                    && frame["request_id"]
                        .as_str()
                        .is_some_and(|id| !id.is_empty()) =>
            {
                Some(Self::BrowserRegistered)
            }
            "chat:session"
                if !deck.active.is_empty()
                    && frame["navigation"].is_null()
                    && frame["session"]["id"] == deck.active
                    && frame["session"]["messages"].is_array()
                    && !deck.current().is_some_and(|chat| chat.loaded) =>
            {
                Some(Self::ChatOpened)
            }
            "session:settings:ack" | "mode:ack" => {
                let change = deck.setting.as_ref()?;
                if change.owner != deck.active
                    || frame["request_id"] != change.request
                    || change.future != (kind == "mode:ack")
                    || !change.future
                        && (frame["session_id"] != deck.active || frame["operation"] != "mode:set")
                {
                    return None;
                }
                match frame["status"].as_str()? {
                    "applied" if change.target.matches(&frame["route"]) => Some(Self::ModelChanged),
                    "rejected" => Some(Self::ModelRejected),
                    _ => None,
                }
            }
            "speech:settings:saved"
                if !deck.active.is_empty()
                    && frame["session_id"] == deck.active
                    && frame["request_id"]
                        .as_str()
                        .is_some_and(|id| !id.is_empty()) =>
            {
                Some(if frame["ok"].as_bool()? {
                    Self::SettingsSaved
                } else {
                    Self::SettingsRefused
                })
            }
            _ => None,
        }
    }

    fn reply(deck: &Deck, frame: &Value) -> Option<Self> {
        let kind = frame["type"].as_str()?;
        if !matches!(
            kind,
            "start"
                | "done"
                | "activity"
                | "token"
                | "thinking"
                | "cancelling"
                | "chat:queue_progress"
                | "chat:rejected"
                | "chat:queue_rejected"
                | "error"
        ) || deck.epoch == 0
            || deck.switching.is_some()
            || !deck.current()?.loaded
            || deck.active.is_empty()
            || frame["session_id"] != deck.active
            || frame.get("chat_id").is_some_and(|id| id != &deck.active)
        {
            return None;
        }
        let turn = deck.current()?.pending.as_ref()?;
        if turn.ticket.is_empty() || frame["ticket_id"] != turn.ticket {
            return None;
        }
        if matches!(kind, "chat:rejected" | "chat:queue_rejected" | "error")
            && turn.run.is_empty()
            && turn.admission.is_empty()
        {
            return Some(Self::Declined);
        }
        let run = frame["run_id"].as_str().filter(|s| !s.is_empty())?;
        let admission = frame["admission_id"].as_str().filter(|s| !s.is_empty())?;
        if kind == "start" {
            return (turn.run.is_empty() && turn.admission.is_empty()).then_some(Self::Started);
        }
        if turn.run != run || turn.admission != admission {
            return None;
        }
        match kind {
            "token"
                if turn.reply.is_empty()
                    && frame["token"].as_str().is_some_and(|t| !t.is_empty()) =>
            {
                Some(Self::Streaming)
            }
            "thinking"
                if crate::deck::ReasoningSource::parse(&frame["summary_source"]).is_some()
                    && frame["summary_revision"] == 1
                    && frame["status"] == "running" =>
            {
                Some(Self::Thinking)
            }
            "chat:queue_progress" if frame["state"] == "delivered" => Some(Self::Delivered),
            "cancelling" if frame["accepted"] == true => Some(Self::Stopping),
            "activity" if crate::deck::settlement_unknown(frame) => Some(Self::Unconfirmed),
            "activity" if frame["event"] == "tool:start" && frame["status"] == "running" => {
                Some(Self::ToolStarted)
            }
            "activity" if frame["event"] == "tool:result" => {
                Some(match frame["status"].as_str()? {
                    "ok" | "completed" | "succeeded" => Self::ToolFinished,
                    "error" | "failed" | "timeout" | "timed_out" | "cancelled" | "interrupted" => {
                        Self::ToolFailed
                    }
                    _ => Self::ToolUnconfirmed,
                })
            }
            "done" if frame["cancelled"] == true => Some(Self::Cancelled),
            "done" if frame["durable"] != true => Some(Self::Unconfirmed),
            "done" if frame["status"] == "ok" && frame["cancelled"] == false => {
                Some(Self::Finished)
            }
            "done" if frame["status"] == "error" => Some(Self::Interrupted),
            "done" => Some(Self::Unconfirmed),
            _ => None,
        }
    }
}

struct Entry {
    seconds: u64,
    kind: EventKind,
}

impl Entry {
    fn text(&self) -> String {
        let s = self.seconds;
        format!(
            "+{:02}:{:02}:{:02}  {}",
            s / 3600,
            s / 60 % 60,
            s % 60,
            self.kind.label()
        )
    }
}

#[derive(Default)]
pub(super) struct Activity {
    first: Option<Instant>,
    connected: bool,
    entries: VecDeque<Entry>,
    copied: bool,
    catalog_revision: Option<u64>,
    sequence: u64,
}

impl Activity {
    pub(super) fn online(&mut self, pinned: bool, trial: bool) {
        if pinned || trial {
            *self = Self::default();
            return;
        }
        self.first.get_or_insert_with(Instant::now);
        self.connected = true;
        self.catalog_revision = None;
        self.record(EventKind::Connected);
    }

    pub(super) fn offline(&mut self, failed: bool) {
        if std::mem::take(&mut self.connected) {
            self.record(if failed {
                EventKind::Failed
            } else {
                EventKind::Disconnected
            });
        }
    }

    pub(super) fn observe(&mut self, deck: &Deck, frame: &Value) {
        if self.connected
            && deck.epoch != 0
            && let Some(kind) =
                EventKind::session(deck, frame).or_else(|| EventKind::reply(deck, frame))
        {
            self.record(kind);
            if frame["type"] == "done" && frame["persistence_warning"].is_string() {
                self.record(EventKind::SaveWarning);
            }
        }
    }

    pub(super) fn catalog(&mut self, deck: &Deck) {
        // Only a request matched and applied by Deck advances this revision
        // while the catalog is loaded. Ignore background polls and stale replies.
        if self.connected
            && deck.epoch != 0
            && deck.catalog_loaded
            && self.catalog_revision != Some(deck.catalog_revision)
        {
            self.catalog_revision = Some(deck.catalog_revision);
            self.record(EventKind::CatalogReady);
        }
    }

    fn record(&mut self, kind: EventKind) {
        let Some(start) = self.first else {
            return;
        };
        if self.entries.len() == CAPACITY {
            self.entries.pop_front();
        }
        self.sequence = self.sequence.saturating_add(1);
        self.entries.push_back(Entry {
            seconds: start.elapsed().as_secs(),
            kind,
        });
        self.copied = false;
    }

    fn summary(&self) -> String {
        self.entries
            .iter()
            .map(Entry::text)
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub(super) fn panel(&mut self, ui: &mut Ui) {
        forms::section(ui, "Window activity");
        ui.label(format!("Last {CAPACITY} events in this window during this launch. Times start at the first connection."));
        ui.weak(
            "Only event labels are kept in memory. No chat content or server log text is included.",
        );
        ui.add_space(6.);
        ui.horizontal_wrapped(|ui| {
            let any = !self.entries.is_empty();
            if ui.add_enabled(any, Button::new("Copy summary")).clicked() {
                ui.ctx().copy_text(self.summary());
                self.copied = true;
            }
            if ui.add_enabled(any, Button::new("Clear list")).clicked() {
                self.entries.clear();
                self.copied = false;
            }
            if self.copied {
                ui.weak("Summary copied.");
            }
        });
        forms::section(ui, "Elapsed time and event");
        if self.entries.is_empty() {
            ui.weak("No events to show.");
            return;
        }
        ScrollArea::vertical()
            .id_salt("live log entries")
            .stick_to_bottom(true)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 5.;
                for row in &self.entries {
                    let color = row.kind.tint();
                    let mut line = RichText::new(row.text()).monospace().color(color);
                    if ui.available_width() >= 340. {
                        line = line.size(13.);
                    }
                    ui.add(Label::new(line).wrap().selectable(true));
                }
            });
    }
}

impl Desktop {
    pub(super) fn activity_visible(&self) -> bool {
        self.activity.first.is_some()
            && !self.pinned
            && !self.trial_profile
            && self.deck.switching.is_none()
            && !self.windows.contains(&self.deck.active)
    }
}

#[cfg(test)]
mod tests;
