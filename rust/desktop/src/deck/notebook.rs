//! Project recall is separate from global chat search. A failed request never
//! retries outside its original scope or copies anything into a model request.
use super::{Deck, Summary, history, nonce};
use crate::library::{
    SearchMatch,
    project::{Binding, local_folder},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

#[derive(Clone, PartialEq, Eq)]
struct Scope {
    session: String,
    branch: String,
    revision: u64,
    root: String,
    epoch: u64,
}

fn identifier(raw: &Value) -> Option<String> {
    raw.as_str()
        .filter(|s| !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control))
        .map(String::from)
}

impl Scope {
    fn load(s: &Value, epoch: u64) -> Option<Self> {
        let root = s["project"]["root"].as_str()?;
        (epoch != 0 && Binding::read(s) == Binding::Local && local_folder(root, cfg!(windows)))
            .then_some(())?;
        Some(Self {
            session: identifier(&s["id"])?,
            branch: identifier(&s["branch_id"])?,
            revision: s["project_revision"].as_u64()?,
            root: root.into(),
            epoch,
        })
    }

    fn contains(&self, rows: &[Summary], id: &str) -> bool {
        rows.iter().any(|s| {
            s.id == id && !s.archived && s.binding == Binding::Local && s.root == self.root
        })
    }
}

#[derive(Deserialize, Serialize, Clone, PartialEq, Eq, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    pub kind: String,
    pub title: String,
    pub body: String,
    pub checks: String,
}

impl Entry {
    pub fn valid(&self) -> bool {
        let safe = |s: &str| {
            s.chars().all(|c| {
            (!c.is_control() || matches!(c, '\n' | '\t')) &&
            !matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        };
        matches!(
            self.kind.as_str(),
            "task" | "handoff" | "decision" | "instruction"
        ) && !self.title.trim().is_empty()
            && !self.title.chars().any(char::is_control)
            && self.title.chars().count() <= 80
            && !self.body.trim().is_empty()
            && self.body.chars().count() <= 4000
            && self.checks.chars().count() <= 1000
            && (self.kind == "task" || self.checks.is_empty())
            && safe(&self.title)
            && safe(&self.body)
            && safe(&self.checks)
    }
    pub fn prompt(&self) -> String {
        let mut value = format!("{} — {}\n{}", self.label(), self.title, self.body);
        if !self.checks.is_empty() {
            value.push_str("\n\nChecks to review\n");
            value.push_str(&self.checks);
        }
        value
    }
    pub fn label(&self) -> &'static str {
        match self.kind.as_str() {
            "task" => "Task",
            "decision" => "Decision",
            "instruction" => "Instructions",
            _ => "Handoff",
        }
    }
}

#[derive(Deserialize, Clone)]
pub(crate) struct Note {
    pub session_id: String,
    pub branch_id: String,
    pub chat_title: String,
    pub id: String,
    pub entry: Entry,
}

#[derive(Clone)]
pub(crate) struct Hit {
    pub chat: String,
    pub title: String,
    pub text: String,
    target: SearchMatch,
}

#[derive(Default)]
pub(crate) struct Page {
    pub rows: Vec<Note>,
    pub offset: usize,
    pub next: Option<usize>,
    pub full: bool,
    pub revision: u64,
}

pub(crate) struct Editor {
    pub id: String,
    pub entry: Entry,
    pub confirm: bool,
    original: Entry,
    revision: u64,
}

impl Editor {
    pub fn dirty(&self) -> bool {
        self.entry != self.original
    }
}

struct Flight {
    id: String,
    until: Instant,
    operation: Operation,
}

enum Operation {
    List(usize),
    Save,
    Remove,
    Search(String, usize),
}

impl Operation {
    fn writes(&self) -> bool {
        matches!(self, Self::Save | Self::Remove)
    }
}

struct Jump {
    hit: Hit,
    root: String,
    query: String,
    requested: bool,
    epoch: u64,
}

#[derive(Default)]
pub(crate) struct Notebook {
    pub enabled: bool,
    pub open: bool,
    pub query: String,
    pub term: String,
    pub hits: Vec<Hit>,
    pub offset: usize,
    pub next: Option<usize>,
    pub page: Option<Page>,
    pub expanded: Option<String>,
    pub remove: Option<String>,
    pub notice: &'static str,
    pub editor: Option<Editor>,
    pub only_tasks: bool,
    scope: Option<Scope>,
    flight: Option<Flight>,
    jump: Option<Jump>,
    // Unsaved entries never cross a session or a folder, even across reconnect.
    drafts: std::collections::HashMap<(String, String, String), Editor>,
}

impl Notebook {
    pub fn waiting(&self) -> bool {
        self.flight.is_some()
    }
    pub fn writing(&self) -> bool {
        self.flight.as_ref().is_some_and(|p| p.operation.writes())
    }
    pub fn dirty_count(&self) -> usize {
        self.drafts.len() + usize::from(self.editor.as_ref().is_some_and(Editor::dirty))
    }
    pub fn clear_match(&mut self) {
        self.jump = None;
    }
    pub(super) fn reconcile(&mut self, sessions: &[Summary]) {
        let Some(scope) = self.scope.as_ref() else {
            return;
        };
        let invalid = |id: &str| !scope.contains(sessions, id);
        if invalid(&scope.session)
            || self
                .page
                .as_ref()
                .is_some_and(|p| p.rows.iter().any(|n| invalid(&n.session_id)))
            || self.hits.iter().any(|h| invalid(&h.chat))
        {
            self.page = None;
            self.hits.clear();
            self.expanded = None;
            self.remove = None;
            self.open = false;
            self.clear_match();
            self.notice = "Project chats changed. Refresh to continue.";
        }
    }
    fn draft_key(s: &Scope) -> (String, String, String) {
        (s.session.clone(), s.branch.clone(), s.root.clone())
    }

    fn reset_scope(&mut self) {
        if let (Some(scope), Some(mut editor)) = (self.scope.take(), self.editor.take())
            && (editor.dirty() || self.writing())
        {
            editor.confirm = false;
            self.drafts.insert(Self::draft_key(&scope), editor);
        }
        *self = Self {
            enabled: self.enabled,
            drafts: std::mem::take(&mut self.drafts),
            jump: self.jump.take(),
            ..Default::default()
        };
    }

    pub(super) fn disconnect(&mut self) {
        self.reset_scope();
        self.enabled = false;
        self.jump = None;
    }

    pub(super) fn deleted(&mut self, ids: &[String]) {
        self.reset_scope();
        self.jump = None;
        self.drafts
            .retain(|(session, _, _), _| !ids.contains(session));
    }

    pub(super) fn bind(&mut self, session: &Value, epoch: u64, hydrated: bool) {
        let scope = if self.enabled && hydrated {
            Scope::load(session, epoch)
        } else {
            None
        };
        if scope != self.scope {
            self.reset_scope();
            if let Some(owner) = &scope {
                self.editor = self.drafts.remove(&Self::draft_key(owner));
            }
            self.scope = scope;
        }
    }

    fn interrupt(&mut self) {
        let writing = self.writing();
        self.flight = None;
        self.remove = None;
        if let Some(editor) = &mut self.editor {
            editor.confirm = false;
        }
        self.notice = if writing {
            self.page = None;
            "Save or removal unconfirmed. Refresh and check the saved notes before trying again."
        } else {
            "Project request unavailable. Refresh to check again."
        };
    }
    pub(super) fn failed(&mut self, msg: &Value) -> bool {
        if self
            .flight
            .as_ref()
            .is_some_and(|p| msg["request_id"] == p.id)
        {
            self.interrupt();
            return true;
        }
        false
    }

    fn begin(&mut self, operation: Operation, payload: Value) -> Option<Value> {
        let scope = self.scope.as_ref()?;
        if !self.enabled || self.waiting() {
            return None;
        }
        let id = nonce();
        let mut msg = json!({"type":"chat:project:notes","version":1,"request_id":id,
            "session_id":scope.session,"expected_branch_id":scope.branch,"project_revision":scope.revision});
        if let Operation::Search(term, offset) = &operation {
            msg["type"] = "chat:search:project".into();
            msg["query"] = term.clone().into();
            msg["limit"] = 16.into();
            msg["offset"] = (*offset).into();
        } else {
            msg["operation"] = payload;
        }
        self.notice = "";
        self.remove = None;
        self.flight = Some(Flight {
            id,
            until: Instant::now() + Duration::from_secs(15),
            operation,
        });
        Some(msg)
    }

    pub fn load(&mut self, offset: usize) -> Option<Value> {
        self.expanded = None;
        self.begin(
            Operation::List(offset),
            json!({"action":"list","offset":offset}),
        )
    }

    pub fn search(&mut self, offset: usize) -> Option<Value> {
        let term = self.query.trim().to_owned();
        if term.is_empty() || term.chars().count() > 300 || self.waiting() {
            return None;
        }
        self.clear_match();
        self.hits.clear();
        self.term.clone_from(&term);
        self.next = None;
        self.begin(Operation::Search(term, offset), Value::Null)
    }

    pub fn edit(&mut self, id: &str, kind: &str) {
        let Some(page) = &self.page else { return };
        let Some(scope) = &self.scope else { return };
        if self.waiting() || self.editor.is_some() {
            return;
        }
        let entry =
            if id.is_empty() && !page.full {
                Entry {
                    kind: kind.to_string(),
                    ..Entry::default()
                }
            } else if let Some(n) = page.rows.iter().find(|n| {
                n.id == id && n.session_id == scope.session && n.branch_id == scope.branch
            }) {
                n.entry.clone()
            } else {
                return;
            };
        self.remove = None;
        self.editor = Some(Editor {
            id: id.into(),
            original: entry.clone(),
            entry,
            revision: page.revision,
            confirm: false,
        });
    }

    pub fn stale(&self) -> bool {
        self.editor
            .as_ref()
            .is_some_and(|e| self.page.as_ref().is_none_or(|p| p.revision != e.revision))
    }

    pub fn recorded(&self) -> bool {
        let (Some(editor), Some(scope), Some(page)) = (&self.editor, &self.scope, &self.page)
        else {
            return false;
        };
        page.revision != editor.revision
            && page.rows.iter().any(|note| {
                note.session_id == scope.session
                    && note.branch_id == scope.branch
                    && (editor.id.is_empty() || editor.id == note.id)
                    && editor.entry == note.entry
            })
    }

    pub fn save(&mut self) -> Option<Value> {
        let editor = self.editor.as_ref()?;
        if !editor.confirm || !editor.entry.valid() || !editor.dirty() || self.stale() {
            return None;
        }
        self.begin(
            Operation::Save,
            json!({"action":"save","revision":editor.revision,"id":editor.id,"entry":editor.entry}),
        )
    }

    pub fn delete(&mut self, id: &str) -> Option<Value> {
        let scope = self.scope.as_ref()?;
        let page = self.page.as_ref()?;
        if self.remove.as_deref() != Some(id)
            || !page
                .rows
                .iter()
                .any(|n| n.session_id == scope.session && n.branch_id == scope.branch && n.id == id)
        {
            return None;
        }
        self.begin(
            Operation::Remove,
            json!({"action":"remove","revision":page.revision,"id":id}),
        )
    }

    pub fn jump_to(&mut self, index: usize) -> Option<String> {
        let scope = self.scope.as_ref()?;
        let hit = self.hits.get(index)?.clone();
        if self.term.is_empty() || self.term != self.query.trim() {
            return None;
        }
        let chat = hit.chat.clone();
        self.jump = Some(Jump {
            hit,
            root: scope.root.clone(),
            query: self.term.clone(),
            requested: false,
            epoch: scope.epoch,
        });
        Some(chat)
    }
    pub(crate) fn message_match(&self, session: &str) -> Option<(&SearchMatch, &str)> {
        let jump = self.jump.as_ref()?;
        let scope = self.scope.as_ref()?;
        (scope.session == session
            && jump.hit.chat == session
            && scope.root == jump.root
            && scope.epoch == jump.epoch
            && scope.branch == jump.hit.target.branch)
            .then_some((&jump.hit.target, jump.query.as_str()))
    }
}

mod receive;
#[cfg(test)]
pub(crate) mod tests;
