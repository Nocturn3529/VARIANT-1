use super::{Action, Summary, Value, json};
use crate::deck::Deck;

pub(crate) const FOLDER_INSTRUCTION: &str =
    "Choose a local folder in Manage chat before sending a message.";

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Binding {
    #[default]
    Local,
    Moved(i64),
    Unverified,
}

impl Binding {
    pub(crate) fn read(row: &Value) -> Self {
        match row.get("project_rebind_required") {
            None | Some(Value::Bool(false)) => Self::Local,
            Some(Value::Bool(true)) if row.get("project") == Some(&Value::Null) => {
                match row["project_revision"].as_i64() {
                    Some(rev) if (0..i64::MAX).contains(&rev) => Self::Moved(rev),
                    _ => Self::Unverified,
                }
            }
            _ => Self::Unverified,
        }
    }
}

impl Summary {
    pub(crate) fn from_list(row: &Value) -> Self {
        let binding = Binding::read(row);
        let project = if binding == Binding::Local {
            &row["project"]
        } else {
            &Value::Null
        };
        Self {
            id: row["id"].as_str().unwrap_or_default().into(),
            title: row["title"].as_str().unwrap_or_default().into(),
            updated_seconds: row["updated_at"]
                .as_f64()
                .or_else(|| row["updated_at"].as_str()?.parse().ok())
                .filter(|t| t.is_finite() && *t > 0.)
                .map(|t| {
                    if t > 1e12 {
                        (t / 1000.) as u64
                    } else {
                        t as u64
                    }
                }),
            pinned: row["pinned"] == true,
            archived: row["archived"] == true,
            project: project["name"].as_str().unwrap_or_default().into(),
            root: project["root"].as_str().unwrap_or_default().into(),
            #[cfg(any(target_os = "linux", windows, test))]
            project_revision: row["project_revision"].as_i64(),
            binding,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Folder {
    Standard,
    Select(i64),
    Refresh,
    Blocked(&'static str),
}

pub(crate) fn local_folder(root: &str, windows: bool) -> bool {
    let unsafe_char = |c: char| {
        c.is_control()
            || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    if root.trim() != root || root.chars().any(unsafe_char) {
        return false;
    }
    if windows {
        root.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
            && variant1_workbench_files::is_windows_project_path(root)
    } else {
        root.strip_prefix('/').is_some_and(|tail| {
            tail.is_empty()
                || tail
                    .strip_suffix('/')
                    .unwrap_or(tail)
                    .split('/')
                    .all(|part| !matches!(part, "" | "." | ".."))
        })
    }
}

impl Deck {
    pub(crate) fn project_shortcut(&self, main: bool, notice: Option<&str>) -> Option<&Summary> {
        if !main
            || !self.recovery.native
            || !self.ready()
            || notice.is_some_and(|s| s != FOLDER_INSTRUCTION)
        {
            return None;
        }
        let chat = self.current()?;
        if chat.pending.is_some() || !matches!(chat.binding, Binding::Moved(_)) {
            return None;
        }
        let mut rows = self.sessions.iter().filter(|s| s.id == self.active);
        let row = rows.next()?;
        (!row.archived && row.binding == chat.binding && rows.next().is_none()).then_some(row)
    }

    pub(crate) fn invalidate_project_choices(&mut self) {
        for item in &mut self.sessions {
            if item.binding != Binding::Local {
                item.binding = Binding::Unverified;
            }
        }
        for chat in self.chats.values_mut() {
            if chat.binding != Binding::Local {
                chat.binding = Binding::Unverified;
            }
        }
        if let Some(edit) = &mut self.library.edit
            && edit.original.binding != Binding::Local
        {
            if edit.pending.as_ref().is_some_and(|p| p.rebind.is_some()) {
                edit.interrupted();
            }
            edit.original.binding = Binding::Unverified;
            edit.root.clear();
        }
    }

    pub(crate) fn local_project(&self, item: &Summary) -> bool {
        item.binding == Binding::Local
            && self
                .chats
                .get(&item.id)
                .is_none_or(|c| c.binding == Binding::Local)
    }

    pub(crate) fn folder_mode(&self, main: bool) -> Folder {
        let Some(edit) = self.library.edit.as_ref() else {
            return Folder::Standard;
        };
        let item = &edit.original;
        let mut rows = self.sessions.iter().filter(|s| s.id == item.id);
        let listed = rows
            .next()
            .is_some_and(|s| s.binding == item.binding && s.archived == item.archived)
            && rows.next().is_none();
        if !edit.refresh_project && listed && self.local_project(item) {
            return Folder::Standard;
        }
        if !main
            || !self.recovery.native
            || item.archived
            || item.id != self.active
            || !self.ready()
        {
            return Folder::Blocked("Open this chat in the main window to choose a local folder.");
        }
        let Some(chat) = self.current() else {
            return Folder::Refresh;
        };
        if edit.refresh_project {
            return Folder::Refresh;
        }
        let Binding::Moved(revision) = item.binding else {
            return Folder::Refresh;
        };
        if chat.binding != item.binding || !listed {
            return Folder::Refresh;
        }
        if chat.pending.is_some()
            || self.questions.pending(&item.id)
            || !chat.controls_idle()
            || !chat.controls.items.is_empty()
        {
            return Folder::Blocked(
                "Finish the current turn and resolve any queued input before choosing a folder.",
            );
        }
        if !chat.controls.ready() || chat.controls.waiting() {
            return Folder::Refresh;
        }
        Folder::Select(revision)
    }

    pub(crate) fn refresh_folder(&mut self, main: bool) -> Vec<Value> {
        if self.folder_mode(main) != Folder::Refresh
            || self.library.edit.as_ref().is_none_or(|e| e.busy())
        {
            return vec![];
        }
        if let Some(edit) = self.library.edit.as_mut() {
            edit.root.clone_from(&edit.original.root);
            edit.refresh_project = false;
            edit.error.clear();
        }
        if let Some(chat) = self.chats.get_mut(&self.active) {
            chat.binding = Binding::Unverified;
        }
        vec![
            json!({"type":"chat:sessions"}),
            json!({"type":"chat:session:get","id":self.active}),
        ]
    }

    pub(crate) fn choose_local_folder(&mut self, main: bool, locked: bool) -> Option<Value> {
        let Folder::Select(rev) = self.folder_mode(main) else {
            return None;
        };
        let edit = self.library.edit.as_mut()?;
        if locked || edit.busy() {
            return None;
        }
        if !local_folder(&edit.root, cfg!(windows)) {
            edit.error = "Enter the full local path to an existing folder.".into();
            return None;
        }
        let msg = json!({"type":"chat:project:set","chat_id":self.active,"root":edit.root,"expected_project_revision":rev});
        self.chats.get_mut(&self.active)?.binding = Binding::Unverified;
        edit.begin(Action::Project, msg, Some(rev))
    }

    pub(crate) fn rebind_result(&mut self, msg: &Value) -> Option<Vec<Value>> {
        let edit = self.library.edit.as_mut()?;
        let pending = edit.pending.as_ref()?;
        let rev = pending.rebind?;
        if msg["type"] != "chat:project:result" || msg["request_id"] != pending.request {
            return None;
        }
        let id = &edit.original.id;
        let root = msg["project"]["root"].as_str().unwrap_or_default();
        if msg["chat_id"] != *id
            || *id != self.active
            || self.switching.is_some()
            || self
                .chats
                .get(id)
                .is_none_or(|chat| !chat.loaded || chat.binding != Binding::Unverified)
            || msg["ok"] != true
            || msg.get("error").is_some()
            || msg["project_revision"].as_i64() != rev.checked_add(1)
            || Binding::read(msg) != Binding::Local
            || !local_folder(root, cfg!(windows))
        {
            edit.interrupted();
            return Some(vec![]);
        }
        self.workers.remove(id);
        if let Some(chat) = self.chats.get_mut(id)
            && chat.notice == FOLDER_INSTRUCTION
        {
            chat.notice.clear();
        }
        self.notice = format!("Project folder set to {root}");
        if edit.title == edit.original.title {
            self.library.edit = None;
        } else {
            edit.pending = None;
            edit.root = root.into();
            edit.original.root = root.into();
            edit.original.binding = Binding::Local;
        }
        Some(vec![json!({"type":"chat:session:get","id":self.active})])
    }
}

#[cfg(test)]
mod tests;
