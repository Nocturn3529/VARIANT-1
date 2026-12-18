mod descriptors;
pub mod publication;
pub mod versioned;

use crate::artifacts::{ArtifactMetadata, ArtifactStore};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use descriptors::{ARTIFACTS, BLOB_METHODS};
use serde_json::{json, Value};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub type ArtifactWork = Arc<dyn Fn(&Value) -> Result<Value> + Send + Sync>;

pub fn descriptor() -> Value {
    ARTIFACTS.clone()
}

pub fn descriptor_with_work() -> Value {
    let mut value = descriptor();
    value["description"] =
        "Read and export chat-owned blobs and author immutable revisions of versioned artifacts."
            .into();
    value["handler_revision"] = "variant1.rust.artifact-tools.v1".into();
    value["methods"]
        .as_array_mut()
        .unwrap()
        .extend(versioned::ROOT.as_array().unwrap().iter().cloned());
    value
}

pub fn handles(args: &Value) -> bool {
    args["handle"]["service"] == "artifacts"
}

#[derive(Debug)]
struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("artifact operation cancelled")
    }
}

impl std::error::Error for Cancelled {}

pub fn error_code(error: &anyhow::Error) -> &'static str {
    if error.is::<Cancelled>() {
        return "cancelled";
    }
    match error.downcast_ref::<io::Error>().map(io::Error::kind) {
        Some(io::ErrorKind::AlreadyExists) => "artifact_destination_exists",
        _ => "tool_error",
    }
}

fn validate(args: &Value, work: bool) -> Result<&str> {
    let operation = args["operation"]
        .as_str()
        .context("missing artifacts operation")?;
    let spec = ARTIFACTS["methods"]
        .as_array()
        .unwrap()
        .iter()
        .chain(
            work.then(|| versioned::ROOT.as_array().unwrap())
                .into_iter()
                .flatten(),
        )
        .find(|row| row["name"] == operation)
        .context("unknown artifacts operation")?;
    let params = spec["params"].as_object().unwrap();
    for key in args
        .as_object()
        .context("artifact arguments must be an object")?
        .keys()
    {
        ensure!(
            key == "operation" || params.contains_key(key),
            "artifacts.{operation} does not accept {key}"
        );
    }
    for (name, parameter) in params {
        let Some(value) = args.get(name) else {
            ensure!(
                parameter["required"] != true,
                "artifacts.{operation} needs {name}"
            );
            continue;
        };
        let valid = match parameter["type"].as_str() {
            Some("string") => value.as_str().is_some_and(|s| {
                !s.contains('\0') && (parameter["required"] != true || !s.trim().is_empty())
            }),
            Some("integer") => value.as_u64().is_some_and(|n| {
                (parameter["minimum"].as_u64().unwrap()..=parameter["maximum"].as_u64().unwrap())
                    .contains(&n)
            }),
            Some("boolean") => value.is_boolean(),
            Some("object") => value
                .as_object()
                .is_some_and(|obj| parameter["required"] != true || !obj.is_empty()),
            _ => false,
        };
        ensure!(valid, "invalid {name} for artifacts.{operation}");
    }
    Ok(operation)
}

struct Prefix {
    bytes: Vec<u8>,
    limit: usize,
}

impl Write for Prefix {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let take = bytes.len().min(self.limit - self.bytes.len());
        self.bytes.extend_from_slice(&bytes[..take]);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub struct ArtifactTools {
    store: Arc<ArtifactStore>,
    cwd: PathBuf,
    scope: String,
    origin: Value,
    dispatch: Value,
    work: Option<versioned::Work>,
    jobs: Option<ArtifactWork>,
}

impl ArtifactTools {
    pub fn new(
        store: Arc<ArtifactStore>,
        cwd: &Path,
        chat_id: &str,
        origin: &Value,
        dispatch: &Value,
    ) -> Result<Self> {
        ensure!(
            cwd.is_absolute() && cwd.is_dir(),
            "invalid artifact workspace"
        );
        ensure!(
            !chat_id.is_empty() && chat_id.trim() == chat_id && !chat_id.contains('\0'),
            "invalid artifact scope"
        );
        ensure!(
            origin.is_object() && origin.get("chat_id").is_none_or(|id| id == chat_id),
            "artifact origin does not match chat"
        );
        ensure!(
            dispatch["schema"] == "variant1.remote-handle-dispatch.v1"
                && ["ref_id", "handler_revision"]
                    .iter()
                    .all(|key| dispatch[*key]
                        .as_str()
                        .is_some_and(|s| !s.trim().is_empty())),
            "invalid artifact dispatch descriptor"
        );
        Ok(Self {
            store,
            cwd: cwd.to_owned(),
            scope: chat_id.into(),
            origin: origin.clone(),
            dispatch: dispatch.clone(),
            work: None,
            jobs: None,
        })
    }

    pub fn with_work(mut self, scope: &Value, work: ArtifactWork) -> Result<Self> {
        self.work = Some(versioned::Work::new(scope, &self.scope, work)?);
        Ok(self)
    }

    pub fn with_jobs(mut self, jobs: ArtifactWork) -> Self {
        self.jobs = Some(jobs);
        self
    }

    fn envelope(&self, item: &ArtifactMetadata) -> Value {
        json!({"$variant1_handle":{
            "service":"artifacts","kind":"blob","id":item.artifact_ref,"generation":1,"revision":1,
            "metadata":{
                "ref":item.artifact_ref,"size":item.bytes,"bytes":item.bytes,"sha256":item.sha256,
                "media_type":item.media_type,"blob_kind":item.kind,"created_at":item.created_at,
                "scope":item.scope,"cell_origin":self.origin,
            },
            "_dispatch":self.dispatch,"methods":*BLOB_METHODS,
        }})
    }

    pub fn blob(&self, reference: &str) -> Result<Value> {
        Ok(self.envelope(&self.store.stat(reference, Some(&self.scope), false)?))
    }

    fn destination(&self, path: &str) -> Result<PathBuf> {
        ensure!(
            !path.ends_with(std::path::is_separator),
            "missing export filename"
        );
        let destination = self.cwd.join(path);
        ensure!(
            destination.to_str().is_some() && destination.file_name().is_some(),
            "invalid export filename"
        );
        Ok(destination)
    }

    fn save(
        &self,
        reference: &str,
        path: &str,
        overwrite: bool,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Value> {
        let destination = self.destination(path)?;
        let exported = self
            .store
            .export_checked(
                reference,
                &self.scope,
                &destination,
                overwrite,
                check,
                check,
            )
            .map_err(|e| {
                if error_code(&e) == "artifact_destination_exists" {
                    e.context("Destination exists. Choose another path or pass overwrite=True.")
                } else {
                    e
                }
            })?;
        let mut result = serde_json::to_value(exported)?;
        result["schema"] = "variant1.artifact-export-receipt.v1".into();
        let receipt = self
            .store
            .put_json(&result, "artifact_export_receipt", &self.scope)
            .and_then(|id| {
                result["receipt_ref"] = id.as_str().into();
                self.blob(&id)
            });
        result["schema"] = "variant1.artifact-save-result.v1".into();
        match receipt {
            Ok(handle) => result["receipt"] = handle,
            Err(error) => {
                result["receipt_error"] = error
                    .to_string()
                    .chars()
                    .take(500)
                    .collect::<String>()
                    .into()
            }
        }
        Ok(result)
    }

    pub fn invoke(&self, args: &Value, cancelled: &dyn Fn() -> bool) -> Result<Value> {
        let check = || {
            if cancelled() {
                return Err(Cancelled.into());
            }
            Ok(())
        };
        check()?;
        let operation = validate(args, self.work.is_some())?;
        let reference = args["ref"].as_str().unwrap_or_default();
        let limit = args["limit"].as_u64().unwrap_or(20) as usize;
        let result = match operation {
            "blobs" => {
                let rows = self.store.list_scope(
                    &self.scope,
                    limit,
                    args["kind"].as_str().unwrap_or_default(),
                )?;
                rows.iter().map(|row| self.envelope(row)).collect()
            }
            "blob" => self.blob(reference)?,
            "manifest" => {
                let after = args["after_ref"].as_str().unwrap_or_default();
                let manifest = self.store.manifest(&self.scope, limit, after, false)?;
                if args["verify"] == true {
                    for row in &manifest.items {
                        self.store.copy_verified(
                            &row.artifact_ref,
                            &self.scope,
                            row.bytes,
                            io::sink(),
                            &check,
                        )?;
                    }
                }
                serde_json::to_value(manifest)?
            }
            "read_bytes" => {
                let bound = args["max_bytes"].as_u64().unwrap_or(4_194_304);
                let mut bytes = Vec::new();
                self.store
                    .copy_verified(reference, &self.scope, bound, &mut bytes, &check)?;
                json!({"$variant1_bytes": STANDARD.encode(bytes)})
            }
            "read_text" => {
                let chars = args["max_chars"].as_u64().unwrap_or(20_000) as usize;
                let mut prefix = Prefix {
                    bytes: Vec::new(),
                    limit: 4 * (chars + 1),
                };
                let item = self.store.copy_verified(
                    reference,
                    &self.scope,
                    u64::MAX,
                    &mut prefix,
                    &check,
                )?;
                let decoded = String::from_utf8_lossy(&prefix.bytes);
                let mut text = decoded.chars();
                let value: String = text.by_ref().take(chars).collect();
                json!({"ref":reference,"text":value,"bytes":item.bytes,"truncated":text.next().is_some()})
            }
            "save" => {
                return self.save(
                    reference,
                    args["path"].as_str().unwrap(),
                    args["overwrite"] == true,
                    &check,
                )
            }
            _ => {
                return self
                    .work
                    .as_ref()
                    .context("artifact work unavailable")?
                    .invoke(self, operation, args, &check)
            }
        };
        check()?;
        Ok(result)
    }

    pub fn dispatch(&self, args: &Value, cancelled: &dyn Fn() -> bool) -> Result<Value> {
        let handle = &args["handle"];
        ensure!(
            args.as_object().is_some_and(|obj| obj
                .keys()
                .all(|k| matches!(k.as_str(), "handle" | "method" | "arguments")))
                && handles(args)
                && handle.as_object().is_some_and(|obj| obj.len() == 5)
                && handle["generation"].as_u64() == Some(1),
            "unsupported artifact handle identity"
        );
        let method = args["method"].as_str().context("missing artifact method")?;
        let mut arguments = args.get("arguments").cloned().unwrap_or_else(|| json!({}));
        if handle["kind"] == "artifact" {
            let check = || {
                if cancelled() {
                    Err(Cancelled.into())
                } else {
                    Ok(())
                }
            };
            return self
                .work
                .as_ref()
                .context("artifact work unavailable")?
                .dispatch(self, handle, method, &arguments, &check);
        }
        ensure!(
            handle["kind"] == "blob"
                && handle["revision"].as_u64() == Some(1)
                && matches!(method, "read_bytes" | "save"),
            "unsupported artifact blob method"
        );
        ensure!(
            arguments.is_object()
                && arguments.get("ref").is_none()
                && arguments.get("operation").is_none(),
            "invalid artifact handle arguments"
        );
        arguments["operation"] = method.into();
        arguments["ref"] = handle["id"].clone();
        self.invoke(&arguments, cancelled)
    }
}
