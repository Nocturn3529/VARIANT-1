use super::{Automations, Deck, Pending, Task, Value, json};
use std::collections::HashSet;
#[cfg(test)]
mod tests;

pub(super) const CHANGED: &str = "This automation changed. Refresh the list and review it again.";

#[derive(Clone, PartialEq)]
pub(super) struct Definition {
    id: String,
    revision: String,
}

impl Definition {
    pub fn parse(row: &Value) -> Option<Self> {
        let id = row["id"].as_str()?;
        let revision = row["definition_revision"].as_str()?;
        if id.is_empty()
            || id.trim() != id
            || id.chars().count() > 256
            || id.contains(char::is_control)
            || !crate::local_models::hex(revision, 64)
        {
            return None;
        }
        Some(Self {
            id: id.into(),
            revision: revision.into(),
        })
    }

    pub fn applies(&self, msg: &Value) -> bool {
        msg["id"] == self.id
            && (msg["type"] == "automation:error"
                || (msg["type"] == "automation:accepted"
                    && msg["checked_definition"] == self.revision))
    }

    pub fn bind(self, msg: &mut Value, pending: &mut Pending) {
        msg["type"] = json!(format!("automation:checked:{}", pending.action));
        msg["expected_definition"] = json!(self.revision);
        pending.definition = Some(self);
    }
}

impl Task {
    pub fn editable(&self, deck: &Deck) -> bool {
        !deck.recovery.native || (deck.automation_revision && self.definition.is_some())
    }
}

impl Automations {
    pub(super) fn replace_list(&mut self, items: &[Value]) {
        let mut tasks: Vec<_> = items.iter().filter_map(Task::parse).collect();
        let repeated = {
            let mut ids = HashSet::new();
            tasks
                .iter()
                .filter(|task| !ids.insert(&task.id))
                .map(|task| task.id.clone())
                .collect::<HashSet<_>>()
        };
        for task in &mut tasks {
            if repeated.contains(&task.id) {
                task.definition = None;
            }
        }
        self.tasks = tasks;
        if self
            .previous()
            .is_some_and(|t| t.definition.is_some() && !self.tasks.contains(t))
        {
            self.invalidate();
        }
    }

    pub(super) fn previous(&self) -> Option<&Task> {
        self.confirm
            .as_ref()
            .map(|(_, t)| t)
            .or_else(|| self.editor.as_ref()?.original.as_ref())
    }

    pub fn can_confirm(&self, deck: &Deck) -> bool {
        self.previous()
            .is_none_or(|task| task.editable(deck) && self.tasks.contains(task))
    }

    fn invalidate(&mut self) {
        self.confirm = None;
        if let Some(original) = self.editor.as_mut().and_then(|e| e.original.as_mut()) {
            original.definition = None;
        }
        self.error = CHANGED;
    }

    pub(super) fn retire_target(&mut self) {
        if let Some(target) = self.pending.take().and_then(|pending| pending.definition) {
            for task in self.tasks.iter_mut().filter(|task| task.id == target.id) {
                task.definition = None;
            }
        }
        self.invalidate();
    }

    pub(super) fn handle_checked(&mut self, msg: &Value, key: &str) -> bool {
        let Some(pending) = self.pending.as_ref().filter(|p| p.key == key) else {
            return false;
        };
        let Some(target) = &pending.definition else {
            return false;
        };
        if !matches!(
            msg["type"].as_str(),
            Some("automation:error" | "automation:accepted")
        ) {
            return false;
        }
        if msg["action"] != pending.action
            || !target.applies(msg)
            || (msg["type"] == "automation:error"
                && (msg["error"].as_str().is_none_or(str::is_empty)
                    || msg["error"] == "automation_persistence_failed"))
        {
            self.interrupted();
            return true;
        }
        if msg["type"] == "automation:error"
            && matches!(
                msg["error"].as_str(),
                Some(
                    "automation_definition_changed"
                        | "automation_confirmation_invalid"
                        | "automation_not_found"
                )
            )
        {
            self.retire_target();
            return true;
        }
        false
    }
}
