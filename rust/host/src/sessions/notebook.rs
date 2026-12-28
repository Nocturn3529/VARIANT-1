//! User-written project notes. Stored with their source chat, never projected into a model request.
use super::{id, now, project, state, store, SessionHead, SessionStore};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const KEY: &str = "project_notes";
const MAX_NOTES: usize = 32;
const PAGE: usize = 16;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    #[serde(rename = "type")]
    kind: String,
    version: u8,
    request_id: String,
    session_id: String,
    expected_branch_id: String,
    project_revision: i64,
    operation: Operation,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Operation {
    List {
        offset: u32,
    },
    Save {
        revision: u64,
        id: String,
        entry: Entry,
    },
    Remove {
        revision: u64,
        id: String,
    },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    kind: String,
    title: String,
    body: String,
    checks: String,
}

impl Entry {
    fn valid(&self) -> bool {
        let safe = |s: &str, limit: usize| {
            s.chars().count() <= limit && s.chars().all(|c| {
                (!c.is_control() || matches!(c, '\n' | '\t'))
                    && !matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            })
        };
        matches!(
            self.kind.as_str(),
            "handoff" | "instruction" | "decision" | "task"
        ) && !self.title.trim().is_empty()
            && !self.title.chars().any(char::is_control)
            && safe(&self.title, 80)
            && !self.body.trim().is_empty()
            && safe(&self.body, 4000)
            && safe(&self.checks, 1000)
            && (self.kind == "task" || self.checks.is_empty())
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Note {
    id: String,
    scope: String,
    updated: f64,
    entry: Entry,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Book {
    revision: u64,
    items: Vec<Note>,
}

fn read_book(db: &Connection, head: &SessionHead) -> Result<Book> {
    let Some(value) = state::field(db, head, KEY)? else {
        return Ok(Book::default());
    };
    let book: Book = serde_json::from_value(value)?;
    ensure!(
        book.items.len() <= MAX_NOTES && book.items.iter().all(|n| n.entry.valid()),
        "invalid notebook"
    );
    Ok(book)
}

fn scope(db: &Connection, head: &SessionHead, request: &Request) -> Result<String> {
    let (binding, revision) = project::state(db, head)?;
    ensure!(
        request.session_id == head.session_id
            && request.expected_branch_id == head.branch_id
            && request.project_revision == revision
            && !SessionStore::foreign_project_binding(&binding)
            && !db.query_row(
                "SELECT archived FROM conversation WHERE conversation_id=?",
                [&head.conversation_id],
                |r| r.get::<_, bool>(0)
            )?,
        "project changed"
    );
    Ok(project::stored(&binding)["root"]
        .as_str()
        .context("project required")?
        .to_owned())
}

fn list(db: &Connection, head: &SessionHead, request: &Request, offset: u32) -> Result<Value> {
    let root = scope(db, head, request)?;
    let scope_key = store::fixed_id("project", &root);
    let own = read_book(db, head)?;
    // Test the current source binding *and* the binding captured when the note was written.
    // Moving a chat never carries its notes into another project's list.
    let mut stmt = db.prepare_cached(
        "SELECT b.runtime_chat_id, b.branch_id, c.title, note.value
         FROM conversation_session_state s
         JOIN conversation_branch b ON b.runtime_chat_id=s.runtime_chat_id AND b.branch_id=s.branch_id
         JOIN conversation c ON c.conversation_id=b.conversation_id
         JOIN json_each(s.state_json, '$.project_notes.items') note
         WHERE b.tombstoned_at IS NULL AND c.tombstoned_at IS NULL AND c.archived=0
            AND s.state_json ->> '$.project.root' = ?1
            AND note.value ->> '$.scope' = ?2
         ORDER BY (note.value ->> '$.updated') DESC, b.runtime_chat_id, note.key
         LIMIT ?3 OFFSET ?4"
    )?;
    let mut rows = stmt.query(params![root, scope_key, PAGE + 1, offset])?;
    let mut items = Vec::new();
    while let Some(row) = rows.next()? {
        let note: Note = serde_json::from_str(&row.get::<_, String>(3)?)?;
        ensure!(
            note.scope == scope_key && note.entry.valid(),
            "invalid note"
        );
        items.push(json!({"session_id": row.get::<_,String>(0)?, "branch_id":row.get::<_,String>(1)?,
            "chat_title":row.get::<_,String>(2)?, "id":note.id,"updated":note.updated,"entry":note.entry}));
    }
    let next = (items.len() > PAGE).then_some(offset as usize + PAGE);
    items.truncate(PAGE);
    Ok(
        json!({"type":"chat:project:notebook","version":1,"request_id":request.request_id,
        "session_id":head.session_id,"branch_id":head.branch_id,"project_revision":request.project_revision,
        "items":items,"revision":own.revision,"offset":offset,"next_offset":next,
        "full":own.items.len() >= MAX_NOTES}),
    )
}

impl SessionStore {
    pub fn project_notes(&self, message: Value) -> Result<Value> {
        let request: Request = serde_json::from_value(message)?;
        ensure!(
            request.kind == "chat:project:notes"
                && request.version == 1
                && !request.request_id.trim().is_empty()
                && request.request_id.len() <= 128,
            "invalid notebook command"
        );
        if let Operation::List { offset } = request.operation {
            ensure!(offset <= 100_000, "invalid notebook offset");
            return self.read(|snapshot| {
                let head = store::resolve(snapshot.db, &request.session_id)?;
                list(snapshot.db, &head, &request, offset)
            });
        }
        self.mutate(&request.session_id, |tx, head| {
            let root = scope(tx, head, &request)?;
            let scope_key = store::fixed_id("project", &root);
            let mut book = read_book(tx, head)?;
            let find = |key: &str| {
                book.items
                    .iter()
                    .position(|n| n.id == key && n.scope == scope_key)
                    .context("note unavailable")
            };
            match &request.operation {
                Operation::Save {
                    revision,
                    id: key,
                    entry,
                } => {
                    ensure!(
                        *revision == book.revision && entry.valid(),
                        "invalid or stale note"
                    );
                    let updated = now()?;
                    if key.is_empty() {
                        ensure!(book.items.len() < MAX_NOTES, "notebook full");
                        book.items.push(Note {
                            id: id("note")?,
                            scope: scope_key,
                            updated,
                            entry: entry.clone(),
                        });
                    } else {
                        let index = find(key)?;
                        let item = &mut book.items[index];
                        item.entry = entry.clone();
                        item.updated = updated;
                    }
                }
                Operation::Remove { revision, id } => {
                    ensure!(*revision == book.revision, "stale note");
                    let index = find(id)?;
                    book.items.remove(index);
                }
                Operation::List { .. } => unreachable!(),
            }
            book.revision = book.revision.checked_add(1).context("revision exhausted")?;
            state::set(tx, head, KEY, &serde_json::to_value(book)?)?;
            list(tx, head, &request, 0)
        })
    }
}
