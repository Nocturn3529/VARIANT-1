use super::*;
use std::collections::{BTreeMap, BTreeSet};

const CODECS: [(&str, &str, &[&str]); 9] = [
    (
        "arrow.ipc.v1",
        "application/vnd.apache.arrow.file",
        &["pyarrow"],
    ),
    ("bytes.v1", "application/octet-stream", &[]),
    ("dataclass.fields.v1", JSON, &[]),
    ("json.strict.v1", JSON, &[]),
    ("numpy.npy.v1", "application/x-npy", &["numpy"]),
    (
        "pandas.arrow.v1",
        "application/vnd.apache.arrow.file",
        &["pandas", "pyarrow"],
    ),
    (
        "safetensors.numpy.v1",
        "application/x-safetensors",
        &["numpy", "safetensors"],
    ),
    ("text.utf8.v1", "text/plain; charset=utf-8", &[]),
    ("tuple.tree.v1", JSON, &[]),
];

pub(super) fn media(serializer: &str) -> Result<&'static str> {
    CODECS
        .iter()
        .find(|(id, _, _)| *id == serializer)
        .map(|(_, media, _)| *media)
        .context("capsule_serializer_unsupported")
}

pub(super) fn registry(versions: &Value) -> Value {
    let rows:Vec<_>=CODECS.iter().map(|(id,media,packages)|{
        let packages:BTreeMap<_,_>=packages.iter().map(|key|(*key,versions[*key].as_str().unwrap_or(""))).collect();
        json!({"id":id,"media_type":media,"packages":packages,"revision":1,
            "available":packages.values().all(|version|!version.is_empty()),"portable":*id!="dataclass.fields.v1"})
    }).collect();
    json!({"schema":"variant1.kernel-serializer-registry.v1","serializers":rows})
}

pub(super) fn descriptors(registry: &Value, capture: bool) -> Result<BTreeMap<&str, &Value>> {
    ensure!(
        registry["schema"] == "variant1.kernel-serializer-registry.v1",
        "capsule_serializer_registry_invalid"
    );
    let rows = registry["serializers"]
        .as_array()
        .context("capsule_serializer_registry_invalid")?;
    let mut descriptors = BTreeMap::new();
    for row in rows {
        let id = required(row, "id")?;
        let (_, media, dependencies) = CODECS
            .iter()
            .find(|(key, _, _)| *key == id)
            .context("capsule_serializer_unsupported")?;
        let packages = row["packages"]
            .as_object()
            .context("capsule_serializer_registry_invalid")?;
        ensure!(
            row["media_type"] == *media
                && row["available"].is_boolean()
                && row["portable"] == (id != "dataclass.fields.v1")
                && row["revision"]
                    .as_u64()
                    .is_some_and(|rev| rev > 0 && (!capture || rev == 1))
                && packages.len() == dependencies.len()
                && dependencies.iter().all(|key| row["packages"][*key]
                    .as_str()
                    .is_some_and(|v| v.len() <= 256))
                && (row["available"] != true
                    || packages
                        .values()
                        .all(|v| v.as_str().is_some_and(|s| !s.is_empty())))
                && descriptors.insert(id, row).is_none(),
            "capsule_serializer_registry_invalid"
        );
    }
    ensure!(
        !descriptors.is_empty(),
        "capsule_serializer_registry_invalid"
    );
    Ok(descriptors)
}

pub(super) fn availability(registry: &Value) -> Result<(Vec<String>, Vec<String>)> {
    let mut supported = Vec::new();
    let mut unsupported = BTreeSet::from(["cloudpickle".to_owned()]);
    for (id, descriptor) in descriptors(registry, true)? {
        if descriptor["available"] == true {
            supported.push(id.to_string());
        } else {
            unsupported.insert(id.to_string());
        }
    }
    Ok((supported, unsupported.into_iter().collect()))
}

pub(super) fn native_platform() -> (&'static str, &'static str) {
    let system = match std::env::consts::OS {
        "macos" => "Darwin",
        "windows" => "Windows",
        "linux" => "Linux",
        name => name,
    };
    let machine = match (system, std::env::consts::ARCH) {
        ("Windows", "x86_64") => "AMD64",
        ("Windows", "aarch64") => "ARM64",
        ("Darwin", "aarch64") => "arm64",
        (_, name) => name,
    };
    (system, machine)
}

struct Checks(Vec<Value>);

impl Checks {
    fn compare(&mut self, field: &str, actual: &str, expected: &str, blocking: bool) {
        let matches = actual == expected;
        let message = if matches {
            ""
        } else if blocking {
            "restore is blocked"
        } else {
            "portable subset can restore with this warning"
        };
        self.0.push(json!({"field":field,"capsule_value":actual,"runtime_value":expected,"status":if matches{"match"}else{"mismatch"},
            "blocking":blocking,"message":message,"value_names":[]}));
    }

    fn value(
        &mut self,
        item: &Entry,
        field: &str,
        actual: &str,
        expected: &str,
        matches: bool,
        message: &str,
    ) -> bool {
        self.0.push(
            json!({"field":format!("value.{}.{field}",item.name),"capsule_value":actual,
            "runtime_value":expected,"status":if matches{"match"}else{"mismatch"},"blocking":true,
            "message":if matches{""}else{message},"value_names":[item.name]}),
        );
        matches
    }
}

pub(super) fn compatibility(
    saved: &Saved,
    ctx: &CapsuleContext,
    registry: &Value,
) -> Result<Value> {
    let target = ctx.runtime()?;
    let registry = descriptors(registry, false)?;
    let manifest = &saved.manifest;
    let mut checks = Checks(Vec::new());
    let python = required(&target, "python_major_minor")?;
    let (system, machine) = native_platform();
    let workspace = if ctx.workspace_digest.is_empty() {
        required(manifest, "workspace_digest")?
    } else {
        &ctx.workspace_digest
    };
    checks.compare("schema", required(manifest, "schema")?, MANIFEST, true);
    checks.compare(
        "python.major_minor",
        required(&manifest["python"], "major_minor")?,
        python,
        false,
    );
    checks.compare(
        "platform.system",
        required(&manifest["platform"], "system")?,
        system,
        false,
    );
    checks.compare(
        "platform.machine",
        manifest["platform"]["machine"].as_str().unwrap_or_default(),
        machine,
        false,
    );
    checks.compare(
        "app_version",
        required(manifest, "app_version")?,
        APP,
        false,
    );
    checks.compare(
        "environment_digest",
        manifest["environment_digest"].as_str().unwrap_or_default(),
        &ctx.environment_digest,
        false,
    );
    checks.compare(
        "catalog_digest",
        required(manifest, "catalog_digest")?,
        &catalog(&ctx.catalog_release_id),
        false,
    );
    checks.compare(
        "workspace_digest",
        required(manifest, "workspace_digest")?,
        workspace,
        false,
    );
    checks.compare(
        "runtime_profile_id",
        required(manifest, "runtime_profile_id")?,
        &ctx.profile_id,
        false,
    );
    checks.compare(
        "runtime_profile_digest",
        required(manifest, "runtime_profile_digest")?,
        required(&target, "digest")?,
        false,
    );
    let mut selected = Vec::new();
    let mut skipped = Vec::new();
    for item in &saved.entries {
        let req = &item.requirements;
        let descriptor = registry
            .get(item.serializer.as_str())
            .copied()
            .unwrap_or(&Value::Null);
        let available = descriptor["available"] == true;
        let revision = req["serializer_revision"].as_u64().unwrap_or_default();
        let current = descriptor["revision"].as_u64().unwrap_or_default();
        let expected = if available {
            format!("{}@{current}", item.serializer)
        } else {
            "unavailable".to_owned()
        };
        let mut matches = checks.value(
            item,
            "serializer",
            &format!("{}@{revision}", item.serializer),
            &expected,
            available && revision == current,
            "this value's serializer is unavailable or has a different revision",
        );
        if let Some(packages) = req["packages"].as_object() {
            for (package, version) in packages {
                let actual = version.as_str().unwrap_or_default();
                let expected = descriptor["packages"][package].as_str().unwrap_or_default();
                let same = !expected.is_empty()
                    && (actual.is_empty()
                        || actual.split('.').next() == expected.split('.').next());
                matches &= checks.value(
                    item,
                    &format!("package.{package}"),
                    actual,
                    expected,
                    same,
                    "this typed value requires a compatible package family",
                );
            }
        }
        if let Some(version) = req["python_major_minor"].as_str().filter(|v| !v.is_empty()) {
            matches &= checks.value(
                item,
                "python_major_minor",
                version,
                python,
                version == python,
                "this value requires the captured Python ABI",
            );
        }
        if req["workspace_sensitive"] == true {
            let origin = required(manifest, "workspace_digest")?;
            matches &= checks.value(
                item,
                "workspace_digest",
                origin,
                workspace,
                origin == workspace,
                "this value's reconstructable type is workspace-sensitive",
            );
        }
        if req["environment_sensitive"] == true {
            let origin = manifest["environment_digest"].as_str().unwrap_or_default();
            matches &= checks.value(
                item,
                "environment_digest",
                origin,
                &ctx.environment_digest,
                origin == ctx.environment_digest,
                "this value's reconstructable type is environment-sensitive",
            );
        }
        if matches {
            selected.push(&item.name);
        } else {
            skipped.push(&item.name);
        }
    }
    selected.sort_unstable();
    skipped.sort_unstable();
    let verdict = if skipped.is_empty() {
        "compatible"
    } else if selected.is_empty() {
        "incompatible"
    } else {
        "partial"
    };
    Ok(
        json!({"verdict":verdict,"compatible":verdict=="compatible","restorable":verdict!="incompatible",
        "restorable_names":selected,"skipped_names":skipped,"checks":checks.0}),
    )
}
