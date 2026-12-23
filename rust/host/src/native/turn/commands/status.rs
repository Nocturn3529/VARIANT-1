use serde_json::Value;
use std::path::Path;
use std::time::Duration;
use variant1_host::volume;

fn memory(total: u64, available: u64) -> String {
    if total == 0 || available > total {
        return "unavailable".to_owned();
    }
    let used = total - available;
    format!(
        "{:.0}% used ({} MiB used, {} MiB available, {} MiB total)",
        100.0 * used as f64 / total as f64,
        used >> 20,
        available >> 20,
        total >> 20
    )
}

fn disk() -> Option<String> {
    let volume = volume::space(Path::new(std::path::MAIN_SEPARATOR_STR)).ok()?;
    let used = volume.total.checked_sub(volume.free)?;
    let usable = used.checked_add(volume.available)?;
    if usable == 0 || usable > volume.total {
        return None;
    }
    let gib = |bytes: u64| bytes as f64 / (1_u64 << 30) as f64;
    Some(format!(
        "{:.0}% used ({:.1} GiB used, {:.1} GiB free, {:.1} GiB total)",
        100.0 * used as f64 / usable as f64,
        gib(used),
        gib(volume.available),
        gib(volume.total)
    ))
}

fn search(web: &Value) -> String {
    match web["provider"].as_str() {
        Some("variant1") => {
            let state = &web["variant1"];
            if state["checked"] != true {
                return "VARIANT-1 Search, not checked yet".into();
            }
            let status = if state["degraded"] == true {
                "degraded"
            } else {
                "healthy"
            };
            let cache = if state["cache_hit"] == true {
                ", cache hit"
            } else {
                ""
            };
            let count = |key: &str| state[key].as_u64().unwrap_or(0);
            format!(
                "VARIANT-1 Search {status}, {}/{} engines, {} ms{cache}",
                count("healthy_engines"),
                count("engine_count"),
                count("last_latency_ms")
            )
        }
        Some(provider)
            if !provider.is_empty()
                && provider.len() < 48
                && provider
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-') =>
        {
            provider.into()
        }
        _ => "status unavailable".into(),
    }
}

pub(super) fn collect(web: Value) -> String {
    let mut system = sysinfo::System::new();
    system.refresh_cpu_usage();
    std::thread::sleep(Duration::from_millis(300).max(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL));
    system.refresh_cpu_usage();
    system.refresh_memory();
    let usage = system.global_cpu_usage();
    let cpu = if system.cpus().is_empty() || !usage.is_finite() {
        "unavailable".into()
    } else {
        format!("{:.0}%", usage.clamp(0.0, 100.0))
    };
    let memory = memory(system.total_memory(), system.available_memory());
    let storage = disk().unwrap_or_else(|| "unavailable".into());
    let battery = super::battery::status().unwrap_or_else(|| "not reported by this device".into());
    let search = search(&web);
    format!("System status\n- CPU: {cpu}\n- RAM: {memory}\n- Disk ({}): {storage}\n- Battery: {battery}\n- Web search: {search}",std::path::MAIN_SEPARATOR)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn public_metrics_exclude_keys_and_provider_error_details() {
        assert_eq!(memory(0, 0), "unavailable");
        assert_eq!(
            memory(4 << 20, 1 << 20),
            "75% used (3 MiB used, 1 MiB available, 4 MiB total)"
        );
        let mut web = json!({"provider":"variant1","key":"secret","variant1":{"last_error":"private","checked":false}});
        assert_eq!(search(&web), "VARIANT-1 Search, not checked yet");
        web["variant1"] = json!({"checked":true,"healthy_engines":2,"engine_count":3,"degraded":true,"cache_hit":true,"last_latency_ms":57,"last_error":"private"});
        assert_eq!(
            search(&web),
            "VARIANT-1 Search degraded, 2/3 engines, 57 ms, cache hit"
        );
    }
}
