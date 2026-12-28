use super::*;

fn next(msg: &Value, offset: usize, count: usize) -> Option<Option<usize>> {
    let raw = msg.get("next_offset")?;
    if raw.is_null() {
        return Some(None);
    }
    let next = usize::try_from(raw.as_u64()?).ok()?;
    (count == 16 && next == offset.checked_add(count)?).then_some(Some(next))
}

impl Notebook {
    fn accept(&mut self, msg: &Value, sessions: &[Summary], now: Instant) -> Option<()> {
        let scope = self.scope.as_ref()?;
        let pending = self.flight.as_ref()?;
        if now >= pending.until
            || msg["session_id"] != scope.session
            || msg["branch_id"] != scope.branch
            || msg["version"].as_u64() != Some(1)
            || msg["project_revision"].as_u64() != Some(scope.revision)
            || msg.get("error").is_some()
            || msg.get("ok").is_some_and(|v| v != true)
        {
            return None;
        }
        let items = msg["items"].as_array().filter(|items| items.len() <= 16)?;
        let mut ids = HashSet::new();
        match &pending.operation {
            Operation::Search(term, offset) => {
                if msg["type"] != "chat:search:project:results" || term != self.query.trim() {
                    return None;
                }
                let mut hits = vec![];
                for row in items {
                    let chat = identifier(&row["session_id"])?;
                    let target = SearchMatch::read(row, &pending.id)?;
                    if !scope.contains(sessions, &chat)
                        || !ids.insert((chat.clone(), target.node.clone()))
                    {
                        return None;
                    }
                    let text = row["snippet"]
                        .as_str()
                        .filter(|s| !s.trim().is_empty() && s.len() <= 8192)?;
                    hits.push(Hit {
                        title: sessions.iter().find(|s| s.id == chat)?.title.clone(),
                        chat,
                        text: text.to_string(),
                        target,
                    });
                }
                self.next = next(msg, *offset, hits.len())?;
                self.hits = hits;
                self.offset = *offset;
            }
            op => {
                let offset = match op {
                    Operation::List(offset) => *offset,
                    _ => 0,
                };
                if msg["type"] != "chat:project:notebook"
                    || msg["offset"].as_u64()? != offset as u64
                {
                    return None;
                }
                let revision = msg["revision"].as_u64()?;
                if op.writes() && self.page.as_ref()?.revision.checked_add(1) != Some(revision) {
                    return None;
                }
                let mut rows = vec![];
                for raw in items {
                    let row: Note = serde_json::from_value(raw.clone()).ok()?;
                    if !scope.contains(sessions, &row.session_id)
                        || identifier(&raw["id"]).is_none()
                        || identifier(&raw["branch_id"]).is_none()
                        || row.chat_title.chars().count() > 512
                        || (row.session_id == scope.session && row.branch_id != scope.branch)
                        || !row.entry.valid()
                        || !ids.insert((row.session_id.clone(), row.id.clone()))
                    {
                        return None;
                    }
                    rows.push(row);
                }
                self.page = Some(Page {
                    next: next(msg, offset, rows.len())?,
                    offset,
                    rows,
                    full: msg["full"].as_bool()?,
                    revision,
                });
                self.notice = match op {
                    Operation::Save => {
                        self.editor = None;
                        "Saved in this project."
                    }
                    Operation::Remove => "Note removed.",
                    _ => "",
                };
                self.expanded = None;
            }
        }
        Some(())
    }
}

impl Deck {
    pub(crate) fn has_notebook(&self) -> bool {
        self.notebook.enabled
            && self.ready()
            && self.history_error().is_none()
            && self.notebook.scope.as_ref().is_some_and(|s| {
                s.epoch == self.epoch
                    && s.session == self.active
                    && s.contains(&self.sessions, &self.active)
                    && self.current().is_some_and(|c| c.binding == Binding::Local)
            })
    }

    pub(crate) fn tick_notebook(&mut self, owner: bool, now: Instant) -> Option<Value> {
        if self
            .notebook
            .scope
            .as_ref()
            .is_some_and(|scope| !owner || scope.epoch != self.epoch)
        {
            self.notebook.reset_scope();
            self.notebook.clear_match();
            return None;
        }
        if self
            .notebook
            .flight
            .as_ref()
            .is_some_and(|f| now >= f.until)
        {
            self.notebook.interrupt();
        }
        if self.notebook.jump.as_ref().is_some_and(|j| !j.requested) && self.switching.is_none() {
            if !self.has_notebook() || self.notebook.message_match(&self.active).is_none() {
                self.notebook.clear_match();
                return None;
            }
            self.notebook.jump.as_mut()?.requested = true;
            return self.history_action(history::Action::ViewMatch, now);
        }
        None
    }

    pub(in crate::deck) fn receive_notebook(&mut self, msg: &Value, now: Instant) {
        if self
            .notebook
            .flight
            .as_ref()
            .is_none_or(|p| msg["request_id"] != p.id)
        {
            return;
        }
        if self.has_notebook() && self.notebook.accept(msg, &self.sessions, now).is_some() {
            self.notebook.flight = None;
        } else {
            self.notebook.interrupt();
        }
    }
}
