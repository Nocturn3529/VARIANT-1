use super::*;

#[derive(Debug, Default, Clone)]
pub struct Transition {
    pub exit_code: Option<i64>,
    pub health: Option<Value>,
    pub recovery: Option<Value>,
    pub pid: Option<u32>,
    pub pid_started_at: Option<f64>,
    pub attempt: Option<u32>,
    pub event_type: String,
    pub payload: Value,
    pub expected_revision: Option<i64>,
}

impl ExecutionStore {
    pub fn transition(
        &self,
        kind: &str,
        id: &str,
        state: &str,
        change: Transition,
    ) -> Result<Value> {
        let kind = Kind::parse(kind)?;
        self.write(|db| {
            let prior = kind.get(db, id)?;
            Self::transition_locked(db, kind, id, &prior, state, change)
        })
    }

    pub(super) fn transition_locked(
        db: &Connection,
        kind: Kind,
        id: &str,
        prior: &Value,
        state: &str,
        change: Transition,
    ) -> Result<Value> {
        kind.check_state(state)?;
        let previous = prior["revision"].as_i64().context("missing revision")?;
        ensure!(
            change.expected_revision.is_none_or(|r| r == previous),
            "{} transition lost a revision race",
            kind.name()
        );
        let revision = previous
            .checked_add(1)
            .context("execution revision exhausted")?;
        let at = now()?;
        let exited_at = if matches!(state, "exited" | "terminated" | "failed" | "unknown_effect") {
            at
        } else {
            0.0
        };
        let recovery = change.recovery.as_ref().unwrap_or(&prior["recovery"]);
        ensure!(recovery.is_object(), "recovery must be an object");
        let code = change.exit_code;
        let mut payload = json!({"from":prior["state"],"to":state,"exit_code":code});
        let changed = match kind {
            Kind::Terminal => {
                ensure!(
                    change.pid.is_none()
                        && change.pid_started_at.is_none()
                        && change.attempt.is_none()
                        && change.health.is_none(),
                    "process fields are invalid for a terminal transition"
                );
                db.execute(
                    "UPDATE execution_terminal SET state=?,exit_code=?,recovery_json=?,revision=?,updated_at=?,exited_at=?
                     WHERE terminal_id=? AND revision=?",
                    params![state, code, canonical(recovery)?, revision, at, exited_at, id, previous],
                )?
            }
            Kind::Process => {
                let pid = change
                    .pid
                    .map(i64::from)
                    .or(prior["pid"].as_i64())
                    .unwrap_or(0);
                let started = change
                    .pid_started_at
                    .or(prior["pid_started_at"].as_f64())
                    .unwrap_or(0.0);
                let attempt = change
                    .attempt
                    .map(i64::from)
                    .or(prior["attempt"].as_i64())
                    .context("missing attempt")?;
                let health = change.health.as_ref().unwrap_or(&prior["health"]);
                ensure!(
                    health.is_object() && started.is_finite() && started >= 0.0 && attempt > 0,
                    "invalid process transition"
                );
                payload["pid"] = pid.into();
                payload["attempt"] = attempt.into();
                db.execute(
                    "UPDATE execution_process SET state=?,exit_code=?,health_json=?,recovery_json=?,
                     pid=?,pid_started_at=?,attempt=?,revision=?,updated_at=?,exited_at=?
                     WHERE process_id=? AND revision=?",
                    params![state, code, canonical(health)?, canonical(recovery)?, pid, started, attempt, revision, at, exited_at, id, previous],
                )?
            }
        };
        ensure!(
            changed == 1,
            "{} transition lost a revision race",
            kind.name()
        );
        if !change.payload.is_null() {
            let extra = change
                .payload
                .as_object()
                .context("event payload must be an object")?;
            payload
                .as_object_mut()
                .context("invalid transition event")?
                .extend(extra.clone());
        }
        let name = if change.event_type.is_empty() {
            format!("{}.state_changed", kind.name())
        } else {
            change.event_type
        };
        event(db, kind, id, &name, revision, &payload, at)?;
        if state == "unknown_effect" && prior["recipe_status"] == "unsupported_health_check" {
            return kind.history(db, id);
        }
        kind.get(db, id)
    }

    pub fn resize_terminal(&self, id: &str, cols: u16, rows: u16) -> Result<Value> {
        self.resize_terminal_if(id, cols, rows, None)
    }

    pub(crate) fn resize_terminal_if(
        &self,
        id: &str,
        cols: u16,
        rows: u16,
        admitted: Option<&Value>,
    ) -> Result<Value> {
        ensure!(cols >= 2 && rows > 0, "terminal dimensions are invalid");
        self.write(|db| {
            let prior = Kind::Terminal.get(db, id)?;
            if let Some(admitted) = admitted {
                ensure!(["owner", "backend_instance_id", "pid", "pid_started_at", "revision", "state", "dimensions"]
                    .iter().all(|&key| prior[key] == admitted[key]), "stale execution handle");
            }
            let dims = &prior["dimensions"];
            if dims["cols"] == cols && dims["rows"] == rows {
                return Ok(prior);
            }
            let at = now()?;
            let previous = prior["revision"].as_i64().context("missing terminal revision")?;
            let revision = previous.checked_add(1).context("terminal revision exhausted")?;
            let count = db.execute(
                "UPDATE execution_terminal SET cols=?,rows=?,revision=?,updated_at=?
                 WHERE terminal_id=? AND revision=?",
                params![cols, rows, revision, at, id, previous],
            )?;
            ensure!(count == 1, "terminal resize lost a revision race");
            event(
                db,
                Kind::Terminal,
                id,
                "terminal.resized",
                revision,
                &json!({
                    "previous_cols":dims["cols"],"previous_rows":dims["rows"],"cols":cols,"rows":rows
                }),
                at,
            )?;
            Kind::Terminal.get(db, id)
        })
    }

    pub fn adjust_terminal_attachments(&self, id: &str, delta: i64) -> Result<Value> {
        self.adjust_attachments_if(id, delta, None)
    }

    pub(crate) fn adjust_attachments_if(
        &self,
        id: &str,
        delta: i64,
        expected: Option<i64>,
    ) -> Result<Value> {
        self.write(|db| {
            let (count, revision): (i64, i64) = db
                .query_row("SELECT attachments,revision FROM execution_terminal WHERE terminal_id=?", [id], |r| Ok((r.get(0)?, r.get(1)?)))
                .with_context(|| Kind::Terminal.missing(id))?;
            ensure!(expected.is_none_or(|prior|prior==revision), "stale execution handle");
            let attachments = count.checked_add(delta).context("attachment count exhausted")?.max(0);
            let revision = revision.checked_add(1).context("terminal revision exhausted")?;
            let at = now()?;
            db.execute("UPDATE execution_terminal SET attachments=?,revision=?,updated_at=? WHERE terminal_id=?", params![attachments, revision, at, id])?;
            let name = if delta > 0 { "terminal.attached" } else { "terminal.detached" };
            event(db, Kind::Terminal, id, name, revision, &json!({"attachments":attachments}), at)?;
            Kind::Terminal.get(db, id)
        })
    }
}
