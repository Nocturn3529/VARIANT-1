pub(crate) mod control;
use super::{Deck, Instant, TIMEOUT, Uuid, Value, json};

pub(crate) const UNAVAILABLE: &str = "Couldn’t check recent cells. Refresh to try again.";
const SCHEMA: &str = "variant1.kernel-recent.v1";

pub(crate) fn number(value: &Value) -> Option<u64> {
    value.as_u64().filter(|n| *n < 1 << 53)
}

fn time(value: &Value) -> Option<f64> {
    value.as_f64().filter(|n| n.is_finite() && *n >= 0.0)
}

#[derive(Debug)]
pub(crate) struct Cell {
    pub sequence: u64,
    pub generation: u64,
    pub execution: u64,
    pub status: &'static str,
    pub completed_at: f64,
    pub duration_ms: Option<f64>,
}

impl Cell {
    fn read(row: &Value) -> Option<Self> {
        if row.as_object()?.len() != 6 {
            return None;
        }
        Some(Self {
            sequence: number(&row["sequence"]).filter(|n| *n > 0)?,
            generation: number(&row["generation"]).filter(|n| *n > 0)?,
            execution: number(&row["execution_count"])?,
            status: match row["status"].as_str()? {
                "ok" => "Completed",
                "error" => "Error",
                "cancelled" => "Cancelled",
                "timed_out" => "Timed out",
                "kernel_died" => "Process exited",
                "interrupted" => "Interrupted",
                "unknown_effect" => "Outcome unconfirmed",
                "unknown" => "Unknown",
                _ => return None,
            },
            completed_at: time(&row["completed_at"])?,
            duration_ms: match row.get("duration_ms")? {
                Value::Null => None,
                value => Some(time(value)?),
            },
        })
    }
}

pub(crate) struct Report {
    pub cells: Vec<Cell>,
    pub target: Option<control::Target>,
}

impl Report {
    fn parse(report: &Value) -> Option<Self> {
        if report["schema"] != SCHEMA
            || report.as_object()?.keys().any(|key| {
                !matches!(
                    key.as_str(),
                    "schema" | "items" | "history_sequence" | "control"
                )
            })
        {
            return None;
        }
        let rows = report["items"].as_array().filter(|rows| rows.len() <= 20)?;
        let mut cells = Vec::with_capacity(rows.len());
        let mut last = 0;
        for row in rows {
            let cell = Cell::read(row)?;
            if cell.sequence <= last {
                return None;
            }
            last = cell.sequence;
            cells.push(cell);
        }
        (number(&report["history_sequence"])? == last).then_some(Self {
            cells,
            target: None,
        })
    }
}

pub(crate) struct Pending {
    id: String,
    until: Instant,
}

impl Pending {
    fn new(now: Instant) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            until: now + TIMEOUT,
        }
    }
}

pub(crate) enum State {
    Waiting(Pending),
    Ready(Report),
    Control(Box<control::Control>),
    Notice(&'static str),
}

pub(crate) struct Recent {
    chat: String,
    epoch: u64,
    pub state: State,
}

impl Recent {
    pub fn available(deck: &Deck) -> bool {
        deck.kernel_recent
            && deck.ready()
            && !deck.active.is_empty()
            && deck.history_error().is_none()
    }

    pub fn open(deck: &Deck, now: Instant) -> Option<(Self, Value)> {
        if !Self::available(deck) {
            return None;
        }
        let request = Pending::new(now);
        let cmd = json!({"type":"kernel:recent:get","chat_id":deck.active,"request_id":request.id});
        let panel = Self {
            chat: deck.active.clone(),
            epoch: deck.epoch,
            state: State::Waiting(request),
        };
        Some((panel, cmd))
    }

    pub fn valid(&self, deck: &Deck) -> bool {
        Self::available(deck) && self.chat == deck.active && self.epoch == deck.epoch
    }

    pub fn tick(&mut self, now: Instant) -> bool {
        if let State::Waiting(pending) = &self.state {
            if now < pending.until {
                return true;
            }
            self.state = State::Notice(UNAVAILABLE);
        }
        false
    }

    pub fn failed(&mut self, receipt: &Value) -> bool {
        let message = match &self.state {
            State::Waiting(pending) if receipt["request_id"] == pending.id => UNAVAILABLE,
            State::Control(control) if control.matches(receipt) => control.failure(),
            _ => return false,
        };
        self.state = State::Notice(message);
        true
    }

    pub fn receive(&mut self, deck: &Deck, msg: &Value, now: Instant) {
        if matches!(self.state, State::Control(_)) {
            self.control_reply(deck, msg, now);
            return;
        }
        let State::Waiting(wait) = &self.state else {
            return;
        };
        if msg["request_id"] != wait.id {
            return;
        }
        self.state = if self.valid(deck)
            && now < wait.until
            && msg["chat_id"] == self.chat
            && msg["type"] == "kernel:recent"
            && msg["ok"] == true
            && let Some(mut report) = Report::parse(&msg["report"])
        {
            report.target = control::Target::read(
                deck,
                &msg["report"]["control"],
                report.cells.last().map_or(0, |c| c.sequence),
            );
            State::Ready(report)
        } else {
            State::Notice(UNAVAILABLE)
        }
    }
}

#[cfg(test)]
mod tests;
