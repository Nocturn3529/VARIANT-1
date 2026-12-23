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

#[derive(PartialEq)]
enum Identity {
    Matched,
    Gone,
    Unverified,
}

fn identity(pid: u32, birth: f64, observation: &Value) -> Identity {
    if pid <= 1 || observation.get("pid").is_some_and(|seen| seen != pid) {
        return Identity::Unverified;
    }
    if observation["exists"] == false
        && observation["identity_matches"] == false
        && observation["observed_started_at"].is_null()
        && (observation["probe_error"].is_null() || observation["probe_error"] == "NotFound")
    {
        return Identity::Gone;
    }
    if !birth.is_finite()
        || birth <= 0.0
        || observation["exists"] != true
        || !observation["probe_error"].is_null()
    {
        return Identity::Unverified;
    }
    let Some(matched) = observation["identity_matches"].as_bool() else {
        return Identity::Unverified;
    };
    if let Some(time) = observation.get("observed_started_at") {
        let Some(seen) = time.as_f64().filter(|t| t.is_finite() && *t > 0.0) else {
            return Identity::Unverified;
        };
        if ((seen - birth).abs() < 0.000_001) != matched {
            return Identity::Unverified;
        }
    }
    if !matched {
        Identity::Gone
    } else if observation["pid"] == pid && pid != std::process::id() {
        Identity::Matched
    } else {
        Identity::Unverified
    }
}

fn unresolved_tree(recovery: &Value, health: &Value) -> bool {
    !recovery["cleanup_error"].is_null()
        || recovery["dispatch_unconfirmed"] == true
        || !health["tree_liveness_error"].is_null()
        || ((health["leader_alive"] == false || health.get("owned_descendant_count").is_some())
            && health["owned_descendant_count"] != 0)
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
                let health = if kind == Kind::Process {
                    "health_json"
                } else {
                    "'{}'"
                };
                let mut stmt = db.prepare(&format!(
                    "SELECT state,pid,pid_started_at,recovery_json,{health} AS health_json FROM {}
                     WHERE json_extract(scope_json,'$.worktree_id')=?
                     AND (state IN {} OR state='unknown_effect')",
                    kind.table(),
                    kind.live_states()
                ))?;
                let mut rows = stmt.query([worktree])?;
                while let Some(row) = rows.next()? {
                    if row.get::<_, String>(0)? != "unknown_effect" {
                        return Ok(true);
                    }
                    let recovery = object(row, "recovery_json")?;
                    let health = object(row, "health_json")?;
                    if unresolved_tree(&recovery, &health) {
                        return Ok(true);
                    }
                    if recovery["status"] == "pid_terminated_on_reconcile"
                        && recovery["terminated"] == true
                    {
                        continue;
                    }
                    let pid: u32 = row.get(1)?;
                    let birth: f64 = row.get(2)?;
                    if identity(pid, birth, &recovery["process_observation"]) == Identity::Gone {
                        continue;
                    }
                    if pid <= 1 || identity(pid, birth, &probe(pid, birth)) != Identity::Gone {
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
            let ids = self.read(|db| Self::stale_ids(db, kind, backend))?;
            let mut changed = Vec::new();
            for id in ids {
                let fenced = self
                    .write(|db| Self::mark_unowned(db, kind, &id, backend, &probe, &terminate))?;
                if fenced {
                    changed.push(id);
                }
            }
            result[plural] = changed.into();
        }
        Ok(result)
    }

    fn stale_ids(db: &Connection, kind: Kind, backend: &str) -> Result<Vec<String>> {
        let key = kind.key();
        let mut stmt = db.prepare(&format!(
            "SELECT {key} FROM {} WHERE state IN {} AND backend_instance_id!=? ORDER BY {key}",
            kind.table(),
            kind.live_states()
        ))?;
        let rows = stmt.query_map([backend], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    fn mark_unowned(
        db: &Connection,
        kind: Kind,
        id: &str,
        backend: &str,
        probe: impl Fn(u32, f64) -> Value,
        terminate: impl Fn(u32, f64) -> bool,
    ) -> Result<bool> {
        let Some(prior) = kind.stale(db, id, backend)? else {
            return Ok(false);
        };
        let pid = u32::try_from(prior["pid"].as_u64().unwrap_or(0))?;
        let started = prior["pid_started_at"].as_f64().unwrap_or(0.0);
        let unsupported = prior["recipe_status"] == "unsupported_health_check";
        let observation = if unsupported {
            Value::Null
        } else {
            probe(pid, started)
        };
        let mut recovery = prior["recovery"].clone();
        if matches!(prior["state"].as_str(), Some("starting" | "restarting")) {
            recovery["dispatch_unconfirmed"] = true.into();
        }
        let unresolved = unsupported || unresolved_tree(&recovery, &prior["health"]);
        let seen = identity(pid, started, &observation);
        let uncertain = unresolved || seen == Identity::Unverified;
        let terminated = !unresolved
            && prior["health"]["leader_alive"] != false
            && seen == Identity::Matched
            && terminate(pid, started);
        let status = if terminated {
            "pid_terminated_on_reconcile"
        } else if uncertain {
            "ownership_unconfirmed"
        } else if seen == Identity::Matched {
            "pid_alive_unattached"
        } else {
            "pid_not_observed"
        };
        recovery["status"] = status.into();
        recovery["process_observation"] = observation;
        recovery["terminated"] = terminated.into();
        recovery["survives_backend_restart"] = false.into();
        recovery["controllable"] = false.into();
        if kind == Kind::Process {
            recovery["automatic_restart_suppressed"] = true.into();
            recovery["reason"] = "The prior backend owned the process pipes. The previous effect may still be alive.".into();
        } else {
            recovery["reason"] = "The prior backend owned the terminal handles. A PID cannot reconstruct the PTY or its streams.".into();
        }
        let fenced = Self::transition_locked(
            db,
            kind,
            id,
            &prior,
            "unknown_effect",
            Transition {
                exit_code: prior["exit_code"].as_i64(),
                recovery: Some(recovery),
                event_type: format!("{}.recovery_unavailable", kind.name()),
                ..Transition::default()
            },
        )?;
        let revision = fenced["revision"]
            .as_i64()
            .context("missing recovery revision")?;
        let receipts = Self::recent_inputs(db, kind.name(), id, 64)?;
        for mut receipt in receipts.into_iter().rev() {
            if matches!(
                receipt["state"].as_str(),
                Some("queued" | "writing" | "cancel_requested")
            ) {
                receipt["state"] = "unknown_effect".into();
                receipt["written_bytes"] = Value::Null;
                event(
                    db,
                    kind,
                    id,
                    &format!("{}.input_unknown_effect", kind.name()),
                    revision,
                    &receipt,
                    now()?,
                )?;
            }
        }
        Ok(true)
    }

    pub fn pending_recovery(db: &Connection) -> Result<i64> {
        let mut total = 0;
        for kind in [Kind::Terminal, Kind::Process] {
            let sql = format!(
                "SELECT count(*) FROM {} WHERE state IN {}",
                kind.table(),
                kind.live_states()
            );
            total += db.query_row(&sql, [], |r| r.get::<_, i64>(0))?;
        }
        Ok(total)
    }

    pub fn rehearse_upgrade(copy: &mut Connection) -> Result<()> {
        ensure!(
            copy.path().is_none_or(str::is_empty),
            "expected a temporary database"
        );
        ensure!(
            paths::check_schema(copy, EXECUTION_TABLES)?,
            "missing execution schema"
        );
        Self::install_schema(copy)?;
        let backend = new_execution_id("trial")?;
        let tx = copy.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for kind in [Kind::Terminal, Kind::Process] {
            for id in Self::stale_ids(&tx, kind, &backend)? {
                ensure!(
                    Self::mark_unowned(&tx, kind, &id, &backend, |_, _| Value::Null, |_, _| false)?,
                    "execution recovery skipped a saved row"
                );
            }
        }
        ensure!(
            Self::pending_recovery(&tx)? == 0,
            "unfinished execution recovery"
        );
        tx.rollback()?;
        Ok(())
    }
}
