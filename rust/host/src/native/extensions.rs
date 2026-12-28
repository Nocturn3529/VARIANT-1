use super::{field, send, Native, Peer};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{path::Path, sync::Arc};
use tokio::task::spawn_blocking;
use variant1_host::workspace::{
    public_job, JobContext, JobOutcome, EXTENSION_PACKAGE_JOB, NATIVE_EXTENSION_PACKAGE_JOB as JOB,
};
use variant1_runtime::execution_store::normalize_scope;
use variant1_runtime::extensions::Extensions;

mod review;
pub(super) use review::PluginReview;

const MANIFEST: &str = "variant1.extension-package-request.v2";

fn boolean(msg: &Value, key: &str) -> Result<bool> {
    msg.get(key)
        .map_or(Some(true), Value::as_bool)
        .context("a boolean control value is required")
}

fn source_path<'a>(value: &'a Value, key: &str) -> Result<&'a Path> {
    let path = Path::new(value[key].as_str().unwrap_or_default());
    ensure!(path.is_absolute(), "an absolute source path is required");
    Ok(path)
}

fn idempotency_key<'a>(msg: &'a Value, request: &'a str) -> Result<&'a str> {
    let key = msg
        .get("idempotency_key")
        .map_or(Some(""), Value::as_str)
        .context("invalid idempotency key")?
        .trim();
    ensure!(
        key.chars().count() <= 512 && !key.contains('\0'),
        "invalid idempotency key"
    );
    Ok(if key.is_empty() { request } else { key })
}

fn validate_job(job: &Value) -> Result<()> {
    let input = &job["input_manifest"];
    let chat = field(input, "chat_id");
    let id = field(input, "package_id");
    ensure!(
        job["kind"] == JOB
            && job["attempt"] == 1
            && job["max_attempts"] == 1
            && job["progress"].as_object().is_some_and(|m| m.is_empty())
            && !field(job, "idempotency_key").is_empty()
            && input["schema"] == MANIFEST
            && input["surface"] == "websocket"
            && input["reviewed_request"].is_object()
            && input["source_identity"]["package_digest"].is_string()
            && !chat.is_empty()
            && job["scope"] == normalize_scope(&json!({"chat_id":chat}))?
            && job["owner"]["kind"] == "extension"
            && job["owner"]["id"] == if id.is_empty() { chat } else { id },
        "invalid or previously dispatched extension task"
    );
    match field(input, "action") {
        "install" | "update" => {
            let identity = &input["source_identity"];
            let version = field(input, "version");
            ensure!(
                input["activate"].is_boolean()
                    && !field(identity, "package_digest").is_empty()
                    && (id.is_empty() || identity["package_id"] == id)
                    && (version.is_empty() || identity["version"] == version),
                "invalid extension identity"
            );
        }
        "rollback" => ensure!(!id.is_empty(), "missing rollback package"),
        "promote_dev_mount" => ensure!(
            !id.is_empty() && !field(input, "source_digest").is_empty(),
            "missing promotion identity"
        ),
        _ => bail!("unsupported package action"),
    }
    Ok(())
}

fn execute(ext: &Extensions, ctx: &JobContext) -> Result<Value> {
    let input = &ctx.job()["input_manifest"];
    let cancelled = || ctx.cancellation_requested();
    let ext = ext.at_reviewed_revision(field(input, "catalog_revision"))?;
    match field(input, "action") {
        action @ ("install" | "update") => ext.install_checked(
            source_path(input, "source")?,
            action == "update" || input["activate"] == true,
            &cancelled,
            Some(field(&input["source_identity"], "package_digest")),
            action == "update",
        ),
        "rollback" => ext.rollback_checked(
            field(input, "package_id"),
            field(input, "version"),
            Some(field(&input["source_identity"], "package_digest")),
            &cancelled,
        ),
        "promote_dev_mount" => ext.promote_dev_mount_checked(
            field(input, "chat_id"),
            field(input, "package_id"),
            field(input, "source_digest"),
            &cancelled,
        ),
        _ => bail!("unsupported package action"),
    }
}

fn rejection(error: &anyhow::Error) -> (&'static str, String) {
    match variant1_runtime::connectors::error_code(error) {
        "stale_mcp_handle" => {
            return (
                "stale_mcp_handle",
                "The MCP capability changed. Refresh its catalog.".into(),
            )
        }
        "unknown_effect" => {
            return (
                "unknown_effect",
                "The operation could not be confirmed. Check the result before retrying.".into(),
            )
        }
        "cancelled" => return ("cancelled", "The operation was cancelled.".into()),
        _ => (),
    }
    let public = error.to_string();
    match public.as_str() {
        "unsupported operation" => (
            "unsupported_operation",
            "This extension operation is unavailable on the native host.".into(),
        ),
        "review required" => (
            "ReviewRequired",
            "Review plugins again in the main window before changing them.".into(),
        ),
        "scope" => (
            "PermissionError",
            "An attached, authorized chat is required.".into(),
        ),
        "request_id is required"
        | "a valid package_id is required"
        | "a boolean control value is required"
        | "invalid idempotency key"
        | "unsupported package action"
        | "an absolute source path is required"
        | "extension source does not match the requested package"
        | "target_request_id or operation_id is required"
        | "unknown plugin operation"
        | "work job idempotency conflict"
        | "invalid plugin deadline" => ("ValueError", public),
        "unknown extension package" | "unknown skill contribution" => ("LookupError", public),
        "plugin package grant expired"
        | "extension source changed during staging"
        | "developer mount changed; validate and mount it again" => {
            ("ExtensionPackageError", public)
        }
        _ => (
            "RuntimeError",
            "The extension request could not be completed.".into(),
        ),
    }
}

fn native_job(job: &Value) -> bool {
    let input = &job["input_manifest"];
    input["surface"] == "websocket"
        && input["schema"] == MANIFEST
        && input["reviewed_request"].is_object()
        && job["owner"]["kind"] == "extension"
        && job["attempt"] == 0
        && job["lease"]["continuation"] == false
}

impl Native {
    pub(super) fn register_extension_jobs(self: &Arc<Self>) -> Result<()> {
        let host = Arc::downgrade(self);
        self.work
            .register_job_handler_if(JOB, 1, Some(Arc::new(native_job)), move |ctx| {
                let host = host.clone();
                async move {
                    match host.upgrade() {
                        Some(native) => native.extension_job(ctx).await,
                        None => JobOutcome::Cancelled,
                    }
                }
            })
    }

    async fn extension_job(self: Arc<Self>, ctx: JobContext) -> JobOutcome {
        let input = &ctx.job()["input_manifest"];
        let chat = field(input, "chat_id").to_owned();
        let action = field(input, "action").to_owned();
        if validate_job(ctx.job()).is_err()
            || !self
                .workspace(&chat)
                .await
                .and_then(|(_, workspace)| review::workspace_digest(&workspace))
                .is_ok_and(|digest| input["workspace_digest"] == digest)
        {
            return JobOutcome::Failed(
                "Invalid, expired or previously dispatched extension task.".into(),
            );
        }
        let progress = json!({"phase":action,"message":format!("Extension {action} in progress")});
        if *self.stopping.borrow() || ctx.progress(&progress).await.is_err() {
            return JobOutcome::Cancelled;
        }
        spawn_blocking(move || self.apply_package(ctx, chat, action))
            .await
            .unwrap_or_else(|_| {
                JobOutcome::UnknownEffect("Extension worker exited unexpectedly.".into())
            })
    }

    fn apply_package(&self, ctx: JobContext, chat: String, action: String) -> JobOutcome {
        if ctx.cancellation_requested() || *self.stopping.borrow() {
            return JobOutcome::Cancelled;
        }
        let Ok(artifacts) = self.kernels.artifacts() else {
            return JobOutcome::Failed("Extension receipt storage is unavailable.".into());
        };
        let result = match execute(&self.integrations.extensions, &ctx) {
            Ok(result) => result,
            Err(_) if ctx.cancellation_requested() => return JobOutcome::Cancelled,
            Err(_) => return JobOutcome::Failed("Extension package operation failed.".into()),
        };
        let artifact = json!({"schema":"variant1.extension-package-result.v2","action":action,"result":result});
        let Ok(reference) = artifacts.put_json(&artifact, "extension_package_result", &chat) else {
            return JobOutcome::UnknownEffect(
                "The extension operation completed but its receipt could not be saved.".into(),
            );
        };
        if ctx.cancellation_requested() {
            return JobOutcome::UnknownEffect(
                "Cancellation arrived after the extension changed.".into(),
            );
        }
        JobOutcome::Succeeded(json!({"result_ref":reference,
            "progress":{"phase":"complete","current":1,"total":1,"message":format!("Extension {action} completed")}}))
    }

    pub(super) async fn extensions(self: &Arc<Self>, peer: &mut Peer, msg: &Value) -> Result<()> {
        let kind = field(msg, "type");
        let operation = if let Some(mcp) = kind.strip_prefix("mcp-v2:") {
            format!("mcp.{mcp}")
        } else {
            kind.strip_prefix("extension-v2:")
                .unwrap_or_default()
                .to_owned()
        };
        if matches!(
            operation.as_str(),
            "review"
                | "confirm"
                | "sources"
                | "install-reviewed"
                | "review-queued"
                | "cancel-queued"
        ) {
            return self.plugin_review(peer, msg, &operation).await;
        }
        let request = field(msg, "request_id")
            .chars()
            .take(512)
            .collect::<String>();
        let result = self
            .extension_command(peer, msg, &operation, &request)
            .await;
        let mut reply = json!({"schema":"variant1.extension-command.v2","request_id":request,"operation":operation});
        match result {
            Ok(value) => {
                reply["type"] = "extension-v2:accepted".into();
                reply["result"] = value;
            }
            Err(error) => {
                let (reason, public) = rejection(&error);
                reply["type"] = "extension-v2:rejected".into();
                reply["reason_code"] = reason.into();
                reply["error"] = public.into();
            }
        }
        let chat = field(msg, "chat_id");
        if !chat.is_empty() {
            reply["chat_id"] = chat.into();
        }
        send(&peer.out, reply).await
    }

    async fn extension_command(
        self: &Arc<Self>,
        peer: &mut Peer,
        msg: &Value,
        op: &str,
        request: &str,
    ) -> Result<Value> {
        if op.starts_with("mcp.") {
            return self.mcp_control(peer, msg, request).await;
        }
        let readonly = match op {
            "list" | "get" | "resource" | "operation" | "status" => true,
            "rescan" | "set-enabled" | "package" | "pin" | "dev-mount" | "invoke" | "cancel" => {
                false
            }
            _ => bail!("unsupported operation"),
        };
        let chat = peer.viewed.as_str();
        ensure!(
            !chat.is_empty()
                && !*self.stopping.borrow()
                && (!self.trial || readonly)
                && (peer.pinned.is_none()
                    || (readonly && op != "status" && peer.pinned.as_deref() == Some(chat)))
                && ["chat_id", "session_id"]
                    .iter()
                    .all(|key| msg.get(key).is_none_or(|v| v
                        .as_str()
                        .is_some_and(|s| s.trim().is_empty() || s.trim() == chat)))
                && self.has_session(chat).await,
            "scope"
        );
        ensure!(
            readonly || (!request.is_empty() && !request.contains('\0')),
            "request_id is required"
        );
        if matches!(
            op,
            "package" | "pin" | "dev-mount" | "set-enabled" | "rescan"
        ) {
            return self
                .plugin_operation(peer, msg, request, op)
                .await
                .map_err(|_| anyhow::anyhow!("review required"));
        }
        if op == "invoke" {
            let context = json!({"schema":"variant1.plugin-context.v1","request_id":request,"surface":"websocket",
                "chat_id":chat, "work_scope":normalize_scope(&json!({"chat_id":chat}))?});
            let mut args = json!({"request_id":request, "package_id":field(msg,"package_id"),
                "contribution_id":field(msg,"contribution_id"),"idempotency_key":idempotency_key(msg,request)?});
            if let Some(deadline) = msg.get("deadline_ms") {
                let value = deadline
                    .as_f64()
                    .filter(|v| v.is_finite())
                    .context("invalid plugin deadline")?;
                if value != 0. {
                    args["deadline_ms"] = json!(value.clamp(100., 300_000.) as u64);
                }
            }
            for key in ["arguments", "package_digest"] {
                if let Some(value) = msg.get(key) {
                    args[key] = value.clone();
                }
            }
            return self
                .integrations
                .plugins
                .submit(chat, &args, &context)
                .await;
        }
        let host = self.clone();
        let (chat, msg, op) = (chat.to_owned(), msg.clone(), op.to_owned());
        spawn_blocking(move || host.extension_control(&chat, &msg, &op)).await?
    }

    fn extension_control(&self, chat: &str, msg: &Value, op: &str) -> Result<Value> {
        let ext = &self.integrations.extensions;
        let plugins = &self.integrations.plugins;
        let id = field(msg, "package_id");
        let version = field(msg, "version");
        let cancelled = || *self.stopping.borrow();
        ensure!(!cancelled(), "scope");
        match op {
            "list" => {
                let limit = msg["limit"]
                    .as_i64()
                    .filter(|n| *n != 0)
                    .unwrap_or(100)
                    .clamp(1, 500);
                Ok(json!(ext.plugins(field(msg, "query"), limit as usize)?))
            }
            "status" => Ok(
                json!({"schema":"variant1.extension-runtime.v2","started":true,
                "installed":ext.plugins("",500)?,"skills":ext.skills().list(chat)?,
                "workers":plugins.state(),"mcp":self.integrations.connectors.configured_for_chat(chat)?,"last_reconnect":{},
                "limitations":{"oauth_pkce":"not_implemented","remote_marketplace":"not_implemented",
                    "worker_isolation":"process_and_import_path_isolation_not_os_sandbox","mcp_control":"scoped_operator"}}),
            ),
            "get" => {
                let mut result = ext.inspect(id, version, field(msg, "digest"))?;
                result["contributions"] = json!(ext.list_contributions(id, chat)?);
                Ok(result)
            }
            "resource" => ext.read_resource(
                id,
                field(msg, "contribution_id"),
                msg["resource"].as_str().unwrap_or_default(),
                chat,
            ),
            "operation" => {
                let row = plugins.operation(field(msg, "operation_id"))?;
                let context = &row["context"];
                ensure!(
                    context["surface"] == "websocket"
                        && context["chat_id"] == chat
                        && context["work_scope"]["chat_id"] == chat,
                    "unknown plugin operation"
                );
                Ok(row)
            }
            "cancel" => {
                let alias = field(msg, "target_request_id");
                let id = field(msg, "operation_id");
                let cancelled = plugins.cancel_websocket(chat, alias, id)?;
                Ok(json!({"request_id":alias,"operation_id":id,"cancelled":cancelled}))
            }
            _ => bail!("unsupported operation"),
        }
    }
}
