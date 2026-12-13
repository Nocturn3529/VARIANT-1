use super::{stale, value};
use serde_json::{json, Value};
use tokio::sync::watch;

#[derive(Clone, Copy, PartialEq)]
enum State {
    Running,
    Pausing,
    Paused,
}

#[derive(Clone)]
pub struct Pause(watch::Sender<(State, u64)>);

impl Default for Pause {
    fn default() -> Self {
        Self(watch::channel((State::Running, 0)).0)
    }
}

impl Pause {
    pub fn snapshot(&self, sid: &str, run: &str, admission: &str) -> Value {
        let (state, revision) = *self.0.borrow();
        let label = if admission.is_empty() {
            "idle"
        } else {
            match state {
                State::Running => "running",
                State::Pausing => "pausing",
                State::Paused => "paused",
            }
        };
        json!({"type":"chat:pause_state","session_id":sid,"run_id":run,
            "admission_id":admission,"state":label,"pause_revision":revision})
    }

    pub fn request(
        &self,
        sid: &str,
        run: &str,
        admission: &str,
        msg: &Value,
        finalizing: bool,
    ) -> Value {
        let kind = value(msg, "type");
        let error =
            if stale(msg, run, admission) || msg.get("session_id").is_some_and(|id| id != sid) {
                Some("stale_run")
            } else if admission.is_empty() || run.is_empty() {
                Some("no_active_run")
            } else if finalizing {
                Some("active_turn_finalizing")
            } else if !matches!(kind, "chat:pause" | "chat:resume") {
                Some("invalid_pause_request")
            } else {
                let pause = kind == "chat:pause";
                self.0.send_if_modified(|(state, revision)| {
                    if (*state != State::Running) == pause {
                        return false;
                    }
                    *state = if pause {
                        State::Pausing
                    } else {
                        State::Running
                    };
                    *revision += 1;
                    true
                });
                None
            };
        let mut row = self.snapshot(sid, run, admission);
        row["accepted"] = error.is_none().into();
        if let Some(reason) = error {
            row["error"] = reason.into();
        }
        if let Some(key) = msg["request_id"].as_str().filter(|s| !s.is_empty()) {
            row["request_id"] = key.into();
        }
        row
    }

    pub fn boundary(&self, sid: &str, run: &str, admission: &str) -> Option<Value> {
        self.0
            .send_if_modified(|(state, revision)| {
                if *state != State::Pausing {
                    return false;
                }
                *state = State::Paused;
                *revision += 1;
                true
            })
            .then(|| {
                let mut row = self.snapshot(sid, run, admission);
                row["accepted"] = true.into();
                row
            })
    }

    pub async fn wait(&self) {
        let mut listener = self.0.subscribe();
        let _ = listener
            .wait_for(|(state, _)| *state != State::Paused)
            .await;
    }
}
