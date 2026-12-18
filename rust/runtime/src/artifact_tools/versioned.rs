mod descriptors;
mod records;
mod service;
mod source;
mod storage;

use super::{ArtifactTools, ArtifactWork};
use crate::artifacts::canonical;
use crate::execution_store::normalize_scope;
use anyhow::{bail, ensure, Context, Result};
use descriptors::METHODS;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub(super) use descriptors::ROOT;
pub use storage::apply;
pub(super) use storage::store_publication;

const SPEC_MEDIA: &str = "application/vnd.variant1.artifact-spec+json";

fn compact(scope: &Value) -> Value {
    let mut result = scope.clone();
    if let Some(fields) = result.as_object_mut() {
        fields.retain(|_, item| !item.is_null() && item != "" && item != 0);
    }
    result
}

fn scope_id(scope: &Value, id: &str) -> String {
    for (key, prefix) in [
        ("chat_id", ""),
        ("workspace_id", "workspace:"),
        ("goal_id", "goal:"),
    ] {
        if let Some(value) = scope[key].as_str().filter(|s| !s.is_empty()) {
            return format!("{prefix}{value}");
        }
    }
    format!("artifact:{id}")
}

fn digest(value: &Value) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(canonical(value.clone())?)))
}

fn scope_key(scope: &Value) -> Result<String> {
    Ok(format!("work-scope:{}", digest(&compact(scope))?))
}

fn random_id(prefix: &str) -> Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes)
        .map_err(|e| anyhow::anyhow!("artifact entropy unavailable: {e}"))?;
    Ok(format!("{prefix}_{:032x}", u128::from_be_bytes(bytes)))
}

fn fresh_id(scope: &Value, key: &str) -> Result<String> {
    if key.is_empty() {
        return random_id("artifact");
    }
    let hex = digest(&json!({"scope":compact(scope),"key":key}))?;
    Ok(format!("artifact_{}", &hex[..32]))
}

fn handle(tools: &ArtifactTools, record: &Value) -> Value {
    let mut methods = METHODS.clone();
    if tools.jobs.is_some() {
        methods["items"]
            .as_array_mut()
            .unwrap()
            .push(super::publication::method());
    }
    json!({"$variant1_handle":{
        "service":"artifacts","kind":"artifact","id":record["artifact_id"],"generation":1,
        "revision":record["version"],"_dispatch":tools.dispatch,"methods":methods,
        "metadata":{"title":record["title"],"kind":record["kind"],"current_revision":record["current_revision"],
                    "tombstoned":!record["tombstoned_at"].is_null(),"cell_origin":tools.origin}
    }})
}

fn pack(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(pack),
        Value::Object(items) => {
            items.values_mut().for_each(pack);
            if items.len() == 1
                && (items.contains_key("$variant1_bytes")
                    || items.contains_key("$variant1_literal"))
            {
                *value = json!({"$variant1_literal":value.take()});
            }
        }
        _ => (),
    }
}

fn validate(method: &str, args: &Value) -> Result<()> {
    let publish;
    let spec = if method == "publish" {
        publish = super::publication::method();
        &publish
    } else {
        METHODS["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["name"] == method)
            .context("unsupported artifacts.artifact method")?
    };
    let params = spec["params"].as_array().unwrap();
    for name in args
        .as_object()
        .context("expected artifact method arguments")?
        .keys()
    {
        ensure!(
            params.iter().any(|p| p["name"] == *name),
            "artifacts.artifact.{method} does not accept {name}"
        );
    }
    for param in params {
        let name = param["name"].as_str().unwrap();
        let required = param["required"] == true;
        let Some(arg) = args.get(name) else {
            ensure!(!required, "artifacts.artifact.{method} requires {name}");
            continue;
        };
        let valid = match param["type"].as_str() {
            Some("array") => arg.is_array(),
            Some("object") => arg.as_object().is_some_and(|v| !required || !v.is_empty()),
            Some("boolean") => arg.is_boolean(),
            Some("integer") => arg.as_i64().is_some_and(|n| match name {
                "limit" => (1..=200).contains(&n),
                "expected_alias_version" => n >= 0,
                "priority" => true,
                _ => n >= 1,
            }),
            Some("string") => arg
                .as_str()
                .is_some_and(|s| !s.contains('\0') && (!required || !s.trim().is_empty())),
            _ => false,
        };
        ensure!(valid, "invalid {name} for artifacts.artifact.{method}");
    }
    Ok(())
}

pub(super) struct Work {
    scope: Value,
    apply: ArtifactWork,
}

impl Work {
    pub fn new(scope: &Value, chat: &str, apply: ArtifactWork) -> Result<Self> {
        let mut scope = normalize_scope(scope)?;
        ensure!(
            scope["chat_id"] == "" || scope["chat_id"] == chat,
            "artifact chat scope mismatch"
        );
        scope["chat_id"] = chat.into();
        Ok(Self { scope, apply })
    }

    fn request(
        &self,
        tools: &ArtifactTools,
        action: &str,
        id: &str,
        version: Option<i64>,
        args: &Value,
    ) -> Value {
        let origin = &tools.origin;
        let correlation = origin["nested_call_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| origin["outer_tool_call_id"].as_str())
            .unwrap_or_default();
        json!({"schema":"variant1.artifact-work.v1","scope":self.scope,"action":action,
            "artifact_id":id,"expected_version":version,"args":args,"correlation_id":correlation})
    }

    pub fn invoke(
        &self,
        tools: &ArtifactTools,
        action: &str,
        args: &Value,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Value> {
        let id = match action {
            "create" => fresh_id(
                &self.scope,
                args["idempotency_key"].as_str().unwrap_or_default(),
            )?,
            "get" => args["artifact_id"]
                .as_str()
                .context("missing artifact id")?
                .to_owned(),
            "list" => String::new(),
            _ => bail!("unknown artifact operation"),
        };
        let mut request = self.request(tools, action, &id, None, args);
        if action == "create" {
            request["source"] = source::prepare(
                tools,
                &id,
                &compact(&self.scope),
                &mut request["args"],
                check,
            )?;
        }
        check()?;
        let result = (self.apply)(&request)?;
        Ok(if action == "list" {
            result
                .as_array()
                .context("invalid artifact list")?
                .iter()
                .map(|row| handle(tools, row))
                .collect()
        } else {
            handle(tools, &result)
        })
    }

    pub fn dispatch(
        &self,
        tools: &ArtifactTools,
        identity: &Value,
        method: &str,
        args: &Value,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Value> {
        check()?;
        validate(method, args)?;
        let id = identity["id"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .context("missing artifact id")?;
        let version = identity["revision"]
            .as_i64()
            .filter(|n| *n > 0)
            .context("invalid artifact revision")?;
        let mut request = self.request(tools, method, id, Some(version), args);
        if method == "publish" {
            let enqueue = tools
                .jobs
                .as_ref()
                .context("publication scheduler unavailable")?;
            request["action"] = "inspect".into();
            let snapshot = (self.apply)(&request)?;
            check()?;
            return super::publication::submit(tools, &snapshot, args, enqueue);
        }
        if method == "revise" {
            let live = (self.apply)(&self.request(tools, "live", id, Some(version), &json!({})))?;
            request["source"] =
                source::prepare(tools, id, &live["scope"], &mut request["args"], check)?;
        }
        if method == "export" {
            request["action"] = "inspect".into();
            let snapshot = (self.apply)(&request)?;
            let mut format = args["format"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .trim_start_matches('.')
                .to_ascii_lowercase();
            if format == "markdown" {
                format = "md".into();
            }
            let render = snapshot["renders"]
                .as_array()
                .context("invalid artifact snapshot")?
                .iter()
                .rev()
                .find(|r| format.is_empty() || r["format"] == format)
                .context("artifact has no matching rendered output")?;
            let reference = render["output_ref"]
                .as_str()
                .context("render output unavailable")?;
            let path = tools.destination(
                args["destination"]
                    .as_str()
                    .context("missing export destination")?,
            )?;
            let live = self.request(tools, "live", id, Some(version), &json!({}));
            let guard = || {
                check()?;
                (self.apply)(&live)?;
                check()
            };
            guard()?;
            let scope = scope_id(&snapshot["artifact"]["scope"], id);
            let saved = tools.store.export_checked(
                reference,
                &scope,
                &path,
                args["overwrite"] == true,
                check,
                &guard,
            )?;
            let mut result = serde_json::to_value(saved)?;
            result["artifact_id"] = id.into();
            result["revision"] = snapshot["revision"]["revision"].clone();
            result["render_id"] = render["render_id"].clone();
            return Ok(result);
        }
        check()?;
        let mut result = (self.apply)(&request)?;
        if matches!(method, "refresh" | "revise") {
            return Ok(handle(tools, &result));
        }
        pack(&mut result);
        Ok(result)
    }
}
