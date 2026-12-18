use super::{Context, Request, Result, FAILED};
use anyhow::ensure;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, watch};

struct Owner {
    peer: String,
    id: String,
    cancel: watch::Sender<bool>,
    enrollment: Option<super::subscription::google::Enrollment>,
}

#[derive(Default)]
struct State {
    stopped: bool,
    waiting: HashMap<String, Owner>,
    used: HashMap<String, HashSet<String>>,
}

#[derive(Clone, Default)]
pub(super) struct Owners(Arc<Mutex<State>>);

pub(super) struct Ticket {
    owners: Owners,
    peer: String,
    request: Request,
    cancelled: watch::Receiver<bool>,
    pub(super) out: mpsc::Sender<Value>,
}

impl Owners {
    pub(super) fn claim(
        &self,
        peer: &str,
        request: &Request,
        out: mpsc::Sender<Value>,
    ) -> Result<Option<Ticket>> {
        let mut state = self.0.lock().ok().context(FAILED)?;
        ensure!(!state.stopped && !out.is_closed(), FAILED);
        if state.waiting.contains_key(&request.provider) {
            return Ok(None);
        }
        let requests = state.used.entry(peer.into()).or_default();
        ensure!(
            requests.len() < 4096 && requests.insert(request.id.clone()),
            FAILED
        );
        let (cancel, cancelled) = watch::channel(false);
        state.waiting.insert(
            request.provider.clone(),
            Owner {
                peer: peer.into(),
                id: request.id.clone(),
                cancel,
                enrollment: request.enrollment.clone(),
            },
        );
        Ok(Some(Ticket {
            owners: self.clone(),
            peer: peer.into(),
            request: request.clone(),
            cancelled,
            out,
        }))
    }

    pub(super) fn cancel(&self, peer: &str, request: &Request) -> Option<bool> {
        let mut state = self.0.lock().ok()?;
        let entry = state.waiting.get(&request.provider)?;
        if entry.peer != peer || entry.id != request.id {
            return None;
        }
        let owner = state.waiting.remove(&request.provider)?;
        let sent = owner.enrollment.is_some_and(|e| e.cancel());
        owner.cancel.send_replace(true);
        Some(sent)
    }

    pub(super) fn end(&self, peer: Option<&str>) {
        if let Ok(mut state) = self.0.lock() {
            if let Some(peer) = peer {
                state.used.remove(peer);
            } else {
                state.stopped = true;
                state.used.clear();
            }
            state.waiting.retain(|_, entry| {
                if peer.is_some_and(|id| id != entry.peer) {
                    return true;
                }
                if let Some(enrollment) = &entry.enrollment {
                    enrollment.cancel();
                }
                entry.cancel.send_replace(true);
                false
            });
        }
    }

    pub(super) fn idle(&self, provider: &str) -> bool {
        self.0
            .lock()
            .is_ok_and(|s| !s.stopped && !s.waiting.contains_key(provider))
    }
}

impl Ticket {
    fn current(&self, state: &State) -> bool {
        state
            .waiting
            .get(&self.request.provider)
            .is_some_and(|owner| {
                owner.peer == self.peer
                    && owner.id == self.request.id
                    && owner.cancel.subscribe().same_channel(&self.cancelled)
            })
    }
    pub(super) fn live(&self) -> bool {
        !self.out.is_closed() && self.owners.0.lock().is_ok_and(|state| self.current(&state))
    }
    pub(super) fn cancellation(&self) -> watch::Receiver<bool> {
        self.cancelled.clone()
    }

    pub(super) fn commit<T>(&self, save: impl FnOnce() -> Result<T>) -> Result<T> {
        let mut state = self.owners.0.lock().ok().context(FAILED)?;
        ensure!(self.current(&state) && !self.out.is_closed(), FAILED);
        let result = save()?;
        state.waiting.remove(&self.request.provider);
        Ok(result)
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        if let Ok(mut state) = self.owners.0.lock() {
            if self.current(&state) {
                state.waiting.remove(&self.request.provider);
            }
        }
    }
}
