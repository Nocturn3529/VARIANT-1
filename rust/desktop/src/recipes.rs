mod catalog;
use crate::local_models::{Inventory, text};
use catalog::Book;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Action {
    Save(Option<usize>),
    Remove(usize),
    Launch(usize),
    Restart(usize),
    Stop(usize),
    Cancel,
}

impl Action {
    pub fn row(self) -> Option<usize> {
        match self {
            Self::Save(index) => index,
            Self::Cancel => None,
            Self::Remove(i) | Self::Launch(i) | Self::Restart(i) | Self::Stop(i) => Some(i),
        }
    }

    fn command(self) -> &'static str {
        match self {
            Self::Save(_) => "inference:recipe:save",
            Self::Remove(_) => "inference:recipe:remove",
            Self::Launch(_) => "inference:recipe:launch",
            Self::Restart(_) => "inference:runtime:restart",
            Self::Stop(_) => "inference:runtime:evict",
            Self::Cancel => "inference:recipe:cancel",
        }
    }

    fn reply(self) -> &'static str {
        match self {
            Self::Save(_) => "inference:recipe:saved",
            Self::Remove(_) => "inference:recipe:removed",
            Self::Launch(_) | Self::Restart(_) => "inference:runtime:process",
            Self::Stop(_) => "inference:recipes",
            Self::Cancel => "inference:recipe:cancelled",
        }
    }
}

#[derive(Default)]
pub(crate) struct Draft {
    pub index: Option<usize>,
    pub name: String,
    pub model: Option<usize>,
}

impl Draft {
    pub fn valid(&self, inventory: &Inventory) -> bool {
        let name = self.name.trim();
        text(name, 480)
            && name.chars().count() <= 120
            && self
                .model
                .and_then(|i| inventory.models.get(i))
                .is_some_and(|m| {
                    m.verified()
                        && m.path.chars().count() <= 1000
                        && m.projector.chars().count() <= 1000
                })
    }
}

#[derive(Clone, Copy)]
enum Request {
    Inventory,
    List,
    Change(Action),
}

struct Pending {
    id: String,
    request: Request,
    deadline: Instant,
}

#[derive(Default)]
pub(crate) struct Panel {
    pub models: Option<Inventory>,
    pub book: Option<Book>,
    pub draft: Option<Draft>,
    pub notice: Option<&'static str>,
    pub filter: String,
    review: Option<(Action, Instant, Value)>,
    pending: Option<Pending>,
    poll: Option<Instant>,
    checked_again: bool,
    launch_pending: bool,
}

impl Panel {
    pub fn review(&self) -> Option<Action> {
        self.review.as_ref().map(|r| r.0)
    }
    pub fn waiting(&self) -> bool {
        self.pending.is_some()
    }
    pub fn saving(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|p| matches!(p.request, Request::Change(_)))
    }
    pub fn polling(&self) -> bool {
        self.poll.is_some()
    }

    fn issue(&mut self, mut cmd: Value, request: Request, now: Instant) -> Value {
        let id = Uuid::new_v4().to_string();
        cmd["request_id"] = json!(id);
        self.pending = Some(Pending {
            id,
            request,
            deadline: now + Duration::from_secs(20),
        });
        cmd
    }

    fn read(&mut self, now: Instant) -> Value {
        self.book = None;
        self.models = None;
        self.poll = None;
        self.issue(json!({"type":"local-models:get"}), Request::Inventory, now)
    }

    pub fn refresh(&mut self, now: Instant) -> Option<Value> {
        if self.waiting() || self.review.is_some() || self.draft.is_some() {
            return None;
        }
        self.notice = None;
        self.launch_pending = false;
        self.checked_again = false;
        Some(self.read(now))
    }

    pub fn edit(&mut self, index: Option<usize>) {
        let (Some(book), Some(models)) = (&self.book, &self.models) else {
            return;
        };
        if self.review.is_some() || self.draft.is_some() || self.waiting() || !book.can_edit(index)
        {
            return;
        }
        let row = index.and_then(|i| book.rows.get(i));
        self.draft = Some(Draft {
            index,
            name: row.map(|r| r.name.clone()).unwrap_or_default(),
            model: row.and_then(|r| models.models.iter().position(|m| m.path == r.model)),
        });
        self.notice = None;
    }

    pub fn back(&mut self) {
        if self.review.take().is_none() {
            self.draft = None;
        }
    }

    fn command(&self, action: Action) -> Option<Value> {
        self.book
            .as_ref()?
            .command(self.models.as_ref()?, action, self.draft.as_ref())
    }

    pub fn choose(&mut self, action: Action, now: Instant) {
        if !self.waiting()
            && self.review.is_none()
            && self.draft.is_some() == matches!(action, Action::Save(_))
            && let Some(cmd) = self.command(action)
        {
            self.review = Some((action, now + Duration::from_secs(120), cmd));
            self.notice = None;
        }
    }

    pub fn confirm(&mut self, now: Instant) -> Option<Value> {
        self.expire(now);
        let (action, _, cmd) = self.review.take()?;
        if self.command(action).as_ref() != Some(&cmd) {
            self.unconfirmed();
            return None;
        }
        self.draft = None;
        self.poll = None;
        Some(self.issue(cmd, Request::Change(action), now))
    }

    fn unconfirmed(&mut self) {
        *self = Self {
            notice: Some("The recipe status is unconfirmed. Refresh before making another change."),
            ..Default::default()
        };
    }

    fn expire(&mut self, now: Instant) {
        if self.pending.as_ref().is_some_and(|p| p.deadline <= now)
            || self.review.as_ref().is_some_and(|r| r.1 <= now)
        {
            self.unconfirmed();
        }
    }

    pub fn tick(&mut self, now: Instant) -> Option<Value> {
        self.expire(now);
        if self.poll.is_some_and(|time| now >= time) && self.review.is_none() && !self.waiting() {
            return Some(self.read(now));
        }
        None
    }

    pub fn failed(&mut self, frame: &Value) -> bool {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| frame["request_id"] == p.id)
        {
            self.unconfirmed();
            return true;
        }
        false
    }

    pub fn receive(&mut self, frame: &Value, now: Instant) -> Option<Value> {
        self.expire(now);
        let current = self.pending.as_ref()?;
        if frame["request_id"] != current.id {
            return None;
        }
        let kind = frame["type"].as_str()?;
        match current.request {
            Request::Inventory if kind == "local-models:result" && frame["operation"] == "get" => {
                self.models = Inventory::parse(&frame["result"]);
                if frame["ok"] != true || self.models.is_none() {
                    self.unconfirmed();
                    return None;
                }
                return Some(self.issue(json!({"type":"inference:recipes"}), Request::List, now));
            }
            Request::List if kind == "inference:recipes" => {
                self.pending = None;
                let Some(book) = self.models.as_ref().and_then(|m| Book::parse(frame, m)) else {
                    self.unconfirmed();
                    return None;
                };
                if !book.guarded && frame["guarded_controls"] == true && !self.checked_again {
                    self.checked_again = true;
                    return Some(self.read(now));
                }
                if book.guarded && (!book.job.is_empty() || book.busy) {
                    self.poll = Some(now + Duration::from_secs(2));
                } else if self.launch_pending {
                    self.notice = None;
                    self.launch_pending = false;
                }
                self.checked_again = false;
                self.book = Some(book);
            }
            Request::Change(a) if kind == a.reply() => {
                self.notice = Some(match a {
                    Action::Save(index)
                        if frame["recipe"]["id"].as_str().is_some_and(|id| {
                            !id.is_empty()
                                && index.is_none_or(|i| {
                                    self.book.as_ref().is_some_and(|b| b.rows[i].id == id)
                                })
                        }) =>
                    {
                        self.filter.clear();
                        "Recipe saved."
                    }
                    Action::Remove(_) if frame["removed"] == true => {
                        "Recipe removed. Model files are unchanged."
                    }
                    Action::Stop(_)
                        if frame["active_recipe_id"] == ""
                            && frame["process"]["ready"] == false =>
                    {
                        "The local engine stopped."
                    }
                    Action::Launch(_) | Action::Restart(_)
                        if frame["job_id"].as_str().is_some_and(|s| text(s, 240)) =>
                    {
                        self.launch_pending = true;
                        "Launch requested."
                    }
                    Action::Cancel if frame["cancelled"] == true => "Cancellation requested.",
                    _ => "The host couldn’t confirm the change. Check the latest status.",
                });
                return Some(self.read(now));
            }
            _ => {}
        }
        None
    }
}
