use super::{field, history, manifest, regular, snapshot};
use crate::native::catalog::document;
use anyhow::{ensure, Context, Result};
use chrono::{Datelike, NaiveDate, NaiveTime, TimeDelta, Timelike, Utc};
use serde_json::{json, Value};
use std::{
    fs::OpenOptions,
    io::{Read, Write},
    path::Path,
};
use tempfile::NamedTempFile;
use variant1_kernel_supervisor::bridge::parse_payload;

const MAX_BYTES: u64 = 64 * 1024 * 1024;

fn load(dir: &Path) -> Result<(Option<Vec<u8>>, Value)> {
    ensure!(
        dir.is_dir() && dir.canonicalize()? == dir,
        "invalid usage path"
    );
    let path = dir.join("cloud_usage.json");
    if !regular(&path)? {
        return Ok((None, json!({"version":3,"days":{},"limits":{}})));
    }
    let mut open = OpenOptions::new();
    open.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = open.open(&path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.len() <= MAX_BYTES && crate::profile_owner::same_file(&file, &path)?,
        "invalid usage file"
    );
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 == meta.len(), "usage file changed");
    let mut value = parse_payload(&bytes)?;
    ensure!(
        value.is_object()
            && value
                .get("version")
                .is_none_or(|v| v.as_u64().is_some_and(|n| n <= 3)),
        "unsupported usage version"
    );
    ensure!(
        value["days"].is_object() && value.get("limits").is_none_or(Value::is_object),
        "invalid usage data"
    );
    if value.get("limits").is_none() {
        value["limits"] = json!({});
    }
    Ok((Some(bytes), value))
}

fn save(dir: &Path, before: Option<Vec<u8>>, data: &Value) -> Result<()> {
    let mut file = NamedTempFile::new_in(dir)?;
    serde_json::to_writer(file.as_file_mut(), data)?;
    file.flush()?;
    ensure!(
        file.as_file().metadata()?.len() <= MAX_BYTES,
        "usage file exceeds limit"
    );
    file.as_file().sync_all()?;
    ensure!(load(dir)?.0 == before, "usage changed externally");
    ensure!(
        crate::profile_owner::same_file(file.as_file(), file.path())?,
        "usage staging file changed"
    );
    file.persist(dir.join("cloud_usage.json"))?;
    #[cfg(unix)]
    std::fs::File::open(dir)?.sync_all()?;
    Ok(())
}

struct Prices {
    input: f64,
    output: f64,
    read: f64,
    write: f64,
}

fn prices(cloud: &Value, provider: &str, model: &str) -> Option<Prices> {
    let custom = &cloud["pricing"];
    let item = custom.get(model).unwrap_or(&custom[provider][model]);
    let number = |key: &str| {
        item[key]
            .as_f64()
            .or_else(|| item[key].as_str()?.parse().ok())
            .filter(|n| (0.0..1e12).contains(n))
    };
    let custom = number("input_per_million").zip(number("output_per_million"));
    let (input, output) =
        custom.or_else(|| match (provider, model.to_ascii_lowercase().as_str()) {
            ("gemini", "gemini-3.5-flash") => Some((1.5, 9.0)),
            ("anthropic", "claude-sonnet-4-6" | "claude-sonnet-4-5") => Some((3., 15.)),
            ("openai", "gpt-5.4") => Some((2.5, 15.)),
            ("openai", "gpt-5.2") => Some((1.75, 14.)),
            ("xai", "grok-4.3") => Some((1.25, 2.5)),
            _ => None,
        })?;
    // A cache request is not a hit. Without a quoted cache rate or
    // explicit charge, keep the regular input rate and mark it estimated.
    Some(Prices {
        input,
        output,
        read: number("cache_read_per_million").unwrap_or(input),
        write: number("cache_write_per_million").unwrap_or(input),
    })
}

fn cost(
    receipt: &Value,
    prompt: u64,
    completion: u64,
    settings: impl FnOnce() -> Value,
) -> (&'static str, f64) {
    let route = &receipt["route"];
    let provider = field(route, "provider");
    let counts = &receipt["usage"];
    if let Some(n) = counts["cost_usd"]
        .as_f64()
        .filter(|v| v.is_finite() && *v >= 0.)
    {
        return ("exact_calls", n);
    }
    // xAI supports both account types. Use the actual adapter on this
    // receipt, not the user's current (potentially edited) billing choice.
    if variant1_host::credentials::subscription::supported(provider)
        || route["adapter"] == "xai.responses"
        || !counts["input_tokens"].is_u64()
        || !counts["output_tokens"].is_u64()
    {
        return ("unpriced_calls", 0.);
    }
    let Some(rates) = prices(&settings()["cloud"], provider, field(route, "model")) else {
        return ("unpriced_calls", 0.);
    };
    let cached = counts["cached_input_tokens"].as_u64().unwrap_or_default();
    let write = counts["cache_write_input_tokens"]
        .as_u64()
        .unwrap_or_default();
    let Some(base) = prompt
        .checked_sub(cached)
        .and_then(|v| v.checked_sub(write))
    else {
        return ("unpriced_calls", 0.);
    };
    let usd = base as f64 * rates.input
        + completion as f64 * rates.output
        + cached as f64 * rates.read
        + write as f64 * rates.write;
    ("estimated_calls", usd / 1e6)
}

fn object<'a>(
    parent: &'a mut Value,
    key: &str,
    empty: impl FnOnce() -> Value,
) -> Result<&'a mut Value> {
    let row = parent
        .as_object_mut()
        .context("invalid usage object")?
        .entry(key)
        .or_insert_with(empty);
    ensure!(row.is_object(), "invalid usage row");
    Ok(row)
}

fn add(row: &mut Value, key: &str, count: u64) -> Result<()> {
    let total = match row.get(key) {
        Some(v) => v
            .as_u64()
            .context("invalid usage counter")?
            .checked_add(count)
            .context("usage overflow")?,
        None => count,
    };
    row[key] = total.into();
    Ok(())
}

fn amount(row: &mut Value, key: &str, delta: f64) -> Result<()> {
    let prev = match row.get(key) {
        Some(v) => v.as_f64().context("invalid usage amount")?,
        None => 0.,
    };
    let total = prev + delta;
    ensure!(
        total.is_finite() && prev >= 0. && delta >= 0.,
        "invalid usage amount"
    );
    row[key] = total.into();
    Ok(())
}

fn sample(target: &mut Value, key: &str, value: f64) -> Result<()> {
    let samples = target
        .as_object_mut()
        .context("missing usage model")?
        .entry(key)
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .context("invalid samples")?;
    samples.push(snapshot::round(value, 6).into());
    if samples.len() > 256 {
        samples.drain(..samples.len() - 256);
    }
    Ok(())
}

fn prune(days: &mut Value, now: chrono::DateTime<Utc>) -> Result<()> {
    let cutoff = (now - TimeDelta::days(45)).naive_utc();
    days.as_object_mut()
        .context("invalid usage days")?
        .retain(|key, _| {
            if key.len() != 10 {
                return true;
            }
            let date = NaiveDate::parse_from_str(key, "%Y-%m-%d")
                .ok()
                .filter(|date| date.year() > 0 && date.to_string() == *key);
            date.is_none_or(|date| date.and_time(NaiveTime::MIN) >= cutoff)
        });
    Ok(())
}

#[test]
fn retention_matches_utc_midnight_and_preserves_unrecognized_entries() {
    use chrono::TimeZone;

    let now = Utc.with_ymd_and_hms(2026, 2, 15, 0, 0, 0).unwrap();
    let mut days = json!({
        "2025-12-31": {}, "2026-01-01": {}, "2026-01-02": {}, "2026-02-16": {},
        "0000-01-01": {}, "2025-12-32": {}, "2025-1-2": {}
    });
    prune(&mut days, now).unwrap();
    assert!(days.get("2025-12-31").is_none());
    assert!(days.get("2026-01-01").is_some());
    prune(&mut days, now + TimeDelta::seconds(1)).unwrap();
    assert_eq!(
        days,
        json!({
            "2026-01-02": {}, "2026-02-16": {},
            "0000-01-01": {}, "2025-12-32": {}, "2025-1-2": {}
        })
    );
}

pub(super) fn record(
    dir: &Path,
    receipt: &Value,
    observed: &Value,
    local: Option<&history::Metrics>,
) -> Result<()> {
    let (before, mut data) = load(dir)?;
    let now = Utc::now();
    prune(&mut data["days"], now)?;
    let timestamp = now.timestamp_millis() as f64 / 1000.;
    let day = object(
        &mut data["days"],
        &now.date_naive().to_string(),
        || json!({"providers":{},"hours":{}}),
    )?;
    let provider = field(&receipt["route"], "provider");
    let model = field(&receipt["route"], "model");
    let counts = &receipt["usage"];
    let outcome = field(receipt, "outcome");
    let duration = local
        .and_then(|m| m.duration_s)
        .or_else(|| receipt["duration_s"].as_f64())
        .unwrap_or_default();
    let count = |key: &str| counts[key].as_u64().unwrap_or_default();
    let cached = count("cached_input_tokens");
    let mut prompt = count("prompt_token_volume");
    let mut completion = super::billable_output(receipt);
    let mut uncached = count("uncached_input_tokens");
    if let Some(metrics) = local {
        let bound = counts["reported_fields"]
            .as_array()
            .filter(|fields| fields.iter().any(|field| field == "total_tokens"))
            .and_then(|_| counts["total_tokens"].as_u64())
            .unwrap_or(u64::MAX);
        if counts["input_tokens"].is_null() {
            prompt = metrics.prompt.min(bound.saturating_sub(completion));
            uncached = prompt.saturating_sub(cached);
        }
        if counts["output_tokens"].is_null() {
            completion = metrics.output.min(bound.saturating_sub(prompt));
        }
    }
    let total = count("token_volume").max(prompt + completion);
    let (kind, cost) = cost(receipt, prompt, completion, || {
        document::load(dir).unwrap_or_default()
    });
    let common = [
        ("prompt_tokens", prompt),
        ("completion_tokens", completion),
        ("cached_prompt_tokens", cached),
        ("uncached_prompt_tokens", uncached),
        ("reasoning_tokens", count("reasoning_tokens")),
        (
            "cache_write_prompt_tokens",
            count("cache_write_input_tokens"),
        ),
    ];
    let apply = |row: &mut Value, hour: bool| -> Result<()> {
        match (outcome, hour) {
            ("cancelled", true) => add(row, "cancelled", 1),
            ("cancelled", false) => add(row, "cancelled_calls", 1),
            ("failed", true) => add(row, "failed", 1),
            ("failed", false) => add(row, "failed_calls", 1),
            _ => {
                for (key, n) in common {
                    add(row, key, n)?;
                }
                amount(row, "inference_time_s", duration)?;
                amount(row, "cost_usd", cost)?;
                if hour {
                    add(row, "tokens", total)?;
                    add(row, "successful", 1)?;
                } else {
                    add(row, "total_tokens", total)?;
                    add(row, "calls", 1)?;
                    add(row, "timed_calls", 1)?;
                    add(row, "cache_hit_calls", u64::from(cached > 0))?;
                    add(row, kind, 1)?;
                }
                Ok(())
            }
        }
    };
    let providers = object(day, "providers", || json!({}))?;
    let row = object(providers, provider, snapshot::provider_row)?;
    row["last_model"] = model.into();
    row["last_request_at"] = timestamp.into();
    if local.is_some() {
        row["last_runtime_id"] = history::RUNTIME_ID.into();
    }
    apply(row, false)?;
    let models = object(row, "models", || json!({}))?;
    let model_row = object(models, model, snapshot::model_row)?;
    apply(model_row, false)?;
    if local.is_some() {
        model_row["runtime_id"] = history::RUNTIME_ID.into();
    }
    if outcome == "succeeded" {
        sample(model_row, "latency_ms_samples", duration * 1000.)?;
        if let Some(ms) = local
            .and_then(|m| m.ttft_ms)
            .or_else(|| receipt["ttft_ms"].as_f64())
        {
            sample(model_row, "ttft_ms_samples", ms)?;
        }
        if let Some(rate) = local.and_then(|m| m.prefill_tps) {
            sample(model_row, "prefill_tps_samples", rate)?;
        }
        if let Some(rate) = local.and_then(|m| m.generation_tps) {
            sample(model_row, "generation_tps_samples", rate)?;
        }
        if local.is_some() || counts["token_volume"].is_number() {
            sample(model_row, "tokens_per_request_samples", total as f64)?;
        }
    }
    let hours = object(day, "hours", || json!({}))?;
    let hour = object(hours, &format!("{:02}", now.hour()), snapshot::hour_row)?;
    add(hour, "requests", 1)?;
    apply(hour, true)?;
    if provider != "local" && observed["limits"].is_object() {
        let mut limits = observed["limits"].clone();
        limits["model"] = model.into();
        limits["updated_at"] = timestamp.into();
        data["limits"][provider] = limits;
    }
    data["version"] = 3.into();
    save(dir, before, &data)
}

pub(super) fn query(dir: &Path, daily: bool, days: usize) -> Result<Value> {
    let Ok((_, stored)) = load(dir) else {
        return Ok(json!({"type":"error","error":"usage_unavailable"}));
    };
    if daily {
        return Ok(json!({"type":"model:usage","model_usage":snapshot::models(&stored,days)}));
    }
    Ok(json!({"type":"cloud:usage","cloud_usage":month(dir,&stored)}))
}

pub(super) fn operations(dir: &Path) -> Option<(Value, Value)> {
    let (Some(_), stored) = load(dir).ok()? else {
        return None;
    };
    Some((month(dir, &stored), snapshot::models(&stored, 30)))
}

fn month(dir: &Path, stored: &Value) -> Value {
    let settings = document::load(dir).unwrap_or_default();
    let cloud = &settings["cloud"];
    let active = field(cloud, "provider").to_ascii_lowercase();
    let active = if manifest::identifier(&active) {
        active.as_str()
    } else {
        ""
    };
    let budget = cloud["monthly_budget_usd"]
        .as_f64()
        .or_else(|| cloud["monthly_budget_usd"].as_str()?.parse().ok())
        .filter(|n| n.is_finite())
        .map(|n| n.max(0.));
    snapshot::month(stored, budget, active)
}

#[test]
fn cache_metering_only_counts_observed_tokens_and_preserves_provider_charges() {
    use variant1_host::models::Usage;
    let model = "claude-sonnet-4-6";
    let usage = Usage {
        input_tokens: Some(100),
        output_tokens: Some(20),
        cached_tokens: Some(70),
        cache_write_tokens: Some(30),
        ..Default::default()
    };
    let mut receipt = json!({"route":{"provider":"anthropic","model":model,"adapter":"anthropic.messages"},
        "usage":manifest::normalize(&usage,&Value::Null,true,false)});
    assert_eq!(receipt["usage"]["prompt_token_volume"], 200);
    assert_eq!(receipt["usage"]["uncached_input_tokens"], 130);
    let pricing = || json!({"cloud":{"pricing":{model:{"input_per_million":3,"output_per_million":15,"cache_read_per_million":1,"cache_write_per_million":5}}}});
    assert_eq!(
        cost(&receipt, 200, 20, pricing),
        ("estimated_calls", 820. / 1e6)
    );
    assert_eq!(
        cost(&receipt, 200, 20, Value::default),
        ("estimated_calls", 900. / 1e6)
    );
    let no_prices = || panic!("subscription or exact charge must not read settings");
    for (provider, adapter) in [
        ("openai-codex", "openai_codex.responses"),
        ("chatgpt", "chatgpt.responses"),
        ("xai", "xai.responses"),
        ("opencode-go-workspace", "openai.responses"),
    ] {
        receipt["route"]["provider"] = provider.into();
        receipt["route"]["adapter"] = adapter.into();
        assert_eq!(cost(&receipt, 200, 20, no_prices), ("unpriced_calls", 0.));
        for exact in [0., 0.125] {
            receipt["usage"]["cost_usd"] = exact.into();
            assert_eq!(cost(&receipt, 200, 20, no_prices), ("exact_calls", exact));
        }
        receipt["usage"]["cost_usd"] = Value::Null;
    }
    receipt["route"] =
        json!({"provider":"xai","adapter":"openai.chat_completions","model":"grok-4.3"});
    assert_eq!(
        cost(&receipt, 200, 20, Value::default),
        ("estimated_calls", 300. / 1e6)
    );
    assert_eq!(
        cost(&receipt, 50, 20, Value::default),
        ("unpriced_calls", 0.)
    );
}
