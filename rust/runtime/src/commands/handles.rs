use super::*;
use descriptors::{PROCESS_METHODS, TERMINAL_METHODS};

fn methods(kind: &str) -> Result<&'static Value> {
    match kind {
        "terminal" => Ok(&TERMINAL_METHODS),
        "process" => Ok(&PROCESS_METHODS),
        _ => bail!("execution handle kind is unsupported"),
    }
}

fn stale(kind: &str, revision: i64) -> anyhow::Error {
    error("stale_execution_handle", format!(
        "stale execution.{kind} handle: expected revision {revision}; assign replacement = handle.refresh(); retry using replacement. The old handle is unchanged."
    ))
}

fn stop_outcome(before: &Value, after: &Value) -> &'static str {
    if matches!(before["state"].as_str(), Some("exited" | "terminated"))
        && before["exit_code"].is_number()
    {
        "already_exited"
    } else if matches!(before["state"].as_str(), Some("running" | "healthy"))
        && after["state"] == "terminated"
        && after["exit_code"].is_number()
        && after["attempt"] == before["attempt"]
        && after["pid"] == before["pid"]
    {
        "exit_after_stop_request"
    } else {
        "state_observed"
    }
}

struct Call<'a> {
    kind: &'a str,
    id: &'a str,
    method: &'a str,
    revision: i64,
    control: bool,
    args: Value,
}

impl<'a> Call<'a> {
    fn parse(request: &'a Value) -> Result<Self> {
        let request = request
            .as_object()
            .context("remote handle dispatch requires an object")?;
        ensure!(
            request
                .keys()
                .all(|key| matches!(key.as_str(), "handle" | "method" | "arguments")),
            "unexpected remote handle dispatch parameter"
        );
        let handle = request
            .get("handle")
            .context("missing remote handle identity")?;
        ensure!(
            handle.as_object().is_some_and(|obj| obj.len() == 5)
                && handle["service"] == "execution",
            "invalid execution handle identity"
        );
        ensure!(
            handle["generation"].as_u64() == Some(1),
            "execution handle generation is unsupported"
        );
        let id = handle["id"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .context("invalid execution id")?;
        let revision = handle["revision"]
            .as_i64()
            .filter(|v| *v > 0)
            .context("invalid execution revision")?;
        let kind = handle["kind"].as_str().context("missing execution kind")?;
        let method = request
            .get("method")
            .and_then(Value::as_str)
            .context("missing execution method")?;
        let descriptor = methods(kind)?
            .as_array()
            .context("invalid execution methods")?
            .iter()
            .find(|item| item["name"] == method)
            .with_context(|| format!("unsupported execution.{kind} method: {method}"))?;
        let control = descriptor["control"] == true;
        let mut args = request
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let options = args
            .as_object()
            .context("remote handle arguments must be an object")?;
        let params = descriptor["params"]
            .as_array()
            .context("invalid execution method specification")?;
        for key in options.keys() {
            ensure!(
                params.iter().any(|param| param["name"] == *key),
                "execution.{kind}.{method}: unknown argument {key}"
            );
        }
        for param in params {
            let name = param["name"].as_str().context("invalid parameter name")?;
            if let Some(value) = args.get(name) {
                let valid = match param["type"].as_str() {
                    Some("int") => value.is_i64(),
                    Some("float") => value.as_f64().is_some_and(f64::is_finite),
                    Some("str") => value.is_string(),
                    Some("bool") => value.is_boolean(),
                    _ => false,
                };
                ensure!(valid, "execution.{kind}.{method}: invalid {name}");
            } else if param["required"] == true {
                bail!("execution.{kind}.{method}: missing {name}");
            } else if let Some(default) = param.get("default") {
                args[name] = default.clone();
            }
        }
        match method {
            "write" => ensure!(
                args["data"]
                    .as_str()
                    .is_some_and(|data| data.len() <= 1024 * 1024),
                "one input write cannot exceed 1 MiB"
            ),
            "signal" => {
                let name = args["name"]
                    .as_str()
                    .unwrap_or_default()
                    .trim()
                    .to_lowercase();
                ensure!(
                    matches!(
                        name.as_str(),
                        "" | "interrupt" | "ctrl_c" | "sigint" | "terminate" | "kill"
                    ),
                    "unsupported signal: {name}"
                );
                if name.is_empty() {
                    args["name"] = "interrupt".into();
                }
            }
            "read" => {
                args["after_cursor"] = args["after_cursor"]
                    .as_i64()
                    .unwrap_or_default()
                    .max(0)
                    .into();
                for (name, default, upper) in
                    [("max_bytes", 65536, 1024 * 1024), ("max_frames", 200, 1000)]
                {
                    let value = args[name].as_i64().filter(|v| *v != 0).unwrap_or(default);
                    args[name] = value.clamp(1, upper).into();
                }
            }
            "wait" => {
                args["timeout"] = args["timeout"].as_f64().unwrap_or(0.).clamp(0., 30.).into();
                if args["condition"] == "" {
                    args["condition"] = "exit".into();
                }
            }
            "resize" => {
                ensure!(
                    args["cols"]
                        .as_u64()
                        .is_some_and(|n| n == 0 || (2..=1000).contains(&n))
                        && args["rows"].as_u64().is_some_and(|n| n <= 500),
                    "invalid terminal dimensions"
                );
            }
            _ => {}
        }
        args["expected_revision"] = revision.into();
        Ok(Self {
            kind,
            id,
            method,
            revision,
            control,
            args,
        })
    }
}

impl Commands {
    pub(super) fn in_chat(&self, record: &Value) -> bool {
        let chat = &self.owner["scope"]["chat_id"];
        let owner = &record["owner"];
        owner["scope"]["chat_id"] == *chat && (owner["kind"] != "chat" || owner["id"] == *chat)
    }

    fn record(&self, call: &Call<'_>) -> Result<Value> {
        let record = self
            .service
            .store()
            .get(call.kind, call.id, Some(&self.owner["scope"]))?;
        ensure!(
            self.in_chat(&record),
            "execution handle is outside the selected chat"
        );
        Ok(record)
    }

    fn check(&self, call: &Call<'_>) -> Result<Value> {
        let record = self.record(call)?;
        let revision = record["revision"]
            .as_i64()
            .context("missing execution revision")?;
        let stale_allowed = matches!(
            call.method,
            "read" | "inspect" | "refresh" | "wait" | "stop" | "close"
        );
        if call.revision > revision || call.revision != revision && !stale_allowed {
            return Err(stale(call.kind, revision));
        }
        Ok(record)
    }

    pub fn control_admission(&self, args: &Value) -> bool {
        Call::parse(args).is_ok_and(|call| call.control && self.check(&call).is_ok())
    }

    pub fn dispatch(&self, args: &Value, cancelled: &dyn Fn() -> bool) -> Result<Value> {
        check_cancelled(cancelled)?;
        let mut call = Call::parse(args)?;
        let before = self.check(&call)?;
        let kind = call.kind;
        if call.method == "refresh" {
            return self.envelope(kind, &before, None);
        }
        if call.method == "resize" {
            for key in ["cols", "rows"] {
                if call.args[key] == 0 {
                    call.args[key] = before["dimensions"][key].clone();
                }
            }
        }
        let result = match self.service.action(
            kind,
            call.id,
            &self.owner["scope"],
            call.method,
            &call.args,
            cancelled,
        ) {
            Err(err) if err.to_string() == "stale execution handle" => {
                let record = self.record(&call)?;
                return Err(stale(
                    kind,
                    record["revision"].as_i64().context("missing revision")?,
                ));
            }
            other => other.map_err(|e| service_error(e, cancelled))?,
        };
        match call.method {
            "read" | "inspect" => Ok(result),
            "write" | "signal" | "resize" => {
                let receipt = match call.method {
                    "signal" => Some(("signal_receipt", result)),
                    "resize" => Some(("resize_receipt", result)),
                    _ => None,
                };
                self.envelope(kind, &self.record(&call)?, receipt)
            }
            "stop" => self.envelope(
                kind,
                &result,
                Some((
                    "stop_receipt",
                    json!({"outcome":stop_outcome(&before,&result)}),
                )),
            ),
            _ => self.envelope(kind, &result, None),
        }
    }

    pub(super) fn envelope(
        &self,
        kind: &str,
        record: &Value,
        receipt: Option<(&str, Value)>,
    ) -> Result<Value> {
        ensure!(
            self.in_chat(record),
            "execution handle is outside the selected chat"
        );
        let id = record["id"]
            .as_str()
            .context("execution record lacks an id")?;
        let mut metadata = json!({
            "state":record["state"], "owner":record["owner"], "output_cursor":record["output_cursor"],
            "cell_origin":self.origin, "backend_restart_survival":false,
            "input_writes":self.service.store().input_receipts(kind,id)?,
        });
        if kind == "terminal" {
            for key in ["profile", "cwd", "transport", "initial_input"] {
                if let Some(value) = record.get(key) {
                    metadata[key] = value.clone();
                }
            }
            for key in ["cols", "rows"] {
                metadata[key] = record["dimensions"][key].clone();
            }
            for key in ["true_pty", "backend_restart_survival"] {
                metadata[key] = (record["capabilities"][key] == true).into();
            }
        } else {
            metadata["cwd"] = record["recipe"]["cwd"].clone();
            metadata["attempt"] = record["attempt"].clone();
            if record["health"]["leader_alive"] == false {
                for key in [
                    "leader_alive",
                    "launcher_exit_code",
                    "owned_descendant_count",
                    "tree_liveness_error",
                ] {
                    if let Some(value) = record["health"].get(key) {
                        metadata["health"][key] = value.clone();
                    }
                }
            }
        }
        if let Some((name, value)) = receipt {
            metadata[name] = value;
        }
        Ok(json!({"$variant1_handle":{
            "service":"execution","kind":kind,"id":id,"generation":1,"revision":record["revision"],
            "metadata":metadata,"_dispatch":self.dispatch,
            "methods":{"schema":"variant1.remote-handle-methods.v1","items":methods(kind)?}
        }}))
    }
}
