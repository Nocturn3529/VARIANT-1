use super::*;
use rusqlite::OptionalExtension;

#[derive(Debug)]
pub struct Reservation {
    pub fresh: bool,
    pub record: Value,
}

#[derive(Debug, Clone)]
pub struct TerminalLaunch {
    pub profile: String,
    pub cwd: String,
    pub cols: u16,
    pub rows: u16,
    pub launch_fingerprint: String,
    pub initial_write_id: String,
}

fn launch_identity(db: &Connection, id: &str) -> Result<(String, String)> {
    let launch = db
        .query_row(
            "SELECT payload_json FROM execution_event WHERE entity_kind='terminal' AND entity_id=?
         AND event_type IN ('terminal.started','terminal.dispatch_reserved') ORDER BY sequence LIMIT 1",
            [id],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    let value: Value = serde_json::from_str(launch.as_deref().unwrap_or("{}"))?;
    Ok((
        value["launch_fingerprint"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        value["initial_write_id"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
    ))
}

fn terminal_launch(db: &Connection, id: &str) -> Result<(String, Value)> {
    let (fingerprint, write_id) = launch_identity(db, id)?;
    if write_id.is_empty() {
        return Ok((fingerprint, json!({})));
    }
    let receipt = db
        .query_row(
            "SELECT payload_json FROM execution_event WHERE entity_kind='terminal' AND entity_id=?
         AND event_type LIKE 'terminal.input_%' AND json_extract(payload_json,'$.write_id')=?
         ORDER BY sequence DESC LIMIT 1",
            params![id, write_id],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    let receipt = match receipt {
        Some(row) => serde_json::from_str(&row)?,
        None => json!({"write_id":write_id,"state":"unknown_effect","written_bytes":null}),
    };
    Ok((fingerprint, receipt))
}

fn check_admission(id: &str, backend: &str) -> Result<()> {
    ensure!(
        !id.trim().is_empty() && !id.contains('\0'),
        "invalid execution identity"
    );
    ensure!(!backend.trim().is_empty(), "missing backend instance ID");
    Ok(())
}

fn check_activation(record: &Value, pid: u32, pid_started_at: f64) -> Result<()> {
    ensure!(
        record["state"] == "starting"
            && record["pid"].is_null()
            && record["recovery"]["dispatch_reserved"] == true,
        "dispatch reservation is no longer activatable"
    );
    ensure!(
        pid > 0 && pid_started_at.is_finite() && pid_started_at >= 0.0,
        "invalid child identity"
    );
    Ok(())
}

impl ExecutionStore {
    pub fn reserve_process(
        &self,
        id: &str,
        owner: &Value,
        recipe: &Value,
        backend: &str,
    ) -> Result<Reservation> {
        self.reserve_process_if(id, owner, recipe, backend, true)
    }

    pub(crate) fn reserve_process_if(
        &self,
        id: &str,
        owner: &Value,
        recipe: &Value,
        backend: &str,
        allow_new: bool,
    ) -> Result<Reservation> {
        check_admission(id, backend)?;
        let owner = normalize_owner(owner)?;
        let recipe = normalize_recipe(recipe)?;
        self.write(|db| {
            ensure!(!retired(db,owner["scope"]["chat_id"].as_str().unwrap_or_default())?, "execution chat is retired");
            if let Some(record) = Kind::Process.find(db, id)? {
                ensure!(record["owner"] == owner && record["recipe"] == recipe, "process_id is reserved for a different recipe or owner");
                return Ok(Reservation { fresh: false, record });
            }
            ensure!(allow_new, "execution admission limit reached");
            let at = now()?;
            db.execute(
                "INSERT INTO execution_process(process_id,owner_kind,owner_id,scope_json,recipe_json,
                    state,backend_instance_id,attempt,health_json,recovery_json,created_at,updated_at)
                 VALUES(?,?,?,?,?,'starting',?,1,?,?,?,?)",
                params![
                    id,
                    owner["kind"].as_str(),
                    owner["id"].as_str(),
                    canonical(&owner["scope"])?,
                    canonical(&recipe)?,
                    backend,
                    r#"{"status":"unchecked"}"#,
                    r#"{"dispatch_reserved":true}"#,
                    at,
                    at
                ],
            )?;
            event(db, Kind::Process, id, "process.dispatch_reserved", 1, &json!({"owner":owner,"recipe":recipe}), at)?;
            Ok(Reservation {
                fresh: true,
                record: Kind::Process.get(db, id)?,
            })
        })
    }

    pub fn activate_reserved_process(
        &self,
        id: &str,
        pid: u32,
        pid_started_at: f64,
    ) -> Result<Value> {
        self.write(|db| {
            let prior = Kind::Process.get(db, id)?;
            check_activation(&prior, pid, pid_started_at)?;
            Self::transition_locked(
                db,
                Kind::Process,
                id,
                &prior,
                "running",
                Transition {
                    pid: Some(pid),
                    pid_started_at: Some(pid_started_at),
                    recovery: Some(json!({"dispatch_reserved":true,"dispatch_activated":true})),
                    event_type: "process.started".to_owned(),
                    ..Transition::default()
                },
            )
        })
    }

    pub fn reserve_terminal(
        &self,
        id: &str,
        owner: &Value,
        launch: &TerminalLaunch,
        backend: &str,
    ) -> Result<Reservation> {
        self.reserve_terminal_if(id, owner, launch, backend, true)
    }

    pub(crate) fn reserve_terminal_if(
        &self,
        id: &str,
        owner: &Value,
        launch: &TerminalLaunch,
        backend: &str,
        allow_new: bool,
    ) -> Result<Reservation> {
        check_admission(id, backend)?;
        ensure!(
            launch.cols >= 2 && launch.rows > 0,
            "terminal dimensions are invalid"
        );
        ensure!(
            !launch.launch_fingerprint.is_empty(),
            "missing terminal launch fingerprint"
        );
        let owner = normalize_owner(owner)?;
        self.write(|db| {
            ensure!(!retired(db,owner["scope"]["chat_id"].as_str().unwrap_or_default())?, "execution chat is retired");
            if let Some(mut record) = Kind::Terminal.find(db, id)? {
                let (fingerprint, mut receipt) = terminal_launch(db, id)?;
                ensure!(!fingerprint.is_empty(), "this terminal predates launch receipts");
                ensure!(record["owner"] == owner && fingerprint == launch.launch_fingerprint, "terminal_id is reserved for a different terminal recipe or owner");
                if receipt.get("write_id").is_some() {
                    if (record["backend_instance_id"] != backend || record["state"] != "running") && matches!(receipt["state"].as_str(), Some("queued" | "writing" | "cancel_requested")) {
                        receipt["state"] = "unknown_effect".into();
                        receipt["written_bytes"] = Value::Null;
                    }
                    record["initial_input"] = receipt;
                }
                return Ok(Reservation { fresh: false, record });
            }
            ensure!(allow_new, "execution admission limit reached");
            let at = now()?;
            db.execute(
                "INSERT INTO execution_terminal(terminal_id,owner_kind,owner_id,scope_json,profile,cwd,
                    cols,rows,state,transport,capabilities_json,backend_instance_id,recovery_json,created_at,updated_at)
                 VALUES(?,?,?,?,?,?,?,?,'starting','','{}',?,?,?,?)",
                params![
                    id,
                    owner["kind"].as_str(),
                    owner["id"].as_str(),
                    canonical(&owner["scope"])?,
                    launch.profile,
                    launch.cwd,
                    launch.cols,
                    launch.rows,
                    backend,
                    r#"{"dispatch_reserved":true}"#,
                    at,
                    at
                ],
            )?;
            event(
                db,
                Kind::Terminal,
                id,
                "terminal.dispatch_reserved",
                1,
                &json!({
                    "owner":owner,"profile":launch.profile,"cwd":launch.cwd,
                    "launch_fingerprint":launch.launch_fingerprint,"initial_write_id":launch.initial_write_id,
                }),
                at,
            )?;
            Ok(Reservation {
                fresh: true,
                record: Kind::Terminal.get(db, id)?,
            })
        })
    }

    pub fn activate_reserved_terminal(
        &self,
        id: &str,
        pid: u32,
        pid_started_at: f64,
        transport: &str,
        capabilities: &Value,
    ) -> Result<Value> {
        ensure!(
            !transport.is_empty() && capabilities.is_object(),
            "invalid terminal transport or capabilities"
        );
        self.write(|db| {
            let prior = Kind::Terminal.get(db, id)?;
            check_activation(&prior, pid, pid_started_at)?;
            let (fingerprint, write_id) = launch_identity(db, id)?;
            ensure!(!fingerprint.is_empty(), "missing terminal launch receipt");
            let at = now()?;
            let revision = prior["revision"].as_i64().context("missing terminal revision")?;
            let count = db.execute(
                "UPDATE execution_terminal SET state='running',pid=?,pid_started_at=?,transport=?,capabilities_json=?,
                     attachments=1,recovery_json=?,updated_at=?,revision=revision+1
                 WHERE terminal_id=? AND revision=? AND state='starting' AND pid=0",
                params![pid, pid_started_at, transport, canonical(capabilities)?, r#"{"dispatch_activated":true,"dispatch_reserved":true}"#, at, id, revision],
            )?;
            ensure!(count == 1, "terminal activation lost a revision race");
            event(
                db,
                Kind::Terminal,
                id,
                "terminal.started",
                revision + 1,
                &json!({
                    "pid":pid, "profile":prior["profile"],"cwd":prior["cwd"],"transport":transport,
                    "capabilities":capabilities,"owner":prior["owner"],"launch_fingerprint":fingerprint,
                    "initial_write_id":write_id,
                }),
                at,
            )?;
            Kind::Terminal.get(db, id)
        })
    }

    pub fn terminal_launch(&self, id: &str) -> Result<(String, Value)> {
        self.read(|db| terminal_launch(db, id))
    }
}

fn retired(db: &Connection, chat: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM execution_chat_tombstone WHERE chat_id=?)",
        [chat],
        |r| r.get(0),
    )?)
}

impl ExecutionStore {
    pub(crate) fn admit_control(
        &self,
        kind: &str,
        pinned: &Value,
        name: &str,
        payload: &Value,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Value> {
        let kind = Kind::parse(kind)?;
        let id = pinned["id"]
            .as_str()
            .context("missing execution identity")?;
        let chat = pinned["owner"]["scope"]["chat_id"]
            .as_str()
            .filter(|chat| !chat.is_empty())
            .context("missing execution chat")?;
        self.write(|db| {
            let current = kind.get(db, id)?;
            ensure!(
                [
                    "owner",
                    "backend_instance_id",
                    "pid",
                    "pid_started_at",
                    "revision",
                    "state"
                ]
                .iter()
                .all(|&key| current[key] == pinned[key]),
                "stale execution handle"
            );
            ensure!(!retired(db, chat)?, "execution chat is retired");
            let state = match current["state"].as_str() {
                Some("running" | "healthy") if name == "termination_requested" => "terminating",
                Some(state @ ("running" | "healthy")) => state,
                _ => anyhow::bail!("execution is not running"),
            };
            let result = Self::transition_locked(
                db,
                kind,
                id,
                &current,
                state,
                Transition {
                    event_type: format!("{}.{name}", kind.name()),
                    expected_revision: pinned["revision"].as_i64(),
                    exit_code: current["exit_code"].as_i64(),
                    payload: payload.clone(),
                    ..Transition::default()
                },
            )?;
            ensure!(!cancelled(), "execution action cancelled");
            Ok(result)
        })
    }

    pub(crate) fn retire_chat(&self, chat: &str) -> Result<()> {
        ensure!(
            !chat.is_empty() && chat == chat.trim() && !chat.chars().any(char::is_control),
            "invalid execution chat"
        );
        self.write(|db| {
            db.execute(
                "INSERT OR IGNORE INTO execution_chat_tombstone(chat_id,retired_at) VALUES(?,?)",
                params![chat, now()?],
            )?;
            Ok(())
        })
    }

    pub(crate) fn chat_retired(&self, chat: &str) -> Result<bool> {
        self.read(|db| retired(db, chat))
    }
}
