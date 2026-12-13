use super::{Extensions, MAX_MESSAGE};
use crate::artifacts::files::Directory;
use crate::extensions::{catalog, manifest::Manifest, sha, source::Snapshot, store::stable};
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::time::Duration;
use variant1_kernel_supervisor::bridge::parse_payload;

pub(super) fn required<'a>(object: &'a Value, key: &str) -> Result<&'a str> {
    object[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .with_context(|| format!("missing plugin {key}"))
}

fn matches(value: &Value, kind: &str) -> bool {
    match kind {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        "number" => value.is_number(),
        "integer" => value
            .as_number()
            .is_some_and(|num| !num.as_str().contains(['.', 'e', 'E'])),
        _ => true,
    }
}

fn validate(value: &Value, schema: &Value, path: &str) -> Result<()> {
    match &schema["type"] {
        Value::Array(kinds) => ensure!(
            kinds
                .iter()
                .any(|item| item.as_str().is_some_and(|s| matches(value, s))),
            "{path} does not match any admitted JSON type"
        ),
        Value::String(kind) => ensure!(matches(value, kind), "{path} must be {kind}"),
        _ => {}
    }
    if let Some(options) = schema.get("enum") {
        ensure!(
            options.as_array().is_some_and(|v| v.contains(value)),
            "{path} is not an admitted enum value"
        );
    }
    match value {
        Value::Object(object) => {
            for field in schema["required"].as_array().into_iter().flatten() {
                let key = field.as_str().context("invalid required property")?;
                ensure!(object.contains_key(key), "{path} is missing: {key}");
            }
            for (key, child) in object {
                if let Some(spec) = schema["properties"].get(key) {
                    validate(child, spec, &format!("{path}.{key}"))?;
                } else if schema["additionalProperties"] == false {
                    bail!("{path} has unknown keys: {key}");
                }
            }
        }
        Value::Array(items) if schema["items"].is_object() => {
            for (index, child) in items.iter().enumerate() {
                validate(child, &schema["items"], &format!("{path}[{index}]"))?;
            }
        }
        Value::String(text) => {
            let len = text.chars().count() as u64;
            ensure!(
                schema["minLength"].as_u64().is_none_or(|min| len >= min),
                "{path} is shorter than minLength"
            );
            ensure!(
                schema["maxLength"].as_u64().is_none_or(|max| len <= max),
                "{path} exceeds maxLength"
            );
        }
        Value::Number(number) => {
            for key in ["minimum", "maximum"] {
                let Some(bound) = schema.get(key) else {
                    continue;
                };
                let ordering = if let (Some(lhs), Some(rhs)) = (
                    number.as_i128(),
                    bound.as_number().and_then(|num| num.as_i128()),
                ) {
                    lhs.cmp(&rhs)
                } else {
                    let lhs = number.as_f64().context("number out of range")?;
                    let rhs = bound.as_f64().context("invalid schema bound")?;
                    lhs.partial_cmp(&rhs)
                        .context("invalid numeric comparison")?
                };
                ensure!(
                    if key == "minimum" {
                        !ordering.is_lt()
                    } else {
                        !ordering.is_gt()
                    },
                    "{path} violates {key}"
                );
            }
        }
        _ => {}
    }
    Ok(())
}

pub(super) struct Grant {
    chat: String,
    package: String,
    digest: String,
    kind: String,
    contribution: String,
    descriptor: String,
}

impl Grant {
    pub fn current(&self, db: &Connection) -> Result<bool> {
        let descriptor: Option<String> = db.query_row(
            "SELECT c.descriptor_json FROM extension_package_v2 p
             JOIN extension_contribution_v2 c USING(package_digest)
             WHERE p.package_id=?1 AND p.package_digest=?2 AND p.status='ready'
               AND c.kind=?3 AND c.contribution_id=?4 AND c.descriptor_digest=?5
               AND NOT EXISTS(SELECT 1 FROM extension_retired_chat_v2 WHERE chat_id=?6)
               AND NOT EXISTS(SELECT 1 FROM extension_dev_mount_v2 WHERE chat_id=?6 AND package_id=?1)
               AND p.package_digest=COALESCE(
                   (SELECT package_digest FROM extension_pin_v2 WHERE ?6<>'' AND chat_id=?6 AND package_id=?1),
                   (SELECT package_digest FROM extension_activation_v2 WHERE package_id=?1))",
            params![self.package,self.digest,self.kind,self.contribution,self.descriptor,self.chat],
            |row| row.get(0)
        ).optional()?;
        let Some(raw) = descriptor else {
            return Ok(false);
        };
        Ok(crate::extensions::digest(&serde_json::from_str(&raw)?)? == self.descriptor)
    }

    pub fn check_source(&self, ext: &Extensions, cancelled: &dyn Fn() -> bool) -> Result<bool> {
        let root = catalog::source(&ext.root, &self.digest)?;
        Ok(Snapshot::read(&root, cancelled)?.digest == self.digest
            && self.current(&catalog::connect(&ext.root, false)?)?)
    }
}

pub(super) struct Invocation {
    pub id: String,
    pub digest: String,
    pub contribution: String,
    pub kind: String,
    descriptor: String,
    pub handler: String,
    pub effect: String,
    pub arguments: Value,
    pub context: Value,
    pub request_id: String,
    pub key: String,
    pub deadline: Duration,
    pub config: Value,
}

impl Invocation {
    pub fn grant(&self) -> Grant {
        Grant {
            chat: self.context["chat_id"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            package: self.id.clone(),
            digest: self.digest.clone(),
            kind: self.kind.clone(),
            contribution: self.contribution.clone(),
            descriptor: self.descriptor.clone(),
        }
    }

    pub(super) fn resolve(
        ext: &Extensions,
        chat: &str,
        args: &Value,
        mut context: Value,
        kind: &str,
    ) -> Result<Self> {
        let id = required(args, "package_id")?;
        let contribution = required(args, "contribution_id")?;
        let arguments = args.get("arguments").cloned().unwrap_or_else(|| json!({}));
        ensure!(
            arguments.is_object() && context.is_object(),
            "plugin arguments and context must be objects"
        );
        if !chat.is_empty() || kind != "messaging_adapters" {
            catalog::validate_chat(chat)?;
        }
        ensure!(
            context.get("chat_id").is_none_or(|v| v == chat)
                && context
                    .get("work_scope")
                    .is_none_or(|v| v["chat_id"] == chat)
                && (context["surface"] != "websocket" || context["work_scope"]["chat_id"] == chat),
            "plugin operation chat mismatch"
        );
        if !chat.is_empty() {
            context["chat_id"] = chat.into();
        }
        ensure!(
            stable(&arguments)?.len() <= MAX_MESSAGE && stable(&context)?.len() <= MAX_MESSAGE,
            "plugin input exceeds 4 MiB"
        );
        let row = ext
            .list_contributions(id, chat)?
            .into_iter()
            .find(|item| item["id"] == contribution && item["kind"] == kind)
            .context("unknown executable contribution")?;
        let digest = required(&row, "package_digest")?;
        ensure!(
            !digest.starts_with("dev:"),
            "development mounts are not executable"
        );
        ensure!(
            args.get("package_digest")
                .is_none_or(|requested| requested == digest),
            "plugin package grant expired"
        );
        let source = catalog::source(&ext.root, digest)?;
        let snapshot = Snapshot::read(&source, &|| false)?;
        ensure!(
            snapshot.digest == digest,
            "immutable extension package digest changed on disk"
        );
        let manifest = Manifest::read(&source, &snapshot)?;
        ensure!(
            manifest.id == id
                && manifest
                    .contributions
                    .iter()
                    .any(|entry| entry["kind"] == kind
                        && entry["id"] == contribution
                        && entry["descriptor_digest"] == row["descriptor_digest"]),
            "worker handler is absent from immutable manifest"
        );
        let descriptor = &row["descriptor"];
        let handler = required(descriptor, "handler")?;
        let effect = descriptor["effect_class"].as_str().unwrap_or("read");
        ensure!(
            matches!(effect, "pure" | "read" | "write" | "external_effect"),
            "invalid plugin effect"
        );
        if let Some(relative) = descriptor["input_schema"]
            .as_str()
            .filter(|s| !s.is_empty())
        {
            let raw = snapshot.bytes(&source, relative)?;
            ensure!(
                descriptor["input_schema_sha256"] == sha(&raw),
                "immutable input schema digest changed"
            );
            validate(&arguments, &parse_payload(&raw)?, "arguments")?;
        }
        let allowed = manifest
            .contributions
            .iter()
            .filter(|item| item["kind"] == kind)
            .filter_map(|item| item["descriptor"]["handler"].as_str())
            .collect::<Vec<_>>();
        let env = source.parent().unwrap().join("environment");
        let python = source.join("python");
        for folder in [&env, &python] {
            if folder.try_exists()? {
                Directory::open(folder, false)?;
            }
        }
        let config = json!({"schema":"variant1.extension-worker-launch.v1","package_id":id,"package_digest":digest,
            "source":source,"import_paths":[env,python,source],"entry_module":manifest.raw["entrypoints"]["python"]["module"],
            "allowed_handlers":allowed,"maximum_concurrency":4});
        ensure!(
            stable(&config)?.len() <= MAX_MESSAGE,
            "worker configuration exceeds 4 MiB"
        );
        let timeout = args["deadline_ms"]
            .as_u64()
            .filter(|t| *t > 0)
            .unwrap_or(30_000)
            .clamp(100, 300_000);
        Ok(Self {
            id: id.to_owned(),
            digest: digest.to_owned(),
            contribution: contribution.to_owned(),
            kind: kind.to_owned(),
            descriptor: required(&row, "descriptor_digest")?.to_owned(),
            handler: handler.to_owned(),
            effect: effect.to_owned(),
            arguments,
            context,
            request_id: args["request_id"].as_str().unwrap_or_default().to_owned(),
            key: args["idempotency_key"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            deadline: Duration::from_millis(timeout),
            config,
        })
    }
    pub fn safe(&self) -> bool {
        matches!(self.effect.as_str(), "pure" | "read")
    }
}
