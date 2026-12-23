use super::{field, inventory, now};
use crate::native::Catalog;
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};

use variant1_host::installer;
const BACKENDS: &[&str] = &["cpu", "cuda", "metal", "vulkan"];

#[derive(serde::Deserialize)]
struct Build {
    tag: String,
    backend: String,
    verified_version: String,
}

fn discover(
    folder: &Path,
    depth: usize,
    remaining: &mut usize,
    matches: &mut Vec<PathBuf>,
) -> Result<()> {
    for entry in fs::read_dir(folder)? {
        ensure!(*remaining != 0, "runtime inventory limit");
        *remaining -= 1;
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() && depth < 4 && inventory::directory(&entry.path())? {
            discover(&entry.path(), depth + 1, remaining, matches)?;
        } else if kind.is_file()
            && matches!(
                entry.file_name().to_str(),
                Some("llama-server" | "llama-server.exe")
            )
        {
            matches.push(entry.path());
        }
    }
    Ok(())
}

fn builds(root: &Path) -> Result<Vec<Value>> {
    let mut records = Vec::new();
    if !inventory::directory(root)? {
        return Ok(Vec::new());
    }
    let mut remaining = 16_384;
    for (position, entry) in fs::read_dir(root)?.enumerate() {
        ensure!(position < 512, "runtime inventory limit");
        let entry = entry?;
        let tag = entry.file_name();
        let Some(tag) = tag.to_str() else { continue };
        let Some(number) = tag.strip_prefix('b').and_then(|s| s.parse::<u64>().ok()) else {
            continue;
        };
        if !entry.file_type()?.is_dir() || !inventory::directory(&entry.path())? {
            continue;
        }
        for (position, build) in fs::read_dir(entry.path())?.enumerate() {
            ensure!(position < 128, "runtime inventory limit");
            let build = build?;
            let name = build.file_name();
            let Some(name) = name.to_str() else { continue };
            let backend = match name.split_once("-repair-") {
                Some((backend, n)) if n.parse::<u8>().is_ok_and(|v| (1..16).contains(&v)) => {
                    backend
                }
                None => name,
                _ => continue,
            };
            if !BACKENDS.contains(&backend) {
                continue;
            }
            let folder = build.path();
            if !inventory::directory(&folder)? {
                continue;
            }
            let Some(manifest) =
                inventory::read::<Build>(&folder.join("manifest.json"), 128 * 1024)?
            else {
                continue;
            };
            let version = manifest.verified_version.trim();
            if manifest.tag != tag
                || manifest.backend != backend
                || version.is_empty()
                || version.len() > 320
            {
                continue;
            }
            let mut matches = Vec::new();
            discover(&folder, 0, &mut remaining, &mut matches)?;
            let [binary] = matches.as_slice() else {
                continue;
            };
            records.push((
                number,
                json!({"tag":tag,"backend":backend,"verified_version":version,
                "folder":folder,"binary":binary,"source":"manifest"}),
            ));
        }
    }
    records.sort_by_key(|(n, _)| std::cmp::Reverse(*n));
    Ok(records.into_iter().map(|(_, row)| row).collect())
}

pub(super) fn status(profile: &Path, engine: &Value) -> Result<Value> {
    let root = profile.join("runtime/llamacpp");
    let records = builds(&root)?;
    let tag = installer::tag();
    let configured = field(engine, "configured_binary");
    let current = records
        .iter()
        .find(|v| !configured.is_empty() && v["binary"] == configured);
    let selected = current
        .filter(|row| row["tag"] == tag)
        .or_else(|| records.iter().find(|row| row["tag"] == tag));
    let build = selected.unwrap_or(&Value::Null);
    let installed = selected.is_some();
    let ready = engine["ready"] == true;
    let managed = engine["managed"] == true;
    let active = current.is_some();
    let supported = managed && !installer::backends().is_empty();
    let executable = if managed && !configured.is_empty() {
        let path = Path::new(configured);
        path.symlink_metadata()
            .is_ok_and(|m| m.is_file() && path.canonicalize().is_ok_and(|v| v == path))
    } else {
        false
    };
    let available = ready || executable;
    let source = if active {
        "managed"
    } else if executable {
        "configured"
    } else if ready {
        "external"
    } else if installed {
        "managed"
    } else {
        "none"
    };

    Ok(
        json!({"supported":supported,"native_install":supported,"tag":tag,"recommended_backend":installer::recommended(),
        "available_backends":installer::backends(),"installed":available,"managed_installed":installed,"bundled_active":false,
        "custom_active":!active&&executable,"install_source":source,
        "backend":field(build,"backend"),"version":field(build,"verified_version"),
        "binary":field(build,"binary"),"active_binary":if available{configured}else{""},"configured_binary":configured,
        "running_binary":if ready{configured}else{""},
        "pending_restart":false,"managed_active":active&&available,"update_available": current.is_some_and(|v|v["tag"]!=tag) || !records.is_empty() && !installed,
        "installed_builds":records,"runtime_root":root,"engine_ready":ready,"inventory_only":true}),
    )
}

pub(super) fn targets(local: &Value) -> Value {
    json!([{"id":"managed-binary:llamacpp","kind":"managed_binary","runtime_id":"llamacpp",
        "label":"VARIANT-1-managed llama.cpp",
        "detail":if local["managed_installed"] == true {&local["binary"]} else {&local["runtime_root"]},
        "available":local["managed_installed"],"installed":local["managed_installed"],"manageable":local["supported"],
        "recommended":local["supported"],"executable":local["binary"],"python":"","installer":"",
        "tag":local["tag"],"backend":local["backend"],"version":local["version"],
        "active":local["managed_active"],"update_available":local["update_available"],
        "reason":if local["supported"]==true{""}else{"A supported managed local runtime is required."}}])
}

pub(super) fn doctor(
    profile: &Path,
    runtime_id: &str,
    engine: &Value,
    catalog: &Catalog,
    findings_only: bool,
) -> Result<Value> {
    let local = status(profile, engine)?;
    let mut findings = vec![
        json!({"level":"ok","check":"Platform",
            "detail":format!("{} · {}", std::env::consts::OS, std::env::consts::ARCH),"fix":""}),
        json!({"level":"info","check":"Passive inspection",
            "detail":"Hardware, executables and remote endpoints were not probed.","fix":""}),
    ];
    let mut summary = "info";
    if let Some(row) =
        catalog.inspect_runtime(|settings| Ok(Catalog::server_finding(settings, runtime_id)))?
    {
        summary = row.level;
        findings.push(
            json!({"level":row.level,"check":"Existing server","detail":row.detail,"fix":row.fix}),
        );
    } else {
        let (level, detail) = if local["engine_ready"] == true {
            ("ok", "The local engine is ready")
        } else if local["managed_installed"] == true {
            (
                "info",
                "The pinned build is recorded on disk. Its executable has not been tested.",
            )
        } else if local["update_available"] == true {
            summary = "warn";
            ("warn", "Only older or unpinned builds are recorded on disk")
        } else {
            ("info", "No managed build is recorded on disk")
        };
        findings.push(json!({"level":level,"check":"llamacpp target","detail":detail,"fix":""}));
    }
    let mut report = json!({"type":"inference:doctor","runtime_id":runtime_id,
        "summary":summary,"findings":findings,"checked_at":now()?});
    if !findings_only {
        report["targets"] = targets(&local);
    }
    Ok(report)
}
