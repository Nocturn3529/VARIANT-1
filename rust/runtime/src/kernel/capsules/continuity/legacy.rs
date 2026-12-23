use super::*;
use crate::kernel::legacy::legacy_runtime;
use std::path::Path;

fn legacy_environment(runtime: &Value, ctx: &mut CapsuleContext, version: &str) -> Result<()> {
    let release = &ctx.catalog_release_id;
    if release.is_empty() || runtime["catalog_release_id"] != *release {
        return Ok(());
    }
    let package: Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../package.json"
    )))?;
    let app = required(&package, "version")?;
    let (system, machine) = codec::native_platform();
    let python = version.replace('.', ", ");
    for payload in [
        format!("{system}\0{machine}\0({python})\0{app}"),
        format!("{app}\0{release}\0worker.ipython.v2"),
    ] {
        let expected = format!("{:x}", Sha256::digest(payload.as_bytes()));
        if runtime["environment_digest"] == expected {
            ctx.environment_digest = expected;
            break;
        }
    }
    Ok(())
}

impl CapsuleStore<'_> {
    fn scoped_receipt(&self, chat: &str, role: &str) -> Result<Option<Value>> {
        let Some(item) = self.artifacts.list_scope(chat, 1, role)?.pop() else {
            return Ok(None);
        };
        let record = Evidence {
            ordinal: 0,
            created: item.created_at,
            reference: item.artifact_ref,
        };
        self.read_evidence(chat, role, &record).map(Some)
    }

    fn check_legacy_capsule(
        &self,
        runtime: &Value,
        checkpoint: &Value,
        target: Option<&CapsuleContext>,
        verify_values: bool,
    ) -> Result<()> {
        let chat = required(runtime, "chat_id")?;
        let generation = runtime["kernel_generation"]
            .as_u64()
            .context("legacy_generation_missing")?;
        ensure!(
            generation > 0
                && checkpoint["status"] == "captured"
                && checkpoint["runtime_chat_id"] == chat
                && checkpoint["kernel_generation"] == generation,
            "legacy_checkpoint_generation_mismatch"
        );
        let capsule = required(checkpoint, "capsule_ref")?;
        let manifest = self.load(chat, capsule, verify_values)?.manifest;
        ensure!(
            manifest["runtime_chat_id"] == chat
                && manifest["kernel_generation"] == generation
                && manifest["catalog_release_id"] == runtime["catalog_release_id"]
                && manifest["environment_digest"] == runtime["environment_digest"],
            "legacy_checkpoint_identity_mismatch"
        );
        if let Some(ctx) = target {
            ensure!(
                manifest["catalog_release_id"] == ctx.catalog_release_id,
                "legacy_checkpoint_catalog_mismatch"
            );
            ensure!(
                manifest["environment_digest"] == ctx.environment_digest,
                "legacy_checkpoint_environment_mismatch"
            );
            ensure!(
                manifest["runtime_profile_id"] == ctx.profile_id,
                "legacy_checkpoint_profile_mismatch"
            );
            ensure!(
                manifest["workspace_digest"] == ctx.workspace_digest,
                "legacy_checkpoint_workspace_mismatch"
            );
        }
        let db = self.connection()?;
        let cursor = db
            .query_row(
                "SELECT sequence,execution_id,status FROM kernel_cell_ledger
             WHERE chat_id=? AND kernel_generation=? ORDER BY sequence DESC LIMIT 1",
                params![chat, generation],
                |row| {
                    Ok((
                        row.get::<_, u64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?;
        ensure!(
            cursor.is_some_and(|(sequence, id, status)| status != "unknown_effect"
                && manifest["cell_cursor"]["sequence"] == sequence
                && manifest["cell_cursor"]["execution_id"] == id),
            "legacy_checkpoint_cursor_mismatch"
        );
        if target.is_some() {
            let newer: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM kernel_cell_ledger WHERE chat_id=? AND kernel_generation>?)",
                params![chat,generation], |row|row.get(0),
            )?;
            ensure!(!newer, "legacy_checkpoint_cursor_stale");
        }
        Ok(())
    }

    fn recovery_candidate(&self, chat: &str, runtime: &Value) -> Result<Option<Value>> {
        let Some(candidate) = self.scoped_receipt(chat, CHECKPOINT)? else {
            return Ok(None);
        };
        if candidate["status"] != "captured"
            || candidate["kernel_generation"] != runtime["kernel_generation"]
        {
            return Ok(None);
        }
        let intent = self
            .scoped_receipt(chat, ATTEMPT)?
            .context("legacy_checkpoint_attempt_missing")?;
        ensure!(
            intent["evidence_ref"] == candidate["attempt_ref"],
            "legacy_checkpoint_attempt_mismatch"
        );
        for key in [
            "capsule_ref",
            "kernel_generation",
            "boundary",
            "previous_recoverable",
        ] {
            ensure!(
                intent[key] == candidate[key],
                "legacy_checkpoint_attempt_mismatch"
            );
        }
        self.check_legacy_capsule(runtime, &candidate, None, true)?;
        Ok(recoverable(&candidate))
    }

    fn signed_checkpoint(&self, chat: &str, checkpoint: &Value) -> Result<bool> {
        let db = self.continuity_db()?;
        Ok(self
            .evidence(
                &db,
                chat,
                CHECKPOINT,
                Some(required(checkpoint, "evidence_ref")?),
            )?
            .is_some_and(|item| item.ordinal > 0))
    }

    pub(in crate::kernel) fn check_explicit_recovery(
        &self,
        root: &Path,
        chat: &str,
        reference: &str,
    ) -> Result<()> {
        let checkpoint = self.latest_checkpoint(chat)?.unwrap_or_default();
        if let Some(recovery) = self.legacy_recovery(root, chat, &checkpoint, None)? {
            ensure!(
                recovery["recovery_candidate"]["capsule_ref"] == reference
                    || (checkpoint["status"] == "captured"
                        && checkpoint["capsule_ref"] == reference
                        && self.signed_checkpoint(chat, &checkpoint)?),
                "legacy_recovery_generation_mismatch"
            );
        }
        Ok(())
    }

    pub(in crate::kernel) fn legacy_recovery(
        &self,
        root: &Path,
        chat: &str,
        checkpoint: &Value,
        target: Option<(&mut CapsuleContext, Option<&str>)>,
    ) -> Result<Option<Value>> {
        let runtime = legacy_runtime(root, chat)?.unwrap_or_default();
        let generation = runtime["kernel_generation"].as_u64().unwrap_or_default();
        let previous = checkpoint["kernel_generation"].as_u64().unwrap_or_default();
        let captured = checkpoint["status"] == "captured";
        let reason = if captured && previous >= generation {
            if previous > generation && self.signed_checkpoint(chat, checkpoint)? {
                return Ok(None);
            }
            let context = if let Some((ctx, version)) = target {
                if let Some(version) = version {
                    legacy_environment(&runtime, ctx, version)?;
                }
                Some(&*ctx)
            } else {
                None
            };
            match self.check_legacy_capsule(&runtime, checkpoint, context, false) {
                Ok(()) => return Ok(None),
                Err(error) => error
                    .downcast_ref::<&'static str>()
                    .copied()
                    .filter(|reason| {
                        matches!(
                            *reason,
                            "legacy_checkpoint_catalog_mismatch"
                                | "legacy_checkpoint_environment_mismatch"
                                | "legacy_checkpoint_profile_mismatch"
                                | "legacy_checkpoint_workspace_mismatch"
                                | "legacy_checkpoint_cursor_mismatch"
                                | "legacy_checkpoint_cursor_stale"
                        )
                    })
                    .unwrap_or("legacy_checkpoint_identity_unverified"),
            }
        } else if generation == 0 {
            return Ok(None);
        } else {
            "legacy_checkpoint_handoff_missing"
        };
        let candidate = self.recovery_candidate(chat, &runtime);
        if !captured && matches!(candidate, Ok(None)) && checkpoint["status"] != "unavailable" {
            return Ok(None);
        }
        let manual = candidate.ok().flatten();
        Ok(Some(
            json!({"status":"manual_recovery_required","reason":reason,
            "runtime_chat_id":chat,"kernel_generation":generation,"checkpoint_generation":previous,
            "recovery_candidate":manual}),
        ))
    }
}

impl CapsuleStore<'_> {
    pub(in crate::kernel) fn review_candidate(
        &self,
        chat: &str,
        status: &Value,
    ) -> Result<Option<Value>> {
        let checkpoint = &status["latest_checkpoint"];
        let auto = &status["latest_auto_restore"];
        let blocked = &auto["legacy_recovery"];
        let candidate = &blocked["recovery_candidate"];
        let policy = &status["policy"]["effective"];
        let saved = checkpoint["kernel_generation"].as_u64().unwrap_or_default();
        let attempted = auto["kernel_generation"].as_u64().unwrap_or_default();
        if policy["checkpoint_enabled"] != true
            || policy["restore_on_boot"] != true
            || checkpoint["status"] != "captured"
            || auto["status"] != "failed"
            || auto["reason"] != "legacy_checkpoint_catalog_mismatch"
            || blocked["status"] != "manual_recovery_required"
            || blocked["reason"] != auto["reason"]
            || [checkpoint, auto, blocked]
                .iter()
                .any(|v| v["runtime_chat_id"] != chat)
            || !candidate.is_object()
            || candidate != &status["latest_recoverable_checkpoint"]
            || candidate["capsule_ref"] != checkpoint["capsule_ref"]
            || auto["checkpoint_evidence_ref"] != checkpoint["evidence_ref"]
            || candidate["evidence_ref"] != checkpoint["evidence_ref"]
            || saved == 0
            || attempted <= saved
            || candidate["kernel_generation"] != saved
            || blocked["kernel_generation"] != saved
            || blocked["checkpoint_generation"] != saved
        {
            return Ok(None);
        }
        let db = self.continuity_db()?;
        let authenticated = self
            .evidence(&db, chat, AUTO, None)?
            .is_some_and(|e| e.ordinal > 0 && auto["evidence_ref"] == e.reference);
        if !authenticated || crate::kernel::Ledger::durable_generation(&db, chat)?.0 != attempted {
            return Ok(None);
        }
        Ok(Some(
            json!({"reason":auto["reason"],"capsule_ref":candidate["capsule_ref"],
            "checkpoint_generation":saved,"generation":0}),
        ))
    }

    pub(in crate::kernel) fn review_legacy_checkpoint(
        &self,
        root: &Path,
        ctx: &mut CapsuleContext,
        reference: &str,
    ) -> Result<Value> {
        let chat = ctx.chat_id.clone();
        let status = self.continuity_status(&chat)?;
        let candidate = self
            .review_candidate(&chat, &status)?
            .context("checkpoint_review_stale")?;
        let auto = &status["latest_auto_restore"];
        let checkpoint = &status["latest_checkpoint"];
        ensure!(
            candidate["capsule_ref"] == reference
                && ctx.generation.checked_sub(1) == auto["kernel_generation"].as_u64()
                && self
                    .legacy_recovery(root, &chat, checkpoint, Some((ctx, None)))?
                    .as_ref()
                    == Some(&auto["legacy_recovery"]),
            "checkpoint_review_stale"
        );
        let inspection = self.inspect(ctx, reference)?;
        let manifest = &inspection["manifest"];
        let source = required(manifest, "catalog_release_id")?;
        ensure!(
            source != ctx.catalog_release_id
                && [source, &ctx.catalog_release_id]
                    .iter()
                    .all(|s| !s.is_empty()
                        && s.len() <= 512
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))),
            "checkpoint_review_stale"
        );
        ensure!(
            inspection["compatibility"]["restorable"] == true
                && manifest["workspace_digest"] == ctx.workspace_digest
                && manifest["runtime_profile_id"] == ctx.profile_id,
            "capsule_incompatible"
        );
        let generation = checkpoint["kernel_generation"]
            .as_u64()
            .context("checkpoint_review_stale")?;
        super::super::restore::require_head(
            &*self.connection()?,
            &chat,
            generation,
            &manifest["cell_cursor"],
        )?;
        let count = |key: &str| {
            manifest[key]
                .as_array()
                .map(Vec::len)
                .context("capsule_manifest_invalid")
        };
        Ok(
            json!({"source_catalog_release_id":source,"target_catalog_release_id":ctx.catalog_release_id,
            "values":count("values")?,"excluded_values":count("excluded_values")?,
            "checkpoint_generation":generation,"target_generation":ctx.generation,
            "reason":candidate["reason"],"capsule_ref":reference,"chat_id":chat,
            "evidence_ref":checkpoint["evidence_ref"],"auto_ref":auto["evidence_ref"],"policy":status["policy"],
            "workspace_digest":ctx.workspace_digest,"environment_digest":ctx.environment_digest,"profile_id":ctx.profile_id}),
        )
    }
}
