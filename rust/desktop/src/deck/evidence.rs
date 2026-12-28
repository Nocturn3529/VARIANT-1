//! On-demand readings of one saved run, and at most two in-memory snapshots.
//! Never use answer text, position, or a Python execution number as identity.
use super::{Deck, Line, Value, json, nonce};
use crate::library::project::Binding;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

mod wire;
pub(crate) use wire::{Action, Item, Kind, Report, Status, Verification};
#[cfg(test)]
pub(crate) mod tests;

const TIMEOUT: Duration = Duration::from_secs(15);

#[derive(PartialEq)]
struct Owner {
    session: String,
    branch: String,
    root: String,
    revision: i64,
    epoch: u64,
}

#[derive(Default)]
pub(crate) struct Evidence {
    owner: Option<Owner>,
    lifetime: Arc<()>,
    pub(crate) panel: Option<Panel>,
    pub(crate) pins: Vec<Pin>,
}

// Review can stay open across a branch or project rebind at the same root.
// A filter must never keep its old session alive.
#[derive(Clone)]
pub(crate) struct ReviewTarget {
    pub path: String,
    pub lifetime: Weak<()>,
}

impl Item {
    pub(crate) fn review_path(&self) -> Option<&str> {
        if self.status == Status::Ok
            && matches!(self.kind, Kind::Patch | Kind::Artifact)
            && matches!(
                self.verification,
                Some(Verification::Current | Verification::Changed | Verification::Missing)
            )
        {
            self.path.as_deref()
        } else {
            None
        }
    }
}

pub(crate) struct Pin {
    pub run: String,
    pub item: Item,
    pub outdated: bool,
}

pub(crate) struct Panel {
    pub run: String,
    pub state: State,
}

pub(crate) enum State {
    Loading { request: String, until: Instant },
    Ready(Report),
    Unavailable,
}

pub(crate) enum Intent {
    Read(String),
    Close,
    Pin { run: String, id: String },
    Remove(usize),
}

pub(super) fn valid_run(id: &str) -> bool {
    !id.is_empty() && id.len() <= 512 && id.trim() == id && !id.chars().any(char::is_control)
}

pub(crate) fn pinned_read(owner: &str, cmd: &Value) -> bool {
    !owner.is_empty()
        && cmd.as_object().is_some_and(|row| row.len() == 4)
        && cmd["type"] == "chat:changes:get"
        && cmd["session_id"] == owner
        && cmd["run_id"].as_str().is_some_and(valid_run)
        && cmd["request_id"].as_str().is_some_and(|s| {
            (1..=128).contains(&s.len())
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
        })
}

impl Line {
    pub(crate) fn evidence_run(&self, owner: &str) -> Option<&str> {
        if self.user || self.omitted {
            return None;
        }
        self.meta.run(owner)
    }
}

impl Evidence {
    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(super) fn bind(&mut self, session: &Value, epoch: u64, enabled: bool) {
        let scope = || {
            Some(Owner {
                session: session["id"].as_str().filter(|s| !s.is_empty())?.into(),
                root: session["project"]["root"]
                    .as_str()
                    .unwrap_or_default()
                    .into(),
                branch: session["branch_id"]
                    .as_str()
                    .filter(|s| valid_run(s))?
                    .into(),
                revision: session["project_revision"].as_i64().filter(|n| *n >= 0)?,
                epoch,
            })
        };
        let owner = (enabled && epoch > 0 && Binding::read(session) == Binding::Local)
            .then(scope)
            .flatten();
        if self.owner != owner {
            self.clear();
            self.owner = owner;
        }
    }

    pub(crate) fn waiting(&self) -> bool {
        matches!(
            self.panel.as_ref().map(|p| &p.state),
            Some(State::Loading { .. })
        )
    }

    fn settle(&mut self, report: Option<Report>) {
        if let Some(panel) = &mut self.panel {
            for pin in self.pins.iter_mut().filter(|p| p.run == panel.run) {
                // A newer observation can invalidate a pin, never silently replace it.
                pin.outdated = !report.as_ref().is_some_and(|r| r.items.contains(&pin.item));
            }
            panel.state = report.map_or(State::Unavailable, State::Ready);
        }
    }

    pub(super) fn expire(&mut self, now: Instant) {
        if let Some(panel) = &mut self.panel
            && matches!(&panel.state, State::Loading { until, .. } if now >= *until)
        {
            self.settle(None);
        }
    }

    pub(super) fn failed(&mut self, value: &Value) -> bool {
        if let Some(panel) = &mut self.panel
            && matches!(&panel.state, State::Loading { request, .. } if value["request_id"] == *request)
            && self
                .owner
                .as_ref()
                .is_some_and(|o| value.get("session_id").is_none_or(|v| v == &o.session))
        {
            self.settle(None);
            return true;
        }
        false
    }

    fn pin(&mut self, run: String, id: &str) {
        let Some(Panel {
            run: shown,
            state: State::Ready(report),
        }) = &self.panel
        else {
            return;
        };
        if *shown != run
            || self.pins.len() >= 2
            || self.pins.iter().any(|p| p.run == run && p.item.id == id)
        {
            return;
        }
        if let Some(item) = report.items.iter().find(|i| i.id == id) {
            self.pins.push(Pin {
                run,
                item: item.clone(),
                outdated: false,
            });
        }
    }
}

impl Deck {
    pub(crate) fn evidence_project(&self) -> bool {
        let Some(owner) = self.evidence_view().and_then(|view| view.owner.as_ref()) else {
            return false;
        };
        let mut sessions = self.sessions.iter().filter(|row| row.id == owner.session);
        !owner.root.is_empty()
            && sessions.next().is_some_and(|row| {
                !row.archived
                    && self.local_project(row)
                    && row.root == owner.root
                    && row.project_revision == Some(owner.revision)
            })
            && sessions.next().is_none()
    }

    pub(crate) fn review_target(&self, run: &str, id: &str) -> Option<ReviewTarget> {
        if !self.evidence_project() || !self.displayed_run(run) {
            return None;
        }
        let panel = self.evidence.panel.as_ref().filter(|p| p.run == run)?;
        let State::Ready(report) = &panel.state else {
            return None;
        };
        let path = report
            .items
            .iter()
            .find(|row| row.id == id)?
            .review_path()?;
        Some(ReviewTarget {
            path: path.to_owned(),
            lifetime: Arc::downgrade(&self.evidence.lifetime),
        })
    }

    pub(crate) fn evidence_view(&self) -> Option<&Evidence> {
        let owner = self.evidence.owner.as_ref()?;
        (self.turn_changes
            && self.recovery.native
            && self.ready()
            && self.match_window().is_none()
            && self.epoch == owner.epoch
            && self.active == owner.session
            && self
                .current()
                .is_some_and(|c| !c.history_unavailable && c.binding == Binding::Local))
        .then_some(&self.evidence)
    }

    fn displayed_run(&self, run: &str) -> bool {
        let Some(chat) = self.current() else {
            return false;
        };
        let lines = self
            .earlier_lines()
            .map_or(chat.lines.as_slice(), |(lines, _)| lines);
        !chat.pending.as_ref().is_some_and(|p| p.run == run)
            && lines
                .iter()
                .any(|line| line.evidence_run(&self.active) == Some(run))
    }

    pub(crate) fn evidence_action(&mut self, action: Intent, now: Instant) -> Option<Value> {
        self.evidence_view()?;
        match action {
            Intent::Read(run) if self.displayed_run(&run) => {
                let request = nonce();
                let command = json!({"type":"chat:changes:get","request_id":request,
                    "session_id":self.active,"run_id":run});
                self.evidence.panel = Some(Panel {
                    run,
                    state: State::Loading {
                        request,
                        until: now + TIMEOUT,
                    },
                });
                return Some(command);
            }
            Intent::Pin { run, id } if self.displayed_run(&run) => self.evidence.pin(run, &id),
            Intent::Close => self.evidence.panel = None,
            Intent::Remove(i) if i < self.evidence.pins.len() => {
                self.evidence.pins.remove(i);
            }
            _ => (),
        }
        None
    }

    pub(super) fn receive_evidence(&mut self, msg: &Value, now: Instant) {
        let Some(view) = self.evidence_view() else {
            return;
        };
        let Some(Panel {
            run,
            state: State::Loading { request, until },
        }) = &view.panel
        else {
            return;
        };
        if msg["session_id"] != self.active
            || msg["run_id"] != *run
            || msg["request_id"] != *request
        {
            return;
        }
        let report = view
            .owner
            .as_ref()
            .filter(|_| now < *until && self.displayed_run(run))
            .and_then(|owner| Report::parse(msg, &owner.branch, owner.revision));
        self.evidence.settle(report);
    }
}
