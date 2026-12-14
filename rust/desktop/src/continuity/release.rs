use super::*;
use crate::local_models::hex;

#[cfg(test)]
mod tests;

pub(super) const UNCERTAIN: &str =
    "Close unconfirmed. Refresh to check this chat’s Python process before taking another action.";
const STALE: &str = "Python state changed or the review expired. Refresh before reviewing again.";
const DECLINED: &str = "Python stays open. No changes made.";
const CLOSED: &str = "Python closed. The next Python call starts a new process.";

pub(crate) fn release_candidate(deck: &Deck, frame: &Value) -> Option<(String, u64, u64)> {
    if !deck.kernel_release_review
        || deck.active.is_empty()
        || deck.switching.is_some()
        || frame.get("ok").is_some_and(|ok| ok != true)
        || frame.get("error").is_some()
    {
        return None;
    }
    let mut rows = frame["items"]
        .as_array()?
        .iter()
        .filter(|row| row["chat_id"] == deck.active);
    let row = rows.next()?;
    let pid = row["pid"]
        .as_u64()
        .filter(|n| (2..=u32::MAX as u64).contains(n))?;
    let generation = row["generation"].as_u64().filter(|n| *n > 0)?;
    (rows.next().is_none()
        && row["state"] == "ready"
        && row["busy"] == false
        && row["queued_cells"].as_u64() == Some(0)
        && row.get("current_cell").is_some_and(Value::is_null)
        && row["resources"]["process"]["pid"].as_u64() == Some(pid))
    .then(|| (deck.active.clone(), pid, generation))
}

pub struct Preview {
    pub pid: u64,
    pub generation: u64,
    pub sequence: u64,
    pub until: Instant,
    proof: Zeroizing<String>,
}

enum Step {
    Inspect(String),
    Review(Preview),
    Confirm {
        key: String,
        proof: Zeroizing<String>,
        approved: bool,
    },
}

pub(super) struct Release {
    pid: u64,
    generation: u64,
    step: Step,
    until: Instant,
}

impl Release {
    fn pending(&self) -> Option<&str> {
        match &self.step {
            Step::Inspect(id) | Step::Confirm { key: id, .. } => Some(id),
            Step::Review(_) => None,
        }
    }

    fn failure(&self) -> &'static str {
        if matches!(self.step, Step::Confirm { approved: true, .. }) {
            UNCERTAIN
        } else {
            STALE
        }
    }
}

impl Continuity {
    pub fn release_waiting(&self) -> bool {
        self.release.as_ref().and_then(Release::pending).is_some()
    }
    pub(super) fn closing_worker(&self) -> bool {
        self.release
            .as_ref()
            .is_some_and(|r| matches!(r.step, Step::Confirm { approved: true, .. }))
    }
    pub fn release_preview(&self) -> Option<&Preview> {
        match &self.release.as_ref()?.step {
            Step::Review(review) => Some(review),
            _ => None,
        }
    }

    fn worker(&self, deck: &Deck) -> Option<(u64, u64)> {
        let (owner, pid, generation) = deck.release_worker.as_ref()?;
        (self.active(deck)
            && idle(deck)
            && deck.kernel_release_review
            && owner == &self.owner
            && self.generation == Some(*generation)
            && deck.workers.get(owner) == Some(&(*pid, *generation)))
        .then_some((*pid, *generation))
    }

    pub fn reviewable_worker(&self, deck: &Deck) -> Option<(u64, u64)> {
        if self.release.is_some()
            || self.waiting()
            || self.review.is_some()
            || self.preview().is_some()
            || self.reload
        {
            return None;
        }
        self.worker(deck)
    }

    pub(super) fn release_issue(&self, deck: &Deck, now: Instant) -> Option<&'static str> {
        let r = self.release.as_ref()?;
        (now >= r.until || self.worker(deck) != Some((r.pid, r.generation))).then(|| r.failure())
    }

    pub(super) fn release_failed(&mut self, msg: &Value) -> bool {
        let Some(r) = &self.release else {
            return false;
        };
        if r.pending().is_some_and(|key| msg["request_id"] == key) {
            self.invalidate(r.failure());
            return true;
        }
        false
    }

    pub fn review_release(&mut self, deck: &Deck, now: Instant) -> Option<Value> {
        let (pid, generation) = self.reviewable_worker(deck)?;
        let key = Uuid::new_v4().to_string();
        let cmd = json!({"type":"kernel:release:review","chat_id":self.owner,"generation":generation,"pid":pid,"request_id":key});
        self.note = "";
        self.outcome = None;
        self.release = Some(Release {
            pid,
            generation,
            step: Step::Inspect(key),
            until: now + TIMEOUT,
        });
        Some(cmd)
    }

    pub fn decide_release(&mut self, deck: &Deck, approved: bool, now: Instant) -> Option<Value> {
        if let Some(issue) = self.release_issue(deck, now) {
            self.invalidate(issue);
            return None;
        }
        let r = self.release.as_mut()?;
        let Step::Review(view) = &r.step else {
            return None;
        };
        let id = Uuid::new_v4().to_string();
        let msg = json!({"type":"kernel:release:confirm","chat_id":self.owner,"generation":r.generation,
            "pid":r.pid,"request_id":id,"review_id":view.proof.as_str(),"approved":approved});
        r.step = Step::Confirm {
            key: id,
            approved,
            proof: view.proof.clone(),
        };
        r.until = now + TIMEOUT;
        Some(msg)
    }

    pub fn receive_release(&mut self, deck: &mut Deck, msg: &Value, now: Instant) {
        if !self
            .release
            .as_ref()
            .and_then(Release::pending)
            .is_some_and(|key| msg["request_id"] == key)
        {
            return;
        }
        if let Some(issue) = self.release_issue(deck, now) {
            self.invalidate(issue);
            return;
        }
        let Some(mut r) = self.release.take() else {
            return;
        };
        if msg["ok"] != true
            || msg["chat_id"] != self.owner
            || msg.get("error").is_some()
            || msg.as_object().is_none_or(|v| v.len() != 5)
        {
            self.invalidate(r.failure());
            return;
        }
        match &r.step {
            Step::Inspect(_) => {
                let view = &msg["review"];
                let until = r.until - TIMEOUT + Duration::from_secs(30);
                if msg["type"] == "kernel:release:reviewed"
                    && view["schema"] == "variant1.kernel-release.v1"
                    && view.as_object().is_some_and(|v| v.len() == 7)
                    && view["chat_id"] == self.owner
                    && view["generation"] == r.generation
                    && view["pid"] == r.pid
                    && view["expires_in_ms"] == 30000
                    && let Some(sequence) = view["history_sequence"].as_u64()
                    && let Some(key) = view["review_id"].as_str().filter(|s| hex(s, 48))
                {
                    r.step = Step::Review(Preview {
                        pid: r.pid,
                        generation: r.generation,
                        sequence,
                        until,
                        proof: Zeroizing::new(key.to_owned()),
                    });
                    r.until = until;
                    self.release = Some(r);
                } else {
                    self.invalidate(STALE);
                }
            }
            Step::Confirm {
                proof, approved, ..
            } => {
                if msg["type"] != "kernel:release:confirmed"
                    || msg["result"]
                        != json!({"review_id":proof.as_str(),
                    "pid":r.pid,"generation":r.generation,"status":if *approved {"closed"}else{"declined"}})
                {
                    self.invalidate(r.failure());
                } else if *approved {
                    deck.workers.remove(&self.owner);
                    deck.release_worker = None;
                    self.invalidate(CLOSED);
                } else {
                    self.note = DECLINED;
                }
            }
            Step::Review(_) => {}
        }
    }
}
