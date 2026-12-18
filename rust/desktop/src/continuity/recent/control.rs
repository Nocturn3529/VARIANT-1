use super::{Deck, Instant, Pending, Recent, State, TIMEOUT, Value, json, number};
use crate::{local_models::hex, tool_catalog::idle};
use std::time::Duration;
use zeroize::Zeroizing;

const TTL: Duration = Duration::from_secs(30);
const STALE: &str =
    "This Python review is no longer available. Refresh Recent cells to check again.";
const UNCERTAIN: &str = "The Python action is unconfirmed. Check the current process and recent cells before trying again.";
const DECLINED: &str = "Review cancelled. Refresh to check recent cells.";
const REQUESTED: &str =
    "Interrupt requested. The cell may still be running. Refresh to check its outcome.";
const CLOSED: &str = "Python closed. The next Python call starts a new process.";

pub(crate) struct Target {
    pub generation: u64,
    pub pid: u64,
    pub sequence: u64,
    execution: String,
    turn: Option<(String, String)>,
}

impl Target {
    pub(super) fn read(deck: &Deck, item: &Value, sequence: u64) -> Option<Self> {
        if !deck.kernel_cell_review || item.as_object()?.len() != 4 {
            return None;
        }
        let execution = item["execution_id"].as_str()?;
        let turn = match item["action"].as_str()? {
            "interrupt" if hex(execution, 48) => {
                let pending = deck.current()?.pending.as_ref()?;
                if pending.ticket.is_empty()
                    || pending.run.is_empty()
                    || pending.admission.is_empty()
                {
                    return None;
                }
                Some((pending.run.clone(), pending.admission.clone()))
            }
            "restart" if execution.is_empty() => None,
            _ => return None,
        };
        let target = Self {
            generation: number(&item["generation"]).filter(|n| *n > 0)?,
            pid: number(&item["pid"]).filter(|n| (2..=u32::MAX as u64).contains(n))?,
            execution: execution.to_owned(),
            sequence,
            turn,
        };
        target.valid(deck).then_some(target)
    }

    pub fn interrupt(&self) -> bool {
        self.turn.is_some()
    }

    fn valid(&self, deck: &Deck) -> bool {
        deck.kernel_cell_review
            && match &self.turn {
                Some((run, admission)) => deck
                    .current()
                    .is_some_and(|c| c.active_turn(run, admission)),
                None => idle(deck),
            }
    }

    fn fields(&self) -> Value {
        json!({"action":if self.interrupt() {"interrupt"} else {"restart"},
            "generation":self.generation,"pid":self.pid,"execution_id":self.execution,
            "history_sequence":self.sequence})
    }

    fn message(&self, chat: &str, pending: &Pending, kind: &str) -> Value {
        let mut cmd = self.fields();
        cmd["type"] = kind.into();
        cmd["chat_id"] = chat.into();
        cmd["request_id"] = pending.id.clone().into();
        cmd
    }
}

enum Step {
    Waiting(Pending),
    Review {
        proof: Zeroizing<String>,
        until: Instant,
    },
    Confirm {
        pending: Pending,
        proof: Zeroizing<String>,
        approved: bool,
    },
}

pub(crate) struct Control {
    pub target: Target,
    step: Step,
}

impl Control {
    pub fn expires(&self) -> Option<Instant> {
        match &self.step {
            Step::Review { until, .. } => Some(*until),
            _ => None,
        }
    }

    pub fn submitting(&self) -> bool {
        matches!(self.step, Step::Confirm { .. })
    }

    pub(super) fn failure(&self) -> &'static str {
        if matches!(self.step, Step::Confirm { approved: true, .. }) {
            UNCERTAIN
        } else {
            STALE
        }
    }

    pub(super) fn matches(&self, msg: &Value) -> bool {
        match &self.step {
            Step::Waiting(pending) | Step::Confirm { pending, .. } => {
                msg["request_id"] == pending.id
            }
            Step::Review { .. } => false,
        }
    }

    fn current(&self, deck: &Deck, now: Instant) -> bool {
        match &self.step {
            Step::Waiting(pending) => now < pending.until && self.target.valid(deck),
            Step::Review { until, .. } => now < *until && self.target.valid(deck),
            Step::Confirm { pending, .. } => now < pending.until && deck.kernel_cell_review,
        }
    }

    fn accept_review(&mut self, chat: &str, review: &Value) -> Option<()> {
        let Step::Waiting(pending) = &self.step else {
            return None;
        };
        let proof = review["review_id"].as_str().filter(|s| hex(s, 48))?;
        let mut expected = self.target.fields();
        expected["schema"] = "variant1.kernel-cell-review.v1".into();
        expected["chat_id"] = chat.into();
        expected["review_id"] = proof.into();
        expected["expires_in_ms"] = json!(TTL.as_millis());
        if *review != expected {
            return None;
        }
        self.step = Step::Review {
            proof: Zeroizing::new(proof.to_owned()),
            until: pending.until - TIMEOUT + TTL,
        };
        Some(())
    }

    fn result(&self, receipt: &Value) -> &'static str {
        let Step::Confirm {
            proof, approved, ..
        } = &self.step
        else {
            return STALE;
        };
        let (status, message) = if !approved {
            ("declined", DECLINED)
        } else if self.target.interrupt() {
            ("requested", REQUESTED)
        } else {
            ("closed", CLOSED)
        };
        let mut expected = self.target.fields();
        expected["review_id"] = proof.as_str().into();
        expected["status"] = status.into();
        if *receipt == expected {
            message
        } else {
            self.failure()
        }
    }
}

impl Recent {
    pub fn abandon(self, deck: &mut Deck) {
        if let State::Control(control) = self.state
            && matches!(control.step, Step::Confirm { approved: true, .. })
            && let Some(chat) = deck.chats.get_mut(&self.chat)
            && chat.notice.is_empty()
        {
            chat.notice = UNCERTAIN.into();
        }
    }

    pub fn review(&mut self, deck: &Deck, now: Instant) -> Option<Value> {
        if !self.valid(deck) {
            return None;
        }
        let State::Ready(report) = &mut self.state else {
            return None;
        };
        let target = report.target.take().filter(|t| t.valid(deck))?;
        let pending = Pending::new(now);
        let cmd = target.message(&self.chat, &pending, "kernel:cell:review");
        self.state = State::Control(Box::new(Control {
            target,
            step: Step::Waiting(pending),
        }));
        Some(cmd)
    }

    pub fn decide(&mut self, deck: &Deck, approved: bool, now: Instant) -> Option<Value> {
        if !self.valid(deck) {
            return None;
        }
        let State::Control(control) = &mut self.state else {
            return None;
        };
        let Step::Review { proof, .. } = &control.step else {
            return None;
        };
        if !control.current(deck, now) {
            self.state = State::Notice(STALE);
            return None;
        }
        let pending = Pending::new(now);
        let mut cmd = control
            .target
            .message(&self.chat, &pending, "kernel:cell:confirm");
        cmd["approved"] = approved.into();
        cmd["review_id"] = proof.as_str().into();
        control.step = Step::Confirm {
            pending,
            proof: proof.clone(),
            approved,
        };
        Some(cmd)
    }

    pub fn tick_control(&mut self, deck: &Deck, now: Instant) -> bool {
        match &mut self.state {
            State::Ready(report) if report.target.as_ref().is_some_and(|t| !t.valid(deck)) => {
                report.target = None;
            }
            State::Control(control) => {
                if control.current(deck, now) {
                    return true;
                }
                self.state = State::Notice(control.failure());
            }
            _ => {}
        }
        false
    }

    pub(super) fn control_reply(&mut self, deck: &Deck, msg: &Value, now: Instant) {
        let valid = self.valid(deck);
        let State::Control(control) = &mut self.state else {
            return;
        };
        if !control.matches(msg) {
            return;
        }
        let mut message = control.failure();
        if valid
            && control.current(deck, now)
            && msg["chat_id"] == self.chat
            && msg["ok"] == true
            && msg.as_object().is_some_and(|m| m.len() == 5)
        {
            if control.submitting() && msg["type"] == "kernel:cell:confirmed" {
                message = control.result(&msg["result"]);
            } else if msg["type"] == "kernel:cell:reviewed"
                && control.accept_review(&self.chat, &msg["review"]).is_some()
            {
                return;
            }
        }
        self.state = State::Notice(message)
    }
}

#[cfg(test)]
mod tests;
