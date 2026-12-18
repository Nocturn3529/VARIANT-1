use super::*;

pub struct Control {
    owner: std::sync::Weak<Inner>,
    pub(super) revision: u64,
    action: Action,
    pub(super) record: Option<Key>,
}

impl Inner {
    pub(super) fn controls(&self, state: &State) -> Value {
        let mut view = self.status(state);
        let mut actions = Vec::new();
        let cfg = &state.cfg;
        if !state.closed && state.active.is_none() && cfg.local.is_some() {
            if cfg.selected {
                actions.push("check");
            }
            if cfg.managed && state.live.running.is_some() {
                actions.push("stop");
            } else if cfg.selected && cfg.managed && !state.live.ready && !self.runtimes.is_empty()
            {
                actions.push("start");
            }
        }
        view["allowed_actions"] = actions.into();
        view
    }
}

impl ManagedSearxng {
    pub fn controls(&self) -> Value {
        self.0.controls(&self.0.state())
    }

    pub fn review(&self, name: &str, expected: &str) -> Result<(Control, Value)> {
        let state = self.0.state();
        let mut view = self.0.controls(&state);
        ensure!(
            view["base_url"] == expected
                && view["allowed_actions"]
                    .as_array()
                    .is_some_and(|rows| rows.iter().any(|row| row == name)),
            CANCELLED
        );
        let action = match name {
            "check" => Action::Probe,
            "start" => Action::Start(true),
            "stop" => Action::Stop,
            _ => bail!(CANCELLED),
        };
        let record = if state.cfg.managed {
            self.0.profile.record()?
        } else {
            None
        };
        if let Some(running) = &state.live.running {
            ensure!(record.as_ref() == Some(running), CANCELLED);
        }
        if let Some(key) = &record {
            view["runtime"] = self.0.runtime(key)?.kind.into();
        }
        Ok((
            Control {
                record,
                owner: Arc::downgrade(&self.0),
                revision: state.revision,
                action,
            },
            view,
        ))
    }

    pub async fn apply(&self, control: Control) -> Result<Value> {
        ensure!(control.owner.ptr_eq(&Arc::downgrade(&self.0)), CANCELLED);
        self.dispatch(control.action, Some(control)).await
    }
}
