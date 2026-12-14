use super::{field, manifest};
use chrono::{Datelike, TimeDelta, Timelike, Utc};
use serde_json::{json, Value};
use std::{cmp::Reverse, collections::BTreeMap};

const SAMPLES: [&str; 5] = [
    "latency_ms_samples",
    "ttft_ms_samples",
    "prefill_tps_samples",
    "generation_tps_samples",
    "tokens_per_request_samples",
];
const FIELDS: [&str; 15] = [
    "calls",
    "prompt_tokens",
    "completion_tokens",
    "total_tokens",
    "cached_prompt_tokens",
    "cache_hit_calls",
    "uncached_prompt_tokens",
    "reasoning_tokens",
    "cache_write_prompt_tokens",
    "exact_calls",
    "estimated_calls",
    "unpriced_calls",
    "timed_calls",
    "failed_calls",
    "cancelled_calls",
];
const HOURS: [&str; 9] = [
    "requests",
    "successful",
    "failed",
    "cancelled",
    "tokens",
    "cached_prompt_tokens",
    "uncached_prompt_tokens",
    "reasoning_tokens",
    "cache_write_prompt_tokens",
];

pub(super) fn days(v: &Value) -> usize {
    let n = v
        .as_i64()
        .or_else(|| v.as_f64().map(|n| n as i64))
        .or_else(|| v.as_str()?.trim().parse().ok())
        .or_else(|| v.as_bool().map(i64::from));
    if v == false || v.as_f64() == Some(0.) {
        30
    } else {
        n.unwrap_or(30).clamp(1, 45) as usize
    }
}

pub(super) fn round(n: f64, places: usize) -> f64 {
    format!("{n:.places$}").parse().unwrap_or(n)
}

#[test]
fn python_decimal_rounding_avoids_double_rounding_at_half_units() {
    assert_eq!(round(0.6064705, 6), 0.606471);
    assert_eq!(round(2.675, 2), 2.67);
    assert_eq!(round(0.125, 2), 0.12);
    assert_eq!(round(0.375, 2), 0.38);
}

fn integer(row: &Value, key: &str) -> u64 {
    row[key].as_u64().unwrap_or_default()
}

fn number(row: &Value, key: &str) -> f64 {
    row[key]
        .as_f64()
        .filter(|x| x.is_finite())
        .unwrap_or(0.)
        .max(0.)
}

fn add(target: &mut Value, key: &str, n: u64) {
    target[key] = integer(target, key).saturating_add(n).into();
}

fn money(target: &mut Value, source: &Value) {
    for key in ["cost_usd", "inference_time_s"] {
        target[key] = (number(target, key) + number(source, key)).into();
    }
}

fn rounded(row: &mut Value) {
    row["cost_usd"] = round(number(row, "cost_usd"), 8).into();
    row["inference_time_s"] = round(number(row, "inference_time_s"), 6).into();
}

fn ratio(row: &Value) -> f64 {
    let prompt = number(row, "prompt_tokens");
    if prompt > 0. {
        round(number(row, "cached_prompt_tokens") / prompt, 8)
    } else {
        0.
    }
}

fn status(row: &Value) -> &'static str {
    let estimated = integer(row, "estimated_calls") > 0;
    let exact = integer(row, "exact_calls") > 0;
    match (integer(row, "unpriced_calls") > 0, estimated, exact) {
        (true, true, _) | (true, _, true) => "partial",
        (_, false, false) => "unavailable",
        (_, true, _) => "estimated",
        _ => "exact",
    }
}

fn name(key: &str) -> String {
    match key {
        "openai" => "OpenAI".into(),
        "anthropic" => "Anthropic".into(),
        "gemini" => "Google AI".into(),
        "xai" => "xAI".into(),
        "nvidia" => "NVIDIA NIM".into(),
        "local" => "Local".into(),
        _ => {
            let mut upper = true;
            key.replace('_', " ")
                .chars()
                .map(|c| {
                    let out = if upper {
                        c.to_ascii_uppercase()
                    } else {
                        c.to_ascii_lowercase()
                    };
                    upper = !c.is_ascii_alphabetic();
                    out
                })
                .collect()
        }
    }
}

pub(super) fn model_row() -> Value {
    let mut row = json!({"inference_time_s":0.0,"cost_usd":0.0});
    for key in FIELDS {
        row[key] = 0.into();
    }
    for key in SAMPLES {
        row[key] = json!([]);
    }
    row
}

pub(super) fn provider_row() -> Value {
    let mut row = model_row();
    row["models"] = json!({});
    row["last_model"] = "".into();
    row["last_request_at"] = 0.into();
    row
}

pub(super) fn hour_row() -> Value {
    let mut row =
        json!({"inference_time_s":0.0,"cost_usd":0.0,"prompt_tokens":0,"completion_tokens":0});
    for key in HOURS {
        row[key] = 0.into();
    }
    row
}

fn merge(row: &mut Value, source: &Value) {
    for key in FIELDS {
        add(row, key, integer(source, key));
    }
    money(row, source);
}

fn limits(raw: &Value) -> Value {
    let mut result = json!({});
    if !raw.is_object() {
        return result;
    }
    for key in ["requests", "tokens"] {
        if raw[key].is_object() {
            for field in ["limit", "remaining", "used"] {
                result[key][field] = raw[key][field].as_u64().into();
            }
            let reset = super::field(&raw[key], "reset");
            result[key]["reset"] = if timing(reset) { reset } else { "" }.into();
        }
    }
    if let Some(status) = raw["status_code"].as_u64() {
        result["status_code"] = status.into();
    }
    if raw["stream_error"] == true && raw["status_code"] == 200 {
        result["stream_error"] = true.into();
        if let Some(status @ 400..=599) = raw["stream_status_code"].as_u64() {
            result["stream_status_code"] = status.into();
        }
    }
    let health = field(raw, "health");
    if matches!(health, "error" | "operational" | "throttled") {
        result["health"] = health.into();
    }
    let retry = field(raw, "retry_after");
    if timing(retry) {
        result["retry_after"] = retry.into();
    }
    if let Some(n) = raw["updated_at"].as_f64() {
        result["updated_at"] = n.into();
    }
    result["error"] = "".into();
    if let Some(id) = raw["model"].as_str() {
        result["model"] = manifest::route_name(id, false).into();
    }
    result
}

fn timing(raw: &str) -> bool {
    raw.len() <= 48
        && raw
            .bytes()
            .all(|b| b.is_ascii_digit() || b".:-+hmsdTZ".contains(&b))
}

pub(super) fn month(data: &Value, budget: Option<f64>, active: &str) -> Value {
    let now = Utc::now().date_naive();
    let first = now.with_day(1).unwrap();
    let days =
        (first.checked_add_months(chrono::Months::new(1)).unwrap() - first).num_days() as u32;
    let month = now.format("%Y-%m").to_string();
    let today = now.to_string();
    let mut providers = BTreeMap::new();
    let mut today_cost = None;
    for (day, source) in data["days"].as_object().into_iter().flatten() {
        if !day.starts_with(&month) {
            continue;
        }
        for (provider, item) in source["providers"].as_object().into_iter().flatten() {
            if provider == "local" || !manifest::identifier(provider) {
                continue;
            }
            let target = providers
                .entry(provider.clone())
                .or_insert_with(provider_row);
            merge(target, item);
            if number(item, "last_request_at") >= number(target, "last_request_at") {
                target["last_request_at"] = number(item, "last_request_at").into();
                let model = field(item, "last_model");
                target["last_model"] = if model.is_empty() {
                    ""
                } else {
                    manifest::route_name(model, false)
                }
                .into();
            }
            for (model, record) in item["models"].as_object().into_iter().flatten() {
                let id = manifest::route_name(model, false);
                let row = target["models"]
                    .as_object_mut()
                    .unwrap()
                    .entry(id)
                    .or_insert_with(model_row);
                merge(row, record);
            }
            if day == &today
                && (integer(item, "exact_calls") > 0 || integer(item, "estimated_calls") > 0)
            {
                *today_cost.get_or_insert(0.) += number(item, "cost_usd");
            }
        }
    }
    if !active.is_empty() {
        providers
            .entry(active.to_owned())
            .or_insert_with(provider_row);
    }
    for (provider, limit) in data["limits"].as_object().into_iter().flatten() {
        if manifest::identifier(provider) {
            providers
                .entry(provider.clone())
                .or_insert_with(provider_row)["limits"] = limits(limit);
        }
    }
    let mut total = model_row();
    total["last_model"] = "".into();
    total["last_request_at"] = 0.into();
    for (key, row) in &mut providers {
        row["name"] = name(key).into();
        if row.get("limits").is_none() {
            row["limits"] = json!({});
        }
        merge(&mut total, row);
        row["cost_status"] = status(row).into();
        row["cost_usd"] = round(number(row, "cost_usd"), 8).into();
        row["cache_share"] = ratio(row).into();
    }
    let cost = round(number(&total, "cost_usd"), 8);
    let status = status(&total);
    total["cost_status"] = status.into();
    total["cost_usd"] = cost.into();
    total["cache_share"] = ratio(&total).into();
    total["today_cost_usd"] = today_cost.map(|v| round(v, 8)).into();
    total["projected_cost_usd"] = (status != "unavailable")
        .then(|| round(cost / now.day() as f64 * days as f64, 8))
        .into();
    total["budget_usd"] = budget.into();
    total["remaining_budget_usd"] = budget.map(|limit| (limit - cost).max(0.)).into();
    total["budget_used_pct"] = budget
        .filter(|n| *n > 0.)
        .map(|limit| (cost / limit * 100.).min(100.))
        .into();
    total["month_elapsed_pct"] = (now.day() as f64 / days as f64 * 100.).into();
    total["days_remaining"] = (days - now.day()).into();
    json!({"period":month,"today":today,"providers":providers,"total":total})
}

#[derive(Default)]
struct Bucket {
    row: Value,
    samples: [Vec<f64>; 5],
}

impl Bucket {
    fn add(&mut self, source: &Value) {
        merge(&mut self.row, source);
        for (key, values) in SAMPLES.into_iter().zip(&mut self.samples) {
            values.extend(
                source[key]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .rev()
                    .take(256)
                    .filter_map(Value::as_f64)
                    .filter(|n| n.is_finite() && *n >= 0.),
            );
        }
    }

    fn finish(mut self) -> Value {
        let row = &mut self.row;
        rounded(row);
        row["cost_status"] = status(row).into();
        for (key, label) in [
            ("calls", "successful_requests"),
            ("failed_calls", "failed_requests"),
            ("cancelled_calls", "cancelled_requests"),
            ("total_tokens", "tokens"),
        ] {
            row[label] = row.as_object_mut().unwrap().remove(key).unwrap_or(0.into());
        }
        let success = integer(row, "successful_requests");
        let failed = integer(row, "failed_requests");
        let decided = success.saturating_add(failed);
        row["requests"] = decided
            .saturating_add(integer(row, "cancelled_requests"))
            .into();
        for (key, value) in [("success_rate", success), ("failure_rate", failed)] {
            row[key] = round(value as f64 / decided.max(1) as f64 * 100., 2).into();
        }
        for key in [
            "tokens",
            "prompt_tokens",
            "completion_tokens",
            "reasoning_tokens",
        ] {
            row[format!("avg_{key}")] = if success > 0 {
                round(number(row, key) / success as f64, 2)
            } else {
                0.
            }
            .into();
        }
        row["cache_share"] = ratio(row).into();
        row["performance_samples"] = self.samples[0].len().into();
        for (index, values) in self.samples.iter_mut().enumerate() {
            let avg =
                (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64);
            if index < 4 {
                let label = [
                    "avg_latency_ms",
                    "avg_ttft_ms",
                    "prefill_tps",
                    "generation_tps",
                ][index];
                let fallback = || {
                    (index == 0 && integer(row, "timed_calls") > 0).then(|| {
                        number(row, "inference_time_s") / number(row, "timed_calls") * 1000.
                    })
                };
                row[label] = avg.or_else(fallback).map(|n| round(n, 2)).into();
            }
            if matches!(index, 2 | 3) {
                continue;
            }
            values.sort_unstable_by(f64::total_cmp);
            let suffix = match index {
                0 => "latency_ms",
                1 => "ttft_ms",
                _ => "tokens",
            };
            for p in [50, 95, 99] {
                if index == 4 && p == 99 {
                    continue;
                }
                let rank = (values.len() * p).div_ceil(100).saturating_sub(1);
                let n = values.get(rank).map(|v| round(*v, 2));
                row[format!("p{p}_{suffix}")] = n.or((index == 4).then_some(0.)).into();
            }
            if index == 4 {
                row["max_tokens"] = round(values.last().copied().unwrap_or_default(), 2).into();
            }
        }
        self.row
    }

    fn model(provider: &str, model: &str, source: &Value) -> Self {
        let runtime = field(source, "runtime_id");
        let runtime = if manifest::identifier(runtime) {
            runtime
        } else {
            ""
        };
        let mut result = Self {
            row: json!({"key":format!("{provider}:{model}"),"model":model,"provider":provider,
            "provider_name":name(provider),"runtime_id":runtime}),
            ..Default::default()
        };
        result.add(source);
        result
    }
}

fn sum(rows: &[Value]) -> Value {
    let mut data = json!({"requests":0,"successful":0,"failed":0,"tokens":0});
    for row in rows {
        for (key, source) in [
            ("requests", "requests"),
            ("successful", "successful_requests"),
            ("failed", "failed_requests"),
            ("tokens", "tokens"),
        ] {
            add(&mut data, key, integer(row, source));
        }
    }
    data
}

fn change(current: u64, previous: u64) -> Option<f64> {
    (previous > 0).then(|| {
        round(
            (current as f64 - previous as f64) / previous as f64 * 100.,
            2,
        )
    })
}

fn peaks(rows: &[Value], field: &str) -> Vec<Value> {
    let mut peaks = rows
        .iter()
        .filter(|row| integer(row, "requests") > 0 || integer(row, "tokens") > 0)
        .collect::<Vec<_>>();
    peaks.sort_by_key(|row| Reverse((integer(row, "requests"), integer(row, "tokens"))));
    peaks
        .into_iter()
        .take(3)
        .map(|row| json!({field:row[field],"requests":row["requests"],"tokens":row["tokens"]}))
        .collect()
}

pub(super) fn models(stored: &Value, days: usize) -> Value {
    let now = Utc::now();
    let start = now.date_naive() - TimeDelta::days(days as i64 - 1);
    let mut daily = Vec::new();
    let mut groups = BTreeMap::<String, Bucket>::new();
    let mut totals = Bucket {
        row: json!({"local_requests":0,"cloud_requests":0}),
        ..Default::default()
    };
    let mut pattern = (0..24).map(|hour| json!({"hour":hour})).collect::<Vec<_>>();
    let mut activity = Vec::new();
    let mut recent = [0u64; 3];
    let mut available = false;
    for offset in 0..days {
        let date = (start + TimeDelta::days(offset as i64)).to_string();
        let day = &stored["days"][&date];
        let mut summary = Bucket {
            row: json!({"date":date,"models":[]}),
            ..Default::default()
        };
        summary.add(&Value::Null);
        for (provider, row) in day["providers"].as_object().into_iter().flatten() {
            if !manifest::identifier(provider) {
                continue;
            }
            let provider = provider.to_ascii_lowercase();
            for (id, source) in row["models"].as_object().into_iter().flatten() {
                let attempts = integer(source, "calls")
                    .saturating_add(integer(source, "failed_calls"))
                    .saturating_add(integer(source, "cancelled_calls"));
                if attempts == 0
                    && integer(source, "total_tokens") == 0
                    && integer(source, "timed_calls") == 0
                {
                    continue;
                }
                let model = manifest::route_name(id, provider == "local");
                let key = format!("{provider}:{model}");
                let sample = Bucket::model(&provider, model, source).finish();
                match groups.get_mut(&key) {
                    Some(bucket) => bucket.add(source),
                    None => {
                        groups.insert(key, Bucket::model(&provider, model, source));
                    }
                }
                summary.add(source);
                summary.row["models"].as_array_mut().unwrap().push(sample);
                totals.add(source);
                add(
                    &mut totals.row,
                    if provider == "local" {
                        "local_requests"
                    } else {
                        "cloud_requests"
                    },
                    attempts,
                );
            }
        }
        daily.push(summary.finish());
        let mut hours = Vec::new();
        for (hour, target) in pattern.iter_mut().enumerate() {
            let stored = &day["hours"][format!("{hour:02}")];
            let mut sample = json!({"hour":hour});
            for key in HOURS {
                sample[key] = integer(stored, key).into();
                add(target, key, integer(stored, key));
            }
            money(&mut sample, stored);
            rounded(&mut sample);
            money(target, &sample);
            let age = (days - offset - 1) * 24 + now.hour() as usize;
            let requests = integer(stored, "requests");
            let tokens = integer(stored, "tokens");
            available |= requests > 0 || tokens > 0;
            if let Some(age) = age.checked_sub(hour) {
                if age < 24 {
                    recent[0] = recent[0].saturating_add(requests);
                    recent[2] = recent[2].saturating_add(tokens);
                } else if age < 48 {
                    recent[1] = recent[1].saturating_add(requests);
                }
            }
            if offset + 7 >= days {
                hours.push(sample);
            }
        }
        if offset + 7 >= days {
            activity.push(json!({"date":date,"hours":hours}));
        }
    }
    for row in &mut pattern {
        rounded(row);
    }
    let mut models = groups.into_values().map(Bucket::finish).collect::<Vec<_>>();
    models.sort_by_cached_key(|row| {
        (
            Reverse(integer(row, "tokens")),
            Reverse(integer(row, "requests")),
            field(row, "model").to_lowercase(),
        )
    });
    totals.add(&Value::Null);
    let this = sum(&daily[days.saturating_sub(7)..]);
    let last = sum(&daily[days.saturating_sub(14)..days.saturating_sub(7)]);
    let delta = json!({"requests":change(integer(&this,"requests"),integer(&last,"requests")),
        "tokens":change(integer(&this,"tokens"),integer(&last,"tokens"))});
    json!({"days":days,"start":start.to_string(),"end":now.date_naive().to_string(),"daily":daily,
        "models":models,"totals":totals.finish(),"week_over_week":{"this_week":this,"last_week":last,"change_pct":delta},
        "recent_activity":{"last_24h_requests":recent[0],"prev_24h_requests":recent[1],"last_24h_tokens":recent[2],
           "change_24h_pct":change(recent[0],recent[1])},
        "peak_hours":peaks(&pattern,"hour"),"peak_days":peaks(&daily,"date"),
        "hourly_pattern":pattern,"hourly_activity":activity,"hourly_available":available,
        "hour_timezone":"UTC","current_hour_utc":now.format("%Y-%m-%dT%H:00:00Z").to_string()})
}
