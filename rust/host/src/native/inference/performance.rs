use super::super::{send, Native, Peer};
use anyhow::Result;
use serde_json::{json, Value};
use sysinfo::{MemoryRefreshKind, System, MINIMUM_CPU_UPDATE_INTERVAL};

fn machine() -> Value {
    let mut system = System::new();
    system.refresh_cpu_usage();
    std::thread::sleep(MINIMUM_CPU_UPDATE_INTERVAL + std::time::Duration::from_millis(50));
    system.refresh_cpu_usage();
    system.refresh_memory_specifics(MemoryRefreshKind::nothing().with_ram());
    let logical = system.cpus().len();
    let percent = system.global_cpu_usage();
    let total = system.total_memory();
    let available = system.available_memory();
    json!({
        "logical_cpus":(logical > 0).then_some(logical),
        "cpu_percent":(logical > 0 && percent.is_finite()).then(|| percent.clamp(0., 100.)),
        "total_bytes":(total > 0).then_some(total),
        "available_bytes":(total > 0 && available <= total).then_some(available)
    })
}

fn aggregate(sample: &Value) -> Option<Value> {
    let count = |key: &str| sample[key].as_u64();
    let completed = count("rolling_completed")?;
    let failed = count("rolling_failed")?;
    let cancelled = count("rolling_cancelled")?;
    let tokens = count("rolling_output_tokens")?;
    let limit = super::history::FINISHED_LIMIT as u64;
    if completed.checked_add(failed)?.checked_add(cancelled)? > limit
        || (completed == 0 && tokens > 0)
    {
        return None;
    }
    let measured = |key: &str| {
        sample[key]
            .as_f64()
            .filter(|v| completed > 0 && v.is_finite() && *v > 0.)
    };
    Some(json!({
        "window_s":count("rolling_window_s")?, "limit":limit,
        "active":count("active_requests")?, "completed":completed, "failed":failed,
        "cancelled":cancelled, "output_tokens":tokens,
        "avg_decode_tps":measured("rolling_avg_decode_tps"),
        "avg_first_token_ms":measured("rolling_avg_ttft_ms")
    }))
}

impl Native {
    async fn performance_report(&self) -> Option<Value> {
        let permit = self.inference.slots.clone().try_acquire_owned().ok()?;
        let system = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            machine()
        })
        .await
        .ok()?;
        let local = aggregate(&self.telemetry.local.snapshot(&Value::Null))?;
        Some(json!({"schema":"variant1.performance-summary.v1","system":system,"local":local}))
    }

    pub(in crate::native) async fn performance_summary(
        &self,
        peer: &Peer,
        msg: &Value,
    ) -> Result<()> {
        let request = msg["request_id"].as_str().filter(|id| {
            (1..=128).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_graphic())
        });
        let current = !peer.viewed.is_empty() && msg["session_id"] == peer.viewed;
        let mut reply = json!({"type":"performance:summary","ok":false,"request_id":request,
            "session_id":current.then_some(&peer.viewed)});
        if current
            && request.is_some()
            && peer.pinned.is_none()
            && msg.as_object().is_some_and(|row| row.len() == 3)
            && self.has_session(&peer.viewed).await
        {
            if let Some(report) = self.performance_report().await {
                reply["result"] = report;
                reply["ok"] = true.into();
            }
        }
        send(&peer.out, reply).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_reports_only_available_measurements_and_disjoint_outcomes() {
        let mut sample = json!({
            "model":"sensitive", "request_id":"sensitive", "runtime_endpoint":"sensitive",
            "rolling_window_s":300, "active_requests":4, "rolling_completed":1,
            "rolling_failed":510, "rolling_cancelled":1, "rolling_output_tokens":11,
            "rolling_avg_ttft_ms":0, "rolling_avg_decode_tps":12.25
        });
        assert_eq!(
            aggregate(&sample),
            Some(json!({
                "window_s":300,"limit":512,"completed":1,"failed":510,"cancelled":1,
                "active":4,"output_tokens":11,"avg_first_token_ms":null,"avg_decode_tps":12.25
            }))
        );
        sample["rolling_completed"] = 2.into();
        assert!(aggregate(&sample).is_none());
        sample["rolling_completed"] = 0.into();
        assert!(aggregate(&sample).is_none());
        sample["rolling_output_tokens"] = 0.into();
        assert!(aggregate(&sample).unwrap()["avg_decode_tps"].is_null());
        sample["rolling_failed"] = u64::MAX.into();
        assert!(aggregate(&sample).is_none());
    }
}
