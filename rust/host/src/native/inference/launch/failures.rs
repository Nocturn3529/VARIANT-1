use super::{field, State};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, VecDeque},
    time::{Duration, Instant},
};

const WINDOW: Duration = Duration::from_secs(300);
const LIMIT: usize = 3;

#[derive(Default)]
pub(super) struct Recent(BTreeMap<String, VecDeque<Instant>>);

impl Recent {
    fn clear_expired(&mut self, now: Instant) {
        self.0.retain(|_, records| {
            records.retain(|at| now.saturating_duration_since(*at) <= WINDOW);
            !records.is_empty()
        });
    }

    pub(super) fn add(&mut self, id: &str, at: Instant) {
        if Instant::now().saturating_duration_since(at) > WINDOW {
            return;
        }
        let history = self.0.entry(id.to_owned()).or_default();
        if history.len() == 8 {
            history.pop_front();
        }
        history.push_back(at);
    }

    pub(super) fn blocked(&self, id: &str) -> bool {
        self.0.get(id).is_some_and(|list| list.len() >= LIMIT)
    }

    pub(super) fn snapshot(&self, id: &str) -> Value {
        json!({"failures":self.0.get(id).map_or(0,VecDeque::len),"blocked":self.blocked(id),"window_s":WINDOW.as_secs()})
    }
}

impl State {
    pub(super) fn observe(&mut self) {
        self.failures.clear_expired(Instant::now());
        if let Some((active, at)) = self
            .active
            .as_ref()
            .and_then(|a| a.instance.unexpected_exit().map(|at| (a, at)))
        {
            let id = field(&active.row, "id").to_owned();
            self.active = None;
            self.last_error = "Local model process exited unexpectedly.".into();
            self.failures.add(&id, at);
            self.record(&id, "Model process exited unexpectedly");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_failures_for_the_same_recipe_in_the_rolling_window_block_launch() {
        let mut recent = Recent::default();
        let origin = Instant::now();
        for n in [0, 1, 5] {
            recent.add("alpha", origin + Duration::from_secs(n));
        }
        recent.add("beta", origin);
        recent.clear_expired(origin + WINDOW);
        assert!(recent.blocked("alpha"));
        assert!(!recent.blocked("beta"));
        recent.clear_expired(origin + WINDOW + Duration::from_millis(1));
        assert_eq!(
            recent.snapshot("alpha"),
            json!({"failures":2,"blocked":false,"window_s":300})
        );
        recent.clear_expired(origin + WINDOW + Duration::from_secs(6));
        assert!(recent.0.is_empty());
    }
}
