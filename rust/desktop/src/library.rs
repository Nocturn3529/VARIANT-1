use crate::deck::Summary;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::Path,
    time::{Duration, Instant},
};
use uuid::Uuid;

pub(crate) mod deletion;
pub(crate) mod project;

const TIMEOUT: Duration = Duration::from_secs(12);
const DEBOUNCE: Duration = Duration::from_millis(200);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Rename,
    Pin,
    Archive,
    Project,
}

struct Pending {
    request: String,
    sent: Instant,
    action: Action,
    rebind: Option<i64>,
}

pub struct Edit {
    pub original: Summary,
    #[cfg(any(target_os = "linux", windows, test))]
    pub(crate) editor_id: Uuid,
    pub title: String,
    pub root: String,
    pub error: String,
    pending: Option<Pending>,
    refresh_project: bool,
}

impl Edit {
    pub fn new(item: &Summary) -> Self {
        Self {
            original: item.clone(),
            #[cfg(any(target_os = "linux", windows, test))]
            editor_id: Uuid::new_v4(),
            title: item.title.clone(),
            root: item.root.clone(),
            error: String::new(),
            pending: None,
            refresh_project: false,
        }
    }
    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }
    pub fn submit(&mut self, action: Action) -> Option<Value> {
        if self.busy() {
            return None;
        }
        let id = &self.original.id;
        let msg = match action {
            Action::Pin => json!({"type":"chat:session:pin","id":id,"value":!self.original.pinned}),
            Action::Archive => {
                json!({"type":"chat:session:archive","id":id,"value":!self.original.archived})
            }
            Action::Rename => {
                self.title = self.title.split_whitespace().collect::<Vec<_>>().join(" ");
                if self.title.is_empty()
                    || self.title.chars().count() > 80
                    || self.title.contains('\0')
                {
                    self.error = "Enter a name of up to 80 characters.".into();
                    return None;
                }
                if self.title == self.original.title {
                    return None;
                }
                json!({"type":"chat:session:rename","id":id,"title":self.title})
            }
            Action::Project => {
                if self.refresh_project
                    || self.original.binding != project::Binding::Local
                    || self.root == self.original.root
                {
                    return None;
                }
                if !self.root.is_empty()
                    && (!Path::new(&self.root).is_absolute() || self.root.contains('\0'))
                {
                    self.error = "Enter the full path to a folder.".into();
                    return None;
                }
                json!({"type":"chat:project:set","chat_id":id,"root":(!self.root.is_empty()).then_some(&self.root)})
            }
        };
        self.begin(action, msg, None)
    }

    fn begin(&mut self, action: Action, mut msg: Value, rebind: Option<i64>) -> Option<Value> {
        let request = Uuid::new_v4().to_string();
        msg["request_id"] = json!(request);
        self.pending = Some(Pending {
            request,
            sent: Instant::now(),
            action,
            rebind,
        });
        self.error.clear();
        Some(msg)
    }

    fn interrupted(&mut self) {
        if self.pending.take().is_some_and(|p| p.rebind.is_some()) {
            self.root.clear();
            self.refresh_project = true;
            self.error =
                "Folder change unconfirmed. Refresh the project before choosing again.".into();
        } else {
            self.error = "Change unconfirmed. Check the chat before retrying.".into();
        }
    }

    fn sync(&mut self, latest: &Summary) {
        if self.title == self.original.title {
            self.title.clone_from(&latest.title);
        }
        if self.original.binding != latest.binding || self.root == self.original.root {
            self.root.clone_from(&latest.root);
        }
        self.original.clone_from(latest);
    }
}

#[derive(Clone, PartialEq)]
pub(crate) struct SearchMatch {
    pub request: String,
    pub branch: String,
    pub node: String,
    pub user: bool,
    pub timestamp: f64,
}

fn reference(raw: &Value) -> Option<String> {
    raw.as_str()
        .filter(|s| {
            !s.is_empty()
                && s.trim() == *s
                && !s.chars().any(char::is_control)
                && s.chars().take(513).count() <= 512
        })
        .map(str::to_owned)
}

impl SearchMatch {
    pub(crate) fn read(hit: &Value, request: &str) -> Option<Self> {
        if hit["kind"] != "message" {
            return None;
        }
        Some(Self {
            request: request.into(),
            branch: reference(&hit["branch_id"])?,
            node: reference(&hit["node_id"])?,
            user: match hit["role"].as_str()? {
                "user" => true,
                "assistant" => false,
                _ => return None,
            },
            timestamp: hit["ts"].as_f64()?,
        })
    }
}

#[derive(Default)]
struct Results {
    hits: Vec<(SearchMatch, String)>,
    cursor: usize,
}

#[derive(Default)]
pub struct Library {
    pub edit: Option<Edit>,
    pub query: String,
    pub archived_open: bool,
    pub snippets: HashMap<String, String>,
    matches: HashMap<String, Results>,
    pub search_error: bool,
    term: String,
    changed: Option<Instant>,
    searching: Option<(String, Instant)>,
}

impl Library {
    pub(crate) fn reset_search(&mut self) {
        self.term.clear();
        self.changed = None;
        self.searching = None;
        self.snippets.clear();
        self.matches.clear();
        self.search_error = false;
    }

    pub(crate) fn message_match(&self, chat: &str) -> Option<(&SearchMatch, &str)> {
        if self.searching()
            || self.search_error
            || self.term.is_empty()
            || self.query.trim() != self.term
        {
            return None;
        }
        let rows = self.matches.get(chat)?;
        Some((&rows.hits.get(rows.cursor)?.0, &self.term))
    }

    pub(crate) fn match_position(&self, chat: &str) -> Option<(usize, usize)> {
        self.message_match(chat)?;
        let rows = self.matches.get(chat)?;
        Some((rows.cursor, rows.hits.len()))
    }

    pub(crate) fn step_match(&mut self, chat: &str, forward: bool) -> bool {
        let Some((cursor, count)) = self.match_position(chat).filter(|&(_, n)| n > 1) else {
            return false;
        };
        let rows = self.matches.get_mut(chat).unwrap();
        rows.cursor = if forward {
            (cursor + 1) % count
        } else {
            (cursor + count - 1) % count
        };
        self.snippets
            .insert(chat.to_owned(), rows.hits[rows.cursor].1.clone());
        true
    }

    pub fn offline(&mut self) {
        self.reset_search();
        if let Some(editor) = &mut self.edit {
            if editor.original.binding != project::Binding::Local {
                editor.root.clear();
            }
            if editor.busy() {
                editor.interrupted();
            }
        }
    }

    pub fn searching(&self) -> bool {
        self.searching.is_some() || self.changed.is_some()
    }

    pub fn tick(&mut self, online: bool) -> Option<Value> {
        if !online {
            return None;
        }
        if let Some(edit) = &mut self.edit
            && edit
                .pending
                .as_ref()
                .is_some_and(|p| p.sent.elapsed() >= TIMEOUT)
        {
            let moved = edit.pending.as_ref().is_some_and(|p| p.rebind.is_some());
            edit.interrupted();
            return (!moved).then(|| json!({"type":"chat:sessions"}));
        }
        if self.query.trim() != self.term {
            self.reset_search();
            self.term = self.query.trim().to_owned();
            if !self.term.is_empty() {
                self.changed = Some(Instant::now());
            }
        }
        if self
            .searching
            .as_ref()
            .is_some_and(|(_, sent)| sent.elapsed() >= TIMEOUT)
        {
            self.searching = None;
            self.search_error = true;
        }
        if self.changed.is_some_and(|t| t.elapsed() >= DEBOUNCE) {
            self.changed = None;
            let key = Uuid::new_v4().to_string();
            let command =
                json!({"type":"chat:search","query":self.term,"limit":30,"request_id":key});
            self.searching = Some((key, Instant::now()));
            return Some(command);
        }
        None
    }

    pub fn failed(&mut self, msg: &Value) -> bool {
        if self
            .searching
            .as_ref()
            .is_some_and(|(id, _)| msg["request_id"] == *id)
        {
            self.search_error = true;
            self.searching = None;
            return true;
        }
        if let Some(edit) = &mut self.edit
            && edit
                .pending
                .as_ref()
                .is_some_and(|p| msg["request_id"] == p.request)
        {
            edit.interrupted();
            return true;
        }
        false
    }

    pub fn reconcile(&mut self, sessions: &[Summary]) {
        self.matches
            .retain(|id, _| sessions.iter().any(|s| s.id == *id));
        let Some(edit) = &mut self.edit else { return };
        let Some(latest) = sessions.iter().find(|s| s.id == edit.original.id) else {
            self.edit = None;
            return;
        };
        if let Some(pending) = &edit.pending {
            if pending.rebind.is_some() && latest.binding != edit.original.binding {
                edit.interrupted();
                edit.sync(latest);
                return;
            }
            let matched = match pending.action {
                Action::Rename => latest.title == edit.title,
                Action::Pin => latest.pinned != edit.original.pinned,
                Action::Archive => latest.archived != edit.original.archived,
                Action::Project => false,
            };
            if !matched {
                return;
            }
            if pending.action == Action::Archive && latest.archived {
                self.archived_open = true;
            }
            edit.pending = None;
            edit.sync(latest);
            if edit.title == latest.title && edit.root == latest.root {
                self.edit = None;
            }
        } else {
            edit.sync(latest);
        }
    }

    pub fn ingest(&mut self, msg: &Value) -> Option<Value> {
        if msg["type"] == "chat:search:results" {
            let (key, _) = self.searching.as_ref()?;
            if msg["query"] != self.term
                || self.term != self.query.trim()
                || msg["request_id"]
                    .as_str()
                    .is_some_and(|request| !request.is_empty() && key != request)
            {
                return None;
            }
            let request = (msg["request_id"] == *key
                && msg.get("error").is_none()
                && msg.get("ok").is_none_or(|v| v == true)
                && msg["items"].as_array().is_some_and(|rows| rows.len() <= 30))
            .then(|| key.clone());
            self.searching = None;
            self.snippets.clear();
            self.matches.clear();
            for hit in msg["items"].as_array().into_iter().flatten().take(30) {
                if let (Some(id), Some(body)) =
                    (hit["session_id"].as_str(), hit["snippet"].as_str())
                    && !id.is_empty()
                    && !body.trim().is_empty()
                    && hit["kind"] != "title"
                {
                    let snippet = body.split_whitespace().collect::<Vec<_>>().join(" ");
                    self.snippets
                        .entry(id.into())
                        .or_insert_with(|| snippet.clone());
                    if let Some(key) = &request
                        && let Some(target) = SearchMatch::read(hit, key)
                    {
                        let rows = self.matches.entry(id.to_owned()).or_default();
                        if !rows
                            .hits
                            .iter()
                            .any(|(h, _)| h.branch == target.branch && h.node == target.node)
                        {
                            // The displayed snippet and the inspected node must always agree.
                            if rows.hits.is_empty() {
                                self.snippets.insert(id.into(), snippet.clone());
                            }
                            rows.hits.push((target, snippet));
                        }
                    }
                }
            }
            return None;
        }
        let edit = self.edit.as_mut()?;
        let pending = edit.pending.as_ref()?;
        if msg["type"] != "chat:project:result"
            || pending.action != Action::Project
            || pending.rebind.is_some()
            || msg["chat_id"] != edit.original.id
            || msg["request_id"] != pending.request
        {
            return None;
        }
        if msg["ok"] == true {
            let id = edit.original.id.clone();
            if edit.title == edit.original.title {
                self.edit = None;
            } else {
                edit.pending = None;
                edit.original.root.clone_from(&edit.root);
            }
            return Some(json!({"type":"chat:session:get","id":id}));
        }
        edit.pending = None;
        edit.error = msg["error"]["message"]
            .as_str()
            .unwrap_or("Could not change the project folder.")
            .into();
        None
    }

    pub fn groups<'a>(&self, sessions: &'a [Summary]) -> Vec<Group<'a>> {
        let query = self.query.trim().to_lowercase();
        let mut projects: HashMap<&str, usize> = HashMap::new();
        let mut groups = vec![Group::new("Pinned")];
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let mut loose = ["Today", "Previous 7 days", "Older", "Conversations"].map(Group::new);
        let mut archived = Group::new("Archived");
        for session in sessions {
            if !query.is_empty()
                && !session.title.to_lowercase().contains(&query)
                && !session.project.to_lowercase().contains(&query)
                && !self.snippets.contains_key(&session.id)
            {
                continue;
            }
            if session.archived {
                archived.items.push(session);
            } else if session.pinned {
                groups[0].items.push(session);
            } else if session.project.is_empty() {
                let bucket = match session.updated_seconds.map(|time| now.saturating_sub(time)) {
                    Some(..86400) => 0,
                    Some(..604800) => 1,
                    Some(_) => 2,
                    None => 3,
                };
                loose[bucket].items.push(session);
            } else {
                let key = if session.root.is_empty() {
                    &session.project
                } else {
                    &session.root
                };
                let idx = projects.entry(key).or_insert_with(|| {
                    groups.push(Group::new(&session.project));
                    groups.len() - 1
                });
                groups[*idx].items.push(session);
            }
        }
        groups.extend(loose);
        groups.push(archived);
        groups.retain(|g| !g.items.is_empty());
        groups
    }
}

pub struct Group<'a> {
    pub title: &'a str,
    pub items: Vec<&'a Summary>,
}

impl<'a> Group<'a> {
    fn new(title: &'a str) -> Self {
        Self {
            title,
            items: Vec::new(),
        }
    }
}

#[cfg(test)]
#[path = "library_tests.rs"]
pub(crate) mod tests;
