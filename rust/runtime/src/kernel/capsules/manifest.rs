use super::*;
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

fn allowed_name(name: &str) -> bool {
    static IDENT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[_\p{XID_Start}]\p{XID_Continue}*$").unwrap());
    !name.starts_with("__")
        && !name.starts_with("_variant1")
        && IDENT.is_match(name)
        && !matches!(
            name,
            "_" | "display"
                | "clear_output"
                | "tools"
                | "toolbelt"
                | "Variant1CapabilityError"
                | "Variant1CapabilityFailure"
                | "False"
                | "None"
                | "True"
                | "and"
                | "as"
                | "assert"
                | "async"
                | "await"
                | "break"
                | "class"
                | "continue"
                | "def"
                | "del"
                | "elif"
                | "else"
                | "except"
                | "finally"
                | "for"
                | "from"
                | "global"
                | "if"
                | "import"
                | "in"
                | "is"
                | "lambda"
                | "nonlocal"
                | "not"
                | "or"
                | "pass"
                | "raise"
                | "return"
                | "try"
                | "while"
                | "with"
                | "yield"
        )
}

impl Entry {
    pub(super) fn verify_payload(&self, data: &[u8]) -> Result<()> {
        ensure!(
            data.len() as u64 == self.bytes && format!("{:x}", Sha256::digest(data)) == self.sha256,
            "capsule_integrity_error"
        );
        match self.serializer.as_str() {
            "text.utf8.v1" => {
                std::str::from_utf8(data).context("capsule_text_invalid")?;
            }
            "dataclass.fields.v1" => {
                let document = parse_payload(data).context("capsule_dataclass_invalid")?;
                ensure!(
                    document["schema"] == "variant1.dataclass-fields.v1"
                        && document["module"] == self.requirements["module"]
                        && document["qualname"] == self.requirements["qualname"]
                        && document["fields"].is_array(),
                    "capsule_dataclass_invalid"
                );
            }
            _ => (),
        }
        Ok(())
    }

    fn validate(&self, descriptor: &Value, prior: &HashMap<&str, &Entry>) -> Result<()> {
        ensure!(
            allowed_name(&self.name)
                && !prior.contains_key(self.name.as_str())
                && !self.type_name.is_empty(),
            "capsule_value_name_invalid"
        );
        ensure!(
            strict_ref(&self.artifact_ref)
                && self.artifact_ref == format!("artifact://sha256/{}", self.sha256),
            "capsule_integrity_error"
        );
        ensure!(self.bytes <= MAX_VALUE_BYTES, "capsule_value_too_large");
        let req = &self.requirements;
        ensure!(
            descriptor["available"] == true
                && req["serializer_revision"] == descriptor["revision"]
                && req["packages"] == descriptor["packages"]
                && req["portable"] == descriptor["portable"],
            "capsule_serializer_unsupported"
        );
        if self.serializer == "dataclass.fields.v1" {
            required(req, "module")?;
            required(req, "qualname")?;
            required(req, "python_major_minor")?;
            ensure!(
                req["workspace_sensitive"] == true && req["environment_sensitive"] == true,
                "capsule_requirements_invalid"
            );
        }
        if !self.alias_of.is_empty() {
            let origin = prior
                .get(self.alias_of.as_str())
                .context("capsule_alias_invalid")?;
            ensure!(
                origin.serializer == self.serializer
                    && origin.type_name == self.type_name
                    && origin.sha256 == self.sha256
                    && origin.bytes == self.bytes,
                "capsule_alias_invalid"
            );
        }
        if let Some(links) = req.get("container_links_v1") {
            ensure!(
                self.alias_of.is_empty()
                    && matches!(self.serializer.as_str(), "json.strict.v1" | "tuple.tree.v1"),
                "capsule_container_link_invalid"
            );
            let mut indexes = HashSet::new();
            for row in links.as_array().context("capsule_container_link_invalid")? {
                ensure!(
                    row.as_array().is_some_and(|v| v.len() == 3),
                    "capsule_container_link_invalid"
                );
                let index = row[0].as_u64().context("capsule_container_link_invalid")?;
                let owner = row[1].as_str().context("capsule_container_link_invalid")?;
                let slot = row[2].as_u64().context("capsule_container_link_invalid")?;
                ensure!(
                    index < 1_000_000
                        && slot < 1_000_000
                        && indexes.insert(index)
                        && ((owner == self.name && slot < index)
                            || prior.get(owner).is_some_and(|e| e.alias_of.is_empty()
                                && matches!(
                                    e.serializer.as_str(),
                                    "json.strict.v1" | "tuple.tree.v1"
                                ))),
                    "capsule_container_link_invalid"
                );
            }
        }
        Ok(())
    }
}

pub(super) fn validate_manifest(value: &Value) -> Result<Vec<Entry>> {
    ensure!(
        value["schema"] == MANIFEST && value.get("artifact_ref").is_none(),
        "capsule_manifest_invalid"
    );
    scope(required(value, "runtime_chat_id")?)?;
    required(value, "capsule_id")?;
    required(value, "workspace_digest")?;
    required(&value["python"], "major_minor")?;
    required(&value["platform"], "system")?;
    ensure!(
        value["environment_digest"].is_string()
            && value["created_at"]
                .as_f64()
                .is_some_and(|v| v > 0.0 && v.is_finite())
            && value["kernel_generation"].as_u64().is_some_and(|n| n > 0)
            && (value["parent_capsule_ref"].is_null()
                || value["parent_capsule_ref"].as_str().is_some_and(strict_ref)),
        "capsule_manifest_invalid"
    );
    let cursor = &value["cell_cursor"];
    ensure!(
        cursor.is_null()
            || (cursor["sequence"].as_u64().is_some_and(|v| v > 0)
                && required(cursor, "execution_id").is_ok()),
        "capsule_manifest_invalid"
    );
    let app_version = required(value, "app_version")?;
    let app_digest = digest(&json!({"name":"VARIANT-1","version":app_version}))?;
    ensure!(
        value["app_digest"] == app_digest
            && value["app"]
                == json!({"name":"VARIANT-1","version":app_version,"digest":app_digest})
            && value["python_digest"] == digest(&value["python"])?
            && value["platform_digest"] == digest(&value["platform"])?
            && value["catalog_digest"]
                == catalog(
                    value["catalog_release_id"]
                        .as_str()
                        .context("capsule_manifest_invalid")?
                ),
        "capsule_identity_invalid"
    );
    let runtime = profile(required(value, "runtime_profile_id")?)?;
    ensure!(
        value["runtime_profile"] == runtime && value["runtime_profile_digest"] == runtime["digest"],
        "capsule_profile_invalid"
    );
    let registry = &value["serializer_registry"];
    let descriptors = codec::descriptors(registry, true)?;
    let (supported, unsupported) = codec::availability(registry)?;
    ensure!(
        value["supported_serializers"] == json!(supported)
            && value["unsupported_serializers"] == json!(unsupported),
        "capsule_serializer_registry_invalid"
    );
    let excluded = value["excluded_values"]
        .as_array()
        .context("capsule_manifest_invalid")?;
    ensure!(excluded.len() <= MAX_EXCLUDED, "capsule_exclusion_limit");
    for row in excluded {
        ensure!(
            row["name"].is_string() && row["type"].is_string() && row["reason"].is_string(),
            "capsule_exclusion_invalid"
        );
    }
    let values = value["values"]
        .as_array()
        .context("capsule_manifest_invalid")?;
    ensure!(values.len() <= MAX_VALUES, "capsule_value_limit");
    let refs = value["artifact_refs"]
        .as_array()
        .context("capsule_manifest_invalid")?;
    ensure!(refs.len() == values.len(), "capsule_manifest_invalid");
    let entries: Vec<Entry> =
        serde_json::from_value(value["values"].clone()).context("capsule_manifest_invalid")?;
    let mut prior = HashMap::new();
    let mut total = 0;
    for (entry, reference) in entries.iter().zip(refs) {
        ensure!(*reference == entry.artifact_ref, "capsule_manifest_invalid");
        let descriptor = descriptors
            .get(entry.serializer.as_str())
            .context("capsule_serializer_unsupported")?;
        entry.validate(descriptor, &prior)?;
        if entry.serializer == "dataclass.fields.v1" {
            ensure!(
                entry.requirements["python_major_minor"] == value["python"]["major_minor"],
                "capsule_requirements_invalid"
            );
        }
        total += entry.bytes;
        ensure!(total <= MAX_TOTAL_BYTES, "capsule_total_too_large");
        prior.insert(entry.name.as_str(), entry);
    }
    Ok(entries)
}

impl CapsuleStore<'_> {
    pub(super) fn read_value(&self, chat: &str, entry: &Entry) -> Result<Vec<u8>> {
        let metadata = self
            .artifacts
            .stat(&entry.artifact_ref, Some(chat), false)
            .context("capsule_value_unavailable")?;
        ensure!(
            metadata.sha256 == entry.sha256
                && metadata.bytes == entry.bytes
                && entry.bytes <= MAX_VALUE_BYTES,
            "capsule_integrity_error"
        );
        self.artifacts
            .stat_semantic(
                &entry.artifact_ref,
                chat,
                codec::media(&entry.serializer)?,
                VALUE_ROLE,
            )
            .context("capsule_role_invalid")?;
        let data = self
            .artifacts
            .read_bytes_bounded(&entry.artifact_ref, chat, entry.bytes)?;
        entry.verify_payload(&data)?;
        Ok(data)
    }

    pub(super) fn load(&self, chat: &str, reference: &str, verify: bool) -> Result<Saved> {
        scope(chat)?;
        ensure!(strict_ref(reference), "capsule_identity_required");
        let mut manifest = self.read_json(chat, reference, MANIFEST_ROLE, MAX_MANIFEST)?;
        let entries = validate_manifest(&manifest)?;
        if verify {
            for entry in &entries {
                self.read_value(chat, entry)?;
            }
        }
        manifest["artifact_ref"] = reference.into();
        Ok(Saved { manifest, entries })
    }
}
