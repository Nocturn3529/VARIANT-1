use super::field;
use anyhow::{ensure, Result};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read};
use std::path::Path;

#[derive(Deserialize)]
struct Inventory {
    version: u8,
    items: Vec<Value>,
}

pub(super) fn directory(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
        Ok(info) => ensure!(
            info.is_dir() && path.canonicalize()? == path,
            "invalid inventory directory"
        ),
    }
    Ok(true)
}

pub(super) fn read<T: DeserializeOwned>(path: &Path, limit: u64) -> Result<Option<T>> {
    let initial = match path.symlink_metadata() {
        Ok(info) => info,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    ensure!(
        initial.is_file() && initial.len() <= limit,
        "invalid inventory"
    );
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let valid = |info: fs::Metadata| -> Result<()> {
        ensure!(
            info.is_file()
                && info.len() == initial.len()
                && info.modified()? == initial.modified()?,
            "inventory changed"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ensure!(
                info.nlink() == 1 && info.dev() == initial.dev() && info.ino() == initial.ino(),
                "invalid inventory identity"
            );
        }
        Ok(())
    };
    valid(file.metadata()?)?;
    let mut bytes = Vec::new();
    (&file).take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == initial.len() && path.canonicalize()? == path,
        "inventory changed"
    );
    valid(file.metadata()?)?;
    valid(path.symlink_metadata()?)?;
    Ok(Some(serde_json::from_slice(&bytes)?))
}

pub(super) fn items(profile: &Path, name: &str) -> Result<Vec<Value>> {
    let dir = profile.join("data/inference");
    if !directory(&dir)? {
        return Ok(Vec::new());
    }
    let Some(Inventory {
        version,
        items: rows,
    }) = read(&dir.join(name), 8 * 1024 * 1024)?
    else {
        return Ok(Vec::new());
    };
    ensure!(version == 1, "unknown inventory format");
    ensure!(
        rows.len() <= 8192 && rows.iter().all(Value::is_object),
        "invalid inventory"
    );
    Ok(rows)
}

pub(super) fn select(row: &Value, strings: &[&str], numbers: &[&str]) -> Value {
    let mut visible = json!({});
    for key in strings {
        if let Some(text) = row[*key].as_str().filter(|s| s.len() <= 4096) {
            visible[*key] = text.into();
        }
    }
    for key in numbers {
        if row[*key].as_f64().is_some_and(f64::is_finite) {
            visible[*key] = row[*key].clone();
        }
    }
    visible
}

pub(super) fn endpoint(text: &str) -> &str {
    if reqwest::Url::parse(text).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none()
            && url.query().is_none()
    }) {
        text
    } else {
        ""
    }
}

pub(super) fn process() -> Value {
    json!({"ready":false,"pid":null,"recipe_id":"","recipe_name":"","runtime_id":"",
        "model":"","endpoint":"","started_at":0.0,"uptime_s":0.0,"launching_recipe_id":"",
        "last_error":"","available":false})
}

pub(super) fn recipes(profile: &Path) -> Result<Value> {
    let recipes = items(profile, "recipes.json")?
        .into_iter()
        .map(|row| {
            let mut recipe = select(
                &row,
                &[
                    "id",
                    "name",
                    "runtime_id",
                    "model",
                    "model_path",
                    "mmproj_path",
                    "model_format",
                    "source_repo",
                    "target_id",
                    "node_id",
                    "remote_recipe_id",
                    "host",
                ],
                &["port", "context_size", "created_at", "updated_at"],
            );
            recipe["endpoint"] = endpoint(field(&row, "endpoint")).into();
            recipe["gpu_ids"] = Value::Array(
                row["gpu_ids"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|n| n.is_u64())
                    .take(32)
                    .cloned()
                    .collect(),
            );
            recipe["arguments"] = json!([]);
            recipe["environment"] = json!({});
            recipe["launch_options_redacted"] = true.into();
            recipe["autostart"] = row["autostart"].as_bool().unwrap_or(false).into();
            recipe["restart_on_crash"] = row["restart_on_crash"].as_bool().unwrap_or(true).into();
            recipe["status"] = "stopped".into();
            recipe["crash_loop"] = json!({"failures":0,"blocked":false,"window_s":300});
            recipe
        })
        .collect::<Vec<_>>();
    Ok(
        json!({"type":"inference:recipes","active_recipe_id":"","launching_recipe_id":"",
        "launch_job_id":"","process":process(),"items":recipes}),
    )
}

pub(super) fn nodes(profile: &Path) -> Result<Value> {
    let nodes = items(profile, "remote_nodes.json")?
        .into_iter()
        .map(|row| {
            let mut node = select(
                &row,
                &["id", "name", "model_directory"],
                &["created_at", "updated_at"],
            );
            for key in ["base_url", "management_url"] {
                node[key] = endpoint(field(&row, key)).into();
            }
            let name = field(&row, "api_key_env");
            node["api_key_env"] = if name.len() <= 120
                && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
            {
                name
            } else {
                ""
            }
            .into();
            let ssh = field(&row, "ssh_target");
            node["ssh_target"] = if ssh.len() <= 240
                && ssh
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-@".contains(&c))
            {
                ssh
            } else {
                ""
            }
            .into();
            node["enabled"] = row["enabled"].as_bool().unwrap_or(true).into();
            node["probe"] = json!({});
            node
        })
        .collect::<Vec<_>>();
    Ok(json!({"type":"inference:nodes","items":nodes}))
}

fn benchmark(row: &Value) -> Value {
    let mut measurement = select(
        row,
        &["id", "model", "runtime_id"],
        &[
            "created_at",
            "rounds",
            "decode_tps_avg",
            "decode_tps_min",
            "ttft_ms_avg",
            "latency_ms_avg",
            "output_tokens",
        ],
    );
    measurement["endpoint"] = endpoint(field(row, "endpoint")).into();
    measurement["hardware"] = select(&row["hardware"], &["gpu"], &["vram_peak_mb", "ram_used_mb"]);
    measurement["samples"] = Value::Array(
        row["samples"]
            .as_array()
            .into_iter()
            .flatten()
            .take(10)
            .map(|s| {
                select(
                    s,
                    &[],
                    &["ttft_ms", "latency_ms", "decode_tps", "output_tokens"],
                )
            })
            .collect(),
    );
    measurement
}

pub(super) fn benchmarks(profile: &Path) -> Result<Value> {
    let metric = |row: &Value, key: &str| row[key].as_f64().unwrap_or_default();
    let mut rows = items(profile, "benchmarks.json")?
        .iter()
        .map(benchmark)
        .collect::<Vec<_>>();
    rows.sort_by(|a, b| metric(b, "created_at").total_cmp(&metric(a, "created_at")));
    let mut seen = HashSet::new();
    let mut latest = rows
        .iter()
        .filter(|row| seen.insert((field(row, "runtime_id"), field(row, "model"))))
        .collect::<Vec<_>>();
    latest.sort_by(|a, b| {
        metric(b, "decode_tps_avg")
            .total_cmp(&metric(a, "decode_tps_avg"))
            .then_with(|| metric(a, "ttft_ms_avg").total_cmp(&metric(b, "ttft_ms_avg")))
    });
    let ranked = latest
        .into_iter()
        .take(5)
        .enumerate()
        .map(|(rank, row)| {
            json!({
                "rank":rank+1,"runtime_id":row["runtime_id"],"model":row["model"],
                "decode_tps":row["decode_tps_avg"],"ttft_ms":row["ttft_ms_avg"],
                "reason":if rank==0 {"Best measured throughput"} else {"Measured on this device"}
            })
        })
        .collect::<Vec<_>>();
    rows.truncate(100);
    Ok(json!({"type":"inference:benchmarks","job":null,"items":rows,"recommendations":ranked}))
}
