mod form;
mod view;
use super::*;
use form::{Form, Plan, identifier};
use serde_json::json;
use std::time::Instant;
use uuid::Uuid;

const UNKNOWN: &str = "Couldn’t confirm the result. Refresh the server list before making changes.";
const BAD: &str = "The host declined this request. Check the server and its settings.";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    List,
    Preview,
    Connect,
    Disconnect,
    Remove,
}
impl Action {
    fn name(self) -> &'static str {
        match self {
            Self::List => "list",
            Self::Preview => "preview",
            Self::Connect => "connect",
            Self::Disconnect => "disconnect",
            Self::Remove => "remove",
        }
    }
}
struct Request {
    id: String,
    server: String,
    action: Action,
    expires: Instant,
}
enum Review {
    Connect(Plan),
    Disconnect,
    Remove,
}
struct Check {
    review_id: Option<String>,
    server: String,
    expires: Instant,
    review: Review,
}
struct Server {
    id: String,
    state: &'static str,
}
impl Server {
    fn read(v: &Value) -> Option<Self> {
        let id = v["server_id"].as_str().filter(|s| identifier(s))?;
        let state = match v["status"].as_str()? {
            "connected" => "Connected",
            "disconnected" => "Disconnected",
            "busy" => "In use",
            "error" => "Check configuration",
            _ => "Unavailable",
        };
        Some(Self {
            id: id.into(),
            state,
        })
    }
}

pub(super) struct Panel {
    trial: bool,
    owner: String,
    epoch: u64,
    project: String,
    form: Form,
    entries: Option<Vec<Server>>,
    pending: Option<Request>,
    check: Option<Check>,
    status: &'static str,
    uncertain: bool,
}

pub(super) fn trial_blocked(msg: &Value) -> bool {
    match msg["type"].as_str() {
        Some("mcp-v2:catalog") => false,
        Some("mcp-v2:server") => {
            !matches!(msg["action"].as_str(), Some("list" | "status" | "preview"))
        }
        Some(kind) => kind.starts_with("mcp-v2:"),
        None => false,
    }
}

fn project(deck: &Deck) -> Option<&str> {
    deck.sessions
        .iter()
        .find(|s| s.id == deck.active && !s.archived)
        .map(|s| s.root.as_str())
}

fn idle(deck: &Deck) -> bool {
    deck.ready()
        && !deck.questions.pending(&deck.active)
        && deck
            .current()
            .is_some_and(|c| c.pending.is_none() && c.controls_idle())
}

impl Panel {
    pub(super) fn editing(&self) -> bool {
        !self.form.destination.is_empty()
            || !self.form.arguments.is_empty()
            || !self.form.bindings.is_empty()
            || (!self.form.server.is_empty()
                && !self
                    .entries
                    .as_ref()
                    .is_some_and(|rows| rows.iter().any(|row| row.id == self.form.server)))
    }

    pub(super) fn saving(&self) -> bool {
        self.pending.as_ref().is_some_and(|r| {
            matches!(
                r.action,
                Action::Connect | Action::Disconnect | Action::Remove
            )
        })
    }

    pub(super) fn open(deck: &Deck, trial: bool) -> Option<Self> {
        if !deck.ready() {
            return None;
        }
        Some(Self {
            trial,
            owner: deck.active.clone(),
            epoch: deck.epoch,
            project: project(deck)?.into(),
            form: Form::default(),
            entries: None,
            pending: None,
            check: None,
            status: "",
            uncertain: false,
        })
    }
    fn bound(&self, deck: &Deck) -> bool {
        deck.epoch != 0
            && self.epoch == deck.epoch
            && self.owner == deck.active
            && deck.switching.is_none()
            && project(deck) == Some(self.project.as_str())
    }
    fn fail(&mut self, msg: &'static str) {
        self.uncertain |= self.pending.as_ref().is_some_and(|p| {
            matches!(
                p.action,
                Action::Connect | Action::Remove | Action::Disconnect
            )
        });
        self.pending = None;
        self.check = None;
        self.status = msg;
    }
    pub(super) fn tick(&mut self, deck: &Deck, now: Instant) -> bool {
        if !self.bound(deck) {
            self.fail("");
            return false;
        }
        if self.pending.as_ref().is_some_and(|p| now >= p.expires) {
            self.fail(UNKNOWN);
        }
        if self
            .check
            .as_ref()
            .is_some_and(|c| now >= c.expires || !idle(deck))
        {
            self.fail("Review expired. Check the details again.");
        }
        true
    }
    fn issue(&mut self, action: Action, server: String, now: Instant) -> Value {
        let id = Uuid::new_v4().to_string();
        let mut msg = json!({"type":"mcp-v2:server","request_id":id,"action":action.name(),"chat_id":self.owner});
        if action != Action::List {
            msg["server_id"] = json!(server);
        }
        self.pending = Some(Request {
            id,
            server,
            action,
            expires: now + Duration::from_secs(30),
        });
        self.status = "";
        msg
    }
    fn prepare(&mut self, deck: &Deck, action: Action, now: Instant) -> Option<Value> {
        if !self.tick(deck, now) || self.pending.is_some() || self.check.is_some() || !deck.ready()
        {
            return None;
        }
        if action == Action::List {
            return Some(self.issue(action, String::new(), now));
        }
        if self.trial || !idle(deck) || self.uncertain {
            return None;
        }
        let server = self.form.server.clone();
        let review = match action {
            Action::Preview => {
                let plan = match self.form.plan() {
                    Ok(p) => p,
                    Err(e) => {
                        self.status = e;
                        return None;
                    }
                };
                let mut cmd = self.issue(action, server, now);
                cmd["spec"] = plan.spec;
                return Some(cmd);
            }
            Action::Disconnect | Action::Remove
                if self.entries.as_ref()?.iter().any(|s| s.id == server) =>
            {
                if action == Action::Disconnect {
                    Review::Disconnect
                } else {
                    Review::Remove
                }
            }
            _ => return None,
        };
        self.check = Some(Check {
            server,
            review_id: None,
            review,
            expires: now + Duration::from_secs(60),
        });
        self.status = "";
        None
    }
    fn confirm(&mut self, deck: &Deck, now: Instant) -> Option<Value> {
        if self.trial {
            self.check = None;
            return None;
        }
        if !self.tick(deck, now) || !idle(deck) || self.pending.is_some() || self.uncertain {
            return None;
        }
        let check = self.check.take()?;
        if check.server != self.form.server {
            return None;
        }
        let cmd = match check.review {
            Review::Connect(plan) => {
                if !plan.filled() || self.form.plan().ok()?.spec != plan.spec {
                    return None;
                }
                let mut cmd = self.issue(Action::Connect, check.server, now);
                cmd["review_id"] = check.review_id?.into();
                cmd["approved"] = true.into();
                plan.attach(&mut cmd);
                cmd
            }
            Review::Disconnect => self.issue(Action::Disconnect, check.server, now),
            Review::Remove => self.issue(Action::Remove, check.server, now),
        };
        Some(cmd)
    }
    pub(super) fn failed(&mut self, frame: &Value) -> bool {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| frame["request_id"] == p.id)
        {
            self.fail(UNKNOWN);
            true
        } else {
            false
        }
    }

    pub(super) fn receive(&mut self, deck: &Deck, frame: &Value, now: Instant) {
        if !self.tick(deck, now) {
            return;
        }
        let Some(req) = &self.pending else { return };
        if frame["request_id"] != req.id
            || frame["schema"] != "variant1.extension-command.v2"
            || frame["operation"] != "mcp.server"
            || frame["chat_id"] != self.owner
        {
            return;
        }
        if frame["type"] == "extension-v2:rejected" {
            self.fail(BAD);
            return;
        }
        if frame["type"] != "extension-v2:accepted" {
            return;
        }
        let data = &frame["result"];
        if req.action != Action::List && data["server_id"] != req.server {
            self.fail(UNKNOWN);
            return;
        }
        let status = match req.action {
            Action::List => {
                let Some(list) = data
                    .as_array()
                    .filter(|rows| rows.len() <= 4096)
                    .and_then(|rows| rows.iter().map(Server::read).collect::<Option<Vec<_>>>())
                else {
                    self.fail(UNKNOWN);
                    return;
                };
                self.entries = Some(list);
                self.uncertain = false;
                ""
            }
            Action::Preview if !self.trial && idle(deck) && self.form.server == req.server => {
                let Ok(plan) = self.form.plan() else {
                    self.fail(BAD);
                    return;
                };
                if data["spec_digest"] != plan.digest {
                    self.fail("Server details changed. Review them again.");
                    return;
                }
                let Some(id) = data["review_id"]
                    .as_str()
                    .filter(|id| id.len() == 48 && id.bytes().all(|b| b.is_ascii_hexdigit()))
                else {
                    self.fail(BAD);
                    return;
                };
                let Some(ms) = data["remaining_ms"]
                    .as_u64()
                    .filter(|ms| (1..=120_000).contains(ms))
                else {
                    self.fail(BAD);
                    return;
                };
                self.check = Some(Check {
                    server: req.server.clone(),
                    review_id: Some(id.into()),
                    review: Review::Connect(plan),
                    expires: now + Duration::from_millis(ms),
                });
                ""
            }
            Action::Connect
                if data["status"] == "connected"
                    && data["transport"] == self.form.transport.kind() =>
            {
                self.update(&req.server.clone(), Some("Connected"));
                "Connected for this chat."
            }
            Action::Disconnect if data["status"] == "disconnected" => {
                self.update(&req.server.clone(), Some("Disconnected"));
                "Disconnected."
            }
            Action::Remove if data["status"] == "removed" && data["removed"] == true => {
                self.update(&req.server.clone(), None);
                self.form = Form::default();
                "Removed from this profile."
            }
            _ => {
                self.fail(UNKNOWN);
                return;
            }
        };
        self.pending = None;
        self.status = status;
    }
    fn update(&mut self, id: &str, state: Option<&'static str>) {
        let entries = self.entries.get_or_insert_default();
        entries.retain(|s| s.id != id);
        if let Some(state) = state {
            entries.insert(
                0,
                Server {
                    id: id.to_owned(),
                    state,
                },
            );
        }
    }
}
#[cfg(feature = "smoke")]
impl Panel {
    pub(crate) fn progress(&self) -> &'static str {
        if self.pending.is_some() {
            return "pending";
        }
        if let Some(check) = &self.check {
            return match &check.review {
                Review::Connect(p) if p.filled() => "filled",
                Review::Connect(_) => "empty",
                Review::Disconnect => "disconnect",
                Review::Remove => "remove",
            };
        }
        if self.entries.as_ref().is_some_and(Vec::is_empty) && self.status.is_empty() {
            return "no servers";
        }
        self.status
    }
}
#[cfg(test)]
mod tests;
