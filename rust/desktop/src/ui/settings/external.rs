use super::*;
mod data;
mod export;
#[cfg(test)]
mod tests;
mod view;
use data::{CHUNK, Detail, Filter, KINDS, LIMIT, Page as Records, Status, Views};

const UNKNOWN: &str = "The save wasn’t confirmed. Reload the view list to check for a new copy.";
const UNAVAILABLE: &str =
    "This request couldn’t be verified. Reload the list to check the available views.";
const TIMEOUT: Duration = Duration::from_secs(30);

#[cfg(feature = "smoke")]
impl Settings {
    pub(crate) fn context_step(&self) -> Option<(&'static str, &str)> {
        let p = self.external.as_ref()?;
        if p.pending.is_some() {
            return Some(("waiting", ""));
        }
        assert!(!matches!(p.notice, UNKNOWN | UNAVAILABLE));
        if p.reviewing {
            assert!(p.selected.is_none());
            return Some(("review", ""));
        }
        let Some(view) = &p.selected else {
            let list = p.views.as_ref().expect("Missing view list");
            assert!(list.cursor.is_none());
            return Some(match list.rows.as_slice() {
                [] => ("empty", ""),
                [(id, _)] => ("listed", id),
                _ => panic!("Unexpected saved views"),
            });
        };
        assert_eq!(view.counts, [2, 0, 0]);
        let Some(page) = &p.records else {
            return Some((
                if p.query == "Cobalt" {
                    "query"
                } else {
                    "status"
                },
                &view.id,
            ));
        };
        assert!(page.cursor.is_none() && page.incomplete == 0);
        let first = &page.records[0];
        assert_eq!(first.kind, "message");
        assert_eq!(first.key, "message:m0");
        assert_eq!(first.preview, "Cobalt entry Δ — local note");
        let phase = if let Some(detail) = &p.detail {
            assert_eq!(detail.text, first.preview);
            assert!(detail.next.is_none());
            "detail"
        } else if page.filter.query.as_deref() == Some("Cobalt") {
            assert_eq!(page.records.len(), 1);
            assert_eq!(first.offset, Some(0));
            "search"
        } else {
            assert_eq!(page.records.len(), 2);
            assert_eq!(page.records[1].preview, "Saved fixture response");
            "read"
        };
        Some((phase, &view.id))
    }
}

struct Expansion {
    row: usize,
    part: &'static str,
    offset: u64,
    total: Option<u64>,
}

enum Read {
    Views { older: bool },
    Status(String),
    Save,
    Page(Filter, u64),
    Expand(Expansion),
}

impl Read {
    fn operation(&self, refresh: bool) -> &'static str {
        match self {
            Self::Views { .. } => "views",
            Self::Status(_) => "status",
            Self::Save if refresh => "refresh",
            Self::Save => "capture",
            Self::Page(f, _) if f.query.is_some() => "search",
            Self::Page(..) => "read",
            Self::Expand(_) => "expand",
        }
    }
}

struct Pending {
    key: String,
    until: Instant,
    operation: &'static str,
    read: Read,
}

enum Action {
    List,
    Older,
    Open(usize),
    Review,
    Cancel,
    Save,
    Back,
    Page(bool),
    Next,
    Expand(usize, &'static str),
    Continue,
    Export,
}

pub(super) struct Panel {
    owner: String,
    epoch: u64,
    views: Option<Views>,
    selected: Option<Status>,
    records: Option<Records>,
    detail: Option<Detail>,
    export: Option<export::Export>,
    kind: &'static str,
    query: String,
    reviewing: bool,
    pending: Option<Pending>,
    notice: &'static str,
    pub(super) serial: u64,
}

impl Panel {
    pub(super) fn open(deck: &Deck, now: Instant) -> Option<(Self, Value)> {
        let mut panel = Self {
            owner: deck.active.clone(),
            epoch: deck.epoch,
            views: None,
            selected: None,
            records: None,
            detail: None,
            export: None,
            kind: "",
            query: String::new(),
            reviewing: false,
            pending: None,
            notice: "",
            serial: 0,
        };
        let cmd = panel.act(deck, Action::List, now)?;
        Some((panel, cmd))
    }

    pub(super) fn current(&self, deck: &Deck) -> bool {
        self.epoch == deck.epoch
            && !self.owner.is_empty()
            && deck.ready()
            && deck.active == self.owner
            && deck.current().is_some_and(|c| !c.history_unavailable)
            && self
                .export
                .as_ref()
                .is_none_or(|e| deck.context_export && self.selected.as_ref() == Some(&e.view))
    }

    fn clear_page(&mut self) {
        self.detail = None;
        self.records = None;
        self.query.clear();
        self.kind = "";
    }

    fn clear_view(&mut self) {
        self.clear_page();
        self.selected = None;
    }

    fn next_state(&mut self) {
        self.serial = self.serial.wrapping_add(1);
    }

    fn failed_read(&mut self, saving: bool) {
        self.pending = None;
        self.reviewing = false;
        self.notice = if saving {
            self.clear_view();
            self.views = None;
            UNKNOWN
        } else {
            UNAVAILABLE
        };
        self.next_state();
    }

    fn expire(&mut self, now: Instant) {
        if let Some(request) = &self.pending
            && now >= request.until
        {
            self.failed_read(matches!(request.read, Read::Save));
        }
    }

    pub(super) fn failed(&mut self, msg: &Value) -> bool {
        if self.export.as_ref().is_some_and(|e| e.matches(msg)) {
            self.finish_export(export::Outcome::Unknown);
            return true;
        }
        let Some(p) = self.pending.as_ref().filter(|p| msg["request_id"] == p.key) else {
            return false;
        };
        self.failed_read(matches!(p.read, Read::Save));
        true
    }

    fn act(&mut self, deck: &Deck, action: Action, now: Instant) -> Option<Value> {
        self.expire(now);
        if !self.current(deck)
            || self.pending.is_some()
            || self.export.is_some()
            || self.reviewing != matches!(action, Action::Save | Action::Cancel)
        {
            return None;
        }
        let read = match action {
            Action::Export if deck.context_export && self.detail.is_none() => {
                self.export = Some(export::Export::new(self.selected.as_ref()?));
                self.notice = "";
                self.next_state();
                return None;
            }
            Action::List => Read::Views { older: false },
            Action::Older if self.selected.is_none() => Read::Views { older: true },
            Action::Open(i) if self.selected.is_none() => {
                Read::Status(self.views.as_ref()?.rows.get(i)?.0.clone())
            }
            Action::Review
                if (self.views.is_some() || self.selected.is_some()) && self.detail.is_none() =>
            {
                self.notice = "";
                self.reviewing = true;
                self.next_state();
                return None;
            }
            Action::Cancel => {
                self.reviewing = false;
                self.next_state();
                return None;
            }
            Action::Save => Read::Save,
            Action::Back => {
                if self.detail.take().is_none() {
                    self.clear_view();
                }
                self.notice = "";
                self.next_state();
                return None;
            }
            Action::Page(search) if self.detail.is_none() => {
                let query = if search {
                    if !data::valid_query(&self.query) {
                        return None;
                    }
                    Some(self.query.trim().to_owned())
                } else {
                    None
                };
                Read::Page(
                    Filter {
                        kind: self.kind,
                        query,
                    },
                    0,
                )
            }
            Action::Next if self.detail.is_none() => {
                let page = self.records.as_ref()?;
                Read::Page(page.filter.clone(), page.cursor?)
            }
            Action::Expand(row, part) if self.detail.is_none() => Read::Expand(Expansion {
                row,
                part,
                offset: 0,
                total: None,
            }),
            Action::Continue => {
                let d = self.detail.as_ref()?;
                Read::Expand(Expansion {
                    row: d.row,
                    part: d.part,
                    offset: d.next?,
                    total: Some(d.total),
                })
            }
            _ => return None,
        };
        let operation = read.operation(self.selected.is_some());
        let key = Uuid::new_v4().to_string();
        let mut cmd = json!({"type":"external-context:request","operation":operation,"request_id":key,"chat_id":self.owner});
        match &read {
            Read::Views { older } => {
                cmd["limit"] = json!(LIMIT);
                if *older {
                    cmd["after"] = json!(self.views.as_ref()?.cursor.as_ref()?);
                }
            }
            Read::Status(id) => cmd["view_id"] = json!(id),
            Read::Save => {
                if let Some(view) = &self.selected {
                    cmd["view_id"] = json!(view.id);
                }
            }
            Read::Page(filter, after) => {
                cmd["view_id"] = json!(self.selected.as_ref()?.id);
                cmd["kind"] = json!(filter.kind);
                cmd["limit"] = json!(LIMIT);
                cmd["after"] = json!(after);
                if let Some(query) = &filter.query {
                    cmd["query"] = json!(query);
                }
            }
            Read::Expand(r) => {
                let record = self.records.as_ref()?.records.get(r.row)?;
                if r.part != "result"
                    && !(record.kind == "cell" && matches!(r.part, "source" | "text" | "output"))
                {
                    return None;
                }
                cmd["view_id"] = json!(self.selected.as_ref()?.id);
                cmd["source_id"] = json!(record.key);
                cmd["part"] = json!(r.part);
                cmd["offset"] = json!(r.offset);
                cmd["max_chars"] = json!(CHUNK);
            }
        }
        self.pending = Some(Pending {
            key,
            until: now + TIMEOUT,
            operation,
            read,
        });
        self.reviewing = false;
        self.notice = "";
        self.next_state();
        Some(cmd)
    }

    pub(super) fn receive(&mut self, msg: &Value, now: Instant) {
        if let Some(export) = &self.export {
            if export.matches(msg) {
                let outcome = export.outcome(msg, &self.owner, now);
                self.finish_export(outcome);
            }
            return;
        }
        self.expire(now);
        if self
            .pending
            .as_ref()
            .is_none_or(|p| msg["request_id"] != p.key)
        {
            return;
        }
        let Some(p) = self.pending.take() else {
            return;
        };
        let saving = matches!(p.read, Read::Save);
        if msg["type"] != "external-context:result"
            || msg["chat_id"] != self.owner
            || msg["operation"] != p.operation
            || msg["ok"] != true
            || msg.get("error").is_some()
            || self.apply(p.read, &msg["result"]).is_none()
        {
            self.failed_read(saving);
            return;
        }
        self.next_state();
    }

    fn apply(&mut self, request: Read, v: &Value) -> Option<()> {
        match request {
            Read::Views { older } => {
                let prior = if older {
                    Some(self.views.as_ref()?)
                } else {
                    None
                };
                let views = Views::parse(v, &self.owner, prior)?;
                self.clear_view();
                self.views = Some(views);
            }
            Read::Status(id) => {
                self.selected = Some(Status::parse(v, &id)?);
                self.clear_page();
            }
            Read::Save => {
                let id = data::identifier(&v["view_id"], 512)?;
                if self.selected.as_ref().is_some_and(|s| s.id == id)
                    || self
                        .views
                        .as_ref()
                        .is_some_and(|p| p.rows.iter().any(|(old, _)| old == id))
                {
                    return None;
                }
                self.selected = Some(Status::parse(&v["status"], id)?);
                self.clear_page();
                self.notice = "New view saved. Reload the list to see the latest entries.";
            }
            Read::Page(filter, after) => {
                self.records = Some(Records::parse(
                    v,
                    &self.owner,
                    self.selected.as_ref()?,
                    filter,
                    after,
                )?);
                self.detail = None;
            }
            Read::Expand(request) => {
                let record = self.records.as_ref()?.records.get(request.row)?;
                self.detail = Some(Detail::parse(
                    v,
                    &self.owner,
                    self.selected.as_ref()?,
                    record,
                    request,
                )?);
            }
        }
        Some(())
    }
}
