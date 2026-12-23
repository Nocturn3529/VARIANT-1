use super::*;
use std::io;

const POLL: Duration = Duration::from_millis(5);
const IDLE_POLL: Duration = Duration::from_millis(40);
const TREE_POLL: Duration = Duration::from_millis(50);
const DRAIN: Duration = Duration::from_secs(2);

struct Pipe {
    stream: Stream,
    name: &'static str,
    eof: bool,
}

impl Pipe {
    fn read(&mut self, job: &Job, child: &Process, buf: &mut [u8]) -> Result<bool> {
        if self.eof {
            return Ok(false);
        }
        match child.read(self.stream, buf) {
            Ok(0) => self.eof = true,
            Ok(n) => {
                if let Err(err) =
                    job.store
                        .append_output(job.key.kind, &job.key.id, self.name, &buf[..n])
                {
                    let _ = job.event("output_spool_failed", &json!({"error":err.to_string()}));
                    return Err(err);
                }
                return Ok(true);
            }
            Err(err) if matches!(err.kind(), ErrorKind::Interrupted | ErrorKind::WouldBlock) => {}
            Err(err) if err.kind() == ErrorKind::BrokenPipe => self.eof = true,
            Err(err) => return Err(err.into()),
        }
        Ok(false)
    }
}

fn streams(transport: Transport) -> Vec<Pipe> {
    if transport == Transport::Pipe {
        vec![
            Pipe {
                stream: Stream::Stdout,
                name: "stdout",
                eof: false,
            },
            Pipe {
                stream: Stream::Stderr,
                name: "stderr",
                eof: false,
            },
        ]
    } else {
        vec![Pipe {
            stream: Stream::Terminal,
            name: "terminal",
            eof: false,
        }]
    }
}

impl ExecutionService {
    pub(super) fn permit_pipe_fallback(
        &self,
        job: &Arc<Job>,
        cancelled: &impl Fn() -> bool,
    ) -> Result<()> {
        let record = job.record()?;
        let retired = self.store.chat_retired(&job.chat)?;
        let withdrawn = cancelled();
        let registry = lock(&self.registry);
        let mut state = lock(&job.state);
        if withdrawn || retired || registry.closing || registry.retired_chats.contains(&job.chat) {
            state.stop = Some(true);
        }
        ensure!(state.stop.is_none(), "execution start was cancelled");
        ensure!(
            registry
                .jobs
                .get(&job.key)
                .is_some_and(|current| Arc::ptr_eq(current, job))
                && !state.done
                && state.child.is_none()
                && job.key.kind == "terminal"
                && record["state"] == "starting"
                && record["pid"].is_null()
                && record["revision"] == 1
                && record["recovery"]["dispatch_reserved"] == true,
            "terminal reservation changed before pipe fallback"
        );
        Ok(())
    }
}

impl Job {
    pub(super) fn activate(
        &self,
        plan: &mut Plan,
        attempt: u32,
        cancelled: &impl Fn() -> bool,
        launch: impl FnOnce(&mut Plan) -> Result<Process>,
    ) -> Result<Value> {
        if cancelled() {
            lock(&self.state).stop = Some(true);
        }
        ensure!(
            lock(&self.state).stop.is_none(),
            "execution start was cancelled"
        );
        let child = Arc::new(launch(plan)?);
        let pid = child.pid();
        let started = crate::identity::birth(pid).unwrap_or(0.0);
        let withdrawn = cancelled();
        let mut state = lock(&self.state);
        state.child = Some(child.clone());
        if withdrawn {
            state.stop = Some(true);
        }
        ensure!(state.stop.is_none(), "execution start was cancelled");
        state.input = Input::default();
        let id = &self.key.id;
        let record = if let Some(launch) = &plan.terminal {
            let mut record = self.store.activate_reserved_terminal(
                id,
                pid,
                started,
                plan::transport_name(child.transport()),
                &plan.capabilities,
            )?;
            if !plan.initial.is_empty() {
                record["initial_input"] = state.input.enqueue(
                    self,
                    std::mem::take(&mut plan.initial),
                    launch.initial_write_id.clone(),
                )?;
            }
            record
        } else if attempt == 1 {
            self.store.activate_reserved_process(id, pid, started)?
        } else {
            self.transition(
                "running",
                "restarted",
                Transition {
                    health: Some(json!({"status":"unchecked"})),
                    pid: Some(pid),
                    pid_started_at: Some(started),
                    attempt: Some(attempt),
                    ..Transition::default()
                },
            )?
        };
        if plan.close_input {
            state.input.close(self)?;
            child.close_input()?;
        }
        Ok(record)
    }

    pub(super) fn request_stop(&self, force: bool, cancelled: &dyn Fn() -> bool) -> Result<()> {
        let mut state = lock(&self.state);
        if state.done {
            return Ok(());
        }
        ensure!(!cancelled(), "execution action cancelled");
        let first = state.stop.is_none();
        state.stop = Some(force || state.stop == Some(true));
        self.wake.notify_all();
        if first {
            let current = self.record()?;
            if live(&current) {
                self.transition(
                    "terminating",
                    "termination_requested",
                    Transition {
                        payload: json!({"force":force}),
                        ..Transition::default()
                    },
                )?;
            }
        }
        Ok(())
    }

    pub(super) fn wait_stopped(&self) -> Result<()> {
        let (state, _) = self
            .wake
            .wait_timeout_while(lock(&self.state), Duration::from_secs(6), |state| {
                !state.done
            })
            .unwrap_or_else(|e| e.into_inner());
        ensure!(
            state.done,
            "{} {} termination is still pending",
            self.key.kind,
            self.key.id
        );
        if let Some(message) = &state.failure {
            bail!("{message}");
        }
        Ok(())
    }

    pub(super) fn failed(&self, error: &anyhow::Error) -> Result<()> {
        let mut state = lock(&self.state);
        let cleanup = state
            .child
            .take()
            .map(|child| child.terminate(true))
            .transpose()
            .err();
        let _ = state.input.close(self);
        let cancelled = state.stop.is_some();
        let target = if cleanup.is_some() {
            "unknown_effect"
        } else if cancelled {
            "terminated"
        } else {
            "failed"
        };
        let message: String = error.to_string().chars().take(1000).collect();
        let mut recovery = json!({"error":message,"controllable":false});
        if let Some(e) = cleanup {
            recovery["cleanup_error"] = e.to_string().into();
        }
        if target != "terminated" {
            state.failure = Some(message.clone());
        }
        let record = self.record()?;
        if live(&record) {
            if state.launch_refused
                && self.key.kind == "process"
                && record["state"] == "starting"
                && record["pid"].is_null()
                && record["attempt"] == 1
            {
                recovery["never_started"] = true.into();
            }
            let event = match (record["state"].as_str(), cancelled) {
                (Some("restarting"), true) => "restart_cancelled",
                (Some("restarting"), false) => "restart_failed",
                (_, true) => "start_cancelled",
                _ => "failed",
            };
            self.transition(
                target,
                event,
                Transition {
                    recovery: Some(recovery),
                    payload: json!({"error":message}),
                    ..Transition::default()
                },
            )?;
        }
        Ok(())
    }

    pub(super) fn watch(&self, mut plan: Plan) -> Result<()> {
        let mut attempt = 1;
        loop {
            let child = lock(&self.state)
                .child
                .clone()
                .context("missing active child")?;
            let (code, drain) = self.monitor(&child)?;
            child.terminate(true)?;
            drop(child);
            let mut state = lock(&self.state);
            state.child.take();
            let record = self.record()?;
            let stopped = state.stop.is_some() || record["state"] == "terminating";
            let mut recovery = record["recovery"].clone();
            if let Some(evidence) = drain {
                recovery
                    .as_object_mut()
                    .context("invalid recovery")?
                    .extend(evidence);
            }
            let recipe = &plan.recipe;
            let restart = !stopped
                && plan.terminal.is_none()
                && u64::from(attempt) < recipe["max_attempts"].as_u64().unwrap_or(1)
                && (recipe["restart"] == "always"
                    || (code != 0 && recipe["restart"] == "on_failure"));
            if !restart {
                let target = if stopped { "terminated" } else { "exited" };
                let health = if plan.terminal.is_none() {
                    let mut health = record["health"].clone();
                    health["status"] = "stopped".into();
                    health["exit_code"] = code.into();
                    if health["leader_alive"] == false {
                        health["owned_descendant_count"] = 0.into();
                        health
                            .as_object_mut()
                            .context("invalid health")?
                            .remove("tree_liveness_error");
                    }
                    Some(health)
                } else {
                    None
                };
                self.transition(
                    target,
                    target,
                    Transition {
                        exit_code: Some(code),
                        health,
                        recovery: Some(recovery),
                        ..Transition::default()
                    },
                )?;
                return Ok(());
            }
            let delay = recipe["restart_delay_s"]
                .as_f64()
                .context("invalid restart delay")?;
            self.transition(
                "restarting",
                "restart_scheduled",
                Transition {
                    exit_code: Some(code),
                    recovery: Some(recovery),
                    payload: json!({"delay_s":delay}),
                    ..Transition::default()
                },
            )?;
            let (state, _) = self
                .wake
                .wait_timeout_while(state, Duration::from_secs_f64(delay), |s| s.stop.is_none())
                .unwrap_or_else(|e| e.into_inner());
            if state.stop.is_some() {
                self.transition(
                    "terminated",
                    "restart_cancelled",
                    Transition {
                        exit_code: Some(code),
                        health: Some(json!({"status":"restart_cancelled"})),
                        ..Transition::default()
                    },
                )?;
                return Ok(());
            }
            drop(state);
            attempt += 1;
            self.activate(&mut plan, attempt, &|| false, |plan| {
                Ok(Process::spawn(plan.spec.clone())?)
            })?;
        }
    }

    fn monitor(&self, child: &Process) -> Result<(i64, Option<serde_json::Map<String, Value>>)> {
        let mut pipes = streams(child.transport());
        let mut chunk = vec![0; 65536];
        let mut exit = None;
        let mut shutdown = None;
        let mut drain = None;
        let mut last_check = None;
        let mut previous = Value::Null;
        let mut poll = POLL;
        loop {
            let mut progress = false;
            for pipe in &mut pipes {
                progress |= pipe.read(self, child, &mut chunk)?;
            }
            if exit.is_none() {
                exit = child.try_wait()?;
            }
            let stop = {
                let mut state = lock(&self.state);
                if exit.is_some() || state.stop.is_some() {
                    if !state.input.closed() {
                        state.input.close(self)?;
                        if child.transport() != Transport::Pty {
                            child.close_input()?;
                        }
                    }
                } else {
                    progress |= state.input.pump(self, child)?;
                }
                state.stop
            };
            if let Some(force) = stop {
                let escalate = shutdown.is_some_and(|(time, killed): (Instant, bool)| {
                    !killed && (force || time.elapsed() >= DRAIN)
                });
                if shutdown.is_none() || escalate {
                    child.terminate(force || escalate)?;
                    shutdown = Some((Instant::now(), force || escalate));
                }
            }
            if let Some(code) = exit {
                if child.transport() == Transport::Pipe
                    && drain.is_none()
                    && last_check.is_none_or(|time: Instant| time.elapsed() >= TREE_POLL)
                {
                    let count = child.active_process_count();
                    if matches!(count, Ok(0)) {
                        drain = Some(Instant::now());
                    } else if last_check.is_some() {
                        let evidence = descendant_status(code, count);
                        if evidence != previous {
                            self.report_descendants(code, &evidence)?;
                            previous = evidence;
                        }
                    }
                    last_check = Some(Instant::now());
                }
                if child.transport() != Transport::Pipe {
                    drain.get_or_insert_with(Instant::now);
                }
                if let Some(start) = drain {
                    if pipes.iter().all(|p| p.eof) {
                        return Ok((code, None));
                    }
                    if start.elapsed() >= DRAIN {
                        let mut status = json!({});
                        for pipe in pipes {
                            status[pipe.name] =
                                json!({"complete":pipe.eof,"eof":pipe.eof,"reader_settled":true});
                        }
                        let evidence = json!({"output_drain_incomplete":true,"output_readers":status,"readers_settled":true});
                        self.event("output_drain_incomplete", &evidence)?;
                        return Ok((code, evidence.as_object().cloned()));
                    }
                }
            }
            if progress {
                poll = POLL;
                continue;
            }
            let state = lock(&self.state);
            if state.stop != stop {
                poll = POLL;
                continue;
            }
            let active = state.input.pending() || state.stop.is_some() || drain.is_some();
            let delay = if active { POLL } else { poll };
            let (state, elapsed) = self
                .wake
                .wait_timeout(state, delay)
                .unwrap_or_else(|e| e.into_inner());
            drop(state);
            poll = if !active && elapsed.timed_out() {
                (poll * 2).min(IDLE_POLL)
            } else {
                POLL
            };
        }
    }

    fn report_descendants(&self, code: i64, evidence: &Value) -> Result<()> {
        let state = lock(&self.state);
        if state.stop.is_some() {
            return Ok(());
        }
        let record = self.record()?;
        let mut health = record["health"].clone();
        let fields = health.as_object_mut().context("invalid health")?;
        fields.remove("tree_liveness_error");
        fields.extend(
            evidence
                .as_object()
                .context("invalid descendant evidence")?
                .clone(),
        );
        self.transition(
            record["state"].as_str().context("missing state")?,
            "owned_descendants_active",
            Transition {
                exit_code: Some(code),
                health: Some(health),
                payload: evidence.clone(),
                ..Transition::default()
            },
        )?;
        Ok(())
    }
}

fn descendant_status(code: i64, count: io::Result<u32>) -> Value {
    let mut evidence = json!({"leader_alive":false,"launcher_exit_code":code});
    match count {
        Ok(n) => evidence["owned_descendant_count"] = n.into(),
        Err(error) => {
            evidence["owned_descendant_count"] = Value::Null;
            evidence["tree_liveness_error"] = error.to_string().into();
        }
    }
    evidence
}
