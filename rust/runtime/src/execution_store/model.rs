use super::*;
use anyhow::bail;
use rusqlite::Row;

pub(super) const TEXT_FIELDS: [&str; 9] = [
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
pub(super) const INT_FIELDS: [&str; 3] = ["workspace_revision", "attempt", "kernel_generation"];

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Kind {
    Terminal,
    Process,
}

#[derive(Clone, Copy, PartialEq)]
enum Purpose {
    Direct,
    Inventory,
    Recovery,
}

impl Kind {
    pub(super) fn parse(name: &str) -> Result<Self> {
        match name {
            "terminal" => Ok(Self::Terminal),
            "process" => Ok(Self::Process),
            _ => bail!("invalid execution entity kind: {name}"),
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Terminal => "terminal",
            Self::Process => "process",
        }
    }
    pub(super) fn table(self) -> &'static str {
        match self {
            Self::Terminal => "execution_terminal",
            Self::Process => "execution_process",
        }
    }
    pub(super) fn key(self) -> &'static str {
        match self {
            Self::Terminal => "terminal_id",
            Self::Process => "process_id",
        }
    }
    pub(super) fn missing(self, id: &str) -> String {
        format!("{} not found: {id}", self.name())
    }

    pub(super) fn live_states(self) -> &'static str {
        match self {
            Self::Terminal => "('starting','running','terminating')",
            Self::Process => "('starting','running','terminating','healthy','restarting')",
        }
    }

    pub(super) fn check_state(self, state: &str) -> Result<()> {
        ensure!(
            matches!(
                state,
                "starting"
                    | "running"
                    | "exited"
                    | "terminating"
                    | "terminated"
                    | "failed"
                    | "unknown_effect"
            ) || (self == Self::Process && matches!(state, "healthy" | "restarting")),
            "invalid {} state: {state}",
            self.name()
        );
        Ok(())
    }

    pub(super) fn find(self, db: &Connection, id: &str) -> Result<Option<Value>> {
        self.fetch(db, id, Purpose::Direct)
    }

    fn fetch(self, db: &Connection, id: &str, purpose: Purpose) -> Result<Option<Value>> {
        let mut stmt = db.prepare_cached(&format!(
            "SELECT * FROM {} WHERE {}=?",
            self.table(),
            self.key()
        ))?;
        let mut rows = stmt.query([id])?;
        rows.next()?.map(|r| self.decode(r, purpose)).transpose()
    }

    pub(super) fn get(self, db: &Connection, id: &str) -> Result<Value> {
        self.find(db, id)?.with_context(|| self.missing(id))
    }

    pub(super) fn stale(self, db: &Connection, id: &str, backend: &str) -> Result<Option<Value>> {
        let mut stmt = db.prepare_cached(&format!(
            "SELECT * FROM {} WHERE {}=? AND state IN {} AND backend_instance_id!=?",
            self.table(),
            self.key(),
            self.live_states()
        ))?;
        let mut rows = stmt.query([id, backend])?;
        rows.next()?
            .map(|row| self.decode(row, Purpose::Recovery))
            .transpose()
    }

    pub(super) fn history(self, db: &Connection, id: &str) -> Result<Value> {
        self.fetch(db, id, Purpose::Inventory)?
            .with_context(|| self.missing(id))
    }

    pub(super) fn inventory(self, row: &Row<'_>) -> Result<Value> {
        self.decode(row, Purpose::Inventory)
    }

    fn decode(self, row: &Row<'_>, purpose: Purpose) -> Result<Value> {
        let state: String = row.get("state")?;
        self.check_state(&state)?;
        let scope = object(row, "scope_json")?;
        let owner = normalize_owner(&json!({
            "kind":row.get::<_,String>("owner_kind")?, "id":row.get::<_,String>("owner_id")?, "scope":scope
        }))?;
        let backend: String = row.get("backend_instance_id")?;
        let pid: i64 = row.get("pid")?;
        let started: f64 = row.get("pid_started_at")?;
        let exited: f64 = row.get("exited_at")?;
        let mut result = json!({
            "schema":format!("variant1.execution-{}.v1",self.name()),
            "id":row.get::<_,String>(self.key())?,
            "owner":owner, "state":state, "pid":(pid!=0).then_some(pid),
            "pid_started_at":(started!=0.0).then_some(started),
            "backend_instance_id":(!backend.is_empty()).then_some(backend),
            "output_cursor":row.get::<_,i64>("output_cursor")?,
            "live_start_cursor":row.get::<_,i64>("live_start_cursor")?,
            "exit_code":row.get::<_,Option<i64>>("exit_code")?,
            "recovery":object(row,"recovery_json")?,
            "revision":row.get::<_,i64>("revision")?,
            "created_at":row.get::<_,f64>("created_at")?,
            "updated_at":row.get::<_,f64>("updated_at")?,
            "exited_at":(exited!=0.0).then_some(exited),
        });
        match self {
            Self::Terminal => {
                let cols: i64 = row.get("cols")?;
                let rows: i64 = row.get("rows")?;
                ensure!(cols >= 2 && rows >= 1, "terminal dimensions are invalid");
                result["dimensions"] = json!({"cols":cols,"rows":rows});
                result["profile"] = row.get::<_, String>("profile")?.into();
                result["cwd"] = row.get::<_, String>("cwd")?.into();
                result["transport"] = row.get::<_, String>("transport")?.into();
                result["capabilities"] = object(row, "capabilities_json")?;
                result["attachments"] = row.get::<_, i64>("attachments")?.into();
            }
            Self::Process => {
                let historical = purpose == Purpose::Recovery
                    || matches!(
                        state.as_str(),
                        "exited" | "terminated" | "failed" | "unknown_effect"
                    );
                let mut raw = object(row, "recipe_json")?;
                match recipe(&raw, historical) {
                    Ok(value) => result["recipe"] = value,
                    Err(error)
                        if historical
                            && purpose != Purpose::Direct
                            && raw["health_check"].is_object() =>
                    {
                        raw["health_check"] = Value::Null;
                        if normalize_recipe(&raw).is_err() {
                            return Err(error);
                        }
                        result["recipe"] = Value::Null;
                        result["recipe_status"] = "unsupported_health_check".into();
                        result["recovery"]["controllable"] = false.into();
                        result["recovery"]["automatic_restart_suppressed"] = true.into();
                    }
                    Err(error) => return Err(error),
                }
                result["attempt"] = row.get::<_, i64>("attempt")?.into();
                result["health"] = object(row, "health_json")?;
            }
        }
        Ok(result)
    }
}

pub(super) fn canonical(value: &Value) -> Result<String> {
    let mut sorted = value.clone();
    sorted.sort_all_objects();
    Ok(serde_json::to_string(&sorted)?)
}

pub(super) fn object(row: &Row<'_>, field: &str) -> Result<Value> {
    let text: String = row.get(field)?;
    if text.is_empty() {
        return Ok(json!({}));
    }
    let value: Value = serde_json::from_str(&text)
        .with_context(|| format!("invalid persisted JSON in {field}"))?;
    ensure!(value.is_object(), "persisted {field} must be an object");
    Ok(value)
}

fn text<'a>(s: &'a str, name: &str, bound: usize, required: bool) -> Result<&'a str> {
    ensure!(!required || !s.trim().is_empty(), "{name} is required");
    ensure!(
        !s.contains('\0') && s.chars().count() <= bound,
        "{name} is invalid or too long"
    );
    Ok(s)
}

pub fn normalize_scope(value: &Value) -> Result<Value> {
    let scope = if value["scope"].is_object() {
        &value["scope"]
    } else {
        value
    };
    ensure!(
        scope.is_object() || scope.is_null(),
        "work scope must be an object"
    );
    let mut out = json!({});
    for field in TEXT_FIELDS {
        let raw = match &scope[field] {
            Value::Null => String::new(),
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => bail!("invalid work scope {field}"),
        };
        out[field] = text(raw.trim(), field, 512, false)?.into();
    }
    for field in INT_FIELDS {
        let n = match &scope[field] {
            Value::Null => 0,
            Value::String(s) if s.is_empty() => 0,
            Value::String(s) => s.trim().parse::<i64>()?,
            other => other
                .as_i64()
                .with_context(|| format!("work scope {field} must be an integer"))?,
        };
        ensure!(n >= 0, "work scope {field} cannot be negative");
        out[field] = n.into();
    }
    Ok(out)
}

pub fn normalize_owner(raw: &Value) -> Result<Value> {
    let kind = raw["kind"]
        .as_str()
        .or(raw["owner_kind"].as_str())
        .unwrap_or("")
        .trim();
    let id = raw["id"]
        .as_str()
        .or(raw["owner_id"].as_str())
        .unwrap_or("")
        .trim();
    Ok(
        json!({"kind":text(kind,"owner.kind",128,true)?,"id":text(id,"owner.id",512,true)?,
        "scope":normalize_scope(&raw["scope"])?}),
    )
}

fn health_integer(value: &Value, min: u64, max: u64, name: &str) -> Result<u64> {
    let number = match value {
        Value::String(s) if s.trim().bytes().all(|b| b.is_ascii_digit()) => s.trim().parse().ok(),
        v => v.as_u64(),
    };
    number
        .filter(|n| (min..=max).contains(n))
        .with_context(|| format!("invalid health check {name}"))
}

fn normalize_health_check(raw: &Value, historical: bool) -> Result<Value> {
    if raw.is_null() {
        return Ok(json!({}));
    }
    let mut check = raw
        .as_object()
        .context("health_check must be an object")?
        .clone();
    let kind = match check.get("kind") {
        None => "process".to_owned(),
        Some(value) => {
            let kind = value.as_str().context("invalid health check kind")?;
            let kind = kind.trim().to_ascii_lowercase();
            check.insert("kind".into(), json!(kind));
            kind
        }
    };
    ensure!(
        matches!(kind.as_str(), "process" | "tcp" | "http"),
        "unsupported health check kind"
    );
    if !historical {
        ensure!(
            kind == "http" || !(check.contains_key("statuses") || check.contains_key("url")),
            "HTTP health check options require kind http"
        );
        ensure!(
            kind == "tcp" || !(check.contains_key("port") || check.contains_key("host")),
            "TCP health check options require kind tcp"
        );
    }
    if kind == "tcp" {
        let port = check
            .get_mut("port")
            .context("missing TCP health check port")?;
        *port = health_integer(port, 1, 65535, "port")?.into();
        if let Some(host) = check.get("host") {
            ensure!(
                host.as_str()
                    .is_some_and(|s| !s.trim().is_empty() && !s.contains('\0')),
                "invalid TCP health check host"
            );
        }
    } else if kind == "http" {
        let url = check
            .get("url")
            .and_then(Value::as_str)
            .context("missing HTTP health check URL")?
            .trim();
        let parsed = reqwest::Url::parse(url).context("invalid HTTP health check URL")?;
        ensure!(
            matches!(parsed.scheme(), "http" | "https")
                && parsed.has_host()
                && parsed.port() != Some(0)
                && url
                    .split_once("://")
                    .is_some_and(|(_, rest)| !rest.starts_with('/')),
            "invalid HTTP health check URL"
        );
        check.insert("url".into(), json!(url));
        if let Some(statuses) = check.get_mut("statuses") {
            for status in statuses
                .as_array_mut()
                .context("health check statuses must be an array")?
            {
                *status = health_integer(status, 100, 599, "HTTP status")?.into();
            }
        }
    }
    if let Some(value) = check.get_mut("request_timeout_s") {
        if let Some(s) = value.as_str() {
            let n = s
                .trim()
                .parse::<f64>()
                .context("invalid health check timeout")?;
            ensure!(n.is_finite(), "invalid health check timeout");
            *value = n.into();
        }
        ensure!(
            value.as_f64().is_some_and(f64::is_finite),
            "invalid health check timeout"
        );
    }
    Ok(Value::Object(check))
}

pub fn normalize_recipe(raw: &Value) -> Result<Value> {
    recipe(raw, false)
}

fn recipe(raw: &Value, historical: bool) -> Result<Value> {
    let argv = if let Some(s) = raw["argv"].as_str() {
        json!([s])
    } else {
        raw["argv"].clone()
    };
    ensure!(
        argv.as_array().is_some_and(|a| !a.is_empty()
            && a.iter().all(|v| v
                .as_str()
                .is_some_and(|s| !s.is_empty() && !s.contains('\0')))),
        "process argv must contain valid arguments"
    );
    let cwd = text(
        raw["cwd"].as_str().unwrap_or(""),
        "process.cwd",
        32768,
        true,
    )?;
    let restart = raw["restart"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("never");
    ensure!(
        matches!(restart, "never" | "always" | "on_failure"),
        "unsupported restart policy: {restart}"
    );
    let attempts = if raw["max_attempts"].is_null() {
        1
    } else {
        raw["max_attempts"]
            .as_i64()
            .context("invalid max_attempts")?
    };
    ensure!(
        (1..=100).contains(&attempts),
        "max_attempts must be between 1 and 100"
    );
    let delay = if raw["restart_delay_s"].is_null() {
        0.25
    } else {
        raw["restart_delay_s"]
            .as_f64()
            .context("invalid restart delay")?
    };
    ensure!(
        (0.0..=60.0).contains(&delay),
        "restart_delay_s must be between 0 and 60"
    );
    let mut environment = json!({});
    if !raw["environment"].is_null() {
        for (key, v) in raw["environment"]
            .as_object()
            .context("environment must be an object")?
        {
            let key = text(key.trim(), "environment key", 32767, true)?;
            let value = v.as_str().context("environment value must be a string")?;
            ensure!(!value.contains('\0'), "environment value contains NUL");
            if variant1_execution_hosts::child_variable(key) {
                environment[key] = value.into();
            }
        }
    }
    let check = normalize_health_check(&raw["health_check"], historical)?;
    let shell = if raw["shell"].is_null() {
        false
    } else {
        raw["shell"].as_bool().context("shell must be boolean")?
    };
    Ok(json!({"argv":argv, "cwd":cwd, "environment":environment,
        "environment_profile_id":raw["environment_profile_id"].as_str().filter(|s|!s.is_empty()),
        "shell":shell, "restart":restart, "max_attempts":attempts, "restart_delay_s":delay,
        "health_check":check}))
}
