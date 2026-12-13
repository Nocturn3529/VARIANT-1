use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{SystemTime, UNIX_EPOCH};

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
            return self.stop(key, flag(args, "force", true)?);
        }
        if terminal && action == "detach" && !live(&record) {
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
                let mut receipt = state
                    .input
                    .enqueue(&job, data, new_execution_id("input")?)?;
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
                    let detail = check_health(&record["recipe"]["health_check"]);
                    ensure!(!cancelled(), "execution wait cancelled");
                    let Ok(job) = self.job(key) else {
                        return self.store.get(key.kind, &key.id, None);
                    };
                    let state = lock(&job.state);
                    let current = job.record()?;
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

fn check_health(check: &Value) -> Value {
    let started = Instant::now();
    let kind = check["kind"]
        .as_str()
        .unwrap_or("process")
        .trim()
        .to_lowercase();
    let probe = || -> Result<(bool, Value)> {
        let time = duration(check, "request_timeout_s", 1.0, 0.1, 5.0)?;
        match kind.as_str() {
            "process" => Ok((true, json!({}))),
            "tcp" => {
                let host = check["host"].as_str().unwrap_or("127.0.0.1");
                let port = u16::try_from(
                    check["port"]
                        .as_u64()
                        .context("TCP health check requires a port")?,
                )?;
                ensure!(port > 0, "TCP health check requires a valid port");
                let ok = (host, port).to_socket_addrs()?.any(|address| {
                    let left = time.saturating_sub(started.elapsed());
                    !left.is_zero() && TcpStream::connect_timeout(&address, left).is_ok()
                });
                Ok((ok, json!({"host":host,"port":port})))
            }
            "http" => {
                let url = check["url"]
                    .as_str()
                    .context("HTTP health check requires url")?;
                let client = reqwest::blocking::Client::builder()
                    .timeout(time)
                    .no_proxy()
                    .redirect(reqwest::redirect::Policy::none())
                    .build()?;
                let status = client.get(url).send()?.status().as_u16();
                let ok = match check["statuses"]
                    .as_array()
                    .filter(|statuses| !statuses.is_empty())
                {
                    Some(statuses) => statuses.iter().any(|s| s == status),
                    None => (200..400).contains(&status),
                };
                Ok((ok, json!({"url":url,"http_status":status})))
            }
            _ => bail!("unsupported health check: {kind}"),
        }
    };
    let (ok, mut detail) = probe().unwrap_or_else(|e| {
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
