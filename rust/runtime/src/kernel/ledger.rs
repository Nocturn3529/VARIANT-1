use super::{legacy, worker::scratch::Scratch, CellRequest, CellResult, KernelConfig};
use crate::artifacts::{files::Directory, ArtifactStore};
use crate::execution_store::normalize_scope;
use crate::identity::birth;
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const OWNER: &str = "variant1.kernel-owner.v1";

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

fn dead(owner: &Value) -> bool {
    if owner["schema"] != OWNER {
        return false;
    }
    let Some(pid) = owner["pid"]
        .as_u64()
        .and_then(|pid| u32::try_from(pid).ok())
        .filter(|pid| *pid > 0)
    else {
        return false;
    };
    let Some(started) = owner["created_at"].as_f64().filter(|s| *s > 0.0) else {
        return false;
    };
    match birth(pid) {
        Ok(current) => (started - current).abs() > 0.001,
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    }
}

fn save_owner(file: &mut File, owner: &Value) -> Result<()> {
    let mut bytes = vec![0];
    serde_json::to_writer(&mut bytes, owner)?;
    file.rewind()?;
    file.write_all(&bytes)?;
    file.set_len(bytes.len() as u64)?;
    file.sync_all()?;
    Ok(())
}

struct Ownership {
    files: Vec<File>,
    identity: Value,
    retired: HashSet<String>,
}

impl Ownership {
    fn acquire(root: &Path, database: &Path, instance: &str) -> Result<Self> {
        let pid = std::process::id();
        let identity = json!({"schema": OWNER, "instance_id": instance, "pid": pid, "created_at": birth(pid)?});
        let mut yes = identity.clone();
        yes["state"] = json!("owned");
        yes["acquired_at"] = json!(now());
        let mut ownership = Self {
            files: Vec::new(),
            identity,
            retired: HashSet::new(),
        };
        let mut paths = [root, database];
        paths.sort();
        for path in paths {
            let mut name = path.as_os_str().to_owned();
            name.push(".owner.lock");
            legacy::regular(Path::new(&name))?;
            let mut options = OpenOptions::new();
            options.create(true).read(true).write(true).truncate(false);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
            }
            let mut file = options.open(&name)?;
            ensure!(
                legacy::regular(Path::new(&name))?,
                "missing kernel owner lock"
            );
            file.try_lock()
                .context("kernel storage is already owned or inaccessible")?;
            let mut bytes = Vec::new();
            file.seek(SeekFrom::Start(1))?;
            Read::by_ref(&mut file).take(8192).read_to_end(&mut bytes)?;
            if let Ok(prior) = serde_json::from_slice::<Value>(&bytes) {
                if prior["schema"] == OWNER && (prior["state"] == "released" || dead(&prior)) {
                    if let Some(id) = prior["instance_id"].as_str().filter(|v| !v.is_empty()) {
                        ownership.retired.insert(id.to_owned());
                    }
                }
            }
            ownership.files.push(file);
        }
        for file in &mut ownership.files {
            save_owner(file, &yes)?;
        }
        Ok(ownership)
    }
}

impl Drop for Ownership {
    fn drop(&mut self) {
        if self.files.len() != 2 {
            return;
        }
        let mut state = self.identity.clone();
        state["state"] = json!("released");
        state["released_at"] = json!(now());
        for file in &mut self.files {
            let _ = save_owner(file, &state);
            let _ = file.unlock();
        }
    }
}

pub(super) struct Ledger {
    pub(super) db: Mutex<Connection>,
    pub(super) root: PathBuf,
    pub(super) scratch: Arc<Scratch>,
    pub(super) checkpoint_enabled: bool,
    pub(super) restore_on_boot: bool,
    pub(super) checkpoint_reasons: Option<Vec<String>>,
    pub artifacts: Arc<ArtifactStore>,
    owner: Ownership,
}

impl Ledger {
    pub fn open(config: &KernelConfig) -> Result<Self> {
        ensure!(
            config.root.is_absolute() && !config.instance_id.trim().is_empty(),
            "invalid kernel storage identity"
        );
        let root = Directory::open(&config.root, true)?;
        let base = root.path.clone();
        let db_path = base.join("kernel-cells.sqlite3");
        let scratch = base.join("kernels");
        legacy::database(&base, "kernel-cells.sqlite3")?;
        let existing = match scratch.symlink_metadata() {
            Ok(_) => Some(Scratch::pin(root.child("kernels", false)?)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let owner = Ownership::acquire(&scratch, &db_path, &config.instance_id)?;
        let scratch = match existing {
            Some(held) => held,
            None => Scratch::pin(root.child("kernels", true)?)?,
        };
        scratch.check()?;
        let conn = Connection::open_with_flags(
            db_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        conn.busy_timeout(Duration::from_secs(10))?;
        conn.execute_batch(
            "PRAGMA trusted_schema=OFF; PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;",
        )?;
        super::KernelManager::migrate_schema(&conn)?;
        let store = Self {
            db: Mutex::new(conn),
            checkpoint_enabled: config.checkpoint_enabled,
            restore_on_boot: config.restore_on_boot,
            checkpoint_reasons: config.checkpoint_reasons.clone(),
            artifacts: Arc::new(ArtifactStore::open(base.join("artifacts"))?),
            root: base,
            scratch: Arc::new(scratch),
            owner,
        };
        store.recover()?;
        Ok(store)
    }

    pub(super) fn connection(&self) -> Result<MutexGuard<'_, Connection>> {
        self.db
            .lock()
            .map_err(|_| anyhow::anyhow!("cell ledger unavailable"))
    }

    fn recover(&self) -> Result<()> {
        let pending = {
            let conn = self.connection()?;
            let mut rows = conn.prepare(
                "SELECT a.instance_id,a.payload_json,a.execution_id FROM kernel_cell_admission a LEFT JOIN kernel_cell_ledger l
                 ON a.execution_id=l.execution_id WHERE l.execution_id IS NULL ORDER BY a.created_at"
            )?;
            let pending = rows.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?;
            pending.collect::<rusqlite::Result<Vec<_>>>()?
        };
        for (instance, raw, execution_id) in pending {
            let record: Value = serde_json::from_str(&raw)?;
            if record["execution_id"] != execution_id
                || instance.is_empty()
                || record["storage_owner"]["instance_id"]
                    .as_str()
                    .is_some_and(|id| id != instance)
                || (self.owner.identity["instance_id"] == instance
                    && !self.owner.retired.contains(&instance))
            {
                continue;
            }
            if !self.owner.retired.contains(&instance) && !dead(&record["storage_owner"]) {
                continue;
            }
            let result = json!({
                "schema":"variant1.kernel-execution.v1", "status":"unknown_effect",
                "execution_id":record["execution_id"],"chat_id":record["chat_id"],
                "kernel_generation":record["kernel_generation"], "duration_ms":null,
                "text":"The cell was admitted, but no completion record was found. Check for changes before retrying.",
                "error":{"code":"kernel_host_interrupted","message":"Cell completion could not be confirmed."}
            });
            self.record(&record, &result)?;
        }
        Ok(())
    }

    pub(super) fn durable_generation(db: &Connection, chat: &str) -> Result<(u64, u64)> {
        Ok(db.query_row(
            "SELECT MAX(previous),COALESCE((SELECT generation FROM kernel_generation_watermark WHERE chat_id=?1),0) FROM (
                SELECT COALESCE(MAX(kernel_generation),0) AS previous FROM kernel_cell_ledger WHERE chat_id=?1
                UNION ALL SELECT generation FROM kernel_generation_watermark WHERE chat_id=?1
                UNION ALL SELECT COALESCE(MAX(json_extract(payload_json,'$.kernel_generation')),0)
                    FROM kernel_cell_admission WHERE json_extract(payload_json,'$.chat_id')=?1
             )", [chat], |row| Ok((row.get(0)?,row.get(1)?)))?)
    }

    pub fn next_generation(&self, chat: &str) -> Result<u64> {
        self.check_open(chat)?;
        let legacy = legacy::generation(&self.root, chat)?;
        let (durable, watermark) = Self::durable_generation(&*self.connection()?, chat)?;
        let imported = if watermark == 0 {
            self.capsules()?.imported_generation(chat)?
        } else {
            0
        };
        let prior = durable.max(legacy).max(imported);
        ensure!(prior < i64::MAX as u64 - 1, "kernel generation exhausted");
        Ok(prior + 1)
    }

    pub(super) fn check_legacy_generation(&self, chat: &str, generation: u64) -> Result<()> {
        self.check_open(chat)?;
        ensure!(
            legacy::generation(&self.root, chat)? < generation,
            "stale legacy kernel generation"
        );
        Ok(())
    }

    pub fn begin_generation(&self, chat: &str, generation: u64) -> Result<()> {
        self.check_legacy_generation(chat, generation)?;
        let mut db = self.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        super::tombstone::require_open(&tx, chat)?;
        ensure!(
            Self::durable_generation(&tx, chat)?.0 < generation,
            "stale kernel generation"
        );
        let inserted = tx.execute(
            "INSERT INTO kernel_generation_watermark(chat_id,generation) VALUES (?1,?2)
            ON CONFLICT(chat_id) DO UPDATE SET generation=excluded.generation
            WHERE kernel_generation_watermark.generation < excluded.generation",
            params![chat, generation],
        )?;
        ensure!(inserted == 1, "stale kernel generation");
        tx.commit()?;
        Ok(())
    }

    fn check_fresh(db: &Connection, request: &CellRequest) -> Result<()> {
        let mut query = db.prepare_cached(
            "SELECT execution_id FROM kernel_cell_admission WHERE execution_id=?1
             UNION ALL SELECT execution_id FROM kernel_cell_ledger WHERE execution_id=?1
             UNION ALL SELECT execution_id FROM kernel_cell_admission
                WHERE json_extract(payload_json,'$.chat_id')=?2 AND json_extract(payload_json,'$.run_id')=?3
                AND json_extract(payload_json,'$.outer_tool_call_id')=?4
             UNION ALL SELECT execution_id FROM kernel_cell_ledger
                WHERE chat_id=?2 AND run_id=?3 AND outer_tool_call_id=?4 LIMIT 1",
        )?;
        let prior = query
            .query_row(
                params![
                    request.execution_id,
                    request.chat_id,
                    request.run_id,
                    request.outer_tool_call_id
                ],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        if let Some(id) = prior {
            bail!("cell already admitted as {id}; automatic replay is forbidden");
        }
        Ok(())
    }

    pub(super) fn preflight(&self, request: &CellRequest) -> Result<()> {
        self.check_legacy_generation(&request.chat_id, request.generation)?;
        let db = self.connection()?;
        Self::check_fresh(&db, request)
    }

    pub fn admit(&self, request: &CellRequest) -> Result<Value> {
        self.check_legacy_generation(&request.chat_id, request.generation)?;
        let scope = normalize_scope(&request.namespace["work_scope"])?;
        ensure!(
            scope["chat_id"] == "" || scope["chat_id"] == request.chat_id,
            "cell workspace scope mismatch"
        );
        let mut scope = scope;
        scope["chat_id"] = json!(request.chat_id);
        scope["run_id"] = json!(request.run_id);
        let workspace = request.workspace()?;
        let source =
            self.artifacts
                .put_text(&request.code, "kernel_cell_source", &request.chat_id)?;
        let record = json!({
            "chat_id":request.chat_id, "run_id":request.run_id,
            "execution_id":request.execution_id, "outer_tool_call_id":request.outer_tool_call_id,
            "kernel_generation":request.generation, "workspace_fingerprint":workspace["workspace_fingerprint"],
            "workspace_root_ids":workspace["workspace_roots"],
            "workspace_revision":scope["workspace_revision"], "work_scope":scope,
            "storage_owner":self.owner.identity, "started_at":now(),
            "source_ref":source, "source_sha256":sha(&source)?,
        });
        let mut db = self.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        super::tombstone::require_open(&tx, &request.chat_id)?;
        let generation: u64 = tx.query_row(
            "SELECT generation FROM kernel_generation_watermark WHERE chat_id=?",
            [&request.chat_id],
            |row| row.get(0),
        )?;
        ensure!(generation == request.generation, "stale kernel generation");
        Self::check_fresh(&tx, request)?;
        let inserted = tx.execute(
            "INSERT INTO kernel_cell_admission(execution_id,instance_id,payload_json,created_at) VALUES (?,?,?,?)",
            params![request.execution_id,self.owner.identity["instance_id"].as_str(),record.to_string(),now()]
        )?;
        ensure!(inserted == 1, "cell admission was not recorded");
        tx.commit()?;
        Ok(record)
    }

    pub fn settle(&self, record: Value, mut result: CellResult, evidence: Value) -> CellResult {
        if self.persist(&record, &mut result, evidence).is_err() {
            let code = "cell_settlement_unconfirmed";
            result.details["ledger"] = json!({"source_ref":record["source_ref"],"error":code});
            result.details["observed_status"] = json!(result.status);
            result.details["error"] = json!({
                "code":code,
                "message":"The cell completion record could not be confirmed. Check for changes before retrying."
            });
            result.details["terminate"] = false.into();
            result.conclusion = None;
            result.status = "unknown_effect".into();
        }
        result
    }

    fn persist(&self, record: &Value, result: &mut CellResult, evidence: Value) -> Result<()> {
        let reference =
            self.artifacts
                .put_json(&evidence, "kernel_output_evidence", &result.chat_id)?;
        let metadata = self
            .artifacts
            .stat(&reference, Some(&result.chat_id), false)?;
        let info = &mut result.details["output_evidence"];
        info["schema"] = json!("variant1.kernel-output-events.v1");
        info["ref"] = json!(reference);
        info["bytes"] = json!(metadata.bytes);
        info["sha256"] = json!(metadata.sha256);
        let (seq, artifact) = self.record(record, &result.to_dict())?;
        result.details["ledger"] = json!({
            "sequence":seq,"source_ref":record["source_ref"],"result_ref":artifact,"error":null,
        });
        Ok(())
    }

    fn record(&self, record: &Value, result: &Value) -> Result<(i64, String)> {
        let field = |name: &str| {
            record[name]
                .as_str()
                .context("missing cell admission field")
        };
        let artifact = self
            .artifacts
            .put_json(result, "kernel_cell_result", field("chat_id")?)?;
        let completed = now();
        let db = self.connection()?;
        let inserted = db.execute(
            "INSERT INTO kernel_cell_ledger(
                execution_id,chat_id,run_id,outer_tool_call_id,kernel_generation,workspace_revision,
                workspace_fingerprint,workspace_root_ids_json,work_scope_json,source_ref,source_sha256,
                result_ref,result_sha256,status,execution_count,started_at,completed_at,duration_ms,error_code,created_at
            ) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            params![
                field("execution_id")?,field("chat_id")?,field("run_id")?,field("outer_tool_call_id")?,
                record["kernel_generation"].as_u64().context("missing generation")?,
                record["workspace_revision"].as_u64().unwrap_or_default(),field("workspace_fingerprint")?,
                record["workspace_root_ids"].to_string(),record["work_scope"].to_string(),
                field("source_ref")?,field("source_sha256")?,artifact,sha(&artifact)?,
                result["status"].as_str().context("missing cell outcome")?,
                result["execution_count"].as_u64().unwrap_or_default(),
                record["started_at"].as_f64().context("missing admission time")?,completed,
                result["duration_ms"].as_f64().unwrap_or_default(),
                result["error"]["code"].as_str().unwrap_or(""),completed,
            ],
        )?;
        ensure!(inserted == 1, "cell completion was not recorded");
        Ok((db.last_insert_rowid(), artifact))
    }
}

fn sha(reference: &str) -> Result<&str> {
    reference
        .strip_prefix("artifact://sha256/")
        .context("invalid kernel artifact reference")
}

impl Ledger {
    fn history_scope(&self, chat: &str) -> Result<()> {
        self.check_open(chat)?;
        legacy::legacy_runtime(&self.root, chat)?;
        if chat.starts_with("childchat_") {
            crate::broker::worker_runtime_id("child", chat)?;
        }
        Ok(())
    }

    pub(super) fn recent_cells(&self, chat: &str) -> Result<Value> {
        self.history_scope(chat)?;
        const MAX: u64 = (1 << 53) - 1;
        let db = self.connection()?;
        let mut query = db.prepare(
            "SELECT sequence,kernel_generation,execution_count,
                    CASE WHEN length(CAST(status AS BLOB))<=24 THEN status ELSE '' END,
                    completed_at,duration_ms,error_code='kernel_host_interrupted',
                    CASE WHEN length(CAST(work_scope_json AS BLOB))<=65536 THEN work_scope_json END
             FROM kernel_cell_ledger WHERE chat_id=? COLLATE BINARY AND sequence>0
             ORDER BY sequence DESC LIMIT 20",
        )?;
        let mut rows = query.query([chat])?;
        let mut items = Vec::new();
        let mut head = 0;
        while let Some(row) = rows.next()? {
            let seq = row.get::<_, u64>(0)?;
            let generation = row.get::<_, u64>(1)?;
            let count = row.get::<_, u64>(2)?;
            let status = match row.get_ref(3)?.as_str()? {
                "timeout" => "timed_out",
                s @ ("ok" | "error" | "cancelled" | "timed_out" | "kernel_died" | "interrupted"
                | "unknown_effect") => s,
                _ => "unknown",
            };
            let completed = row.get::<_, f64>(4)?;
            let elapsed = row.get::<_, f64>(5)?;
            let interrupted = row.get::<_, bool>(6)?;
            let scope = variant1_kernel_supervisor::bridge::parse_payload(
                row.get_ref(7)?.as_str()?.as_bytes(),
            )?;
            ensure!(
                seq <= MAX
                    && (1..=MAX).contains(&generation)
                    && count <= MAX
                    && (0.0..=MAX as f64).contains(&completed)
                    && (0.0..=MAX as f64).contains(&elapsed)
                    && scope.is_object()
                    && (scope["chat_id"].is_null()
                        || scope["chat_id"] == ""
                        || scope["chat_id"] == chat)
                    && (scope["kernel_generation"].is_null()
                        || scope["kernel_generation"] == 0
                        || scope["kernel_generation"] == generation),
                "invalid recent cell metadata"
            );
            head = head.max(seq);
            items.push(json!({"sequence":seq,"generation":generation,"execution_count":count,
                "status":status,"completed_at":completed,"duration_ms":(!interrupted).then_some(elapsed)}));
        }
        items.reverse();
        Ok(json!({"schema":"variant1.kernel-recent.v1","history_sequence":head,"items":items}))
    }

    pub(super) fn history_head(&self, chat: &str) -> Result<u64> {
        self.history_scope(chat)?;
        let db = self.connection()?;
        Ok(db.query_row(
            "SELECT COALESCE(MAX(sequence),0) FROM kernel_cell_ledger WHERE chat_id=? COLLATE BINARY",
            [chat],
            |row| row.get(0),
        )?)
    }

    pub fn history(
        &self,
        chat: &str,
        after: u64,
        limit: usize,
        tail: Option<usize>,
        labels: bool,
    ) -> Result<Value> {
        self.history_through(chat, after, limit, tail, labels, None)
    }

    pub(super) fn history_through(
        &self,
        chat: &str,
        after: u64,
        limit: usize,
        tail: Option<usize>,
        labels: bool,
        through: Option<u64>,
    ) -> Result<Value> {
        self.history_scope(chat)?;
        let upper = through.unwrap_or(u64::MAX).min(i64::MAX as u64);
        let limit = if limit == 0 { 100 } else { limit.min(500) };
        let (cursor, count, order) = match tail {
            Some(n) => (0, n.clamp(1, 50), "DESC"),
            None => (after.min(i64::MAX as u64), limit, "ASC"),
        };
        let mut items = Vec::with_capacity(count);
        {
            let db = self.connection()?;
            let mut statement = db.prepare(&format!(
                "SELECT * FROM kernel_cell_ledger WHERE chat_id=? COLLATE BINARY AND sequence>? AND sequence<=? ORDER BY sequence {order} LIMIT ?"
            ))?;
            let mut rows = statement.query(params![chat, cursor, upper, count])?;
            while let Some(row) = rows.next()? {
                let mut item = json!({"schema":"variant1.kernel-cell-ledger-entry.v2"});
                for key in [
                    "execution_id",
                    "chat_id",
                    "run_id",
                    "outer_tool_call_id",
                    "workspace_fingerprint",
                    "source_ref",
                    "source_sha256",
                    "result_ref",
                    "result_sha256",
                    "status",
                    "error_code",
                ] {
                    item[key] = json!(row.get::<_, String>(key)?);
                }
                for key in [
                    "sequence",
                    "kernel_generation",
                    "workspace_revision",
                    "execution_count",
                ] {
                    item[key] = json!(row.get::<_, u64>(key)?);
                }
                for key in ["started_at", "completed_at", "duration_ms"] {
                    item[key] = json!(row.get::<_, f64>(key)?);
                }
                if item["error_code"] == "kernel_host_interrupted" {
                    item["duration_ms"] = Value::Null;
                }
                item["code_sha256"] = item["source_sha256"].clone();
                for (field, column) in [
                    ("workspace_root_ids", "workspace_root_ids_json"),
                    ("work_scope", "work_scope_json"),
                ] {
                    item[field] = variant1_kernel_supervisor::bridge::parse_payload(
                        row.get_ref(column)?.as_str()?.as_bytes(),
                    )?;
                }
                let scope = &item["work_scope"];
                ensure!(
                    item["chat_id"] == chat
                        && scope.is_object()
                        && (scope["chat_id"].is_null()
                            || scope["chat_id"] == ""
                            || scope["chat_id"] == chat)
                        && item["workspace_root_ids"].is_array(),
                    "cell history scope mismatch"
                );
                items.push(item);
            }
        }
        if tail.is_some() {
            items.reverse();
        }
        if labels {
            for item in &mut items {
                let reference = item["source_ref"].as_str().unwrap_or_default();
                if !sha(reference).is_ok_and(|value| value == item["source_sha256"]) {
                    item["label"] = json!("");
                    continue;
                }
                let bytes = self
                    .artifacts
                    .read_bytes_bounded(reference, chat, 64 * 1024 * 1024)
                    .unwrap_or_default();
                let source = String::from_utf8_lossy(&bytes);
                let line = source
                    .lines()
                    .map(str::trim)
                    .find(|line| !line.is_empty())
                    .unwrap_or_default();
                let safe = crate::display::text(&json!(line), line.len(), false);
                let label = safe.split_whitespace().collect::<Vec<_>>().join(" ");
                item["label"] = json!(label.chars().take(120).collect::<String>());
            }
        }
        let next = items
            .last()
            .and_then(|item| item["sequence"].as_u64())
            .unwrap_or(after);
        Ok(json!({
            "schema":"variant1.kernel-cell-ledger.v1", "runtime_chat_id":chat, "items":items,
            "after_sequence":after, "next_sequence":next, "limit":limit, "through_sequence":through,
        }))
    }
}

impl super::KernelManager {
    pub fn migrate_schema(conn: &Connection) -> Result<()> {
        conn.execute_batch(include_str!("ledger.sql"))?;
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS kernel_admission_origin ON kernel_cell_admission(
                json_extract(payload_json,'$.chat_id'),
                json_extract(payload_json,'$.run_id'),
                json_extract(payload_json,'$.outer_tool_call_id')
            )",
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod settlement_tests {
    use super::*;

    fn fixture() -> Result<(tempfile::TempDir, KernelConfig, Ledger, CellRequest)> {
        let dir = tempfile::tempdir()?;
        let config = KernelConfig {
            root: dir.path().join("data/astb"),
            instance_id: "owner".into(),
            ..KernelConfig::settings()
        };
        let ledger = Ledger::open(&config)?;
        let request = CellRequest {
            chat_id: "chat".into(),
            run_id: "run".into(),
            outer_tool_call_id: "call".into(),
            execution_id: "execution".into(),
            generation: 1,
            cwd: dir.path().to_owned(),
            namespace: json!({"capabilities":[]}),
            code: "print(42)".into(),
            timeout: None,
        };
        ledger.begin_generation(&request.chat_id, request.generation)?;
        Ok((dir, config, ledger, request))
    }

    fn completed() -> CellResult {
        CellResult {
            status: "ok".into(),
            execution_id: "execution".into(),
            chat_id: "chat".into(),
            generation: 1,
            pid: 1,
            text: "42".into(),
            terminal: json!({"type":"done","status":"ok"}),
            retired: false,
            conclusion: Some("done".into()),
            details: json!({"terminate":true,"reply_status":"ok"}),
        }
    }

    #[test]
    fn failed_cell_settlement_keeps_the_observation_and_recovers_once() -> Result<()> {
        let (_dir, mut config, ledger, mut request) = fixture()?;
        let admission = ledger.admit(&request)?;
        let source = admission["source_ref"].clone();
        ledger.connection()?.execute_batch(
            "CREATE TEMP TRIGGER fail_settlement BEFORE INSERT ON kernel_cell_ledger
             BEGIN SELECT RAISE(ABORT, 'private storage error'); END;",
        )?;
        let result = ledger.settle(admission, completed(), json!({"events":[]}));
        let body = result.to_dict();
        assert_eq!(result.status, "unknown_effect");
        assert_eq!(result.terminal["status"], "ok");
        assert_eq!(body["observed_status"], "ok");
        assert_eq!(body["execution_id"], "execution");
        assert_eq!(body["text"], "42");
        assert_eq!(body["terminate"], false);
        assert!(result.conclusion("chat", "execution").is_none());
        assert_eq!(body["ledger"]["error"], "cell_settlement_unconfirmed");
        assert_eq!(body["ledger"]["source_ref"], source);
        assert!(body["ledger"]["sequence"].is_null());
        assert!(!body.to_string().contains("private storage error"));
        assert_eq!(ledger.history_head("chat")?, 0);
        drop(ledger);

        let mut prior = None;
        for instance in ["first", "second"] {
            config.instance_id = instance.into();
            let reopened = Ledger::open(&config)?;
            let history = reopened.history("chat", 0, 10, None, false)?;
            assert_eq!(history["items"].as_array().unwrap().len(), 1);
            let row = &history["items"][0];
            assert_eq!(row["execution_id"], "execution");
            assert_eq!(row["run_id"], "run");
            assert_eq!(row["outer_tool_call_id"], "call");
            assert_eq!(row["source_ref"], source);
            assert_eq!(row["status"], "unknown_effect");
            assert_eq!(row["error_code"], "kernel_host_interrupted");
            assert!(row["duration_ms"].is_null());
            if let Some(previous) = prior.replace(history.clone()) {
                assert_eq!(previous, history);
            }
            for (id, call) in [("execution", "other"), ("different", "call")] {
                request.execution_id = id.into();
                request.outer_tool_call_id = call.into();
                let error = reopened.preflight(&request).unwrap_err();
                assert!(error.to_string().contains("already admitted as execution"));
            }
        }
        Ok(())
    }

    #[test]
    fn ignored_writes_cannot_authorize_execution_or_confirm_success() -> Result<()> {
        let (_dir, _config, ledger, request) = fixture()?;
        ledger.connection()?.execute_batch(
            "CREATE TEMP TRIGGER skip_admission BEFORE INSERT ON kernel_cell_admission
             BEGIN SELECT RAISE(IGNORE); END;",
        )?;
        assert!(ledger.admit(&request).is_err());
        ledger.connection()?.execute_batch(
            "DROP TRIGGER skip_admission;
             CREATE TEMP TRIGGER skip_result BEFORE INSERT ON kernel_cell_ledger
             BEGIN SELECT RAISE(IGNORE); END;",
        )?;
        let admission = ledger.admit(&request)?;
        let result = ledger.settle(admission, completed(), json!({"events":[]}));
        assert_eq!(result.status, "unknown_effect");
        assert_eq!(ledger.history_head("chat")?, 0);
        Ok(())
    }
}
