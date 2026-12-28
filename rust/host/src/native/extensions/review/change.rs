//! The operator controls use the same one-use main-window review as the
//! settings panel. Only the server's saved selection reaches the writer.
use super::super::{
    ensure, field, idempotency_key, json, public_job, source_path, Context, Native, Result, Value,
    EXTENSION_PACKAGE_JOB, JOB, MANIFEST,
};
use super::INVALID;
use anyhow::bail;
use sha2::{Digest, Sha256};
use variant1_runtime::extensions::Extensions;

pub(super) struct Change {
    operation: String,
    input: Value,
    pub(super) item: Value,
}

pub(in crate::native::extensions) fn workspace_digest(workspace: &Value) -> Result<String> {
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(workspace)?)
    ))
}

fn identity(
    ext: &Extensions,
    chat: &str,
    op: &str,
    input: &Value,
    cancelled: &dyn Fn() -> bool,
) -> Result<Value> {
    let id = field(input, "package_id");
    let version = field(input, "version");
    let catalog = ext.review_installed()?;
    let selected = match op {
        "rescan" => ext.review_sources(cancelled)?.rescan_plan(),
        "set-enabled" => {
            let enable = input["enabled"].as_bool().context(INVALID)?;
            catalog
                .items()
                .iter()
                .find(|it| it["package_id"] == id && catalog.allows(it, enable))
                .context(INVALID)?
                .clone()
        }
        "pin" => ext.target_identity(id, version, false, cancelled)?,
        "dev-mount" => ext.source_identity(source_path(input, "path")?)?,
        "package" => match field(input, "action") {
            "install" | "update" => ext.source_identity(source_path(input, "source")?)?,
            "rollback" => ext.target_identity(id, version, true, cancelled)?,
            "promote_dev_mount" => ext.dev_mount_identity(chat, id)?,
            _ => bail!(INVALID),
        },
        _ => bail!(INVALID),
    };
    for (supplied, expected) in [
        ("package_id", "package_id"),
        ("version", "version"),
        ("digest", "package_digest"),
        ("source_digest", "package_digest"),
        ("package_digest", "package_digest"),
    ] {
        ensure!(
            input
                .get(supplied)
                .is_none_or(|v| v.is_string() && *v == selected[expected]),
            INVALID
        );
    }
    Ok(
        json!({"operation":op,"chat_id":chat,"input":input,"identity":selected,
        "catalog_revision":catalog.activation_revision()}),
    )
}

impl Change {
    pub(super) fn preview(
        host: &Native,
        chat: &str,
        op: &str,
        msg: &Value,
        request: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Self> {
        ensure!(msg["preview"] == true, INVALID);
        let mut input = msg.clone();
        let fields = input.as_object_mut().context(INVALID)?;
        for key in ["type", "chat_id", "request_id", "preview"] {
            fields.remove(key);
        }
        let allowed: &[&str] = match op {
            "package" => &[
                "action",
                "package_id",
                "version",
                "source",
                "activate",
                "digest",
                "package_digest",
                "source_digest",
                "idempotency_key",
            ],
            "dev-mount" => &[
                "path",
                "package_id",
                "version",
                "source_digest",
                "package_digest",
            ],
            "pin" => &["package_id", "version", "package_digest"],
            "set-enabled" => &["package_id", "enabled", "version", "package_digest"],
            "rescan" => &[],
            _ => bail!(INVALID),
        };
        ensure!(
            fields.keys().all(|key| allowed.contains(&key.as_str())),
            INVALID
        );
        if op == "package" {
            let action = field(&input, "action");
            ensure!(input["action"] == action, INVALID);
            let source = matches!(action, "install" | "update");
            ensure!(source == input.get("source").is_some(), INVALID);
            let enable = super::super::boolean(&input, "activate")?;
            ensure!(enable || action == "install", INVALID);
            input["activate"] = json!(enable);
            let key = idempotency_key(&input, request)?.to_owned();
            input["idempotency_key"] = json!(key);
            let owner = input["package_id"].as_str().unwrap_or(chat);
            if let Some(job) = host
                .work
                .existing_job(chat, JOB, "extension", owner, &key)?
            {
                ensure!(job["input_manifest"]["reviewed_request"] == input, INVALID);
                // This branch can only read an existing receipt. No source access,
                // scheduler submission, or authorization for a second job.
                return Ok(Self {
                    operation: op.into(),
                    input,
                    item: json!({"receipt":public_job(job)}),
                });
            }
            ensure!(
                host.work
                    .existing_job(chat, EXTENSION_PACKAGE_JOB, "extension", owner, &key)?
                    .is_none(),
                INVALID
            );
        }
        let item = identity(&host.integrations.extensions, chat, op, &input, cancelled)?;
        Ok(Self {
            operation: op.into(),
            input,
            item,
        })
    }

    pub(super) fn apply(
        &self,
        host: &Native,
        chat: &str,
        workspace: &Value,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Value> {
        let ext = &host.integrations.extensions;
        let op = self.operation.as_str();
        let input = &self.input;
        let selected = &self.item["identity"];
        let digest = field(selected, "package_digest");
        let id = field(selected, "package_id");
        ensure!(
            identity(ext, chat, op, input, cancelled)? == self.item && !cancelled(),
            INVALID
        );
        let ext = ext.at_reviewed_revision(field(&self.item, "catalog_revision"))?;
        match op {
            "set-enabled" => {
                let catalog = ext.review_installed()?;
                ensure!(
                    self.item["catalog_revision"] == catalog.activation_revision(),
                    INVALID
                );
                let enable = input["enabled"].as_bool().context(INVALID)?;
                ext.decide_installed(&catalog, selected, enable, cancelled)?;
                Ok(json!({"package_id":id,"active":enable}))
            }
            "rescan" => {
                let scan = ext.rescan_reviewed(selected, cancelled)?;
                Ok(json!({"scan":scan,"plugins":ext.plugins("",500)?}))
            }
            "pin" => ext.pin_checked(chat, id, field(input, "version"), Some(digest), cancelled),
            "dev-mount" => {
                ext.dev_mount_checked(source_path(input, "path")?, chat, Some(digest), cancelled)
            }
            "package" => {
                let mut manifest = json!({
                    "schema":MANIFEST,"action":input["action"],"package_id":field(input,"package_id"),
                    "version":field(input,"version"),"activate":input["activate"],"chat_id":chat,
                    "source":input["source"].as_str().unwrap_or_default(),"surface":"websocket","source_identity":selected,
                    "reviewed_request":input,"workspace_digest":workspace_digest(workspace)?,
                    "catalog_revision":self.item["catalog_revision"]
                });
                if input["action"] == "promote_dev_mount" {
                    manifest["source_digest"] = json!(digest);
                }
                ensure!(!cancelled(), INVALID);
                host.work.enqueue(&json!({
                    "kind":JOB,"owner_kind":"extension","owner_id":input["package_id"].as_str().unwrap_or(chat),
                    "scope":{"chat_id":chat}, "input_manifest":manifest,"max_attempts":1,
                    "idempotency_key":input["idempotency_key"]
                })).map(public_job)
            }
            _ => bail!(INVALID),
        }
    }
}
