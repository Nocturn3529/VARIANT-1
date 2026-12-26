mod rows;
#[cfg(test)]
mod tests;

use super::{Deck, Duration, Instant, Value, json, nonce};
pub(crate) use rows::{Agent, Detail, Snapshot};

const STALE: &str = "Agent activity changed. Refresh the list to inspect the current run.";
const UNAVAILABLE: &str = "Agent details are unavailable. Refresh to check again.";

struct Read {
    request: String,
    index: Option<usize>,
    started: Instant,
}
#[derive(Default)]
pub(crate) struct Inspection {
    state: Option<Box<State>>,
}
pub(crate) struct State {
    owner: String,
    epoch: u64,
    revision: u64,
    activity_revision: u64,
    pending: Option<Read>,
    pub snapshot: Option<Snapshot>,
    pub detail: Option<Detail>,
    pub notice: &'static str,
}
impl State {
    fn invalidate(&mut self, notice: &'static str) {
        self.pending = None;
        self.snapshot = None;
        self.detail = None;
        self.notice = notice;
    }
    fn accept(&mut self, msg: &Value, index: Option<usize>) -> Option<()> {
        let revision = rows::revision(&msg["revision"])?;
        if revision < self.revision {
            return None;
        }
        if let Some(index) = index {
            if revision != self.revision {
                self.revision = revision;
                self.invalidate(STALE);
                return Some(());
            }
            let selected = self.snapshot.as_ref()?.rows.get(index)?;
            let activity = rows::revision(&msg["activity_revision"])?;
            if activity < self.activity_revision {
                return None;
            }
            let detail = Detail::parse(msg, &self.owner, selected, index)?;
            self.detail = Some(detail);
            self.activity_revision = activity;
        } else {
            self.snapshot = Some(Snapshot::parse(msg, &self.owner)?);
            self.revision = revision;
        }
        self.notice = "";
        Some(())
    }
}
impl Inspection {
    pub fn clear(&mut self) {
        self.state = None
    }
    pub fn state(&self) -> Option<&State> {
        self.state.as_deref()
    }
    pub fn waiting(&self) -> bool {
        self.state().is_some_and(|s| s.pending.is_some())
    }
    pub fn back(&mut self) {
        if let Some(state) = self.state.as_deref_mut() {
            state.detail = None;
        }
    }
    pub(super) fn failed(&mut self, cmd: &Value) -> bool {
        let Some(state) = self.state.as_deref_mut() else {
            return false;
        };
        if cmd["session_id"] == state.owner
            && state
                .pending
                .as_ref()
                .is_some_and(|r| cmd["request_id"] == r.request)
        {
            state.invalidate(UNAVAILABLE);
            return true;
        }
        false
    }
    pub(super) fn expire(&mut self, now: Instant) {
        if let Some(state) = self.state.as_deref_mut()
            && state
                .pending
                .as_ref()
                .is_some_and(|r| now.duration_since(r.started) >= Duration::from_secs(15))
        {
            state.invalidate("The read timed out. Refresh to check again.");
        }
    }
    pub(super) fn receive(&mut self, msg: &Value, epoch: u64, now: Instant) {
        self.expire(now);
        let Some(state) = self.state.as_deref_mut() else {
            return;
        };
        if epoch != state.epoch
            || msg["session_id"] != state.owner
            || msg.get("chat_id").is_some_and(|v| v != &state.owner)
        {
            return;
        }
        if msg["type"] == "children:changed" {
            if msg["schema"] == "variant1.children-changed.v1"
                && let Some(revision) = rows::revision(&msg["revision"])
                && revision > state.revision
            {
                state.revision = revision;
                state.invalidate(STALE);
            }
            return;
        }
        if state
            .pending
            .as_ref()
            .is_none_or(|read| msg["request_id"] != read.request)
        {
            return;
        }
        let pending = state.pending.take().unwrap();
        if state.accept(msg, pending.index).is_none() {
            state.invalidate(UNAVAILABLE)
        }
    }
}

pub(crate) fn pinned_read(owner: &str, cmd: &Value) -> bool {
    if owner.is_empty()
        || cmd["session_id"] != owner
        || cmd["request_id"]
            .as_str()
            .is_none_or(|s| uuid::Uuid::parse_str(s).is_err())
    {
        return false;
    }
    let Some(obj) = cmd.as_object() else {
        return false;
    };
    match cmd["type"].as_str() {
        Some("children:snapshot:get") => obj.len() == 4 && cmd["limit"] == 100,
        Some("children:detail:get") => {
            obj.len() == 5 && cmd["limit"] == 50 && rows::token(&cmd["child_id"]).is_some()
        }
        _ => false,
    }
}

impl Deck {
    pub(crate) fn agent_count(&self) -> Option<u64> {
        let state = self.agents.state()?;
        if state.owner != self.active || self.epoch == 0 || state.epoch != self.epoch {
            return None;
        }
        Some(state.snapshot.as_ref()?.active)
    }

    pub fn read_agents(&mut self, index: Option<usize>) -> Option<Value> {
        if !self.ready() || !self.recovery.native || self.active.is_empty() || self.agents.waiting()
        {
            return None;
        }
        let state = self.agents.state.get_or_insert_with(|| {
            Box::new(State {
                owner: self.active.clone(),
                epoch: self.epoch,
                revision: 0,
                activity_revision: 0,
                pending: None,
                snapshot: None,
                detail: None,
                notice: "",
            })
        });
        if state.epoch != self.epoch || state.owner != self.active {
            self.agents.clear();
            return None;
        }
        let request = nonce();
        let cmd = if let Some(index) = index {
            let row = state.snapshot.as_ref()?.rows.get(index)?;
            if row.cleanup.is_some() {
                return None;
            }
            json!({"type":"children:detail:get","session_id":self.active,"request_id":request,"child_id":row.id,"limit":50})
        } else {
            state.snapshot = None;
            json!({"type":"children:snapshot:get","session_id":self.active,"request_id":request,"limit":100})
        };
        state.notice = "";
        state.detail = None;
        state.pending = Some(Read {
            request,
            index,
            started: Instant::now(),
        });
        Some(cmd)
    }
}
