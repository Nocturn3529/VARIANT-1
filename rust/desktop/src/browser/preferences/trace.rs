use crate::{deck::Deck, local_models::hex};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;
use zeroize::Zeroizing;

const MAX_TTL: u64 = 120000;
const MAX_BYTES: u64 = 268435456;
pub(crate) const UNKNOWN: &str =
    "Couldn’t confirm the trace decision. Check this chat’s artifacts before continuing.";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Phase {
    Armed,
    Recording,
    Review,
}

struct Request {
    id: String,
    share: bool,
    deadline: Instant,
}

pub(crate) struct Trace {
    owner: String,
    epoch: u64,
    id: String,
    proof: Zeroizing<String>,
    prior: Vec<Zeroizing<String>>,
    phase: Phase,
    expires: Instant,
    ticket: Option<String>,
    run: String,
    admission: String,
    bytes: u64,
    digest: String,
    pending: Option<Request>,
}

fn token(msg: &Value, key: &str) -> Option<String> {
    msg[key].as_str().filter(|s| hex(s, 48)).map(str::to_owned)
}

fn empty(msg: &Value) -> bool {
    msg["bytes"] == 0 && msg["sha256"] == ""
}

impl Trace {
    pub(super) fn arm(deck: &Deck, msg: &Value, now: Instant) -> Option<Box<Self>> {
        let ttl = msg["remaining_ms"]
            .as_u64()
            .filter(|n| (1..=MAX_TTL).contains(n))?;
        if !deck.ready()
            || deck.active.is_empty()
            || deck.current()?.pending.is_some()
            || msg["state"] != "armed"
            || msg["chat_id"] != deck.active
            || msg["requires_share"] != true
            || msg["run_id"] != ""
            || msg["admission_id"] != ""
            || !empty(msg)
            || msg.as_object()?.len() != 10
        {
            return None;
        }
        Some(Box::new(Self {
            owner: deck.active.clone(),
            epoch: deck.epoch,
            id: token(msg, "trace_id")?,
            proof: Zeroizing::new(token(msg, "review_id")?),
            prior: Vec::new(),
            phase: Phase::Armed,
            expires: now + Duration::from_millis(ttl),
            ticket: None,
            run: String::new(),
            admission: String::new(),
            bytes: 0,
            digest: String::new(),
            pending: None,
        }))
    }

    pub(crate) fn phase(&self) -> Phase {
        self.phase
    }
    pub(crate) fn remaining(&self, now: Instant) -> u128 {
        self.expires
            .saturating_duration_since(now)
            .as_millis()
            .div_ceil(1000)
    }
    pub(crate) fn scope(&self) -> &str {
        &self.id
    }
    pub(crate) fn sharing(&self) -> bool {
        self.phase == Phase::Review && self.pending.is_none()
    }
    pub(crate) fn sending(&self) -> bool {
        self.pending.is_some()
    }
    pub(crate) fn archive(&self) -> (u64, &str) {
        (self.bytes, &self.digest)
    }
    pub(super) fn timed_out(&self, now: Instant) -> bool {
        self.pending.as_ref().is_some_and(|p| now >= p.deadline)
    }
    pub(super) fn matches(&self, msg: &Value) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|p| msg["request_id"] == p.id)
    }

    pub(super) fn valid(&mut self, deck: &Deck, now: Instant) -> bool {
        if deck.epoch == 0
            || deck.epoch != self.epoch
            || deck.active != self.owner
            || deck.switching.is_some()
            || now >= self.expires
            || self.timed_out(now)
            || !deck.sessions.iter().any(|s| s.id == self.owner)
        {
            return false;
        }
        let Some(chat) = deck
            .current()
            .filter(|c| c.loaded && !c.history_unavailable)
        else {
            return false;
        };
        let Some(turn) = &chat.pending else {
            return self.phase == Phase::Armed && self.ticket.is_none();
        };
        if turn.stopping || turn.ticket.is_empty() {
            return false;
        }
        if self
            .ticket
            .get_or_insert_with(|| turn.ticket.clone())
            .as_str()
            != turn.ticket
        {
            return false;
        }
        self.phase == Phase::Armed || chat.active_turn(&self.run, &self.admission)
    }

    pub(crate) fn decide(&mut self, deck: &Deck, share: bool, now: Instant) -> Option<Value> {
        if self.sending() || !self.valid(deck, now) || (share && !self.sharing()) {
            return None;
        }
        let id = Uuid::new_v4().to_string();
        let mut command = json!({"type":"browser:trace:decision","request_id":id,"chat_id":self.owner,
            "trace_id":self.id,"review_id":self.proof.as_str(),"run_id":self.run,"admission_id":self.admission,"share":share});
        if share {
            command["bytes"] = json!(self.bytes);
            command["sha256"] = json!(self.digest);
        }
        self.pending = Some(Request {
            id,
            share,
            deadline: now + Duration::from_secs(12),
        });
        Some(command)
    }

    fn same(&self, msg: &Value) -> bool {
        msg["chat_id"] == self.owner && msg["trace_id"] == self.id
    }

    pub(super) fn ack(&mut self, msg: &Value) -> Option<(&'static str, bool)> {
        if msg["type"] != "browser:trace:ack"
            || !self.matches(msg)
            || !self.same(msg)
            || msg["review_id"] != self.proof.as_str()
            || msg.as_object()?.len() != 6
        {
            return None;
        }
        let accepted = msg["accepted"].as_bool()?;
        let request = self.pending.take()?;
        if accepted {
            Some((
                if request.share {
                    "Trace sharing approved for this chat."
                } else {
                    "Trace permission and any private recording discarded."
                },
                true,
            ))
        } else {
            Some((
                "Trace decision declined. Check the current trace status.",
                false,
            ))
        }
    }

    pub(super) fn status(&mut self, deck: &Deck, msg: &Value, now: Instant) -> Option<bool> {
        if msg["type"] != "browser:trace:status"
            || !self.same(msg)
            || msg["requires_share"] != true
            || msg.as_object()?.len() != 11
        {
            return None;
        }
        let proof = Zeroizing::new(token(msg, "review_id")?);
        if msg["state"] == "closed" {
            return (proof == self.proof
                && msg["run_id"] == self.run
                && msg["admission_id"] == self.admission
                && msg["remaining_ms"] == 0
                && empty(msg))
            .then_some(false);
        }
        if proof == self.proof || self.prior.contains(&proof) {
            return None;
        }
        let ttl = msg["remaining_ms"]
            .as_u64()
            .filter(|n| (1..=MAX_TTL).contains(n))?;
        let run = token(msg, "run_id")?;
        let admission = token(msg, "admission_id")?;
        if !self.valid(deck, now) || !deck.current()?.active_turn(&run, &admission) {
            return None;
        }
        match self.phase {
            Phase::Armed if msg["state"] == "recording" && empty(msg) => {
                self.run = run;
                self.admission = admission;
                self.phase = Phase::Recording;
            }
            Phase::Recording
                if msg["state"] == "awaiting_share"
                    && run == self.run
                    && admission == self.admission =>
            {
                let bytes = msg["bytes"]
                    .as_u64()
                    .filter(|n| (1..=MAX_BYTES).contains(n))?;
                let digest = msg["sha256"].as_str().filter(|s| hex(s, 64))?;
                self.bytes = bytes;
                self.digest = digest.to_owned();
                self.phase = Phase::Review;
            }
            _ => return None,
        }
        self.pending = None;
        self.prior.push(std::mem::replace(&mut self.proof, proof));
        self.expires = now + Duration::from_millis(ttl);
        Some(true)
    }
}

impl super::Preferences {
    pub(crate) fn sync_trace(&mut self, deck: &Deck, now: Instant) {
        let Some(grant) = &mut self.trace else { return };
        if !grant.valid(deck, now) {
            if grant.sending() {
                self.notice = Some(UNKNOWN)
            }
            self.trace = None;
        }
    }

    pub(crate) fn trace_event(&mut self, deck: &Deck, msg: &Value, now: Instant) {
        self.sync_trace(deck, now);
        let Some(grant) = &mut self.trace else { return };
        if msg["type"] == "browser:trace:ack" {
            if let Some((notice, close)) = grant.ack(msg) {
                self.notice = Some(notice);
                if close {
                    self.trace = None;
                }
            }
        } else if grant.status(deck, msg, now) == Some(false) {
            if grant.sending() {
                self.notice = Some(UNKNOWN)
            }
            self.trace = None;
        }
    }
}

#[cfg(test)]
mod tests;
