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
        let mut stmt = db.prepare_cached(&format!(
            "SELECT * FROM {} WHERE {}=?",
            self.table(),
            self.key()
        ))?;
        let mut rows = stmt.query([id])?;
        rows.next()?.map(|r| self.record(r)).transpose()
    }

    pub(super) fn get(self, db: &Connection, id: &str) -> Result<Value> {
        self.find(db, id)?.with_context(|| self.missing(id))
    }

    pub(super) fn record(self, row: &Row<'_>) -> Result<Value> {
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
                result["recipe"] = normalize_recipe(&object(row, "recipe_json")?)?;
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

pub fn normalize_recipe(raw: &Value) -> Result<Value> {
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
            environment[key] = value.into();
        }
    }
    let check = if raw["health_check"].is_null() {
        json!({})
    } else {
        raw["health_check"].clone()
    };
    ensure!(check.is_object(), "health_check must be an object");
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
