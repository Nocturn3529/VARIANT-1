use anyhow::{ensure, Context, Result};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use variant1_runtime::artifacts::files::Directory;

#[derive(Clone)]
pub(in crate::native) struct Preferences {
    path: PathBuf,
    profiles: PathBuf,
}

pub(super) const STALE: &str = "revision_conflict";
pub(super) const UNSUPPORTED: &str = "unsupported_selection";
const DEFAULT: &str = "@default";

fn location(root: &Path, key: &str, name: &str, installed: bool) -> Result<PathBuf> {
    if !installed {
        if let Some(path) = std::env::var_os(key).filter(|s| !s.is_empty()) {
            let path = PathBuf::from(path);
            ensure!(
                path.is_absolute() && path.file_name().is_some(),
                "invalid browser path"
            );
            return Ok(path);
        }
    }
    Ok(root.join("data/browser").join(name))
}

fn load(db: &Connection, owner: &str) -> Result<(Value, i64)> {
    let raw = db
        .query_row(
            "SELECT selection_json,revision FROM browser_preference WHERE owner_id=?1",
            [owner],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()?;
    let Some((value, revision)) = raw else {
        return Ok((json!({}), 0));
    };
    ensure!(
        revision >= 0 && value.len() <= 64 * 1024,
        "invalid browser preference"
    );
    let selection = serde_json::from_str::<Value>(&value)?;
    let keys = selection
        .as_object()
        .context("invalid browser preference")?;
    if keys.is_empty() {
        return Ok((selection, revision));
    }
    let mode = selection["mode"].as_str().context("missing browser mode")?;
    if mode == "embedded" {
        return Ok((normalize(&selection)?, revision));
    }
    ensure!(
        matches!(mode, "personal" | "managed" | "cloud" | "cdp"),
        "invalid browser mode"
    );
    Ok((json!({"mode":mode}), revision))
}

fn normalize(selection: &Value) -> Result<Value> {
    ensure!(
        selection["mode"] == "embedded"
            && selection.as_object().is_some_and(|m| m
                .keys()
                .all(|k| matches!(k.as_str(), "mode" | "evaluate_enabled")))
            && selection
                .get("evaluate_enabled")
                .is_none_or(Value::is_boolean),
        UNSUPPORTED
    );
    Ok(selection.clone())
}

fn table(db: &Connection, name: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
        [name],
        |r| r.get(0),
    )?)
}

impl Preferences {
    pub(super) fn new(profile: &Path, installed: bool) -> Result<Self> {
        Ok(Self {
            path: location(
                profile,
                "VARIANT1_BROWSER_FABRIC_DB",
                "browser-fabric.sqlite3",
                installed,
            )?,
            profiles: location(
                profile,
                "VARIANT1_BROWSER_PROFILE_ROOT",
                "profiles",
                installed,
            )?,
        })
    }

    fn open(&self, write: bool, create: bool) -> Result<Option<Connection>> {
        if !create && !self.path.try_exists()? {
            ensure!(!self.path.is_symlink(), "invalid browser store");
            return Ok(None);
        }
        let root = Directory::open(self.path.parent().context("invalid database")?, create)?;
        let path = root
            .path
            .join(self.path.file_name().context("invalid database name")?);
        for extension in ["", "-wal", "-shm", "-journal"] {
            let mut name = path.clone().into_os_string();
            name.push(extension);
            let target = Path::new(&name);
            ensure!(
                !target.is_symlink() && (!target.try_exists()? || target.is_file()),
                "invalid browser storage"
            );
        }
        let mut flags = OpenFlags::SQLITE_OPEN_NOFOLLOW | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        flags |= if write {
            OpenFlags::SQLITE_OPEN_READ_WRITE
        } else {
            OpenFlags::SQLITE_OPEN_READ_ONLY
        };
        if create {
            flags |= OpenFlags::SQLITE_OPEN_CREATE;
        }
        let db = Connection::open_with_flags(path, flags)?;
        db.busy_timeout(Duration::from_secs(2))?;
        db.pragma_update(None, "trusted_schema", false)?;
        Ok(Some(db))
    }

    pub(super) fn effective(&self, chat: &str) -> Result<Value> {
        let (choice, revision, default) = if let Some(mut db) = self.open(false, false)? {
            let tx = db.transaction()?;
            if table(&tx, "browser_preference")? {
                let (choice, revision) = load(&tx, if chat.is_empty() { DEFAULT } else { chat })?;
                let default = if !chat.is_empty() && choice["mode"].is_null() {
                    load(&tx, DEFAULT)?.0
                } else {
                    Value::Null
                };
                (choice, revision, default)
            } else {
                (Value::Null, 0, Value::Null)
            }
        } else {
            (Value::Null, 0, Value::Null)
        };
        let own = !choice["mode"].is_null();
        let selection = if own {
            choice
        } else if !default["mode"].is_null() {
            default
        } else {
            json!({"mode":"embedded"})
        };
        let mut result = json!({"selection":selection,"revision":revision});
        if !chat.is_empty() {
            result["selection_source"] = json!(if own { "chat" } else { "default" });
        }
        Ok(result)
    }

    pub(super) fn settings(&self) -> Result<Value> {
        Ok(
            json!({"default":self.effective("")?,"browsers":[],"catalog":{"modes":["embedded"],"fields":[],"defaults":{},"cloud_providers":[]}}),
        )
    }

    pub(super) fn select(&self, chat: &str, selection: &Value, revision: i64) -> Result<Value> {
        let chosen = normalize(selection)?;
        let owner = if chat.is_empty() { DEFAULT } else { chat };
        let mut db = self.open(true, true)?.context("missing browser store")?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch("CREATE TABLE IF NOT EXISTS browser_preference(owner_id TEXT PRIMARY KEY,selection_json TEXT NOT NULL,state_json TEXT NOT NULL DEFAULT '{}',revision INTEGER NOT NULL,updated_at REAL NOT NULL);")?;
        let current: i64 = tx
            .query_row(
                "SELECT revision FROM browser_preference WHERE owner_id=?1",
                [owner],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0);
        ensure!(current == revision && current >= 0, STALE);
        let next = current.checked_add(1).context(STALE)?;
        let updated = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64();
        let state = json!({"state":"idle","message":"","actions":[]});
        let changed=tx.execute("INSERT INTO browser_preference(owner_id,selection_json,state_json,revision,updated_at) VALUES(?,?,?,?,?) ON CONFLICT(owner_id) DO UPDATE SET selection_json=excluded.selection_json,state_json=excluded.state_json,revision=excluded.revision,updated_at=excluded.updated_at",rusqlite::params![owner,chosen.to_string(),state.to_string(),next,updated])?;
        ensure!(changed == 1, STALE);
        tx.commit()?;
        Ok(json!({"selection":chosen,"revision":next,"ok":true}))
    }

    pub(in crate::native) fn delete(&self, chat: &str) -> Result<()> {
        ensure!(!chat.is_empty() && chat != DEFAULT, "invalid browser owner");
        if let Some(db) = self.open(true, false)? {
            if table(&db, "browser_preference")? {
                db.execute("DELETE FROM browser_preference WHERE owner_id=?1", [chat])?;
            }
        }
        Ok(())
    }

    pub(super) fn recordings(&self, chat: &str) -> Result<Value> {
        let mut items = Vec::new();
        let Some(db) = self.open(false, false)? else {
            return Ok(json!({"items":[]}));
        };
        if table(&db, "browser_session")?
            && table(&db, "browser_profile")?
            && self.profiles.try_exists()?
        {
            let root = Directory::open(&self.profiles, false)?;
            let mut query=db.prepare("SELECT s.session_id,p.profile_id,p.user_data_dir FROM browser_session s JOIN browser_profile p ON p.profile_id=s.profile_id WHERE json_extract(s.scope_json,'$.chat_id')=?1 AND coalesce(json_extract(p.scope_json,'$.chat_id'),'') IN ('',?1)")?;
            let mut sessions = query.query([chat])?;
            while let Some(row) = sessions.next()? {
                let id = row.get::<_, String>(0)?;
                let profile = row.get::<_, String>(1)?;
                let path = PathBuf::from(row.get::<_, String>(2)?);
                let Ok(dir) = root.child(&profile, false) else {
                    continue;
                };
                if dir.path != path {
                    continue;
                }
                let Ok(folder) = dir
                    .child("recordings", false)
                    .and_then(|d| d.child(&id, false))
                else {
                    continue;
                };
                for entry in std::fs::read_dir(&folder.path)? {
                    let entry = entry?;
                    let Some(name) = entry
                        .file_name()
                        .to_str()
                        .map(String::from)
                        .filter(|s| s.ends_with(".webm"))
                    else {
                        continue;
                    };
                    if !entry.file_type()?.is_file() {
                        continue;
                    }
                    let Ok(file) = folder.read(&name) else {
                        continue;
                    };
                    let stat = file.metadata()?;
                    if !stat.is_file() {
                        continue;
                    }
                    let modified = stat
                        .modified()?
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs_f64();
                    items.push(json!({"name":name,"path":folder.path.join(&name),"bytes":stat.len(),"modified_at":modified,"session_id":id,"complete":true}));
                    ensure!(items.len() <= 4096, "recording list too large");
                }
            }
        }
        items.sort_by(|a, b| {
            b["modified_at"]
                .as_f64()
                .partial_cmp(&a["modified_at"].as_f64())
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        Ok(json!({"items":items}))
    }
}
