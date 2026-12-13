use super::{field, inventory, now};
use anyhow::Result;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;

pub(super) fn telemetry(engine: &Value) -> Result<Value> {
    Ok(json!({
        "type":"inference:telemetry","route":"local","state":"idle","status":"idle","available":false,
        "active_requests":0,"queue_depth":0,"requests_per_second":0.0,
        "rolling_window_s":300,"rolling_completed":0,"rolling_failed":0,"rolling_cancelled":0,
        "rolling_success_pct":0.0,"rolling_output_tokens":0,"rolling_avg_decode_tps":0.0,
        "rolling_avg_ttft_ms":0.0,"rolling_p95_ttft_ms":0.0,"ts":now()?,
        "request_id":"","model":field(engine,"model"),"engine_ready":engine["ready"]==true,
        "runtime_id":"llamacpp","runtime_name":"llama.cpp","runtime_managed":engine["managed"]==true,
        "runtime_endpoint":"","prompt_tokens":0,"output_tokens":0,"prompt_tps":0.0,
        "cached_prompt_tokens":0,"processed_prompt_tokens":0,"cache_hit_pct":0.0,
        "decode_tps":0.0,"ttft_ms":0.0,"tpot_ms":0.0,"generation_time_s":0.0,"time_to_last_token_s":0.0
    }))
}

fn recent(row: &Value) -> Value {
    let mut item = inventory::select(
        row,
        &[
            "request_id",
            "status",
            "runtime_id",
            "runtime_name",
            "model",
            "source",
        ],
        &[
            "finished_at",
            "started_at",
            "prompt_tokens",
            "cached_prompt_tokens",
            "processed_prompt_tokens",
            "output_tokens",
            "ttft_ms",
            "tpot_ms",
            "decode_tps",
            "prompt_tps",
            "latency_ms",
        ],
    );
    item["error"] = if field(row, "error").is_empty() {
        ""
    } else {
        "Request failed"
    }
    .into();
    item
}

fn number(row: &Value, key: &str) -> f64 {
    row[key]
        .as_f64()
        .filter(|v| v.is_finite() && *v > 0.0 && *v <= 1e15)
        .unwrap_or_default()
}

fn count(row: &Value, key: &str) -> u64 {
    number(row, key) as u64
}

fn tokens(row: &Value) -> u64 {
    count(row, "prompt_tokens") + count(row, "output_tokens")
}

fn rounded(value: f64) -> f64 {
    (value * 100.0).round_ties_even() / 100.0
}

fn percent(n: u64, d: u64) -> f64 {
    if d == 0 {
        0.0
    } else {
        rounded(n as f64 / d as f64 * 100.0)
    }
}

#[derive(Default)]
struct Samples {
    sum: f64,
    values: Vec<f64>,
}

impl Samples {
    fn observe(&mut self, value: f64) {
        if value > 0.0 {
            self.sum += value;
            self.values.push(value);
        }
    }
    fn mean(&self) -> f64 {
        rounded(self.sum / self.values.len().max(1) as f64)
    }
    fn percentile(&mut self, quantile: usize) -> f64 {
        self.values.sort_by(f64::total_cmp);
        let position = (quantile * self.values.len()).div_ceil(100);
        rounded(
            self.values
                .get(position.saturating_sub(1))
                .copied()
                .unwrap_or_default(),
        )
    }
}

fn window(rows: &[Value], now: f64, seconds: u32) -> Value {
    let (mut total, mut completed, mut failed, mut cancelled) = (0u64, 0, 0, 0u64);
    let (mut prompt, mut cached, mut processed, mut output) = (0u64, 0, 0, 0u64);
    let mut ttft = Samples::default();
    let mut latency = Samples::default();
    let mut decode = Samples::default();
    for row in rows
        .iter()
        .filter(|r| number(r, "finished_at") >= now - f64::from(seconds))
    {
        total += 1;
        match field(row, "status") {
            "complete" => {
                completed += 1;
                prompt += count(row, "prompt_tokens");
                cached += count(row, "cached_prompt_tokens");
                processed += count(row, "processed_prompt_tokens");
                output += count(row, "output_tokens");
                ttft.observe(number(row, "ttft_ms"));
                latency.observe(number(row, "latency_ms"));
                decode.observe(number(row, "decode_tps"));
            }
            "error" => failed += 1,
            "cancelled" => cancelled += 1,
            _ => (),
        }
    }
    let minutes = f64::from(seconds) / 60.0;
    json!({"window_s":seconds,"requests":total,"completed":completed,"failed":failed,"cancelled":cancelled,
        "success_pct":percent(completed,completed+failed),
        "requests_per_minute":(total as f64/minutes*1000.0).round_ties_even()/1000.0,
        "prompt_tokens":prompt,"cached_prompt_tokens":cached,"output_tokens":output,
        "total_tokens":prompt+output,"tokens_per_minute":rounded((prompt+output) as f64/minutes),
        "cache_hit_pct":percent(cached,cached+processed),
        "avg_ttft_ms":ttft.mean(),"p50_ttft_ms":ttft.percentile(50),"p95_ttft_ms":ttft.percentile(95),
        "avg_latency_ms":latency.mean(),"p95_latency_ms":latency.percentile(95),
        "avg_decode_tps":decode.mean(),"p50_decode_tps":decode.percentile(50)})
}

#[derive(Default)]
struct Bucket {
    requests: usize,
    errors: usize,
    tokens: u64,
    ttft: Samples,
}

fn series(rows: &[Value], now: f64) -> Vec<Value> {
    let start = now as u64 / 60 - 59;
    let mut buckets: [Bucket; 60] = std::array::from_fn(|_| Bucket::default());
    for row in rows {
        let minute = count(row, "finished_at") / 60;
        if (start..start + 60).contains(&minute) {
            let bucket = &mut buckets[(minute - start) as usize];
            bucket.requests += 1;
            bucket.errors += usize::from(row["status"] == "error");
            bucket.tokens += tokens(row);
            bucket.ttft.observe(number(row, "ttft_ms"));
        }
    }
    buckets.into_iter().enumerate().map(|(idx,b)|json!({
        "ts":(start+idx as u64)*60,"requests":b.requests,"errors":b.errors,"tokens":b.tokens,"avg_ttft_ms":b.ttft.mean()
    })).collect()
}

fn mix(rows: &[Value], now: f64, key: &str) -> Vec<Value> {
    let mut counts = HashMap::new();
    for (i, row) in rows
        .iter()
        .enumerate()
        .filter(|(_, row)| number(row, "finished_at") >= now - 86400.0)
    {
        let label = field(row, key);
        let name = if label.is_empty() || label.len() > 4096 {
            "unknown"
        } else {
            label
        };
        let entry = counts.entry(name).or_insert((i, 0usize, 0u64));
        entry.1 += 1;
        entry.2 += tokens(row);
    }
    let mut ranking = counts.into_iter().collect::<Vec<_>>();
    ranking.sort_by_key(|(_, (i, requests, _))| (std::cmp::Reverse(*requests), *i));
    if key == "model" {
        ranking.truncate(12);
    }
    ranking
        .into_iter()
        .map(|(name, (_, requests, tokens))| {
            let mut record = json!({"requests":requests});
            record[key] = name.into();
            if key == "model" {
                record["tokens"] = tokens.into();
            }
            record
        })
        .collect()
}

pub(super) fn snapshot(profile: &Path, engine: &Value) -> Result<Value> {
    let rows = inventory::items(profile, "request_history.json")?;
    let rows = &rows[rows.len().saturating_sub(2000)..];
    let now = now()?;
    let history = rows.iter().rev().take(40).map(recent).collect::<Vec<_>>();
    Ok(
        json!({"type":"inference:operations","generated_at":now,"live":telemetry(engine)?,
            "windows":{"5m":window(rows,now,300),"1h":window(rows,now,3600),"24h":window(rows,now,86400)},
            "throughput_series":series(rows,now),"model_mix":mix(rows,now,"model"),"runtime_mix":mix(rows,now,"runtime_id"),
            "recent_requests":history,"events":[],"hardware_series":[],"hardware_available":false,
            "resource_peaks":{"gpu_utilization_pct":0.0,"variant1_gpu_utilization_pct":0.0,"vram_used_mb":0.0,
                "temperature_c":0.0,"power_draw_w":0.0,"variant1_rss_mb":0.0},
            "cloud_usage":{"available":false,"providers":{},"total":{}},
            "model_usage":{"available":false,"days":30,"models":[],"daily":[],"totals":{}}
        }),
    )
}
