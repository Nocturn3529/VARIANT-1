use super::*;
use hmac::{Hmac, Mac};
use rusqlite::{params, OptionalExtension};

mod legacy;
mod recovery;

const POLICY: &str = "kernel_continuity_policy";
const ATTEMPT: &str = "kernel_checkpoint_attempt";
const CHECKPOINT: &str = "kernel_checkpoint_outcome";
const AUTO: &str = "kernel_auto_restore_outcome";
const MAX_RECORD: usize = 128 * 1024;
const STORAGE: &str = "
CREATE TABLE IF NOT EXISTS kernel_continuity_evidence(
    ordinal INTEGER PRIMARY KEY CHECK(ordinal>0),
    chat_id TEXT NOT NULL,
    role TEXT NOT NULL,
    artifact_ref TEXT NOT NULL,
    mac BLOB NOT NULL CHECK(length(mac)=32),
    UNIQUE(chat_id,role,artifact_ref)
);
CREATE INDEX IF NOT EXISTS kernel_continuity_by_role
    ON kernel_continuity_evidence(chat_id,role,ordinal);
CREATE TRIGGER IF NOT EXISTS kernel_continuity_evidence_no_update
BEFORE UPDATE ON kernel_continuity_evidence BEGIN
    SELECT RAISE(ABORT,'kernel continuity evidence is append-only');
END;
CREATE TRIGGER IF NOT EXISTS kernel_continuity_evidence_no_delete
BEFORE DELETE ON kernel_continuity_evidence BEGIN
    SELECT RAISE(ABORT,'kernel continuity evidence is append-only');
END;";

fn schema(role: &str) -> &'static str {
    match role {
        POLICY => "variant1.kernel-continuity-policy.v1",
        ATTEMPT => "variant1.kernel-checkpoint-attempt.v1",
        CHECKPOINT => "variant1.kernel-checkpoint-outcome.v1",
        AUTO => "variant1.kernel-auto-restore-outcome.v1",
        _ => unreachable!(),
    }
}

fn mac(
    db: &Connection,
    ordinal: u64,
    chat: &str,
    role: &str,
    reference: &str,
) -> Result<Hmac<Sha256>> {
    let key: Vec<u8> = db.query_row(
        "SELECT secret FROM kernel_capsule_authority WHERE singleton=1",
        [],
        |row| row.get(0),
    )?;
    ensure!(key.len() == 32, "continuity_key_invalid");
    let mut mac = Hmac::<Sha256>::new_from_slice(&key)
        .map_err(|_| anyhow::anyhow!("continuity_key_invalid"))?;
    mac.update(&canonical(json!([
        "variant1.kernel-continuity-evidence.v1",
        ordinal,
        chat,
        role,
        reference
    ]))?);
    Ok(mac)
}

struct Evidence {
    ordinal: u64,
    created: f64,
    reference: String,
}

impl Evidence {
    fn newer_than(&self, other: &Self) -> bool {
        self.ordinal > other.ordinal
            || (self.ordinal == other.ordinal && self.created > other.created)
    }
}

fn clean_outcome(outcome: &Value, role: &str) -> Result<Value> {
    let chat = required(outcome, "runtime_chat_id")?;
    scope(chat)?;
    let generation = outcome["kernel_generation"]
        .as_u64()
        .context("invalid kernel generation")?;
    let status = required(outcome, "status")?;
    match role {
        CHECKPOINT => {
            ensure!(
                matches!(status, "captured" | "skipped" | "failed" | "not_requested"),
                "checkpoint_status_invalid"
            );
            if status == "captured" {
                ensure!(
                    generation > 0 && strict_ref(required(outcome, "capsule_ref")?),
                    "checkpoint_identity_invalid"
                );
            }
        }
        AUTO => ensure!(
            generation > 0
                && matches!(
                    status,
                    "restoring"
                        | "restored"
                        | "restored_with_warning"
                        | "failed"
                        | "skipped"
                        | "unknown_effect"
                ),
            "auto_restore_status_invalid"
        ),
        _ => unreachable!(),
    }
    let mut current = outcome.clone();
    let data = current
        .as_object_mut()
        .context("continuity_outcome_invalid")?;
    for key in [
        "evidence_ref",
        "recorded_at",
        "persistence",
        "attempt_ref",
        "previous_recoverable",
    ] {
        data.remove(key);
    }
    current["schema"] = schema(role).into();
    Ok(current)
}

fn generation_fence(db: &Connection, chat: &str, generation: u64) -> Result<()> {
    if generation == 0 {
        return Ok(());
    }
    let exists:bool=db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='kernel_generation_watermark')",
        [],|row|row.get(0)
    )?;
    if exists {
        let active: Option<u64> = db
            .query_row(
                "SELECT generation FROM kernel_generation_watermark WHERE chat_id=?",
                [chat],
                |row| row.get(0),
            )
            .optional()?;
        ensure!(
            active.is_none_or(|id| generation == id),
            "kernel_identity_stale"
        );
    }
    Ok(())
}

fn unavailable(chat: &str, role: &str, reference: Option<&str>) -> Value {
    let reason = match role {
        CHECKPOINT => "checkpoint_evidence_invalid",
        AUTO => "auto_restore_evidence_invalid",
        POLICY => "continuity_policy_evidence_invalid",
        _ => "checkpoint_attempt_invalid",
    };
    let mut value = json!({"schema":schema(role),"runtime_chat_id":chat,"reason":reason,
        "message":"Kernel continuity evidence failed verification.","evidence_ref":reference});
    value[if role == POLICY { "mode" } else { "status" }] = "unavailable".into();
    value
}

fn check_policy(data: &Value) -> Result<()> {
    ensure!(
        data["policy_id"].as_str().is_some_and(|s| !s.is_empty())
            && data["revision"].as_u64().is_some_and(|n| n > 0),
        "continuity_policy_invalid"
    );
    match data["mode"].as_str() {
        Some("override") => ensure!(
            data["checkpoint_enabled"].is_boolean()
                && data["restore_on_boot"].is_boolean()
                && (data["restore_on_boot"] != true || data["checkpoint_enabled"] == true),
            "continuity_policy_invalid"
        ),
        Some("inherit") => ensure!(
            data["checkpoint_enabled"].is_null() && data["restore_on_boot"].is_null(),
            "continuity_policy_invalid"
        ),
        _ => bail!("continuity_policy_invalid"),
    }
    ensure!(
        data["configured_by"].is_object()
            && canonical(data["configured_by"].clone())?.len() <= 8192,
        "continuity_actor_invalid"
    );
    Ok(())
}

fn recoverable(outcome: &Value) -> Option<Value> {
    let value = if outcome["status"] == "captured" {
        outcome
    } else {
        &outcome["previous_recoverable"]
    };
    if value["status"] != "captured"
        || !value["evidence_ref"].is_string()
        || !value["capsule_ref"].is_string()
    {
        return None;
    }
    Some(
        json!({"status":"captured","kernel_generation":value["kernel_generation"],"capsule_ref":value["capsule_ref"],"evidence_ref":value["evidence_ref"]}),
    )
}

impl CapsuleStore<'_> {
    fn continuity_db(&self) -> Result<MutexGuard<'_, Connection>> {
        let db = self.connection()?;
        db.execute_batch(STORAGE)?;
        Ok(db)
    }

    pub(in crate::kernel) fn imported_generation(&self, chat: &str) -> Result<u64> {
        let db = self.continuity_db()?;
        let mut highest = 0;
        for role in [CHECKPOINT, ATTEMPT, AUTO] {
            if let Some(record) = self.evidence(&db, chat, role, None)? {
                if let Ok(data) = self.read_evidence(chat, role, &record) {
                    highest = highest.max(data["kernel_generation"].as_u64().unwrap_or_default());
                }
            }
        }
        if let Some(pointer) = self.legacy_pointer(&db, chat)? {
            if let Ok(data) = self.read_json(chat, &pointer, POINTER_ROLE, 64 * 1024) {
                if data["schema"] == POINTER
                    && data["runtime_chat_id"] == chat
                    && data["origin_runtime_chat_id"] == chat
                {
                    highest = highest.max(data["kernel_generation"].as_u64().unwrap_or_default());
                }
            }
        }
        Ok(highest)
    }

    fn evidence(
        &self,
        db: &Connection,
        chat: &str,
        role: &str,
        specific: Option<&str>,
    ) -> Result<Option<Evidence>> {
        let row = |r: &rusqlite::Row<'_>| {
            Ok((
                r.get::<_, u64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Vec<u8>>(2)?,
            ))
        };
        let native = if let Some(reference) = specific {
            db.query_row(
                "SELECT ordinal,artifact_ref,mac FROM kernel_continuity_evidence
                 WHERE chat_id=? AND role=? AND artifact_ref=?",
                params![chat, role, reference],
                row,
            )
        } else {
            db.query_row(
                "SELECT ordinal,artifact_ref,mac FROM kernel_continuity_evidence
                 WHERE chat_id=? AND role=? ORDER BY ordinal DESC LIMIT 1",
                params![chat, role],
                row,
            )
        }
        .optional()?;
        if let Some((ordinal, reference, tag)) = native {
            mac(db, ordinal, chat, role, &reference)?
                .verify_slice(&tag)
                .map_err(|_| anyhow::anyhow!("continuity_evidence_invalid"))?;
            return Ok(Some(Evidence {
                ordinal,
                reference,
                created: 0.0,
            }));
        }
        let established: f64 = db.query_row(
            "SELECT established FROM kernel_capsule_authority WHERE singleton=1",
            [],
            |row| row.get(0),
        )?;
        if role == POLICY {
            ensure!(
                established.is_finite() && established > 0.0,
                "continuity_key_invalid"
            );
        }
        let legacy = if let Some(reference) = specific {
            let item = self.artifacts.stat(reference, Some(chat), false)?;
            ensure!(
                item.bytes <= MAX_RECORD as u64,
                "continuity_evidence_invalid"
            );
            let entry = self.artifacts.stat_semantic(reference, chat, JSON, role)?;
            ensure!(
                entry.created_at <= established,
                "continuity_evidence_invalid"
            );
            Some(entry)
        } else {
            self.artifacts
                .list_scope(chat, 200, role)?
                .into_iter()
                .find(|item| {
                    item.created_at <= established && (role != POLICY || item.created_at > 0.0)
                })
        };
        Ok(legacy.map(|item| Evidence {
            ordinal: 0,
            reference: item.artifact_ref,
            created: item.created_at,
        }))
    }

    fn read_evidence(&self, chat: &str, role: &str, record: &Evidence) -> Result<Value> {
        let mut data = self.read_json(chat, &record.reference, role, MAX_RECORD)?;
        ensure!(
            data["schema"] == schema(role)
                && data["runtime_chat_id"] == chat
                && data["recorded_at"]
                    .as_f64()
                    .is_some_and(|v| v.is_finite() && v > 0.0)
                && data.get("evidence_ref").is_none(),
            "continuity_evidence_invalid"
        );
        match role {
            POLICY => check_policy(&data)?,
            CHECKPOINT | AUTO => {
                clean_outcome(&data, role)?;
            }
            ATTEMPT => ensure!(
                data["kernel_generation"].as_u64().is_some_and(|g| g > 0)
                    && strict_ref(required(&data, "capsule_ref")?),
                "checkpoint_attempt_invalid"
            ),
            _ => unreachable!(),
        }
        data["evidence_ref"] = record.reference.clone().into();
        Ok(data)
    }

    fn store_evidence(
        &self,
        db: &Connection,
        chat: &str,
        role: &str,
        document: &Value,
        prior_policy: Option<&str>,
    ) -> Result<Value> {
        crate::kernel::tombstone::guard_capsule(db, chat)?;
        let mut durable = document.clone();
        durable["recorded_at"] = now()?.into();
        ensure!(
            canonical(durable.clone())?.len() <= MAX_RECORD,
            "continuity_evidence_too_large"
        );
        let reference = self.artifacts.put_json(&durable, role, chat)?;
        let verified = self.read_json(chat, &reference, role, MAX_RECORD)?;
        ensure!(
            canonical(verified)? == canonical(durable.clone())?,
            "continuity_evidence_mismatch"
        );
        if role == POLICY {
            let records = self.artifacts.list_scope(chat, 2, POLICY)?;
            ensure!(
                records.first().is_some_and(|r| r.artifact_ref == reference)
                    && records.get(1).map(|r| r.artifact_ref.as_str()) == prior_policy,
                "continuity_policy_conflict"
            );
        }
        let ordinal: u64 = db.query_row(
            "SELECT COALESCE(MAX(ordinal),0)+1 FROM kernel_continuity_evidence",
            [],
            |r| r.get(0),
        )?;
        let tag = mac(db, ordinal, chat, role, &reference)?
            .finalize()
            .into_bytes();
        let inserted = db.execute(
            "INSERT INTO kernel_continuity_evidence(ordinal,chat_id,role,artifact_ref,mac)
             VALUES (?,?,?,?,?)",
            params![ordinal, chat, role, reference, &tag[..]],
        )?;
        ensure!(
            inserted == 1
                && self
                    .evidence(db, chat, role, None)?
                    .is_some_and(
                        |stored| stored.ordinal == ordinal && stored.reference == reference
                    ),
            "continuity_evidence_mismatch"
        );
        durable["evidence_ref"] = reference.into();
        Ok(durable)
    }

    fn policy_state(&self, chat: &str, document: Option<Value>) -> Value {
        let reasons = match self.checkpoint_reasons {
            Some(reasons) => json!(reasons),
            None => json!([
                "backend_shutdown",
                "capacity_eviction",
                "chat_closed",
                "idle_or_absolute_eviction",
                "operator_restart",
                "operator_release",
                "workspace_rebound"
            ]),
        };
        let defaults = json!({"checkpoint_enabled":self.checkpoint_enabled,
            "restore_on_boot":self.restore_on_boot,"reasons":reasons});
        let mut effective = defaults.clone();
        let source = match document.as_ref().and_then(|v| v["mode"].as_str()) {
            Some("override") => {
                let policy = document.as_ref().unwrap();
                effective["checkpoint_enabled"] = policy["checkpoint_enabled"].clone();
                effective["restore_on_boot"] = policy["restore_on_boot"].clone();
                "chat_override"
            }
            Some("unavailable") => {
                effective["checkpoint_enabled"] = false.into();
                effective["restore_on_boot"] = false.into();
                "global_fallback"
            }
            _ => "global_default",
        };
        json!({"schema":"variant1.kernel-continuity-policy-state.v1","runtime_chat_id":chat,
            "source":source,"defaults":defaults,"effective":effective,"override":document})
    }

    fn latest_policy_ref(&self, chat: &str) -> Result<Option<String>> {
        Ok(self
            .artifacts
            .list_scope(chat, 1, POLICY)?
            .into_iter()
            .next()
            .map(|item| item.artifact_ref))
    }

    fn policy_document(
        &self,
        db: &Connection,
        chat: &str,
        latest: Option<&str>,
    ) -> Result<Option<Value>> {
        let record = self.evidence(db, chat, POLICY, None)?;
        let mut blocked = unavailable(chat, POLICY, record.as_ref().map(|r| r.reference.as_str()));
        if let Some(record) = record {
            let Ok(policy) = self.read_evidence(chat, POLICY, &record) else {
                return Ok(Some(blocked));
            };
            if latest == Some(&record.reference) {
                return Ok(Some(policy));
            }
            blocked["revision"] = policy["revision"].clone();
        } else if latest.is_none() {
            return Ok(None);
        }
        blocked["reason"] = "continuity_policy_unverified_change".into();
        Ok(Some(blocked))
    }

    fn state(&self, db: &Connection, chat: &str) -> Value {
        let doc = self
            .latest_policy_ref(chat)
            .and_then(|latest| self.policy_document(db, chat, latest.as_deref()))
            .unwrap_or_else(|_| Some(unavailable(chat, POLICY, None)));
        self.policy_state(chat, doc)
    }

    pub fn policy(&self, chat: &str) -> Result<Value> {
        scope(chat)?;
        let db = self.continuity_db()?;
        Ok(self.state(&db, chat))
    }

    pub fn configure(&self, chat: &str, options: &Value) -> Result<Value> {
        self.edit_policy(chat, options, recovery::Edit::Local)
    }

    fn edit_policy(&self, chat: &str, options: &Value, edit: recovery::Edit<'_>) -> Result<Value> {
        scope(chat)?;
        ensure!(options.is_object(), "continuity_policy_invalid");
        let inherit = options
            .get("inherit_defaults")
            .map(|v| v.as_bool().context("continuity_policy_invalid"))
            .transpose()?
            .unwrap_or(false);
        let optional = |key: &str| {
            options
                .get(key)
                .filter(|v| !v.is_null())
                .map(|v| v.as_bool().context("continuity_policy_invalid"))
                .transpose()
        };
        let checkpoint = optional("checkpoint_enabled")?;
        let restore = optional("restore_on_boot")?;
        let explicit = checkpoint.is_some() || restore.is_some();
        ensure!(!inherit || !explicit, "continuity_policy_conflict");
        ensure!(inherit || explicit, "continuity_policy_empty");
        let actor = options
            .get("configured_by")
            .filter(|v| !v.is_null())
            .cloned()
            .unwrap_or_else(|| json!({}));
        ensure!(actor.is_object(), "continuity_actor_invalid");
        ensure!(
            canonical(actor.clone())?.len() <= 8192,
            "continuity_actor_too_large"
        );
        let state = {
            let db = self.continuity_db()?;
            let latest = self.latest_policy_ref(chat)?;
            let doc = self
                .policy_document(&db, chat, latest.as_deref())
                .context("continuity_policy_stale")?;
            let current = self.policy_state(chat, doc);
            edit.verify(&db, chat, &current, latest.as_deref())?;
            let revision = current["override"]["revision"]
                .as_u64()
                .unwrap_or_default()
                .checked_add(1)
                .context("continuity_revision_exhausted")?;
            let mut checkpoint_enabled = None;
            let mut restore_on_boot = None;
            if !inherit {
                let active = &current["effective"];
                let enabled = checkpoint
                    .unwrap_or(restore == Some(true) || active["checkpoint_enabled"] == true);
                let automatic = restore
                    .unwrap_or(checkpoint != Some(false) && active["restore_on_boot"] == true);
                ensure!(!automatic || enabled, "continuity_policy_conflict");
                checkpoint_enabled = Some(enabled);
                restore_on_boot = Some(automatic);
            }
            let id = u128::from_be_bytes(random::<16>()?);
            let doc = json!({"schema":schema(POLICY),"policy_id":format!("continuity_{id:032x}"),"runtime_chat_id":chat,
                "revision":revision,"mode":if inherit{"inherit"}else{"override"},"checkpoint_enabled":checkpoint_enabled,
                "restore_on_boot":restore_on_boot,"configured_by":actor});
            check_policy(&doc)?;
            let written = self
                .store_evidence(&db, chat, POLICY, &doc, latest.as_deref())
                .context("continuity_policy_persistence_failed")?;
            self.policy_state(chat, Some(written))
        };
        self.status(chat, state)
    }

    fn verify_attempt(&self, db: &Connection, chat: &str, receipt: &Value) -> Result<()> {
        let reference = required(receipt, "attempt_ref")?;
        let record = self
            .evidence(db, chat, ATTEMPT, Some(reference))?
            .context("checkpoint_attempt_missing")?;
        let intent = self.read_evidence(chat, ATTEMPT, &record)?;
        for key in [
            "boundary",
            "kernel_generation",
            "capsule_ref",
            "previous_recoverable",
        ] {
            ensure!(intent[key] == receipt[key], "checkpoint_attempt_invalid");
        }
        Ok(())
    }

    fn verify_previous(&self, db: &Connection, chat: &str, current: &Value) -> Result<()> {
        let previous = &current["previous_recoverable"];
        if previous.is_null() {
            return Ok(());
        }
        let reference = required(previous, "evidence_ref")?;
        let record = self
            .evidence(db, chat, CHECKPOINT, Some(reference))?
            .context("checkpoint_evidence_invalid")?;
        let data = self.read_evidence(chat, CHECKPOINT, &record)?;
        ensure!(
            data["status"] == "captured" && recoverable(&data).as_ref() == Some(previous),
            "checkpoint_evidence_invalid"
        );
        self.verify_attempt(db, chat, &data)
    }

    fn checkpoint_record(&self, db: &Connection, chat: &str) -> Result<Option<Value>> {
        let latest = self.evidence(db, chat, CHECKPOINT, None)?;
        let attempt = self.evidence(db, chat, ATTEMPT, None)?;
        if let Some(pending) = attempt
            .as_ref()
            .filter(|a| latest.as_ref().is_none_or(|o| a.newer_than(o)))
        {
            let mut failed = json!({"schema":schema(CHECKPOINT),"runtime_chat_id":chat,"status":"failed",
                "reason":"checkpoint_receipt_missing","attempt_ref":pending.reference});
            if let Ok(intent) = self.read_evidence(chat, ATTEMPT, pending) {
                self.verify_previous(db, chat, &intent)?;
                for key in [
                    "kernel_generation",
                    "boundary",
                    "capsule_ref",
                    "previous_recoverable",
                ] {
                    failed[key] = intent[key].clone();
                }
            } else {
                failed["reason"] = "checkpoint_attempt_invalid".into();
            }
            return Ok(Some(failed));
        }
        let Some(record) = latest else {
            return Ok(None);
        };
        let value = match self.read_evidence(chat, CHECKPOINT, &record) {
            Ok(data) => data,
            Err(_) => return Ok(Some(unavailable(chat, CHECKPOINT, Some(&record.reference)))),
        };
        if value["status"] == "captured" {
            if !attempt.is_some_and(|a| value["attempt_ref"] == a.reference)
                || self.verify_attempt(db, chat, &value).is_err()
            {
                let mut failed = unavailable(chat, CHECKPOINT, Some(&record.reference));
                failed["status"] = "failed".into();
                failed["reason"] = "checkpoint_attempt_invalid".into();
                return Ok(Some(failed));
            }
        } else {
            self.verify_previous(db, chat, &value)?;
        }
        Ok(Some(value))
    }

    pub fn latest_checkpoint(&self, chat: &str) -> Result<Option<Value>> {
        scope(chat)?;
        let db = self.continuity_db()?;
        Ok(self
            .checkpoint_record(&db, chat)
            .unwrap_or_else(|_| Some(unavailable(chat, CHECKPOINT, None))))
    }

    pub fn save_checkpoint(&self, outcome: &Value) -> Result<Value> {
        let mut current = clean_outcome(outcome, CHECKPOINT)?;
        let chat = required(outcome, "runtime_chat_id")?;
        let generation = outcome["kernel_generation"]
            .as_u64()
            .context("checkpoint_identity_invalid")?;
        if current["status"] == "captured" {
            let saved = self.load(chat, required(outcome, "capsule_ref")?, true)?;
            ensure!(
                saved.manifest["runtime_chat_id"] == chat
                    && saved.manifest["kernel_generation"] == generation,
                "checkpoint_identity_invalid"
            );
        }
        let db = self.continuity_db()?;
        generation_fence(&db, chat, generation)?;
        let previous = self
            .checkpoint_record(&db, chat)?
            .as_ref()
            .and_then(recoverable);
        if let Some(prior) = &previous {
            current["previous_recoverable"] = prior.clone();
        }
        if current["status"] == "captured" {
            let attempt = json!({"schema":schema(ATTEMPT),"runtime_chat_id":chat,"kernel_generation":generation,
                "boundary":current["boundary"],"capsule_ref":current["capsule_ref"],"previous_recoverable":previous});
            match self.store_evidence(&db, chat, ATTEMPT, &attempt, None) {
                Ok(intent) => current["attempt_ref"] = intent["evidence_ref"].clone(),
                Err(_) => {
                    current["status"] = "failed".into();
                    current["reason"] = "checkpoint_attempt_write_failed".into();
                    current["persistence"] =
                        json!({"status":"failed","error":"checkpoint_attempt_write_failed"});
                }
            }
        }
        match self.store_evidence(&db, chat, CHECKPOINT, &current, None) {
            Ok(result) => Ok(result),
            Err(_) => {
                if current["status"] == "captured" {
                    current["status"] = "failed".into();
                    current["reason"] = "checkpoint_receipt_write_failed".into();
                }
                current["persistence"] =
                    json!({"status":"failed","error":"checkpoint_receipt_write_failed"});
                Ok(current)
            }
        }
    }

    pub fn save_auto_restore(&self, outcome: &Value) -> Result<Value> {
        let mut current = clean_outcome(outcome, AUTO)?;
        let chat = required(outcome, "runtime_chat_id")?;
        let generation = outcome["kernel_generation"]
            .as_u64()
            .context("auto_restore_identity_invalid")?;
        let db = self.continuity_db()?;
        generation_fence(&db, chat, generation)?;
        if matches!(
            current["status"].as_str(),
            Some("restored" | "restored_with_warning" | "restoring")
        ) {
            let checkpoint = self
                .checkpoint_record(&db, chat)?
                .context("auto_restore_checkpoint_missing")?;
            ensure!(
                checkpoint["status"] == "captured"
                    && current["capsule_ref"] == checkpoint["capsule_ref"]
                    && current["checkpoint_evidence_ref"] == checkpoint["evidence_ref"]
                    && checkpoint["kernel_generation"]
                        .as_u64()
                        .is_some_and(|previous| previous < generation),
                "auto_restore_generation_fence"
            );
        }
        match self.store_evidence(&db, chat, AUTO, &current, None) {
            Ok(result) => Ok(result),
            Err(_) => {
                current["persistence"] =
                    json!({"status":"failed","error":"auto_restore_receipt_write_failed"});
                Ok(current)
            }
        }
    }

    fn status(&self, chat: &str, policy: Value) -> Result<Value> {
        let (checkpoint, auto) = {
            let db = self.continuity_db()?;
            let checkpoint = self
                .checkpoint_record(&db, chat)
                .unwrap_or_else(|_| Some(unavailable(chat, CHECKPOINT, None)));
            let auto = match self.evidence(&db, chat, AUTO, None) {
                Ok(Some(record)) => Some(
                    self.read_evidence(chat, AUTO, &record)
                        .unwrap_or_else(|_| unavailable(chat, AUTO, Some(&record.reference))),
                ),
                Ok(None) => None,
                Err(_) => Some(unavailable(chat, AUTO, None)),
            };
            (checkpoint, auto)
        };
        let latest = self.latest(chat).unwrap_or_else(|_| {
            Some(json!({"status":"unavailable","error":"capsule_lineage_invalid"}))
        });
        Ok(
            json!({"schema":"variant1.kernel-continuity.v1","runtime_chat_id":chat,"policy":policy,
            "latest_checkpoint":checkpoint,"latest_recoverable_checkpoint":checkpoint.as_ref().and_then(recoverable),
            "latest_auto_restore":auto,"latest_capsule":latest}),
        )
    }

    pub fn continuity_status(&self, chat: &str) -> Result<Value> {
        self.status(chat, self.policy(chat)?)
    }
}
