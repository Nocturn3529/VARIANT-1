use super::*;
use std::collections::HashSet;

fn names(value: &Value) -> Result<Vec<String>> {
    let mut names: Vec<String> =
        serde_json::from_value(value.clone()).context("capsule_restore_unknown_effect")?;
    names.sort_unstable();
    Ok(names)
}

pub(super) fn require_head(
    db: &Connection,
    chat: &str,
    generation: u64,
    cursor: &Value,
) -> Result<()> {
    let (current, pending): (bool, bool) = db.query_row(
        "WITH head AS (
             SELECT sequence,execution_id,kernel_generation,status FROM kernel_cell_ledger
             WHERE chat_id=?1 ORDER BY sequence DESC LIMIT 1
         )
         SELECT CASE WHEN ?3 THEN NOT EXISTS(SELECT 1 FROM head)
                     ELSE EXISTS(SELECT 1 FROM head WHERE sequence=?4 AND execution_id=?5
                          AND kernel_generation<=?2 AND status!='unknown_effect') END,
                EXISTS(SELECT 1 FROM kernel_cell_admission a
                       WHERE json_extract(a.payload_json,'$.chat_id')=?1 AND NOT EXISTS(
                           SELECT 1 FROM kernel_cell_ledger l
                           WHERE l.execution_id=a.execution_id AND l.chat_id=?1))",
        rusqlite::params![
            chat,
            generation,
            cursor.is_null(),
            cursor["sequence"].as_u64(),
            cursor["execution_id"].as_str()
        ],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    ensure!(current, "auto_restore_checkpoint_stale");
    ensure!(!pending, "auto_restore_admission_unsettled");
    Ok(())
}

impl CapsuleStore<'_> {
    pub(in crate::kernel) fn require_current_cursor(&self, plan: &RestorePlan) -> Result<()> {
        ensure!(
            plan.manifest["runtime_chat_id"] == plan.ctx.chat_id,
            "auto_restore_identity_mismatch"
        );
        require_head(
            &*self.connection()?,
            &plan.ctx.chat_id,
            plan.origin_generation,
            &plan.manifest["cell_cursor"],
        )
    }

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_matches_the_latest_chat_effect_not_the_reserved_generation() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("../ledger.sql"))?;
        db.execute_batch(
            r#"INSERT INTO kernel_generation_watermark VALUES ('chat',9);
               INSERT INTO kernel_cell_admission VALUES ('foreign','worker','{"chat_id":"other","kernel_generation":10}',1);"#,
        )?;
        let check = |generation, cursor: &Value| require_head(&db, "chat", generation, cursor);
        let append = |sequence: u64,
                      id: &str,
                      chat: &str,
                      generation: u64,
                      status: &str|
         -> Result<()> {
            db.execute(
                "INSERT INTO kernel_cell_ledger(
                     sequence,execution_id,chat_id,run_id,outer_tool_call_id,kernel_generation,
                     workspace_revision,workspace_fingerprint,workspace_root_ids_json,work_scope_json,
                     source_ref,source_sha256,result_ref,result_sha256,status,execution_count,
                     started_at,completed_at,duration_ms,error_code,created_at
                 ) VALUES (?1,?2,?3,'run','call',?4,0,'','[]','{}','','','','',?5,0,1,1,0,'',1)",
                rusqlite::params![sequence, id, chat, generation, status],
            )?;
            Ok(())
        };
        let head = json!({"sequence":1,"execution_id":"first"});
        check(1, &Value::Null)?;
        assert!(check(1, &head).is_err());
        db.execute_batch(
            r#"INSERT INTO kernel_cell_admission VALUES ('first','worker','{"chat_id":"chat","kernel_generation":2}',1);"#,
        )?;
        append(1, "first", "chat", 2, "ok")?;
        append(2, "unrelated", "other", 12, "unknown_effect")?;
        check(2, &head)?;
        check(4, &head)?;
        assert!(check(1, &head).is_err());
        assert!(check(2, &Value::Null).is_err());
        assert!(check(2, &json!({"sequence":1,"execution_id":"unrelated"})).is_err());
        assert!(check(2, &json!({"sequence":2,"execution_id":"first"})).is_err());
        db.execute_batch(
            r#"INSERT INTO kernel_cell_admission VALUES ('unsettled','worker','{"chat_id":"chat","kernel_generation":5}',1);"#,
        )?;
        assert_eq!(
            check(4, &head).unwrap_err().to_string(),
            "auto_restore_admission_unsettled"
        );
        append(3, "unsettled", "chat", 5, "ok")?;
        assert!(check(4, &head).is_err());
        let recent = json!({"sequence":3,"execution_id":"unsettled"});
        check(5, &recent)?;
        append(4, "later", "chat", 5, "ok")?;
        assert!(check(5, &recent).is_err());
        append(5, "lost", "chat", 6, "unknown_effect")?;
        assert!(check(6, &json!({"sequence":5,"execution_id":"lost"})).is_err());
        Ok(())
    }
}
