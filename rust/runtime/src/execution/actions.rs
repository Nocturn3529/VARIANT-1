use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use std::sync::atomic::Ordering;
use std::sync::{mpsc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::{net::TcpStream, runtime::Runtime, sync::Semaphore};

pub(super) fn duration(
    args: &Value,
    key: &str,
    default: f64,
    lower: f64,
    upper: f64,
) -> Result<Duration> {
    let value = if args[key].is_null() {
        default
    } else {
        args[key]
            .as_f64()
            .with_context(|| format!("invalid {key}"))?
    };
    ensure!(value.is_finite(), "invalid {key}");
    Ok(Duration::from_secs_f64(value.clamp(lower, upper)))
}

pub(super) fn count(args: &Value, key: &str, default: usize) -> Result<usize> {
    if args[key].is_null() {
        return Ok(default);
    }
    let n = args[key]
        .as_i64()
        .with_context(|| format!("invalid {key}"))?;
    Ok(usize::try_from(n.max(1))?)
}

impl ExecutionService {
    pub fn action(
        &self,
        kind: &str,
        id: &str,
        scope: &Value,
        action: &str,
        args: &Value,
        cancelled: impl Fn() -> bool,
    ) -> Result<Value> {
        let record = self.store.get(kind, id, Some(scope))?;
        self.act(&Key::new(kind, id)?, record, action, args, &cancelled)
    }

    pub fn action_for_chat(
        &self,
        kind: &str,
        id: &str,
        chat: &str,
        action: &str,
        args: &Value,
        cancelled: impl Fn() -> bool,
    ) -> Result<Value> {
        let record = self.store.get_for_chat(kind, id, chat)?;
        self.act(&Key::new(kind, id)?, record, action, args, &cancelled)
    }

    pub(crate) fn project_terminal_dimensions(&self, row: &mut Value) {
        let Some(id) = row["id"].as_str() else { return };
        let Ok(key) = Key::new("terminal", id) else {
            return;
        };
        if lock(&self.registry).jobs.get(&key).is_some_and(|job| {
            row["backend_instance_id"] == job.backend
                && job.resize_unconfirmed.load(Ordering::Acquire)
        }) {
            row["dimensions_unconfirmed"] = true.into();
            row["capabilities"]["resize"] = false.into();
        }
    }

    pub(crate) fn guarded_control(
        &self,
        kind: &str,
        pinned: &Value,
        action: &str,
        message: &Value,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Value> {
        let id = pinned["id"]
            .as_str()
            .context("missing execution identity")?;
        let job = self.job(&Key::new(kind, id)?)?;
        let mut state = lock(&job.state);
        ensure!(
            pinned["owner"] == job.owner && pinned["backend_instance_id"] == self.backend,
            "execution reservation owner changed"
        );
        ensure!(state.stop.is_none() && !state.done, "execution is stopping");
        let child = state
            .child
            .clone()
            .context("execution has no active runtime")?;
        ensure!(pinned["pid"] == child.pid(), "stale execution handle");
        ensure!(!cancelled(), "execution action cancelled");
        let admit = |name: &str, payload: &Value| {
            self.store
                .admit_control(kind, pinned, name, payload, cancelled)
        };
        let mut record = match (kind, action) {
            ("terminal", "resize") => {
                ensure!(
                    !job.resize_unconfirmed.load(Ordering::Acquire),
                    "terminal resize outcome unconfirmed"
                );
                let (cols, rows) = plan::dimensions(message, None)?;
                ensure!(
                    pinned["state"] == "running"
                        && pinned["capabilities"]["true_pty"] == true
                        && pinned["capabilities"]["resize"] == true
                        && matches!(pinned["transport"].as_str(), Some("posix_pty" | "conpty"))
                        && child.try_wait()?.is_none(),
                    "terminal resize requires a running PTY"
                );
                let dims = &pinned["dimensions"];
                ensure!(
                    dims["cols"] != cols || dims["rows"] != rows,
                    "terminal dimensions unchanged"
                );
                let admitted = admit("resize_requested", &json!({"cols":cols,"rows":rows}))?;
                ensure!(!cancelled(), "execution action cancelled");
                job.resize_unconfirmed.store(true, Ordering::Release);
                let apply = || -> Result<Value> {
                    ensure!(child.resize(cols, rows)?, "resize unsupported");
                    let mut result =
                        self.store
                            .resize_terminal_if(id, cols, rows, Some(&admitted))?;
                    job.resize_unconfirmed.store(false, Ordering::Release);
                    result["input_writes"] = self.store.input_receipts(kind, id)?.into();
                    Ok(result)
                };
                return apply().context("terminal resize outcome unconfirmed");
            }
            ("terminal", "write") => {
                let data = message["data"].as_str().context("write requires data")?;
                ensure!(
                    data.len() <= MAX_INPUT,
                    "one input write cannot exceed 1 MiB"
                );
                let record = state.input.enqueue_with(
                    data.as_bytes().to_vec(),
                    new_execution_id("input")?,
                    |receipt| admit("input_queued", receipt),
                )?;
                job.wake.notify_all();
                record
            }
            (_, "signal") => {
                let mut record = admit("signal_requested", &json!({"signal":"interrupt"}))?;
                record["signal_receipt"] =
                    self.signal(&job, &child, &mut state, &json!({"name":"interrupt"}))?;
                record
            }
            ("terminal", "close") | ("process", "stop") => {
                admit("termination_requested", &json!({"force":true}))?;
                state.stop = Some(true);
                job.wake.notify_all();
                drop(state);
                job.wait_stopped()?;
                job.record()?
            }
            _ => bail!("unsupported guarded execution action"),
        };
        record["input_writes"] = self.store.input_receipts(kind, id)?.into();
        Ok(record)
    }

    fn act(
        &self,
        key: &Key,
        mut record: Value,
        action: &str,
        args: &Value,
        cancelled: &impl Fn() -> bool,
    ) -> Result<Value> {
        let kind = key.kind;
        let id = &key.id;
        let terminal = kind == "terminal";
        let revision = record["revision"]
            .as_i64()
            .context("invalid execution revision")?;
        ensure!(!cancelled(), "execution action cancelled");
        match action {
            "get" | "refresh" => return Ok(record),
            "inspect" => {
                record["input_writes"] = self.store.input_receipts(kind, id)?.into();
                return Ok(record);
            }
            "input_status" => return Ok(self.store.input_receipts(kind, id)?.into()),
            "read" | "logs" => {
                let after = if args["after_cursor"].is_null() {
                    0
                } else {
                    args["after_cursor"]
                        .as_i64()
                        .context("invalid output cursor")?
                };
                return self.store.read_output(
                    kind,
                    id,
                    after,
                    count(args, "max_bytes", 65536)?,
                    count(args, "max_frames", 200)?,
                    flag(args, "prefer_artifact_refs", false)?,
                );
            }
            "wait" => return self.wait(key, record, args, cancelled),
            _ => {}
        }
        let stop = matches!(
            (kind, action),
            ("process", "stop") | ("terminal", "close") | (_, "terminate")
        );
        if let Some(raw) = args
            .get("expected_revision")
            .or_else(|| args.get("revision"))
        {
            let expected = raw.as_i64().context("invalid execution revision")?;
            ensure!(
                expected == revision || stop && (1..=revision).contains(&expected),
                "stale execution handle"
            );
        }
        if stop {
            return self.stop_unless_cancelled(key, flag(args, "force", true)?, cancelled);
        }
        if terminal && action == "detach" && !live(&record) {
            ensure!(!cancelled(), "execution action cancelled");
            return self.store.adjust_attachments_if(id, -1, Some(revision));
        }
        ensure!(
            record["backend_instance_id"] == self.backend,
            "execution belongs to a different backend"
        );
        let job = self.job(key)?;
        let mut state = lock(&job.state);
        ensure!(state.stop.is_none() && !state.done, "execution is stopping");
        let child = state
            .child
            .clone()
            .context("execution has no active runtime")?;
        let current = job.record()?;
        ensure!(
            current["revision"] == revision && current["pid"] == child.pid(),
            "stale execution handle"
        );
        ensure!(
            matches!(current["state"].as_str(), Some("running" | "healthy")),
            "execution is not running"
        );
        ensure!(!cancelled(), "execution action cancelled");
        match action {
            "attach" if terminal => self.store.adjust_terminal_attachments(id, 1),
            "detach" if terminal => self.store.adjust_terminal_attachments(id, -1),
            "resize" if terminal => self.resize(&job, &child, &current, args),
            "signal" => self.signal(&job, &child, &mut state, args),
            "write" => {
                let data = if let Some(bytes) = args["data_base64"].as_str() {
                    ensure!(
                        args["data"].is_null() && bytes.len() <= MAX_INPUT.div_ceil(3) * 4,
                        "invalid input data"
                    );
                    STANDARD.decode(bytes)?
                } else {
                    let raw = args["data"].as_str().context("write requires data")?;
                    ensure!(
                        raw.len() <= MAX_INPUT,
                        "one input write cannot exceed 1 MiB"
                    );
                    raw.as_bytes().to_vec()
                };
                let write_id = new_execution_id("input")?;
                ensure!(!cancelled(), "execution action cancelled");
                let mut receipt = state.input.enqueue(&job, data, write_id)?;
                job.wake.notify_all();
                receipt[format!("{kind}_id")] = id.clone().into();
                receipt["bytes"] = 0.into();
                Ok(receipt)
            }
            _ => bail!("unsupported {kind} action: {action}"),
        }
    }

    fn resize(&self, job: &Job, child: &Process, record: &Value, args: &Value) -> Result<Value> {
        let (width, height) = plan::dimensions(args, None)?;
        let dims = &record["dimensions"];
        let same = dims["cols"] == width && dims["rows"] == height;
        let supported =
            same && record["capabilities"]["resize"] == true || child.resize(width, height)?;
        if supported && !same {
            self.store.resize_terminal(&job.key.id, width, height)?;
        } else if !supported {
            job.event(
                "resize_unsupported",
                &json!({"cols":width,"rows":height,"transport":record["transport"]}),
            )?;
        }
        Ok(
            json!({"terminal_id":job.key.id,"supported":supported,"cols":width,"rows":height,
            "previous_cols":dims["cols"],"previous_rows":dims["rows"],
            "effective_cols":if supported{Value::from(width)}else{dims["cols"].clone()},
            "effective_rows":if supported{Value::from(height)}else{dims["rows"].clone()}}),
        )
    }

    fn signal(&self, job: &Job, child: &Process, state: &mut State, args: &Value) -> Result<Value> {
        let name = args["name"]
            .as_str()
            .or(args["signal"].as_str())
            .unwrap_or("interrupt")
            .trim()
            .to_lowercase();
        let interrupt = matches!(name.as_str(), "interrupt" | "ctrl_c" | "sigint");
        ensure!(
            interrupt || matches!(name.as_str(), "terminate" | "kill"),
            "unsupported signal: {name}"
        );
        let transport = plan::transport_name(child.transport());
        let supported = !interrupt || !cfg!(windows) || child.transport() == Transport::Pty;
        let mut receipt = json!({"signal":name,"transport":transport,"supported":supported,
            "accepted":false,"status":"unavailable","effect":"not_sent"});
        if !supported {
            receipt["status"] = "unsupported".into();
            receipt["reason"] =
                "Windows pipe children have no console. Use a terminal for console interrupts."
                    .into();
        } else {
            let sent = if interrupt {
                if transport == "conpty" {
                    receipt["delivery"] = "terminal_input".into();
                }
                child.interrupt()
            } else {
                let force = name == "kill";
                state.stop = Some(force);
                job.wake.notify_all();
                child.terminate(force).map(|_| true)
            };
            match sent {
                Ok(true) => {
                    receipt["accepted"] = true.into();
                    receipt["status"] = "accepted".into();
                    receipt["effect"] = "unverified".into();
                }
                Ok(false) => {}
                Err(error) => receipt["reason"] = error.to_string().into(),
            }
        }
        job.event(
            &format!(
                "signal_{}",
                receipt["status"].as_str().unwrap_or("unavailable")
            ),
            &receipt,
        )?;
        receipt[format!("{}_id", job.key.kind)] = job.key.id.clone().into();
        Ok(receipt)
    }

    fn wait(
        &self,
        key: &Key,
        mut record: Value,
        args: &Value,
        cancelled: &impl Fn() -> bool,
    ) -> Result<Value> {
        let condition = args["condition"]
            .as_str()
            .unwrap_or("exit")
            .trim()
            .to_lowercase();
        ensure!(
            condition == "exit"
                || key.kind == "process" && matches!(condition.as_str(), "running" | "healthy"),
            "invalid execution wait condition"
        );
        let timeout = duration(args, "timeout", 30.0, 0.0, 86400.0)?;
        let poll = duration(args, "poll_interval_s", 0.1, 0.02, 5.0)?;
        let started = Instant::now();
        let deadline = (!timeout.is_zero()).then_some(started + timeout);
        let expired = || deadline.is_some_and(|end| Instant::now() >= end);
        while live(&record) {
            ensure!(!cancelled(), "execution wait cancelled");
            if condition == "running"
                && matches!(record["state"].as_str(), Some("running" | "healthy"))
            {
                break;
            }
            if condition == "healthy" {
                if record["state"] == "healthy" {
                    break;
                }
                if record["state"] == "running" {
                    if expired() || record["backend_instance_id"] != self.backend {
                        break;
                    }
                    let Ok(job) = self.job(key) else {
                        return self.store.get(key.kind, &key.id, None);
                    };
                    let detail =
                        check_health(&record["recipe"]["health_check"], deadline, cancelled)?;
                    ensure!(!cancelled(), "execution wait cancelled");
                    if expired() {
                        return job.record();
                    }
                    let state = lock(&job.state);
                    let current = job.record()?;
                    ensure!(!cancelled(), "execution wait cancelled");
                    if expired() {
                        return Ok(current);
                    }
                    if state.stop.is_none()
                        && current["state"] == "running"
                        && current["revision"] == record["revision"]
                        && current["backend_instance_id"] == self.backend
                        && current["pid"] == record["pid"]
                        && current["attempt"] == record["attempt"]
                        && current["pid_started_at"] == record["pid_started_at"]
                    {
                        let mut health = current["health"].clone();
                        let ok = detail["status"] == "healthy";
                        health
                            .as_object_mut()
                            .context("invalid process health")?
                            .extend(detail.as_object().context("invalid health result")?.clone());
                        record = job.transition(
                            if ok { "healthy" } else { "running" },
                            if ok { "healthy" } else { "health_checked" },
                            Transition {
                                health: Some(health),
                                exit_code: current["exit_code"].as_i64(),
                                expected_revision: current["revision"].as_i64(),
                                ..Transition::default()
                            },
                        )?;
                    } else {
                        record = current;
                    }
                    if record["state"] == "healthy" || !live(&record) {
                        break;
                    }
                }
            }
            let remaining = timeout.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                break;
            }
            let target = Instant::now() + remaining.min(poll);
            while Instant::now() < target {
                ensure!(!cancelled(), "execution wait cancelled");
                thread::sleep(
                    target
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_millis(40)),
                );
            }
            record = self.store.get(key.kind, &key.id, None)?;
        }
        Ok(record)
    }
}

fn check_health(
    check: &Value,
    deadline: Option<Instant>,
    cancelled: &impl Fn() -> bool,
) -> Result<Value> {
    static RUNTIME: OnceLock<std::io::Result<Runtime>> = OnceLock::new();
    static PROBES: Semaphore = Semaphore::const_new(16);

    let started = Instant::now();
    let kind = check["kind"]
        .as_str()
        .unwrap_or("process")
        .trim()
        .to_lowercase();
    let detail = |result| health_detail(&kind, started, result);
    let request_end = match duration(check, "request_timeout_s", 1.0, 0.1, 5.0) {
        Ok(time) => started + time,
        Err(e) => return Ok(detail(Err(e))),
    };
    match kind.as_str() {
        "process" => return Ok(detail(Ok((true, json!({}))))),
        "tcp" | "http" => {}
        _ => return Ok(detail(Err(anyhow!("unsupported health check: {kind}")))),
    }
    let end = deadline.map_or(request_end, |time| time.min(request_end));
    let permit = PROBES
        .try_acquire()
        .context("execution health probe capacity reached")?;
    let runtime = RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .worker_threads(2)
                .max_blocking_threads(8)
                .thread_name("execution-health")
                .build()
        })
        .as_ref()
        .map_err(|e| anyhow!("cannot start execution health checks: {e}"))?;
    let http = kind == "http";
    let check = check.clone();
    let (tx, rx) = mpsc::sync_channel(1);
    ensure!(!cancelled(), "execution wait cancelled");
    let probe = runtime.spawn(async move {
        let _permit = permit;
        if Instant::now() < end {
            let outcome = tokio::time::timeout_at(end.into(), network_health(http, &check)).await;
            if let Ok(result) = outcome {
                let _ = tx.send(result);
            }
        }
    });
    loop {
        if cancelled() {
            probe.abort();
            bail!("execution wait cancelled");
        }
        let left = end.saturating_duration_since(Instant::now());
        if !left.is_zero() {
            match rx.recv_timeout(left.min(Duration::from_millis(40))) {
                Ok(result) if Instant::now() < end => return Ok(detail(result)),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                _ => {}
            }
        }
        probe.abort();
        return Ok(detail(Err(anyhow!("health check timed out"))));
    }
}

async fn network_health(http: bool, check: &Value) -> Result<(bool, Value)> {
    if !http {
        let host = check["host"].as_str().unwrap_or("127.0.0.1");
        let port = u16::try_from(
            check["port"]
                .as_u64()
                .context("TCP health check requires a port")?,
        )?;
        ensure!(port > 0, "TCP health check requires a valid port");
        let ok = TcpStream::connect((host, port)).await.is_ok();
        return Ok((ok, json!({"host":host,"port":port})));
    }
    let url = check["url"]
        .as_str()
        .context("HTTP health check requires url")?;
    let statuses = match check.get("statuses") {
        Some(value) => value
            .as_array()
            .context("invalid health check statuses")?
            .as_slice(),
        None => &[],
    };
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let status = client.get(url).send().await?.status().as_u16();
    let ok = if statuses.is_empty() {
        (200..400).contains(&status)
    } else {
        statuses.iter().any(|s| s == status)
    };
    Ok((ok, json!({"url":url,"http_status":status})))
}

fn health_detail(kind: &str, started: Instant, result: Result<(bool, Value)>) -> Value {
    let (ok, mut detail) = result.unwrap_or_else(|e| {
        (
            false,
            json!({"error":e.to_string().chars().take(1000).collect::<String>()}),
        )
    });
    detail["kind"] = kind.into();
    detail["status"] = if ok { "healthy" } else { "unhealthy" }.into();
    detail["checked_at"] = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
        .into();
    detail["duration_ms"] =
        ((started.elapsed().as_secs_f64() * 1_000_000.0).round() / 1000.0).into();
    detail
}
