use super::{document::Document, schedule, Rejected};
use crate::sessions::now;
use crate::workspace::{empty, store, text};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fmt::Write;
use variant1_runtime::broker::worker_runtime_id;

pub(super) fn token<const N: usize>() -> Result<String> {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!("randomness unavailable"))?;
    let mut out = String::with_capacity(2 * N);
    for b in bytes {
        write!(out, "{b:02x}")?;
    }
    Ok(out)
}

fn fingerprint(definition: &Value) -> Result<String> {
    let mut ascii = String::new();
    for c in store::canonical(definition.clone())?.encode_utf16() {
        if c <= 126 {
            ascii.push(c as u8 as char);
        } else {
            write!(ascii, "\\u{c:04x}")?;
        }
    }
    Ok(format!("{:x}", Sha256::digest(ascii)))
}

pub(super) fn route_valid(route: &Value) -> bool {
    let provider = text(&route["provider"]);
    route["model"]
        .as_str()
        .is_some_and(|s| !s.trim().is_empty())
        && route["provider"].is_string()
        && match route["mode"].as_str() {
            Some("local") => provider == "local",
            Some("cloud") => !provider.trim().is_empty() && provider != "local",
            _ => false,
        }
}

fn pinned(route: Option<&Value>) -> Result<Value> {
    let supplied = route
        .filter(|r| route_valid(r))
        .ok_or_else(|| Rejected::new("automation_model_route_unavailable"))?;
    let mut value = json!({});
    for key in [
        "mode",
        "provider",
        "model",
        "reasoning_effort",
        "reasoning_enabled",
        "reasoning_efforts",
    ] {
        if let Some(field) = supplied.get(key) {
            value[key] = field.clone();
        }
    }
    Ok(value)
}

pub(super) fn execution_snapshot(task: &Value) -> Value {
    let mut snapshot = json!({});
    for key in [
        "id",
        "name",
        "prompt",
        "trigger",
        "enabled",
        "durable_checkpoints",
        "misfire_policy",
        "model_route",
        "cancellation_epoch",
    ] {
        if let Some(value) = task.get(key) {
            snapshot[key] = value.clone();
        }
    }
    snapshot
}

pub(super) fn epoch(task: &Value) -> Result<u64> {
    match &task["cancellation_epoch"] {
        Value::Null => Ok(0),
        raw => raw.as_u64().context("invalid cancellation epoch"),
    }
}

fn validate(tr: &Value) -> Result<()> {
    schedule::describe(tr).map_err(|e| Rejected(e.to_string()))?;
    Ok(())
}

fn choose(value: &Value, fallback: Value) -> Value {
    if empty(value) {
        fallback
    } else {
        value.clone()
    }
}

fn valid_token(secret: &str) -> bool {
    (16..=512).contains(&secret.len())
        && secret
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b'~'))
}

pub(super) fn webhook_text_editable(task: &Value) -> bool {
    task["trigger"]["type"] == "webhook"
        && task["trigger"]["token"].as_str().is_some_and(valid_token)
        && task["enabled"].is_boolean()
        && task["name"].is_string()
        && task["prompt"].is_string()
        && empty(&task["scheduled_claim"])
        && empty(&task["trigger_claims"])
}

// Validate under the same document lock as the write. Omission preserves
// an existing URL. An explicit empty token requests a newly generated URL.
fn webhook_token(tasks: &Document, trigger: &mut Value, previous: Option<&Value>) -> Result<()> {
    if trigger["type"] != "webhook" {
        return Ok(());
    }
    let prior = previous
        .filter(|task| task["trigger"]["type"] == "webhook")
        .and_then(|task| task["trigger"]["token"].as_str())
        .filter(|s| !s.is_empty());
    let secret = match trigger.get("token") {
        None if prior.is_some() => prior.unwrap_or_default().to_owned(),
        None => token::<16>()?,
        Some(Value::String(s)) if s.is_empty() => token::<16>()?,
        Some(Value::String(s)) => s.clone(),
        _ => return Err(Rejected::new("invalid_webhook_token").into()),
    };
    ensure!(valid_token(&secret), Rejected::new("invalid_webhook_token"));
    ensure!(
        !tasks.rows().iter().any(|other| {
            previous.is_none_or(|task| task["id"] != other["id"])
                && other["trigger"]["type"] == "webhook"
                && other["trigger"]["token"] == secret
        }),
        Rejected::new("duplicate_webhook_token")
    );
    trigger["token"] = secret.into();
    Ok(())
}

pub(super) fn add(tasks: &mut Document, msg: &Value, route: Option<&Value>) -> Result<Value> {
    let create = msg
        .get("create_request_id")
        .map_or(Some(""), Value::as_str)
        .filter(|id| id.chars().count() <= 128)
        .ok_or_else(|| Rejected::new("invalid_create_request_id"))?;
    let trigger = choose(&msg["trigger"], json!({}));
    validate(&trigger)?;
    let mut task = json!({
        "name":choose(&msg["name"],json!("(unnamed)")),
        "prompt":choose(&msg["prompt"],json!("")),
        "trigger":trigger,
        "enabled":msg.get("enabled").is_none_or(|v| !empty(v)),
        "misfire_policy": if msg["misfire_policy"] == "skip" { "skip" } else { "latest" },
    });
    let mut receipt = json!({});
    if !create.is_empty() {
        let hash = fingerprint(&task)?;
        if let Some(prior) = tasks
            .rows()
            .iter()
            .find(|row| row["create_request_id"] == create)
        {
            ensure!(
                prior["create_fingerprint"] == hash,
                Rejected::new("automation_create_conflict")
            );
            return Ok(json!({"id":prior["id"],"create_request_id":create}));
        }
        task["create_request_id"] = json!(create);
        task["create_fingerprint"] = hash.into();
    }
    webhook_token(tasks, &mut task["trigger"], None)?;
    let id = token::<6>()?;
    ensure!(tasks.find(&id).is_none(), "automation identity collision");
    if !create.is_empty() {
        receipt = json!({"id":id, "create_request_id":create});
    }
    task["id"] = id.into();
    task["durable_checkpoints"] = true.into();
    task["last_run"] = 0.into();
    task["schedule_started_at"] = now()?.into();
    task["model_route"] = pinned(route)?;
    task["cancellation_epoch"] = 0.into();
    tasks.rows_mut().push(task);
    tasks.save()?;
    Ok(receipt)
}

pub(super) fn discard(task: &mut Value) -> bool {
    let Some(row) = task.as_object_mut() else {
        return false;
    };
    let mut changed = false;
    for (key, field) in [
        ("trigger_claims", "last_trigger_status"),
        ("scheduled_claim", "last_schedule_status"),
    ] {
        if row.get(key).is_some_and(|v| !empty(v)) {
            row.remove(key);
            row.insert(field.into(), "cancelled_disabled".into());
            changed = true;
        }
    }
    changed
}

pub(super) fn update(
    tasks: &mut Document,
    pos: usize,
    msg: &Value,
    route: Option<&Value>,
) -> Result<()> {
    if let Some(mut trigger) = msg.get("trigger").cloned() {
        validate(&trigger)?;
        webhook_token(tasks, &mut trigger, Some(&tasks.rows()[pos]))?;
        let task = &mut tasks.rows_mut()[pos];
        if task["trigger"] != trigger {
            task["schedule_started_at"] = now()?.into();
            task["trigger"] = trigger;
        }
    }
    let task = &mut tasks.rows_mut()[pos];
    for key in ["name", "prompt"] {
        if let Some(value) = msg.get(key) {
            task[key] = value.clone();
        }
    }
    if let Some(value) = msg.get("enabled") {
        if empty(value) {
            task["cancellation_epoch"] = epoch(task)?
                .checked_add(1)
                .context("cancellation epoch overflow")?
                .into();
        }
        task["enabled"] = (!empty(value)).into();
    }
    if let Some(policy) = msg.get("misfire_policy") {
        task["misfire_policy"] = schedule::policy(policy).into();
    }
    if msg.get("model_route").is_some() {
        task["model_route"] = pinned(route)?;
    }
    if empty(&task["enabled"]) {
        discard(task);
    }
    Ok(())
}

pub(super) fn listing(tasks: &Document, revisions: bool) -> Result<Value> {
    let items = tasks.rows().iter().map(|task| {
        let tr = choose(&task["trigger"], json!({}));
        let enabled = !empty(&task["enabled"]);
        let (label, error) = match schedule::describe(&tr) {
            Ok(label) => (label, String::new()),
            Err(err) => (err.to_string(), err.to_string()),
        };
        let mut row = json!({
            "id":task["id"], "name":task.get("name").cloned().unwrap_or_else(||json!("(unnamed)")),
            "enabled":enabled, "prompt":task.get("prompt").cloned().unwrap_or_else(||json!("")),
            "trigger":tr,"schedule":label,"schedule_error":error, "schedule_runnable":enabled && error.is_empty(),
            "last_run":task.get("last_run").cloned().unwrap_or_else(||json!(0)),
            "durable_checkpoints":task["durable_checkpoints"] != false,
            "model_route":choose(&task["model_route"],json!({})),
            "misfire_policy":schedule::policy(&task["misfire_policy"]),
            "trigger_claims":task["trigger_claims"].as_array().map_or(0,Vec::len),
            "scheduled_claim":task["scheduled_claim"],
            "webhook_token":if tr["type"]=="webhook" { text(&tr["token"]) } else {String::new()},
            "runtime":{
                "schema":"variant1.automation-runtime.v1","runtime_id":worker_runtime_id("automation",&text(&task["id"])).unwrap_or_default(),
                "assignment_state":"unassigned","lifecycle_state":"","action_surface":"","trust_profile":"",
                "graph_revision":"","catalog_release_id":"","busy":false,"mutation_enabled":false,
                "kernel":{"state":"absent","generation":0,"pid":null},"warning":"","error":""
            }
        });
        if !empty(&task["create_request_id"]) {
            row["create_request_id"] = task["create_request_id"].clone();
        }
        if revisions {
            row["definition_revision"] = super::guard::revision(task)?.into();
            if webhook_text_editable(task) {
                row["webhook_text_editable"] = true.into();
            }
        }
        Ok(row)
    }).collect::<Result<Vec<_>>>()?;
    Ok(json!({"type":"automations","items":items}))
}
