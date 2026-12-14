use super::{digest, random, worker::profile};
use crate::artifacts::{canonical, ArtifactStore};
use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};
use variant1_kernel_supervisor::bridge::parse_payload;

mod capture;
mod codec;
mod continuity;
mod lineage;
mod manifest;
mod restore;

#[derive(Debug)]
pub struct LegacyRestoreBlocked(pub(in crate::kernel) String);

impl std::fmt::Display for LegacyRestoreBlocked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "automatic restore failed before cell admission: {}. Inspect the checkpoint and restore explicitly", self.0)
    }
}

impl std::error::Error for LegacyRestoreBlocked {}

#[derive(Debug)]
pub enum CheckpointMismatch {
    Interpreter,
    Binding,
}

impl std::fmt::Display for CheckpointMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Interpreter => "auto_restore_interpreter_mismatch",
            Self::Binding => "auto_restore_binding_mismatch",
        })
    }
}

impl std::error::Error for CheckpointMismatch {}

const MANIFEST: &str = "variant1.kernel-capsule.v2";
const POINTER: &str = "variant1.kernel-capsule-pointer.v1";
const WORKER: &str = "variant1.kernel-capsule-worker.v1";
const APP: &str = "0.1.0";
const MAX_VALUES: usize = 256;
const MAX_EXCLUDED: usize = 2048;
const MAX_VALUE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 32 * 1024 * 1024;
const MAX_MANIFEST: usize = 4 * 1024 * 1024;
pub const MAX_WORKER_RESPONSE_BYTES: usize = 48 * 1024 * 1024;
const JSON: &str = "application/json";
const MANIFEST_ROLE: &str = "kernel_capsule_manifest";
const VALUE_ROLE: &str = "kernel_capsule_value";
const POINTER_ROLE: &str = "kernel_capsule_pointer";

pub fn worker_limits() -> Value {
    json!({"max_values":MAX_VALUES,"max_excluded_values":MAX_EXCLUDED,"max_depth":64,"max_container_items":1_000_000,
        "max_value_bytes":MAX_VALUE_BYTES,"max_total_value_bytes":MAX_TOTAL_BYTES,"max_response_bytes":MAX_WORKER_RESPONSE_BYTES})
}

#[derive(Clone, Debug)]
pub struct CapsuleContext {
    pub chat_id: String,
    pub generation: u64,
    pub profile_id: String,
    pub environment_digest: String,
    pub catalog_release_id: String,
    pub workspace_digest: String,
}

impl CapsuleContext {
    fn runtime(&self) -> Result<Value> {
        scope(&self.chat_id)?;
        profile(&self.profile_id)
    }

    fn require_live(&self) -> Result<()> {
        ensure!(self.generation > 0, "kernel_not_live");
        self.runtime()?;
        Ok(())
    }
}

pub struct CapturePlan {
    pub request: Value,
    ctx: CapsuleContext,
    previous: Option<Saved>,
    prior_pointer: Option<String>,
    cursor: Value,
}

pub struct RestorePlan {
    pub request: Value,
    pub compatibility: Value,
    pub origin_generation: u64,
    ctx: CapsuleContext,
    manifest: Value,
    prior_pointer: Option<String>,
    expected_names: Vec<String>,
    skipped: Vec<String>,
    fork: Option<Value>,
}

impl RestorePlan {
    pub(super) fn require_identity(&self, version: &str) -> Result<()> {
        let (system, machine) = codec::native_platform();
        let manifest = &self.manifest;
        ensure!(
            manifest["python"]["implementation"] == "CPython"
                && manifest["python"]["version"] == version
                && manifest["platform"]["system"] == system
                && manifest["platform"]["machine"] == machine,
            CheckpointMismatch::Interpreter
        );
        ensure!(
            manifest["runtime_profile_id"] == self.ctx.profile_id
                && manifest["catalog_release_id"] == self.ctx.catalog_release_id
                && manifest["environment_digest"] == self.ctx.environment_digest
                && manifest["workspace_digest"] == self.ctx.workspace_digest,
            CheckpointMismatch::Binding
        );
        Ok(())
    }
}

pub struct CapsuleStore<'a> {
    artifacts: &'a ArtifactStore,
    db: &'a Mutex<Connection>,
    checkpoint_enabled: bool,
    restore_on_boot: bool,
    checkpoint_reasons: Option<&'a [String]>,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct Entry {
    name: String,
    #[serde(rename = "type")]
    type_name: String,
    serializer: String,
    sha256: String,
    bytes: u64,
    artifact_ref: String,
    requirements: Value,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    alias_of: String,
}

struct Saved {
    manifest: Value,
    entries: Vec<Entry>,
}

struct Head {
    pointer: String,
    saved: Saved,
}

impl<'a> CapsuleStore<'a> {
    pub fn new(artifacts: &'a ArtifactStore, db: &'a Mutex<Connection>) -> Result<Self> {
        let store = Self {
            artifacts,
            db,
            checkpoint_enabled: false,
            restore_on_boot: false,
            checkpoint_reasons: None,
        };
        store.initialize()?;
        Ok(store)
    }

    pub fn with_defaults(
        mut self,
        checkpoint: bool,
        restore: bool,
        reasons: Option<&'a [String]>,
    ) -> Self {
        self.checkpoint_enabled = checkpoint;
        self.restore_on_boot = restore;
        self.checkpoint_reasons = reasons;
        self
    }

    fn connection(&self) -> Result<MutexGuard<'_, Connection>> {
        self.db
            .lock()
            .map_err(|_| anyhow::anyhow!("capsule_ledger_unavailable"))
    }

    fn read_json(&self, chat: &str, reference: &str, role: &str, limit: usize) -> Result<Value> {
        let meta = self
            .artifacts
            .stat(reference, Some(chat), false)
            .context("capsule_scope_denied")?;
        ensure!(meta.bytes <= limit as u64, "capsule_manifest_too_large");
        self.artifacts
            .stat_semantic(reference, chat, JSON, role)
            .context("capsule_role_invalid")?;
        let bytes = self
            .artifacts
            .read_bytes_bounded(reference, chat, limit as u64)?;
        let value = parse_payload(&bytes).context("capsule_manifest_invalid")?;
        ensure!(
            value.is_object() && canonical(value.clone())? == bytes,
            "capsule_manifest_invalid"
        );
        Ok(value)
    }

    pub fn inspect(&self, ctx: &CapsuleContext, reference: &str) -> Result<Value> {
        let runtime = ctx.runtime()?;
        let saved = self.load(&ctx.chat_id, reference, true)?;
        let registry = codec::registry(&runtime["packages"]);
        let compatibility = codec::compatibility(&saved, ctx, &registry)?;
        let review_required = saved.manifest["catalog_release_id"] != ctx.catalog_release_id
            && !self.native_capture(&ctx.chat_id, &saved.manifest)?;
        Ok(
            json!({"schema":"variant1.kernel-capsule-inspection.v1","manifest":saved.manifest,"compatibility":compatibility,"verified":true,
                "checkpoint_review_required":review_required}),
        )
    }

    pub fn latest(&self, chat: &str) -> Result<Option<Value>> {
        let Some(head) = self.head(chat)? else {
            return Ok(None);
        };
        let m = &head.saved.manifest;
        Ok(Some(
            json!({"status":"available","capsule_ref":m["artifact_ref"],"capsule_id":m["capsule_id"],
            "created_at":m["created_at"],"kernel_generation":m["kernel_generation"],"values":head.saved.entries.len(),
            "excluded_values":m["excluded_values"].as_array().map_or(0,Vec::len),"parent_capsule_ref":m["parent_capsule_ref"],
            "runtime_profile_id":m["runtime_profile_id"],"lineage_ref":head.pointer}),
        ))
    }
}

fn scope(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty() && name == name.trim() && !name.contains('\0'),
        "runtime_chat_id_required"
    );
    Ok(())
}

fn now() -> Result<f64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64())
}

fn required<'a>(data: &'a Value, key: &str) -> Result<&'a str> {
    data[key]
        .as_str()
        .filter(|v| !v.is_empty())
        .context("capsule_protocol_error")
}

fn catalog(id: &str) -> String {
    format!(
        "{:x}",
        Sha256::digest(format!("variant1.catalog-release\0{id}").as_bytes())
    )
}

fn strict_ref(reference: &str) -> bool {
    reference
        .strip_prefix("artifact://sha256/")
        .is_some_and(|hash| {
            hash.len() == 64 && hash.bytes().all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f'))
        })
}
