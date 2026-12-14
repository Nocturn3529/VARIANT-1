use super::{field, now, Plan};
use anyhow::{ensure, Context, Result};
use reqwest::Client;
use serde_json::{json, Value};
use std::time::Instant;
use variant1_host::models::{ChatEvent, ChatStream, Disposition};

fn hundredths(number: f64) -> f64 {
    (number * 100.).round() / 100.
}

pub(super) async fn sample(client: &Client, plan: &Plan) -> Result<Value> {
    let payload = json!({
        "model":plan.model, "stream":true, "stream_options":{"include_usage":true},
        "messages":[{"role":"user","content":plan.prompt}],"max_tokens":128,"temperature":0
    });
    let start = Instant::now();
    let mut response = client
        .post(format!("{}/v1/chat/completions", plan.endpoint))
        .json(&payload)
        .send()
        .await?;
    ensure!(response.status() == 200, "benchmark endpoint unavailable");
    let mut stream = ChatStream::new(1 << 20);
    let mut first = None;
    let mut fragments = 0u64;
    let mut usage = None;
    let mut remaining = 8 << 20;
    let mut receive = |event: ChatEvent| {
        if event.delta.is_some_and(|item| !item.content.is_empty()) {
            first.get_or_insert_with(Instant::now);
            fragments += 1;
        }
        if let Some(count) = event.metadata["usage"]["completion_tokens"].as_u64() {
            usage = Some(count);
        }
    };
    while !stream.done() {
        let Some(bytes) = response.chunk().await? else {
            break;
        };
        ensure!(bytes.len() <= remaining, "benchmark response too large");
        remaining -= bytes.len();
        stream
            .feed(&bytes, &mut receive)
            .map_err(|_| anyhow::anyhow!("invalid benchmark stream"))?;
    }
    let outcome = stream
        .finish(receive)
        .map_err(|_| anyhow::anyhow!("incomplete benchmark stream"))?;
    ensure!(
        matches!(
            outcome.disposition,
            Disposition::Stop | Disposition::Truncated
        ) && stream.diagnostics().malformed_events == 0,
        "unsuccessful benchmark stream"
    );
    let finished = Instant::now();
    let first = first.context("empty benchmark response")?;
    let elapsed = finished.duration_since(first).as_secs_f64();
    let count = usage.filter(|n| *n > 0).unwrap_or(fragments);
    ensure!(count <= 1_000_000, "invalid completion count");
    let throughput = if elapsed > 0. {
        count.saturating_sub(1) as f64 / elapsed
    } else {
        0.
    };
    Ok(json!({
        "ttft_ms":hundredths(first.duration_since(start).as_secs_f64()*1000.),
        "latency_ms":hundredths(finished.duration_since(start).as_secs_f64()*1000.),
        "output_tokens":count,"decode_tps":hundredths(throughput)
    }))
}

pub(super) fn result(job: &Value, samples: Vec<Value>) -> Result<Value> {
    ensure!(
        !samples.is_empty() && samples.len() <= 10,
        "invalid measurement count"
    );
    let mean = |key: &str| {
        let (total, n) = samples
            .iter()
            .filter_map(|sample| sample[key].as_f64())
            .filter(|v| key != "decode_tps" || *v > 0.)
            .fold((0., 0usize), |(sum, n), v| (sum + v, n + 1));
        hundredths(total / n.max(1) as f64)
    };
    let minimum = samples
        .iter()
        .filter_map(|s| s["decode_tps"].as_f64())
        .filter(|v| *v > 0.)
        .reduce(f64::min)
        .unwrap_or(0.);
    let tokens: u64 = samples
        .iter()
        .filter_map(|s| s["output_tokens"].as_u64())
        .sum();
    let mut system = sysinfo::System::new();
    system.refresh_memory();
    let memory = (system.total_memory() > 0).then(|| {
        (system
            .total_memory()
            .saturating_sub(system.available_memory()))
            >> 20
    });
    Ok(json!({
        "id":job["id"], "created_at":now()?, "endpoint":job["endpoint"],
        "model":field(job,"model"), "runtime_id":field(job,"runtime_id"),
        "rounds":samples.len(),"decode_tps_avg":mean("decode_tps"),"decode_tps_min":minimum,
        "ttft_ms_avg":mean("ttft_ms"),"latency_ms_avg":mean("latency_ms"),
        "output_tokens":tokens,"samples":samples,"hardware":{"ram_used_mb":memory}
    }))
}
