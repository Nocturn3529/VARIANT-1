use super::{CellRequest, KernelManager, Ledger};
use rusqlite::Row;
use serde::Deserialize;
use serde_json::Value;
use std::fmt::Write;
use std::path::Path;

#[derive(Deserialize, PartialEq)]
struct Scope {
    chat_id: String,
    conversation_id: String,
    branch_id: String,
    workspace_revision: u64,
}

struct Record {
    sequence: u64,
    generation: u64,
    outcome: &'static str,
}

const SUCCESS: &str = "succeeded";
const UNCERTAIN: &str = "has unconfirmed effects";

impl Record {
    fn read(row: &Row<'_>, scope: &Scope, fingerprint: &str) -> Option<Self> {
        if row.get_ref(3).ok()?.as_str().ok()? != fingerprint
            || row.get::<_, u64>(4).ok()? != scope.workspace_revision
        {
            return None;
        }
        let raw = row.get_ref(5).ok()?.as_str().ok()?;
        if raw.len() > 8192
            || !raw.trim_start().starts_with('{')
            || serde_json::from_str::<Scope>(raw).ok()? != *scope
        {
            return None;
        }
        let sequence = row.get(0).ok()?;
        let generation = row.get(1).ok()?;
        let outcome = match row.get_ref(2).ok()?.as_str().ok()? {
            "ok" => SUCCESS,
            "error" => "returned an error",
            "cancelled" => "was cancelled",
            "timeout" => "timed out",
            "unknown_effect" => UNCERTAIN,
            _ => return None,
        };
        (sequence > 0 && generation > 0).then_some(Self {
            sequence,
            generation,
            outcome,
        })
    }

    fn append(&self, text: &mut String, label: &str, live: Option<u64>) {
        let _ = write!(text, " {label} cell #{}", self.sequence);
        if live != Some(self.generation) {
            let _ = write!(text, " (generation {})", self.generation);
        }
        let _ = write!(text, " {}.", self.outcome);
    }
}

fn recent(ledger: &Ledger, scope: &Scope, fingerprint: &str) -> Option<(Record, Option<Record>)> {
    let head = ledger.history_head(&scope.chat_id).ok()?;
    if head == 0 {
        return None;
    }
    let db = ledger.connection().ok()?;
    let mut query = db
        .prepare_cached(
            "SELECT sequence,kernel_generation,status,workspace_fingerprint,workspace_revision,work_scope_json
             FROM kernel_cell_ledger WHERE chat_id=? COLLATE BINARY ORDER BY sequence DESC LIMIT 32",
        )
        .ok()?;
    let mut rows = query.query([&scope.chat_id]).ok()?;
    let latest = Record::read(rows.next().ok()??, scope, fingerprint)?;
    if latest.sequence != head {
        return None;
    }
    let mut earlier = None;
    if latest.outcome != UNCERTAIN {
        while let Some(row) = rows.next().ok()? {
            let Some(record) = Record::read(row, scope, fingerprint) else {
                break;
            };
            if record.outcome == UNCERTAIN {
                earlier = Some(record);
                break;
            }
            if latest.outcome == SUCCESS && earlier.is_none() && record.outcome != SUCCESS {
                earlier = Some(record);
            }
        }
    }
    Some((latest, earlier))
}

impl KernelManager {
    pub fn notebook_context(&self, chat: &str, cwd: &Path, namespace: &Value) -> Option<String> {
        let scope = Scope::deserialize(&namespace["work_scope"]).ok()?;
        if scope.chat_id != chat
            || chat.is_empty()
            || scope.conversation_id.is_empty()
            || scope.branch_id.is_empty()
        {
            return None;
        }
        let binding = CellRequest::workspace_binding(cwd, namespace).ok()?;
        let [root] = binding["workspace_roots"].as_array()?.as_slice() else {
            return None;
        };
        if !cwd.is_absolute() || root != &binding["workspace_root"] {
            return None;
        }
        let fingerprint = &binding["workspace_fingerprint"];
        let ledger = self.ledger().ok()?;
        let (latest, earlier) = recent(&ledger, &scope, fingerprint.as_str()?)?;
        let registry = self.registry().ok()?;
        let session = registry.sessions.get(chat)?;
        if session.tombstone.is_cancelled() || session.generation < latest.generation {
            return None;
        }
        let slot = session.worker.try_lock().ok()?;
        let live = match slot.as_ref() {
            Some(worker) if worker.monitor.fingerprint() != fingerprint => return None,
            Some(worker) if worker.live() => Some(session.generation),
            _ => None,
        };
        drop(slot);
        drop(registry);
        let mut text = match live {
            Some(n) => format!("CPython generation {n} was live at turn start."),
            None => "No live CPython worker at turn start.".to_owned(),
        };
        latest.append(&mut text, "Last recorded", live);
        if let Some(record) = earlier {
            record.append(&mut text, "Earlier", live);
        }
        Some(text)
    }
}
