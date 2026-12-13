use super::*;
use std::collections::HashSet;

fn names(value: &Value) -> Result<Vec<String>> {
    let mut names: Vec<String> =
        serde_json::from_value(value.clone()).context("capsule_restore_unknown_effect")?;
    names.sort_unstable();
    Ok(names)
}

impl CapsuleStore<'_> {
    pub fn prepare_restore(
        &self,
        ctx: &CapsuleContext,
        reference: &str,
        registry: &Value,
        require_compatible: bool,
    ) -> Result<RestorePlan> {
        self.plan_restore(ctx, reference, registry, require_compatible, None)
    }

    pub fn prepare_fork(
        &self,
        source_chat: &str,
        target: &CapsuleContext,
        reference: &str,
        registry: &Value,
        created: bool,
    ) -> Result<RestorePlan> {
        scope(source_chat)?;
        ensure!(target.chat_id != source_chat, "capsule_fork_target_invalid");
        self.plan_restore(
            target,
            reference,
            registry,
            true,
            Some((source_chat, created)),
        )
    }

    fn plan_restore(
        &self,
        ctx: &CapsuleContext,
        reference: &str,
        registry: &Value,
        require_compatible: bool,
        fork: Option<(&str, bool)>,
    ) -> Result<RestorePlan> {
        ctx.require_live()?;
        self.cursor(ctx)?;
        ensure!(
            !ctx.workspace_digest.is_empty(),
            "capsule_workspace_required"
        );
        let source = fork.map_or(ctx.chat_id.as_str(), |(name, _)| name);
        let saved = self.load(source, reference, false)?;
        let compatibility = codec::compatibility(&saved, ctx, registry)?;
        ensure!(
            !require_compatible || compatibility["restorable"] == true,
            "capsule_incompatible"
        );
        let prior_pointer = self.head(&ctx.chat_id)?.map(|h| h.pointer);
        let skipped: Vec<String> = if require_compatible {
            serde_json::from_value(compatibility["skipped_names"].clone())?
        } else {
            Vec::new()
        };
        let selected: HashSet<&str> = saved
            .entries
            .iter()
            .filter(|e| skipped.binary_search(&e.name).is_err())
            .map(|e| e.name.as_str())
            .collect();
        let mut values = Vec::new();
        let mut expected_names = Vec::new();
        let mut grants = Vec::new();
        for entry in &saved.entries {
            let bytes = self.read_value(source, entry)?;
            if selected.contains(entry.name.as_str()) {
                let mut value = serde_json::to_value(entry)?;
                let object = value.as_object_mut().context("capsule_manifest_invalid")?;
                object.remove("artifact_ref");
                if !selected.contains(entry.alias_of.as_str()) {
                    object.remove("alias_of");
                }
                if let Some(links) = object
                    .get_mut("requirements")
                    .and_then(|v| v.get_mut("container_links_v1"))
                    .and_then(Value::as_array_mut)
                {
                    links.retain(|row| {
                        row[1]
                            .as_str()
                            .is_some_and(|owner| selected.contains(owner))
                    });
                }
                object.insert("data_b64".into(), STANDARD.encode(&bytes).into());
                values.push(value);
                expected_names.push(entry.name.clone());
            }
            if fork.is_some() {
                grants.push((entry, bytes));
            }
        }
        let request = json!({"schema":WORKER,"values":values});
        ensure!(
            serde_json::to_vec(&request)?.len() <= MAX_WORKER_RESPONSE_BYTES,
            "capsule_response_too_large"
        );
        let fork = if let Some((source, created)) = fork {
            let mut granted = vec![reference.to_owned()];
            for (entry, data) in grants {
                let target = self
                    .artifacts
                    .put_bytes(
                        &data,
                        codec::media(&entry.serializer)?,
                        VALUE_ROLE,
                        &ctx.chat_id,
                    )
                    .context("capsule_grant_failed")?;
                ensure!(entry.artifact_ref == target, "capsule_integrity_error");
                granted.push(target);
            }
            let manifest =
                self.artifacts
                    .read_bytes_bounded(reference, source, MAX_MANIFEST as u64)?;
            let target = self
                .artifacts
                .put_bytes(&manifest, JSON, MANIFEST_ROLE, &ctx.chat_id)
                .context("capsule_grant_failed")?;
            ensure!(target == reference, "capsule_integrity_error");
            Some(
                json!({"schema":"variant1.kernel-capsule-fork.v1","source_runtime_chat_id":source,"target_runtime_chat_id":ctx.chat_id,
                "capsule_ref":reference,"created_capsule":created,"granted_artifact_refs":granted}),
            )
        } else {
            None
        };
        expected_names.sort_unstable();
        let origin_generation = saved.manifest["kernel_generation"]
            .as_u64()
            .context("capsule_manifest_invalid")?;
        Ok(RestorePlan {
            request,
            compatibility,
            origin_generation,
            ctx: ctx.clone(),
            manifest: saved.manifest,
            prior_pointer,
            expected_names,
            skipped,
            fork,
        })
    }

    pub fn complete_restore(&self, plan: RestorePlan, response: &Value) -> Result<Value> {
        ensure!(
            response["schema"] == WORKER
                && response["namespace_reinstalled"] == true
                && response["error"].is_null()
                && names(&response["restored_names"])? == plan.expected_names,
            "capsule_restore_unknown_effect"
        );
        let removed = names(&response["removed_names"])?;
        let lineage = match self.publish(
            &plan.ctx,
            &plan.manifest,
            "restore",
            plan.prior_pointer.as_deref(),
        ) {
            Ok(pointer) => json!({"persisted":true,"ref":pointer,"error":null}),
            Err(_) => json!({"persisted":false,"ref":null,"error":"capsule_lineage_write_failed"}),
        };
        let result = json!({"schema":"variant1.kernel-capsule-restore.v1","runtime_chat_id":plan.ctx.chat_id,
            "capsule_ref":plan.manifest["artifact_ref"],"kernel_generation":plan.ctx.generation,
            "restored_names":plan.expected_names,"removed_names":removed,"namespace_reinstalled":true,"skipped_names":plan.skipped,
            "compatibility":plan.compatibility,"lineage":lineage});
        if let Some(mut fork) = plan.fork {
            fork["restore"] = result;
            return Ok(fork);
        }
        Ok(result)
    }
}
