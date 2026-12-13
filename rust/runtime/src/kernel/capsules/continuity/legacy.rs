use super::*;
use crate::kernel::legacy::legacy_runtime;
use std::path::Path;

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
                manifest["catalog_release_id"] == ctx.catalog_release_id
                    && manifest["environment_digest"] == ctx.environment_digest
                    && manifest["runtime_profile_id"] == ctx.profile_id
                    && manifest["workspace_digest"] == ctx.workspace_digest,
                "legacy_checkpoint_target_mismatch"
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
        target: Option<&CapsuleContext>,
    ) -> Result<Option<Value>> {
        let runtime = legacy_runtime(root, chat)?.unwrap_or_default();
        let generation = runtime["kernel_generation"].as_u64().unwrap_or_default();
        let previous = checkpoint["kernel_generation"].as_u64().unwrap_or_default();
        let captured = checkpoint["status"] == "captured";
        let reason = if captured && previous >= generation {
            if previous > generation && self.signed_checkpoint(chat, checkpoint)? {
                return Ok(None);
            }
            if self
                .check_legacy_capsule(&runtime, checkpoint, target, false)
                .is_ok()
            {
                return Ok(None);
            }
            "legacy_checkpoint_identity_unverified"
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
