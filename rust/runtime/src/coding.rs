mod checks;
mod git;
mod review;
mod service;
mod store;
mod worktrees;

pub use checks::{CheckRecipe, CODING_CHECK_JOB};

use crate::{
    artifacts::{canonical, files::Directory, ArtifactStore},
    execution::ExecutionService,
    execution_store::{new_execution_id, paths},
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use git::Git;
use rusqlite::{params, Connection, Params, TransactionBehavior};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use store::{event, one, rows};

#[derive(Clone)]
pub struct CodingRuntime(Arc<Inner>);

struct Inner {
    git: Git,
    database: PathBuf,
    managed: PathBuf,
    db: Mutex<Connection>,
    changes: Mutex<()>,
    artifacts: Arc<ArtifactStore>,
    execution: Arc<ExecutionService>,
    recipes: Mutex<BTreeMap<String, CheckRecipe>>,
}

#[derive(Clone)]
pub struct CodingConfig {
    pub database: PathBuf,
    pub managed_root: PathBuf,
    pub git_executable: Option<PathBuf>,
    pub git_timeout: Duration,
}

impl CodingConfig {
    pub fn check_bindings(&self, db: &Connection) -> Result<()> {
        if !paths::check_schema(
            db,
            &[
                "coding_schema_migration",
                "coding_repository",
                "coding_worktree",
                "coding_operation",
                "coding_review",
                "coding_review_file",
                "coding_review_finding",
                "coding_check_run",
                "coding_event",
            ],
        )? {
            return Ok(());
        }
        let mut statement = db.prepare(
            "SELECT repository_id,worktree_id,root FROM coding_worktree WHERE state<>'retired'",
        )?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let target = worktrees::slot(
                &self.managed_root,
                row.get_ref(0)?.as_str()?,
                row.get_ref(1)?.as_str()?,
            )?;
            ensure!(
                key(&target)? == key(Path::new(row.get_ref(2)?.as_str()?))?,
                "configured managed worktree root conflicts with existing worktrees"
            );
        }
        Ok(())
    }

    pub fn new(data_root: &Path) -> Self {
        let root = data_root.join("coding");
        Self {
            database: root.join("coding.sqlite3"),
            managed_root: root.join("worktrees"),
            git_executable: None,
            git_timeout: Duration::from_secs(30),
        }
    }
}

fn lock<T>(value: &Mutex<T>) -> Result<MutexGuard<'_, T>> {
    value
        .lock()
        .map_err(|_| anyhow!("coding service unavailable"))
}
fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}
fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn fingerprint(kind: &str, args: &Value) -> Result<String> {
    Ok(sha(&canonical(json!({"operation":kind,"arguments":args}))?))
}
fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}
fn required<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .filter(|s| !s.is_empty() && !s.contains('\0'))
        .with_context(|| format!("missing {key}"))
}
fn nullable(value: &str) -> Option<&str> {
    (!value.is_empty()).then_some(value)
}
fn path(value: &Path) -> Result<&str> {
    value.to_str().context("non-UTF8 coding path")
}
fn key(value: &Path) -> Result<String> {
    let path = path(value)?;
    Ok(if cfg!(windows) {
        path.trim_start_matches(r"\\?\")
            .replace('/', r"\")
            .to_lowercase()
    } else {
        path.to_string()
    })
}

const IDS: [&str; 9] = [
    "chat_id",
    "conversation_id",
    "branch_id",
    "workspace_id",
    "goal_id",
    "goal_run_id",
    "step_id",
    "worktree_id",
    "catalog_release_id",
];
const NUMBERS: [&str; 3] = ["workspace_revision", "attempt", "kernel_generation"];

fn scope(value: &Value) -> Result<Value> {
    let raw = value
        .get("scope")
        .filter(|v| v.is_object())
        .unwrap_or(value);
    ensure!(
        raw.is_null() || raw.is_object(),
        "invalid coding work scope"
    );
    let mut out = json!({});
    for key in IDS {
        if raw[key].is_null() {
            continue;
        }
        let id = raw[key]
            .as_str()
            .context("invalid scope identifier")?
            .trim();
        ensure!(
            id.chars().count() <= 512 && !id.contains('\0'),
            "invalid coding scope"
        );
        if !id.is_empty() {
            out[key] = id.into()
        }
    }
    for key in NUMBERS {
        let value = &raw[key];
        if value.is_null() || value == "" {
            continue;
        }
        let n = value
            .as_u64()
            .or_else(|| value.as_str()?.parse::<u64>().ok())
            .context("invalid scope counter")?;
        ensure!(n <= i64::MAX as u64, "invalid scope counter");
        if n > 0 {
            out[key] = n.into()
        }
    }
    Ok(out)
}
fn full_scope(value: &Value) -> Value {
    let mut out = value.clone();
    for key in IDS {
        if out[key].is_null() {
            out[key] = "".into()
        }
    }
    for key in NUMBERS {
        if out[key].is_null() {
            out[key] = 0.into()
        }
    }
    out
}
fn owner_scope(value: &Value) -> Result<Value> {
    let value = scope(value)?;
    ensure!(value != json!({}), "coding operations require a work scope");
    Ok(value)
}
fn visible(record: &Value, requested: &Value) -> bool {
    record
        .as_object()
        .is_some_and(|fields| fields.iter().all(|(k, v)| &requested[k] == v))
}

impl CodingRuntime {
    pub fn install_schema(db: &Connection) -> Result<()> {
        db.execute_batch(include_str!("coding/store/schema.sql"))?;
        db.execute("INSERT OR IGNORE INTO coding_schema_migration VALUES(1,?,'coding repositories, worktrees, reviews, checks')", [now()])?;
        Ok(())
    }

    pub fn open(
        data_root: &Path,
        artifacts: Arc<ArtifactStore>,
        execution: Arc<ExecutionService>,
    ) -> Result<Self> {
        Self::configured(CodingConfig::new(data_root), artifacts, execution)
    }
    pub fn configured(
        config: CodingConfig,
        artifacts: Arc<ArtifactStore>,
        execution: Arc<ExecutionService>,
    ) -> Result<Self> {
        execution
            .store()
            .check_coding(&config.database, &config.managed_root)?;
        let mut config = config;
        config.database = paths::database(&config.database)?;
        config.managed_root = Directory::open(&config.managed_root, true)?.path;
        ensure!(
            !config.database.starts_with(&config.managed_root),
            "coding database is inside managed worktrees"
        );
        let db = paths::connect(&config.database, true)?;
        db.busy_timeout(Duration::from_secs(5))?;
        config.check_bindings(&db)?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL;PRAGMA synchronous=FULL;PRAGMA foreign_keys=ON;",
        )?;
        Self::install_schema(&db)?;
        Ok(Self(Arc::new(Inner {
            git: Git::new(config.git_executable, config.git_timeout)?,
            database: config.database,
            managed: config.managed_root,
            db: Mutex::new(db),
            changes: Mutex::new(()),
            artifacts,
            execution,
            recipes: Mutex::default(),
        })))
    }

    pub(crate) fn owns(
        &self,
        artifacts: &Arc<ArtifactStore>,
        execution: &Arc<ExecutionService>,
    ) -> bool {
        Arc::ptr_eq(&self.0.artifacts, artifacts) && Arc::ptr_eq(&self.0.execution, execution)
    }

    fn write<T>(&self, body: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let mut connection = lock(&self.0.db)?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let result = body(&tx)?;
        tx.commit()?;
        Ok(result)
    }
    fn rows(&self, sql: &str, params: impl Params) -> Result<Vec<Value>> {
        let db = lock(&self.0.db)?;
        rows(&db, sql, params)
    }
    fn one(&self, sql: &str, params: impl Params) -> Result<Value> {
        let db = lock(&self.0.db)?;
        one(&db, sql, params)
    }
}
