#[cfg(test)]
mod tests;

use super::{field, Request};
use anyhow::{bail, ensure, Context, Result};
use hmac::{Hmac, Mac};
use rusqlite::{params, Connection, OpenFlags, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::Sha256;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::task::spawn_blocking;
use variant1_host::FileLock;
use variant1_kernel_supervisor::bridge::canonicalize;
use variant1_runtime::artifacts::files::{Directory, Stage};
use variant1_runtime::broker::{is_unknown_effect, unknown_effect};
use zeroize::Zeroizing;

const INVALID: &str = "Cannot verify the browser operation journal.";
const CONFLICT: &str = "The idempotency key belongs to a different browser request.";
const UNCERTAIN: &str = "Browser action outcome unknown. Inspect the tab before continuing.";
const KEY: &str = "profile.key";
const PIN: &str = "operations.identity";
const DB: &str = "journal.sqlite3";
const ROWS: &str = "SELECT o.id,o.chat,o.audience,o.pending,o.body,o.proof,e.seq,e.audience
    FROM operations o LEFT JOIN events e ON e.id=o.id";
type Key = Zeroizing<[u8; 32]>;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn mac(key: &Key, purpose: &str, body: &[u8]) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key.as_ref()).expect("fixed HMAC key");
    mac.update(b"variant1.browser.journal.v1\0");
    mac.update(purpose.as_bytes());
    mac.update(&[0]);
    mac.update(body);
    mac
}

fn digest(key: &Key, purpose: &str, value: impl Serialize) -> Result<String> {
    let raw = Zeroizing::new(serde_json::to_vec(&value)?);
    Ok(format!(
        "{:x}",
        mac(key, purpose, &raw).finalize().into_bytes()
    ))
}

fn present(dir: &Directory, name: &str) -> Result<bool> {
    let path = dir.path.join(name);
    let meta = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    ensure!(meta.is_file(), INVALID);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            meta.nlink() == 1 && (name != KEY || meta.mode() & 0o077 == 0),
            INVALID
        );
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(meta.file_attributes() & 0x400 == 0, INVALID);
    }
    Ok(true)
}

fn private_key(dir: &Directory, fresh: bool) -> Result<(Key, FileLock)> {
    ensure!(present(dir, KEY)? != fresh, INVALID);
    let mut key = Zeroizing::new([0u8; 32]);
    if fresh {
        getrandom::fill(key.as_mut()).map_err(|_| anyhow::anyhow!(INVALID))?;
        let mut stage = Stage::new(dir)?;
        stage.writer().write_all(key.as_ref())?;
        stage.publish(dir, KEY.as_ref(), false)?;
    }
    let mut file = dir.read(KEY)?;
    ensure!(file.metadata()?.len() == 32, INVALID);
    file.read_exact(key.as_mut())?;
    Ok((
        key,
        FileLock::acquire(file).context("Browser journal is already in use.")?,
    ))
}

#[derive(Clone)]
pub(in crate::native) struct Journal(Arc<Storage>);

struct Storage {
    db: Mutex<Connection>,
    key: Key,
    _lock: FileLock,
}

#[derive(Serialize, Deserialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum State {
    Dispatched,
    Committed,
    Failed,
    UnknownEffect,
}

#[derive(Serialize, Deserialize)]
struct Record {
    id: String,
    chat: String,
    audience: String,
    authority: String,
    request: String,
    target: String,
    action: String,
    modifying: bool,
    generation: u64,
    epoch: u64,
    revision: u64,
    state: State,
    created: u64,
    updated: u64,
    interrupted: bool,
}

impl Record {
    fn interrupt(&mut self) {
        self.state = if self.modifying {
            State::UnknownEffect
        } else {
            State::Failed
        };
        self.updated = now();
        self.interrupted = true;
    }

    fn project(&self, session: &str, chat: &str, sequence: Option<u64>) -> Value {
        let diagnostic = match self.state {
            State::Failed => Some("Browser request failed."),
            State::UnknownEffect => Some(UNCERTAIN),
            _ => None,
        };
        let mut row = json!({
            "session_id":session, "target_id":self.target,
            "scope":{"chat_id":chat}, "created_at":self.created as f64 / 1000.0,
        });
        let result = if self.state == State::Committed {
            json!({"operation_id":self.id,"action":self.action,"target_id":self.target})
        } else {
            json!({})
        };
        if let Some(sequence) = sequence {
            let state = json!(self.state);
            row["schema"] = "variant1.browser-event.v1".into();
            row["sequence"] = sequence.into();
            row["event_id"] = self.id.replacen("browserop_", "browserevent_", 1).into();
            row["kind"] = format!("operation.{}", state.as_str().unwrap_or_default()).into();
            row["created_at"] = (self.updated as f64 / 1000.0).into();
            row["payload"] = json!({"operation_id":self.id,"kind":self.action,
                "previous_state":"dispatched","result":result,"diagnostic":diagnostic,
                "recovery":self.interrupted});
        } else {
            row["schema"] = "variant1.browser-operation.v1".into();
            row["operation_id"] = self.id.clone().into();
            row["kind"] = self.action.clone().into();
            row["state"] = json!(self.state);
            row["before"] = json!({"generation":self.generation,"document_epoch":self.epoch,
                "observation_revision":self.revision});
            row["idempotency_key"] = Value::Null;
            row["diagnostic"] = json!(diagnostic);
            row["result"] = result;
            row["updated_at"] = (self.updated as f64 / 1000.0).into();
        }
        row
    }
}

impl Journal {
    pub(super) fn open(profile: &Path) -> Result<Self> {
        let root = Directory::open(&profile.join("data/browser"), true)?;
        let target = root.path.join("operations");
        let pinned = present(&root, PIN)?;
        if !target.try_exists()? {
            ensure!(!target.is_symlink() && !pinned, INVALID);
            let temp = tempfile::Builder::new()
                .prefix(".operations-")
                .tempdir_in(&root.path)?;
            let dir = Directory::open(temp.path(), false)?;
            drop(Self::open_db(&dir, true)?);
            #[cfg(unix)]
            std::fs::File::open(&dir.path)?.sync_all()?;
            drop(dir);
            std::fs::rename(temp.path(), &target)?;
            #[cfg(unix)]
            std::fs::File::open(&root.path)?.sync_all()?;
        }
        let journal = Self::open_db(&root.child("operations", false)?, false)?;
        let proof = digest(&journal.0.key, "identity", 1)?;
        if !pinned {
            let untouched = journal.db()?.query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM operations)
                AND NOT EXISTS(SELECT 1 FROM events) AND NOT EXISTS(SELECT 1 FROM retired)",
                [],
                |row| row.get::<_, bool>(0),
            )?;
            ensure!(untouched, INVALID);
            let mut stage = Stage::new(&root)?;
            stage.writer().write_all(proof.as_bytes())?;
            stage.publish(&root, PIN.as_ref(), false)?;
        }
        let mut pin = root.read(PIN)?;
        let mut stored = [0u8; 64];
        ensure!(pin.metadata()?.len() == stored.len() as u64, INVALID);
        pin.read_exact(&mut stored)?;
        ensure!(stored == proof.as_bytes(), INVALID);
        journal.recover()?;
        Ok(journal)
    }

    fn open_db(dir: &Directory, fresh: bool) -> Result<Self> {
        ensure!(present(dir, DB)? != fresh, INVALID);
        for suffix in ["-wal", "-shm", "-journal"] {
            ensure!(!present(dir, &format!("{DB}{suffix}"))? || !fresh, INVALID);
        }
        let (key, lock) = private_key(dir, fresh)?;
        let mut flags = OpenFlags::SQLITE_OPEN_NOFOLLOW | OpenFlags::SQLITE_OPEN_READ_WRITE;
        if fresh {
            flags |= OpenFlags::SQLITE_OPEN_CREATE;
        }
        let mut db = Connection::open_with_flags(dir.path.join(DB), flags)?;
        db.busy_timeout(Duration::from_secs(2))?;
        db.execute_batch(
            "PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON;
            PRAGMA secure_delete=ON; PRAGMA synchronous=FULL; PRAGMA temp_store=MEMORY;",
        )?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let marker = digest(&key, "profile", 1)?;
        if fresh {
            tx.execute_batch("CREATE TABLE profile(marker TEXT PRIMARY KEY);
                CREATE TABLE retired(chat TEXT PRIMARY KEY);
                CREATE TABLE operations(seq INTEGER PRIMARY KEY AUTOINCREMENT,
                    id TEXT NOT NULL UNIQUE,chat TEXT NOT NULL,audience TEXT NOT NULL,
                    pending INTEGER NOT NULL,body BLOB NOT NULL,proof BLOB NOT NULL);
                CREATE INDEX operation_scope ON operations(audience,seq);
                CREATE INDEX operation_chat ON operations(chat);
                CREATE INDEX operation_pending ON operations(pending) WHERE pending=1;
                CREATE TABLE events(seq INTEGER PRIMARY KEY AUTOINCREMENT,
                    audience TEXT NOT NULL,id TEXT NOT NULL UNIQUE REFERENCES operations(id) ON DELETE CASCADE);
                CREATE INDEX event_scope ON events(audience,seq);")?;
            tx.execute("INSERT INTO profile VALUES(?)", [&marker])?;
        }
        ensure!(
            tx.query_row("SELECT marker FROM profile", [], |r| r.get::<_, String>(0))? == marker,
            INVALID
        );
        tx.commit()?;
        Ok(Self(Arc::new(Storage {
            db: Mutex::new(db),
            key,
            _lock: lock,
        })))
    }

    fn db(&self) -> Result<MutexGuard<'_, Connection>> {
        self.0.db.lock().map_err(|_| anyhow::anyhow!(INVALID))
    }

    fn check(db: &Connection, chat: &str) -> Result<()> {
        ensure!(
            !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM retired WHERE chat=?)",
                [chat],
                |row| row.get::<_, bool>(0)
            )?,
            "Browser history is retired."
        );
        Ok(())
    }

    pub(in crate::native) fn delete(&self, chat: &str) -> Result<()> {
        ensure!(!chat.is_empty(), INVALID);
        let chat = digest(&self.0.key, "chat", chat)?;
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("INSERT OR IGNORE INTO retired VALUES(?)", [&chat])?;
        tx.execute("DELETE FROM operations WHERE chat=?", [&chat])?;
        tx.commit()?;
        Ok(())
    }

    fn record(&self, row: &rusqlite::Row<'_>) -> Result<Record> {
        let body = row.get_ref(4)?.as_blob().ok().context(INVALID)?;
        let proof = row.get_ref(5)?.as_blob().ok().context(INVALID)?;
        ensure!(body.len() <= 4096 && proof.len() == 32, INVALID);
        mac(&self.0.key, "record", body)
            .verify_slice(proof)
            .map_err(|_| anyhow::anyhow!(INVALID))?;
        let (record, sequence): (Record, Option<u64>) = serde_json::from_slice(body)?;
        let pending = record.state == State::Dispatched;
        ensure!(
            row.get::<_, String>(0)? == record.id
                && row.get::<_, String>(1)? == record.chat
                && row.get::<_, String>(2)? == record.audience
                && row.get::<_, i64>(3)? == i64::from(pending)
                && sequence.is_none() == pending
                && row.get::<_, Option<u64>>(6)? == sequence
                && (pending || row.get::<_, String>(7)? == record.audience),
            INVALID
        );
        Ok(record)
    }

    fn write(&self, db: &Connection, record: &Record) -> Result<()> {
        let sequence = if record.state == State::Dispatched {
            ensure!(
                !db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM events WHERE id=?)",
                    [&record.id],
                    |row| row.get::<_, bool>(0)
                )?,
                INVALID
            );
            None
        } else {
            db.execute(
                "INSERT INTO events(audience,id) VALUES(?,?)",
                params![record.audience, record.id],
            )?;
            Some(db.last_insert_rowid())
        };
        let body = serde_json::to_vec(&(record, sequence))?;
        let proof = mac(&self.0.key, "record", &body).finalize().into_bytes();
        if record.state == State::Dispatched {
            db.execute(
                "INSERT INTO operations(id,chat,audience,pending,body,proof) VALUES(?,?,?,1,?,?)",
                params![
                    record.id,
                    record.chat,
                    record.audience,
                    body,
                    proof.as_slice()
                ],
            )?;
        } else {
            ensure!(
                db.execute(
                    "UPDATE operations SET pending=0,body=?,proof=?
                WHERE id=? AND chat=? AND audience=? AND pending=1",
                    params![
                        body,
                        proof.as_slice(),
                        record.id,
                        record.chat,
                        record.audience
                    ]
                )? == 1,
                INVALID
            );
        }
        Ok(())
    }

    fn recover(&self) -> Result<()> {
        let mut db = self.db()?;
        loop {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut pending = Vec::new();
            {
                let mut stmt = tx.prepare(&format!("{ROWS} WHERE o.pending=1 LIMIT 64"))?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    pending.push(self.record(row)?);
                }
            }
            if pending.is_empty() {
                return Ok(());
            }
            for mut record in pending {
                record.interrupt();
                self.write(&tx, &record)?;
            }
            tx.commit()?;
        }
    }

    fn finish(&self, record: &Record) -> Result<()> {
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        self.write(&tx, record)?;
        tx.commit()?;
        Ok(())
    }

    fn admit(&self, record: Record) -> Result<Operation> {
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        Self::check(&tx, &record.chat)?;
        let previous = {
            let mut stmt = tx.prepare(&format!("{ROWS} WHERE o.id=?"))?;
            let mut rows = stmt.query([&record.id])?;
            rows.next()?.map(|row| self.record(row)).transpose()?
        };
        let replay = previous.is_some();
        let record = if let Some(old) = previous {
            ensure!(
                record.chat == old.chat
                    && record.audience == old.audience
                    && record.authority == old.authority
                    && record.request == old.request
                    && record.action == old.action
                    && record.modifying == old.modifying
                    && record.generation == old.generation
                    && (record.action == "new_page" || record.target == old.target),
                CONFLICT
            );
            old
        } else {
            self.write(&tx, &record)?;
            record
        };
        tx.commit()?;
        Ok(Operation {
            journal: self.clone(),
            record,
            replay,
        })
    }

    fn history(&self, scope: &Scope, args: &Value) -> Result<Value> {
        let events = match field(args, "kind") {
            "events" => true,
            "operations" => false,
            "traces" | "downloads" => bail!("This browser does not support that history yet."),
            _ => bail!("Choose events or operations for browser history."),
        };
        let limit = args
            .get("limit")
            .map_or(Some(100), Value::as_u64)
            .context("Invalid browser history limit.")?
            .clamp(1, 1000);
        let after = args
            .get("after_sequence")
            .map_or(Some(0), Value::as_u64)
            .filter(|n| *n <= i64::MAX as u64)
            .context("Invalid browser history cursor.")?;
        let filter = args
            .get("operation_id")
            .map_or(Some(""), Value::as_str)
            .filter(|id| {
                id.is_empty()
                    || id
                        .strip_prefix("browserop_")
                        .is_some_and(|s| s.len() == 32 && s.bytes().all(|c| c.is_ascii_hexdigit()))
            })
            .context("Invalid browser operation ID.")?;
        let condition = if events {
            "e.audience=?1 AND e.seq>?2 AND (?3='' OR o.id=?3) ORDER BY e.seq LIMIT ?4"
        } else {
            "o.audience=?1 AND (?3='' OR o.id=?3) ORDER BY o.seq DESC LIMIT ?4"
        };
        let db = self.db()?;
        Self::check(&db, &scope.chat)?;
        let mut stmt = db.prepare(&format!("{ROWS} WHERE {condition}"))?;
        let mut rows = stmt.query(params![scope.audience, after, filter, limit])?;
        let mut values = Vec::new();
        while let Some(row) = rows.next()? {
            let record = self.record(row)?;
            ensure!(
                record.chat == scope.chat && record.audience == scope.audience,
                INVALID
            );
            let sequence = if events {
                Some(row.get::<_, u64>(6)?)
            } else {
                None
            };
            values.push(record.project(&scope.session, &scope.chat_id, sequence));
        }
        Ok(Value::Array(values))
    }
}

struct Scope {
    chat_id: String,
    session: String,
    chat: String,
    audience: String,
    authority: String,
}

fn target_id(key: &Key, tab: &str) -> Result<String> {
    let generated = tab.strip_prefix("url:").is_some_and(|id| {
        (id.len() == 48 && id.bytes().all(|c| c.is_ascii_hexdigit()))
            || (id.len() == 36
                && id.bytes().enumerate().all(|(i, c)| {
                    if matches!(i, 8 | 13 | 18 | 23) {
                        c == b'-'
                    } else {
                        c.is_ascii_hexdigit()
                    }
                }))
    });
    if generated {
        return Ok(tab.into());
    }
    Ok(format!("target_{}", &digest(key, "tab", tab)?[..32]))
}

fn operation_id(key: &Key, chat: &str, supplied: Option<&Value>, origin: &Value) -> Result<String> {
    let idempotency = supplied
        .map_or(Some(""), Value::as_str)
        .filter(|key| key.len() <= 512 && key.trim() == *key && !key.chars().any(char::is_control))
        .context("Invalid browser idempotency key.")?;
    let identity = if idempotency.is_empty() {
        digest(key, "origin", (chat, origin))?
    } else {
        digest(key, "idempotency", (chat, idempotency))?
    };
    Ok(format!("browserop_{}", &identity[..32]))
}

impl Request<'_> {
    fn journal_scope(&self) -> Result<Scope> {
        ensure!(
            self.call.owner["scope"]["chat_id"] == self.call.chat_id
                && !self.call.chat_id.is_empty(),
            INVALID
        );
        let key = &self.browser.journal.as_ref().context(INVALID)?.0.key;
        let chat = digest(key, "chat", &self.call.chat_id)?;
        let mut owner = self.call.owner.clone();
        let work = owner["scope"].as_object_mut().context(INVALID)?;
        work.remove("kernel_generation");
        work.remove("catalog_release_id");
        let session = self.session_id();
        let audience = digest(
            key,
            "audience",
            (
                &chat,
                &session,
                owner,
                &self.selection,
                self.binding.as_ref().map(|entry| &entry.selection),
            ),
        )?;
        let authority = digest(
            key,
            "authority",
            (
                &audience,
                self.epoch,
                self.generation,
                &self.call.owner,
                self.binding.as_ref().map(|entry| &entry.nonce),
            ),
        )?;
        Ok(Scope {
            chat_id: self.call.chat_id.clone(),
            session,
            chat,
            audience,
            authority,
        })
    }

    fn check_journal_owner(&self) -> Result<()> {
        let active = self.browser.runs.lock().unwrap();
        let turn = active
            .get(&self.call.chat_id)
            .filter(|r| r.id == self.call.run_id && !r.ticket.is_empty() && !r.finalizing)
            .context("Browser history requires an active turn.")?;
        let host = self.browser.inside.lock().unwrap();
        ensure!(
            !self.cancel.is_cancelled()
                && !*turn.cancel.borrow()
                && host.epoch == self.epoch
                && (self.binding.is_none() || turn.owner == host.owner),
            "Browser owner changed."
        );
        Ok(())
    }

    pub(in crate::native::browser) async fn check_journal_selection(&self) -> Result<()> {
        let (selected, binding) = self.browser.binding(&self.call.chat_id).await?;
        ensure!(
            selected == self.selection
                && binding.as_ref().map(|b| &b.nonce) == self.binding.as_ref().map(|b| &b.nonce),
            "Browser selection changed."
        );
        self.check_journal_owner()
    }

    pub(super) async fn history(&self, args: &Value) -> Result<Value> {
        self.check_journal_owner()?;
        let scope = self.journal_scope()?;
        let journal = self.browser.journal.clone().context(INVALID)?;
        let args = args.clone();
        let value = spawn_blocking(move || journal.history(&scope, &args)).await??;
        self.check_journal_selection().await?;
        Ok(value)
    }

    pub(super) async fn reserve(
        &self,
        name: &str,
        args: &Value,
        tab: &str,
        rows: &[Value],
        modifying: bool,
    ) -> Result<Operation> {
        self.check_journal_owner()?;
        let scope = self.journal_scope()?;
        let journal = self.browser.journal.clone().context(INVALID)?;
        let key = &journal.0.key;
        let id = operation_id(
            key,
            &scope.chat,
            args.get("idempotency_key"),
            &self.call.origin,
        )?;
        let mut payload = self.call.args.clone();
        canonicalize(&mut payload)?;
        let request = digest(key, "request", (name, &self.call.alias, payload))?;
        let target = target_id(key, tab)?;
        let epoch = rows
            .iter()
            .find(|r| r["tab_id"] == tab)
            .and_then(|r| r["document_epoch"].as_u64())
            .unwrap_or_default();
        let element = self.element_handle();
        let revision = if element["kind"] == "element" {
            element["revision"].as_u64().unwrap_or_default()
        } else {
            0
        };
        let stamp = now();
        let record = Record {
            id,
            chat: scope.chat,
            audience: scope.audience,
            authority: scope.authority,
            request,
            target,
            action: name.to_owned(),
            modifying,
            generation: self.generation,
            epoch,
            revision,
            state: State::Dispatched,
            created: stamp,
            updated: stamp,
            interrupted: false,
        };
        let op = spawn_blocking(move || journal.admit(record)).await??;
        self.check_journal_selection().await?;
        self.call
            .set_receipt_metadata(json!({"operation_id":op.id(),"replayed":op.replay}))?;
        Ok(op)
    }
}

pub(super) struct Operation {
    journal: Journal,
    record: Record,
    replay: bool,
}

impl Operation {
    pub(super) fn id(&self) -> &str {
        &self.record.id
    }

    pub(super) fn replay(&self) -> Result<Option<Value>> {
        if !self.replay {
            return Ok(None);
        }
        let record = &self.record;
        match record.state {
            State::Committed => Ok(Some(
                json!({"schema":"variant1.browser-operation-replay.v1",
                "ok":true,"replayed":true,"operation_id":record.id,"action":record.action,"target_id":record.target}),
            )),
            State::UnknownEffect | State::Dispatched if record.modifying => {
                Err(unknown_effect(UNCERTAIN))
            }
            _ => bail!("This browser request did not complete. Check session history."),
        }
    }

    pub(super) async fn settle(mut self, mut outcome: Result<Value>) -> Result<Value> {
        ensure!(!self.replay, INVALID);
        let modifying = self.record.modifying;
        let state = match &mut outcome {
            Ok(view) => {
                if view.is_object() && view.get("$variant1_handle").is_none() {
                    view["operation_id"] = self.id().into();
                    if view["result"].is_object() {
                        view["result"]["operation_id"] = self.id().into();
                    }
                }
                State::Committed
            }
            Err(err) if is_unknown_effect(err) => State::UnknownEffect,
            Err(_) => State::Failed,
        };
        let settled = spawn_blocking(move || {
            self.record.state = state;
            self.record.updated = now();
            self.journal.finish(&self.record)
        })
        .await;
        if !matches!(settled, Ok(Ok(()))) {
            if modifying {
                return Err(unknown_effect(UNCERTAIN));
            }
            bail!(INVALID);
        }
        outcome
    }
}

impl Drop for Operation {
    fn drop(&mut self) {
        if !self.replay && self.record.state == State::Dispatched {
            self.record.interrupt();
            let _ = self.journal.finish(&self.record);
        }
    }
}
