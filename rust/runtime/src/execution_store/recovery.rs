use super::*;

fn probe_pid(pid: u32, started_at: f64) -> Value {
    if pid == 0 {
        return json!({"pid":pid,"exists":false,"identity_matches":false});
    }
    match crate::identity::birth(pid) {
        Ok(observed) => json!({
            "pid": pid,
            "exists": true,
            "observed_started_at": observed,
            "identity_matches": started_at > 0.0 && (observed - started_at).abs() < 0.000_001
        }),
        Err(err) => json!({
            "pid": pid, "exists": false, "identity_matches": false,
            "probe_error": format!("{:?}", err.kind())
        }),
    }
}

fn matches_identity(pid: u32, birth: f64, observation: &Value) -> bool {
    pid > 1
        && pid != std::process::id()
        && birth.is_finite()
        && birth > 0.0
        && observation["pid"] == pid
        && observation["exists"] == true
        && observation["identity_matches"] == true
        && observation.get("observed_started_at").is_none_or(|time| {
            time.as_f64()
                .is_some_and(|seen| (seen - birth).abs() < 0.000_001)
        })
}

impl ExecutionStore {
    pub fn has_live_worktree_owner(&self, worktree: &str) -> Result<bool> {
        self.has_live_worktree_owner_with(worktree, probe_pid)
    }

    pub fn has_live_worktree_owner_with(
        &self,
        worktree: &str,
        probe: impl Fn(u32, f64) -> Value,
    ) -> Result<bool> {
        let worktree = worktree.trim();
        if worktree.is_empty() {
            return Ok(false);
        }
        self.read(|db| {
            for kind in [Kind::Terminal, Kind::Process] {
                let mut stmt = db.prepare(&format!(
                    "SELECT state,pid,pid_started_at FROM {} WHERE json_extract(scope_json,'$.worktree_id')=?
                     AND (state IN {} OR (state='unknown_effect' AND
                          json_extract(recovery_json,'$.status')='pid_alive_unattached'))",
                    kind.table(),
                    kind.live_states()
                ))?;
                let mut rows = stmt.query([worktree])?;
                while let Some(row) = rows.next()? {
                    if row.get::<_, String>(0)? != "unknown_effect" {
                        return Ok(true);
                    }
                    let seen = probe(row.get(1)?, row.get(2)?);
                    if seen["exists"] == true && seen["identity_matches"] == true {
                        return Ok(true);
                    }
                }
            }
            Ok(false)
        })
    }

    pub fn reconcile_stale_backends(&self, backend: &str) -> Result<Value> {
        self.reconcile_stale_backends_with(backend, probe_pid, |_, _| false)
    }

    pub fn reconcile_stale_backends_with(
        &self,
        backend: &str,
        probe: impl Fn(u32, f64) -> Value,
        terminate: impl Fn(u32, f64) -> bool,
    ) -> Result<Value> {
        ensure!(!backend.trim().is_empty(), "missing backend instance ID");
        let mut result = json!({});
        for (kind, plural) in [(Kind::Terminal, "terminals"), (Kind::Process, "processes")] {
            let ids = self.read(|db| {
                let key = kind.key();
                let mut stmt = db.prepare(&format!("SELECT {key} FROM {} WHERE state IN {} AND backend_instance_id!=? ORDER BY {key}", kind.table(), kind.live_states()))?;
                let rows = stmt.query_map([backend], |r| r.get::<_, String>(0))?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })?;
            let mut changed = Vec::new();
            for id in ids {
                let fenced = self.write(|db| {
                    let prior = kind.get(db, &id)?;
                    if prior["backend_instance_id"] == backend || !matches!(prior["state"].as_str(), Some("starting" | "running" | "healthy" | "restarting" | "terminating")) {
                        return Ok(false);
                    }
                    let pid = u32::try_from(prior["pid"].as_u64().unwrap_or(0))?;
                    let started = prior["pid_started_at"].as_f64().unwrap_or(0.0);
                    let observation = probe(pid, started);
                    let matched = matches_identity(pid, started, &observation);
                    let terminated = matched && terminate(pid, started);
                    let status = if terminated {
                        "pid_terminated_on_reconcile"
                    } else if matched {
                        "pid_alive_unattached"
                    } else {
                        "pid_not_observed"
                    };
                    let mut recovery = json!({
                        "status":status,"process_observation":observation,"terminated":terminated,
                        "survives_backend_restart":false,"controllable":false
                    });
                    if kind == Kind::Process {
                        recovery["automatic_restart_suppressed"] = true.into();
                        recovery["reason"] = "The prior backend owned the process pipes. The previous effect may still be alive.".into();
                    } else {
                        recovery["reason"] = "The prior backend owned the terminal handles. A PID cannot reconstruct the PTY or its streams.".into();
                    }
                    let fenced = Self::transition_locked(
                        db,
                        kind,
                        &id,
                        &prior,
                        "unknown_effect",
                        Transition {
                            recovery: Some(recovery),
                            event_type: format!("{}.recovery_unavailable", kind.name()),
                            ..Transition::default()
                        },
                    )?;
                    let revision = fenced["revision"].as_i64().context("missing recovery revision")?;
                    let receipts = Self::recent_inputs(db, kind.name(), &id, 64)?;
                    for mut receipt in receipts.into_iter().rev() {
                        if matches!(receipt["state"].as_str(), Some("queued" | "writing" | "cancel_requested")) {
                            receipt["state"] = "unknown_effect".into();
                            receipt["written_bytes"] = Value::Null;
                            event(db, kind, &id, &format!("{}.input_unknown_effect",kind.name()), revision, &receipt, now()?)?;
                        }
                    }
                    Ok(true)
                })?;
                if fenced {
                    changed.push(id);
                }
            }
            result[plural] = changed.into();
        }
        Ok(result)
    }
}
