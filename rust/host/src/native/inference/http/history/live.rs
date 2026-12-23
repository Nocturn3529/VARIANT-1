use crate::native::usage::local_name;
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};
use variant1_host::models::Usage;

#[cfg(test)]
mod tests;

const WINDOW: Duration = Duration::from_secs(300);
const STARTS: Duration = Duration::from_secs(60);

pub(in crate::native) const RUNTIME_ID: &str = "llamacpp";

pub(in crate::native) struct Metrics {
    pub(in crate::native) prompt: u64,
    pub(in crate::native) output: u64,
    pub(in crate::native) duration_s: Option<f64>,
    pub(in crate::native) ttft_ms: Option<f64>,
    pub(in crate::native) prefill_tps: Option<f64>,
    pub(in crate::native) generation_tps: Option<f64>,
}

impl Metrics {
    pub(super) fn from_row(row: &Value) -> Self {
        Self {
            prompt: tokens(&row["prompt_tokens"]).unwrap_or_default(),
            output: tokens(&row["output_tokens"]).unwrap_or_default(),
            duration_s: number(&row["time_to_last_token_s"]),
            ttft_ms: number(&row["ttft_ms"]),
            prefill_tps: number(&row["prompt_tps"]),
            generation_tps: number(&row["decode_tps"]),
        }
    }
}

fn number(value: &Value) -> Option<f64> {
    value.as_f64().filter(|v| (0.0..=1e12).contains(v))
}

fn tokens(value: &Value) -> Option<u64> {
    value.as_u64().filter(|n| *n <= 1_000_000_000)
}

fn rounded(x: f64) -> f64 {
    (x * 1000.).round() / 1000.
}

#[derive(Default)]
pub(super) struct Sample {
    first: Option<f64>,
    chunks: u64,
    prompt: Option<u64>,
    cached: Option<u64>,
    processed: Option<u64>,
    output: Option<u64>,
    predicted: Option<u64>,
    prompt_rate: Option<f64>,
    decode_rate: Option<f64>,
    per_token: Option<f64>,
    prompt_ms: Option<f64>,
    decode_ms: Option<f64>,
    elapsed: f64,
}

impl Sample {
    pub(super) fn token(&mut self, elapsed: f64) {
        self.first.get_or_insert(elapsed);
        self.chunks += 1;
        self.elapsed = elapsed;
    }

    pub(super) fn usage(&mut self, usage: &Usage) {
        let bound = |n: &u64| *n <= 1_000_000_000;
        self.prompt = usage.input_tokens.filter(bound).or(self.prompt);
        self.cached = usage.cached_tokens.filter(bound).or(self.cached);
        self.output = usage.output_tokens.filter(bound).or(self.output);
    }

    pub(super) fn timings(&mut self, data: &Value) {
        self.processed = tokens(&data["prompt_n"]).or(self.processed);
        self.cached = tokens(&data["cache_n"]).or(self.cached);
        self.predicted = tokens(&data["predicted_n"]).or(self.predicted);
        self.prompt_rate = number(&data["prompt_per_second"]).or(self.prompt_rate);
        self.decode_rate = number(&data["predicted_per_second"]).or(self.decode_rate);
        self.per_token = number(&data["predicted_per_token_ms"]).or(self.per_token);
        self.prompt_ms = number(&data["prompt_ms"]).or(self.prompt_ms);
        self.decode_ms = number(&data["predicted_ms"]).or(self.decode_ms);
    }

    fn metrics(&self) -> Value {
        let cached = self.cached.unwrap_or(0);
        let prompt = self
            .prompt
            .unwrap_or_else(|| self.processed.unwrap_or(0) + cached);
        let cached = cached.min(prompt);
        let processed = self.processed.unwrap_or(prompt - cached);
        let output = self.output.or(self.predicted).unwrap_or(self.chunks);
        let first = self
            .first
            .map(|t| t * 1000.)
            .or(self.prompt_ms)
            .unwrap_or(0.);
        let duration = self
            .decode_ms
            .map(|ms| ms / 1000.)
            .or_else(|| self.first.map(|t| (self.elapsed - t).max(0.)))
            .unwrap_or(0.);
        let decode = self.decode_rate.unwrap_or_else(|| {
            if duration > 0. {
                output.saturating_sub(1) as f64 / duration
            } else {
                0.
            }
        });
        let per_token =
            self.per_token
                .unwrap_or_else(|| if decode > 0. { 1000. / decode } else { 0. });
        json!({
            "prompt_tokens":prompt,"cached_prompt_tokens":cached,"processed_prompt_tokens":processed,
            "cache_hit_pct":if processed+cached>0 {rounded(cached as f64 * 100. / (processed+cached) as f64)}else{0.},
            "output_tokens":output,"prompt_tps":rounded(self.prompt_rate.unwrap_or_default()),
            "decode_tps":rounded(decode),"ttft_ms":rounded(first),"tpot_ms":rounded(per_token),
            "generation_time_s":rounded(duration),"time_to_last_token_s":rounded(self.elapsed)
        })
    }
}

pub(super) struct Request {
    pub(super) sample: Sample,
    id: String,
    model: String,
    source: &'static str,
    wall: f64,
    start: Instant,
}

impl Request {
    pub(super) fn token(&mut self) {
        self.sample.token(self.start.elapsed().as_secs_f64());
    }

    fn row(&self, status: &str) -> Value {
        let mut row = self.sample.metrics();
        row["request_id"] = self.id.clone().into();
        row["source"] = self.source.into();
        row["model"] = self.model.clone().into();
        row["started_at"] = self.wall.into();
        row["status"] = status.into();
        row["runtime_id"] = RUNTIME_ID.into();
        row["runtime_name"] = "llama.cpp".into();
        row["error"] = if status == "error" {
            "Request incomplete"
        } else {
            ""
        }
        .into();
        row
    }
}

struct Finished {
    at: Instant,
    status: &'static str,
    tokens: u64,
    ttft: f64,
    decode: f64,
}

#[derive(Default)]
pub(super) struct Live {
    next: u64,
    pub(super) active: BTreeMap<u64, Request>,
    starts: VecDeque<Instant>,
    finished: VecDeque<Finished>,
    last: Option<Value>,
}

impl Live {
    fn trim(&mut self, now: Instant) {
        while self
            .starts
            .front()
            .is_some_and(|time| now.duration_since(*time) > STARTS)
        {
            self.starts.pop_front();
        }
        while self
            .finished
            .front()
            .is_some_and(|row| now.duration_since(row.at) > WINDOW)
        {
            self.finished.pop_front();
        }
    }

    pub(super) fn begin(&mut self, model: &str, source: &'static str, wall: f64) -> u64 {
        let start = Instant::now();
        self.trim(start);
        self.next += 1;
        self.starts.push_back(start);
        let prefix = if source == "gateway" { "GW" } else { "LM" };
        let mut bytes = [0; 8];
        if getrandom::fill(&mut bytes).is_err() {
            bytes = (wall.to_bits() ^ self.next).to_be_bytes();
        }
        self.active.insert(
            self.next,
            Request {
                id: format!("{prefix}-{:016X}", u64::from_be_bytes(bytes)),
                model: local_name(model).to_owned(),
                source,
                wall,
                start,
                sample: Sample::default(),
            },
        );
        self.next
    }

    pub(super) fn finish(&mut self, key: u64, status: &'static str, wall: f64) -> Option<Value> {
        let mut request = self.active.remove(&key)?;
        let at = Instant::now();
        self.trim(at);
        let elapsed = at.duration_since(request.start).as_secs_f64();
        request.sample.elapsed = elapsed;
        let mut row = request.row(status);
        row["finished_at"] = wall.into();
        row["latency_ms"] = rounded(elapsed * 1000.).into();
        if self.finished.len() == super::FINISHED_LIMIT {
            self.finished.pop_front();
        }
        self.finished.push_back(Finished {
            at,
            status,
            tokens: row["output_tokens"].as_u64().unwrap_or_default(),
            ttft: row["ttft_ms"].as_f64().unwrap_or_default(),
            decode: row["decode_tps"].as_f64().unwrap_or_default(),
        });
        self.last = Some(row.clone());
        Some(row)
    }

    pub(super) fn snapshot(&mut self, engine: &Value, wall: f64) -> Value {
        self.trim(Instant::now());
        let (mut data, state) = if let Some((_, request)) = self.active.last_key_value() {
            (
                request.row("running"),
                if request.sample.first.is_some() {
                    "decode"
                } else {
                    "prefill"
                },
            )
        } else if let Some(last) = &self.last {
            (
                last.clone(),
                if last["status"] == "error" {
                    "error"
                } else {
                    "idle"
                },
            )
        } else {
            let mut data = Sample::default().metrics();
            data["status"] = "idle".into();
            data["request_id"] = "".into();
            data["model"] = local_name(engine["model"].as_str().unwrap_or_default()).into();
            (data, "idle")
        };
        let mut ttfts = vec![];
        let mut rates = vec![];
        let (mut success, mut failed, mut cancelled, mut output) = (0, 0, 0, 0u64);
        for row in &self.finished {
            match row.status {
                "complete" => {
                    success += 1;
                    output += row.tokens;
                    if row.ttft > 0. {
                        ttfts.push(row.ttft);
                    }
                    if row.decode > 0. {
                        rates.push(row.decode);
                    }
                }
                "cancelled" => cancelled += 1,
                _ => failed += 1,
            }
        }
        ttfts.sort_by(f64::total_cmp);
        let mean = |items: &[f64]| rounded(items.iter().sum::<f64>() / items.len().max(1) as f64);
        let p95 = ttfts
            .get((ttfts.len() * 95).div_ceil(100).saturating_sub(1))
            .copied()
            .unwrap_or_default();
        let active = self.active.len();
        let stats = json!({
            "type":"inference:telemetry","route":"local","state":state,"available":active>0 || self.last.is_some(),
            "active_requests":active,"queue_depth":active.saturating_sub(1),
            "requests_per_second":rounded(self.starts.len() as f64/60.),
            "rolling_window_s":300,"rolling_completed":success,"rolling_failed":failed,"rolling_cancelled":cancelled,
            "rolling_success_pct":rounded(success as f64 * 100. / (success+failed).max(1) as f64),
            "rolling_output_tokens":output,"rolling_avg_decode_tps":mean(&rates),
            "rolling_avg_ttft_ms":mean(&ttfts),"rolling_p95_ttft_ms":p95,"ts":wall,
            "engine_ready":engine["ready"]==true,"runtime_id":RUNTIME_ID,"runtime_name":"llama.cpp",
            "runtime_managed":engine["managed"]==true,"runtime_endpoint":""
        });
        data.as_object_mut()
            .unwrap()
            .extend(stats.as_object().unwrap().clone());
        data
    }
}
