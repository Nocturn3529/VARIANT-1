use super::records;
use crate::sessions::now;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OpenFlags, TransactionBehavior};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::path::Path;
use std::time::Duration;
use variant1_kernel_supervisor::bridge::canonicalize;

pub(super) struct Writer {
    pub db: Connection,
    _ownership: crate::FileLock,
}

pub(super) fn clean(raw: &str, max: usize, required: bool) -> Result<&str> {
    let value = raw.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c));
    ensure!(
        (!required || !value.is_empty()) && !value.contains('\0') && value.chars().count() <= max,
        "invalid work field"
    );
    Ok(value)
}

pub(super) fn field<'a>(
    data: &'a Value,
    key: &str,
    limit: usize,
    required: bool,
) -> Result<&'a str> {
    let raw = match &data[key] {
        Value::Null => "",
        value => value.as_str().context("invalid work field")?,
    };
    clean(raw, limit, required)
}

pub(super) fn object(value: &Value) -> Result<Value> {
    if value.is_null() {
        return Ok(json!({}));
    }
    ensure!(value.is_object(), "work field must be an object");
    Ok(value.clone())
}

pub(super) fn canonical(mut value: Value) -> Result<String> {
    canonicalize(&mut value)?;
    Ok(serde_json::to_string(&value)?)
}

pub(super) fn encode(value: &Value) -> Result<String> {
    let text = canonical(value.clone())?;
    let limit = std::env::var("VARIANT1_WORK_MAX_INLINE_JSON_BYTES")
        .ok()
        .filter(|v| !v.is_empty())
        .map(|v| v.trim().parse::<i64>())
        .transpose()?
        .unwrap_or(4 * 1024 * 1024)
        .max(64 * 1024) as usize;
    ensure!(text.len() <= limit, "inline work JSON too large");
    Ok(text)
}

pub(super) fn fingerprint(operation: &str, arguments: &Value) -> Result<String> {
    let bytes = canonical(json!({"operation":operation, "arguments":arguments}))?;
    Ok(format!("{:x}", Sha256::digest(bytes.as_bytes())))
}

pub(super) fn creation(job: &Value) -> Value {
    json!({
        "kind":job["kind"], "owner":job["owner"], "scope":job["scope"], "priority":job["priority"],
        "input_manifest":job["input_manifest"], "artifact_refs":job["artifact_refs"],
        "retry_policy":job["retry_policy"], "max_attempts":job["max_attempts"]
    })
}

pub(super) fn job(db: &Connection, id: &str) -> Result<Value> {
    let mut statement = db.prepare_cached("SELECT * FROM work_job WHERE job_id=?")?;
    let mut rows = statement.query([id])?;
    records::job(rows.next()?.context("unknown work job")?)
}

fn add_column(db: &Connection, table: &str, name: &str, definition: &str) -> Result<bool> {
    let exists: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?) WHERE name=?)",
        [table, name],
        |r| r.get(0),
    )?;
    if !exists {
        db.execute(
            &format!("ALTER TABLE {table} ADD COLUMN {name} {definition}"),
            [],
        )?;
    }
    Ok(!exists)
}

fn migrate(db: &Connection) -> Result<()> {
    db.execute_batch(include_str!("schema.sql"))?;
    add_column(db, "work_job", "continuation", "INTEGER NOT NULL DEFAULT 0")?;
    if add_column(db, "work_job", "sync_handler", "INTEGER NOT NULL DEFAULT 0")? {
        db.execute(
            "UPDATE work_job SET sync_handler=1 WHERE status='running'",
            [],
        )?;
    }
    for table in ["work_job", "work_event", "work_operation"] {
        add_column(db, table, "request_fingerprint", "TEXT NOT NULL DEFAULT ''")?;
    }
    let mut stmt = db.prepare("SELECT * FROM work_job WHERE request_fingerprint=''")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let job = records::job(row)?;
        let mut request = creation(&job);
        request["scope"] = records::object(row, "scope_json")?;
        let digest = fingerprint("work.job.create", &request)?;
        db.execute(
            "UPDATE work_job SET request_fingerprint=? WHERE job_id=? AND request_fingerprint=''",
            params![digest, row.get::<_, String>("job_id")?],
        )?;
    }
    let mut stmt = db.prepare("SELECT * FROM work_operation WHERE request_fingerprint=''")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let mut request = records::object(row, "request_json")?;
        request.as_object_mut().unwrap().remove("attribution");
        request["scope"] = records::object(row, "scope_json")?;
        let digest = fingerprint(row.get_ref("kind")?.as_str()?, &request)?;
        db.execute("UPDATE work_operation SET request_fingerprint=? WHERE operation_id=? AND request_fingerprint=''",
            params![digest,row.get::<_,String>("operation_id")?])?;
    }
    db.execute(
        "INSERT OR IGNORE INTO work_schema_migration(version,applied_at,description)
        VALUES(5,?,'Fence synchronous Work handlers on lease expiry')",
        [now()?],
    )?;
    Ok(())
}

fn compatible(db: &Connection) -> Result<()> {
    let used:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%')",
        [],|r|r.get(0))?;
    if used {
        let version: i64 = db.query_row(
            "SELECT coalesce(max(version),0) FROM work_schema_migration",
            [],
            |r| r.get(0),
        )?;
        ensure!(version <= 6, "unsupported work schema");
    }
    Ok(())
}

pub(super) fn open(profile: &Path, path: &Path) -> Result<Writer> {
    ensure!(
        profile.is_absolute(),
        "native work requires an absolute profile"
    );
    let root = profile.canonicalize()?;
    let dir = path
        .parent()
        .context("work database directory is required")?;
    let relative = dir
        .strip_prefix(profile)
        .context("work database outside native profile")?;
    let mut checked = root.clone();
    for component in relative.components() {
        ensure!(
            matches!(component, std::path::Component::Normal(_)),
            "invalid work directory"
        );
        checked.push(component);
        if !checked.try_exists()? {
            fs::create_dir(&checked)?;
        }
        ensure!(
            fs::symlink_metadata(&checked)?.is_dir() && checked.canonicalize()?.starts_with(&root),
            "invalid work directory"
        );
    }
    let path = checked.join(path.file_name().context("invalid work file")?);
    match fs::symlink_metadata(&path) {
        Ok(metadata) => {
            ensure!(metadata.is_file(), "invalid native work store");
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                ensure!(metadata.nlink() == 1, "shared work inode");
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let lock = options.open(checked.join(".native-work.lock"))?;
    ensure!(lock.metadata()?.is_file(), "invalid worker lock");
    let lock = crate::FileLock::acquire(lock).context("native work store already owned")?;
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(Duration::from_secs(30))?;
    compatible(&db)?;
    db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON;")?;
    super::WorkService::migrate_schema(&mut db)?;
    Ok(Writer {
        db,
        _ownership: lock,
    })
}

impl super::WorkService {
    pub fn migrate_schema(db: &mut Connection) -> Result<()> {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        compatible(&tx)?;
        migrate(&tx)?;
        super::validate_schema(&tx)?;
        tx.commit()?;
        Ok(())
    }
}
