use super::*;
use std::collections::HashMap;

fn decode_entry(row: &Value, known: &HashMap<&str, &Entry>) -> Result<(Entry, Option<Vec<u8>>)> {
    let bytes = row["bytes"].as_u64().context("capsule_protocol_error")?;
    ensure!(bytes <= MAX_VALUE_BYTES, "capsule_value_too_large");
    let sha256 = required(row, "sha256")?.to_owned();
    let entry = Entry {
        name: required(row, "name")?.to_owned(),
        type_name: required(row, "type")?.to_owned(),
        serializer: required(row, "serializer")?.to_owned(),
        artifact_ref: format!("artifact://sha256/{sha256}"),
        bytes,
        sha256,
        requirements: row["requirements"].clone(),
        alias_of: row
            .get("alias_of")
            .map(|v| v.as_str().context("capsule_alias_invalid"))
            .transpose()?
            .unwrap_or_default()
            .to_owned(),
    };
    let data = if row["reused"] == true {
        let previous = known
            .get(entry.name.as_str())
            .context("capsule_incremental_reference_invalid")?;
        ensure!(
            row.get("data_b64").is_none()
                && row["artifact_ref"] == previous.artifact_ref
                && previous.artifact_ref == entry.artifact_ref
                && previous.serializer == entry.serializer
                && previous.bytes == bytes
                && previous.sha256 == entry.sha256,
            "capsule_incremental_reference_invalid"
        );
        None
    } else {
        ensure!(
            row.get("reused").is_none_or(|v| v == false) && row.get("artifact_ref").is_none(),
            "capsule_protocol_error"
        );
        let encoded = row["data_b64"].as_str().context("capsule_protocol_error")?;
        ensure!(
            encoded.len() as u64 == bytes.div_ceil(3) * 4,
            "capsule_integrity_error"
        );
        let data = STANDARD.decode(encoded).context("capsule_protocol_error")?;
        entry.verify_payload(&data)?;
        Some(data)
    };
    Ok((entry, data))
}

impl CapsuleStore<'_> {
    pub fn prepare_capture(&self, ctx: &CapsuleContext) -> Result<CapturePlan> {
        ctx.require_live()?;
        ensure!(
            !ctx.workspace_digest.is_empty(),
            "capsule_workspace_required"
        );
        let head = self.head(&ctx.chat_id)?;
        let prior_pointer = head.as_ref().map(|v| v.pointer.clone());
        let previous = head.map(|v| v.saved);
        let known = previous
            .as_ref()
            .map_or(&[][..], |saved| saved.entries.as_slice());
        let request = json!({"schema":"variant1.kernel-capsule-capture-request.v1","limits":worker_limits(),"known_values":known});
        Ok(CapturePlan {
            request,
            ctx: ctx.clone(),
            previous,
            prior_pointer,
            cursor: self.cursor(ctx)?,
        })
    }

    pub fn commit_capture(&self, plan: CapturePlan, response: &Value) -> Result<Value> {
        let CapturePlan {
            ctx,
            previous,
            prior_pointer,
            cursor,
            ..
        } = plan;
        ensure!(
            response["schema"] == WORKER,
            "capsule_worker_schema_unsupported"
        );
        if response["error"].is_object() {
            let code = response["error"]["code"]
                .as_str()
                .filter(|v| {
                    v.starts_with("capsule_")
                        && v.len() <= 128
                        && v.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
                })
                .unwrap_or("capsule_worker_error");
            bail!("{code}");
        }
        ensure!(
            serde_json::to_vec(response)?.len() <= MAX_WORKER_RESPONSE_BYTES,
            "capsule_response_too_large"
        );
        let raw = response["values"]
            .as_array()
            .context("capsule_protocol_error")?;
        let excluded = response["excluded"]
            .as_array()
            .context("capsule_protocol_error")?;
        ensure!(raw.len() <= MAX_VALUES, "capsule_value_limit");
        ensure!(excluded.len() <= MAX_EXCLUDED, "capsule_exclusion_limit");
        let excluded: Vec<_> = excluded
            .iter()
            .map(|row| json!({"name":row["name"],"type":row["type"],"reason":row["reason"]}))
            .collect();
        let known: HashMap<_, _> = previous
            .iter()
            .flat_map(|s| &s.entries)
            .map(|e| (e.name.as_str(), e))
            .collect();
        let mut entries = Vec::with_capacity(raw.len());
        let mut payloads = Vec::with_capacity(raw.len());
        let mut total = 0;
        let mut reused = 0;
        for row in raw {
            let (entry, bytes) = decode_entry(row, &known)?;
            total += entry.bytes;
            ensure!(total <= MAX_TOTAL_BYTES, "capsule_total_too_large");
            if bytes.is_none() {
                reused += 1;
            }
            entries.push(entry);
            payloads.push(bytes);
        }
        let app_digest = digest(&json!({"name":"VARIANT-1","version":APP}))?;
        let runtime = ctx.runtime()?;
        let registry = &response["serializer_registry"];
        let (supported, unsupported) = codec::availability(registry)?;
        let refs: Vec<_> = entries.iter().map(|e| &e.artifact_ref).collect();
        let parent = previous.as_ref().map(|s| &s.manifest["artifact_ref"]);
        let identity = u128::from_be_bytes(random::<16>()?);
        let incremental = json!({"known_values":known.len(),"reused_values":reused,"materialized_values":entries.len()-reused});
        ensure!(
            response
                .get("incremental")
                .is_none_or(|v| v == &incremental),
            "capsule_incremental_reference_invalid"
        );
        let mut manifest = json!({"schema":MANIFEST,"capsule_id":format!("capsule_{identity:032x}"),"runtime_chat_id":ctx.chat_id,
            "created_at":now()?,"app_version":APP,"app":{"name":"VARIANT-1","version":APP,"digest":app_digest},"app_digest":app_digest,
            "python":response["python"],"python_digest":digest(&response["python"])?,
            "platform":response["platform"],"platform_digest":digest(&response["platform"])?,
            "environment_digest":ctx.environment_digest,"catalog_release_id":ctx.catalog_release_id,"catalog_digest":catalog(&ctx.catalog_release_id),
            "workspace_digest":ctx.workspace_digest,"kernel_generation":ctx.generation,"cell_cursor":cursor,
            "values":entries,"excluded_values":excluded,"artifact_refs":refs,"parent_capsule_ref":parent,"incremental":incremental,
            "serializer_registry":registry,"runtime_profile_id":ctx.profile_id,"runtime_profile_digest":runtime["digest"],"runtime_profile":runtime,
            "compatibility_at_creation":"compatible","compatibility":{"verdict":"compatible","evaluated_against":"capture_runtime"},
            "supported_serializers":supported,"unsupported_serializers":unsupported});
        ensure!(
            canonical(manifest.clone())?.len() <= MAX_MANIFEST,
            "capsule_manifest_too_large"
        );
        manifest::validate_manifest(&manifest)?;
        ensure!(self.cursor(&ctx)? == cursor, "capsule_capture_stale");
        for (entry, bytes) in entries.iter().zip(payloads) {
            if let Some(data) = bytes {
                let reference = self
                    .artifacts
                    .put_bytes(
                        &data,
                        codec::media(&entry.serializer)?,
                        VALUE_ROLE,
                        &ctx.chat_id,
                    )
                    .context("capsule_artifact_write_failed")?;
                ensure!(reference == entry.artifact_ref, "capsule_integrity_error");
            } else {
                self.read_value(&ctx.chat_id, entry)?;
            }
        }
        let reference = self
            .artifacts
            .put_json(&manifest, MANIFEST_ROLE, &ctx.chat_id)
            .context("capsule_manifest_write_failed")?;
        manifest["artifact_ref"] = reference.into();
        self.publish(&ctx, &manifest, "capture", prior_pointer.as_deref())
            .context("capsule_lineage_write_failed")?;
        Ok(manifest)
    }
}
