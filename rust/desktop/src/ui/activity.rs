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
    Started,
    Finished,
    Cancelled,
    Interrupted,
    Unconfirmed,
}

impl EventKind {
    fn label(self) -> &'static str {
        match self {
            Self::Connected => "Connected to the host",
            Self::Disconnected => "Disconnected from the host",
            Self::Failed => "Host connection failed",
            Self::Started => "Reply started",
            Self::Finished => "Reply finished",
            Self::Cancelled => "Reply cancelled",
            Self::Interrupted => "Reply interrupted",
            Self::Unconfirmed => "Reply outcome unconfirmed",
        }
    }

    fn reply(deck: &Deck, frame: &Value) -> Option<Self> {
        let kind = frame["type"].as_str()?;
        if !matches!(kind, "start" | "done" | "activity")
            || !deck.ready()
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
        let run = frame["run_id"].as_str().filter(|s| !s.is_empty())?;
        let admission = frame["admission_id"].as_str().filter(|s| !s.is_empty())?;
        if kind == "start" {
            return (turn.run.is_empty() && turn.admission.is_empty()).then_some(Self::Started);
        }
        if turn.run != run || turn.admission != admission {
            return None;
        }
        match kind {
            "activity" if crate::deck::settlement_unknown(frame) => Some(Self::Unconfirmed),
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
}

impl Activity {
    pub(super) fn online(&mut self, runtime: Runtime, pinned: bool, trial: bool) {
        if runtime != Runtime::Native || pinned || trial {
            *self = Self::default();
            return;
        }
        self.first.get_or_insert_with(Instant::now);
        self.connected = true;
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
            && let Some(kind) = EventKind::reply(deck, frame)
        {
            self.record(kind);
        }
    }

    fn record(&mut self, kind: EventKind) {
        let Some(start) = self.first else {
            return;
        };
        if self.entries.len() == CAPACITY {
            self.entries.pop_front();
        }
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
        ui.label(format!("Last {CAPACITY} connection and reply events seen in this window during this launch. Times start at the first connection."));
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
        ui.separator();
        if self.entries.is_empty() {
            ui.weak("No events to show.");
            return;
        }
        ScrollArea::vertical()
            .id_salt("live log entries")
            .stick_to_bottom(true)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for row in &self.entries {
                    let color = match row.kind {
                        EventKind::Failed | EventKind::Interrupted | EventKind::Unconfirmed => {
                            Color32::LIGHT_RED
                        }
                        EventKind::Connected | EventKind::Finished => GREEN,
                        _ => PAPER,
                    };
                    ui.add(
                        Label::new(RichText::new(row.text()).monospace().color(color))
                            .wrap()
                            .selectable(true),
                    );
                }
            });
    }
}

impl Desktop {
    pub(super) fn activity_visible(&self) -> bool {
        self.activity.first.is_some()
            && self.config.runtime == Runtime::Native
            && !self.pinned
            && !self.trial_profile
            && self.deck.switching.is_none()
            && !self.windows.contains(&self.deck.active)
    }
}

#[cfg(test)]
mod tests;
