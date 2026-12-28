use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use variant1_runtime::display::text;

fn alias<'a>(raw: &'a Value, key: &str, alt: &str) -> &'a Value {
    raw.get(key).filter(|v| !v.is_null()).unwrap_or(&raw[alt])
}

fn number(value: &Value) -> f64 {
    value
        .as_f64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|v| v.is_finite())
        .unwrap_or_default()
}

fn evidence(value: &Value) -> Vec<Value> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .take(8)
        .filter_map(|item| {
            let kind = item["kind"].as_str()?.trim().to_lowercase();
            if !matches!(
                kind.as_str(),
                "file" | "folder" | "url" | "screen" | "search" | "command"
            ) {
                return None;
            }
            let body = text(&item["value"], 400, false);
            if body.is_empty() && kind != "screen" {
                return None;
            }
            let mut row = json!({"kind":kind,"id":text(&item["id"],80,false),
            "label":text(&item["label"],120,false),"value":body});
            let tool = text(&item["tool"], 80, false);
            if !tool.is_empty() {
                row["tool"] = tool.into();
            }
            Some(row)
        })
        .collect()
}

fn thought(raw: &Value) -> bool {
    raw["kind"] == "thinking"
        && matches!(
            raw["source"].as_str(),
            Some("provider_summary" | "provider_reasoning")
        )
}

fn step(raw: &Value) -> Option<Value> {
    let label = text(&raw["label"], 160, true);
    if label.is_empty() {
        return None;
    }
    let kind = raw["kind"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    let kind = match kind.as_str() {
        "tool" | "note" | "step" | "thinking" | "text" => kind.as_str(),
        _ => "note",
    };
    let summary = thought(raw);
    let status = raw["status"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    let status = match status.as_str() {
        "" => "done",
        "ok" | "done" | "error" | "cancelled" => status.as_str(),
        "discarded" if summary => "discarded",
        "interrupted" | "timed_out" | "skipped" | "degraded" if !summary => status.as_str(),
        "running" if summary => "cancelled",
        "running" => "interrupted",
        _ => "unknown",
    };
    let mut result = json!({"id":text(&raw["id"],40,false),"kind":kind,"label":label,"status":status,"ts":number(&raw["ts"])});
    if number(&raw["ts"]) == 0.0 {
        result["ts"] = 0.into();
    }
    if summary {
        result["source"] = raw["source"].clone();
        if let Some(revision) = raw["summary_revision"].as_i64() {
            result["summary_revision"] = revision.max(0).into();
        }
        if let Some(page) = raw["summary_page"]
            .as_u64()
            .filter(|n| (1..=200).contains(n))
        {
            result["summary_page"] = page.into();
        }
    }
    if let Some(segment) = raw["segment"].as_i64().filter(|v| *v > 0) {
        result["segment"] = segment.into();
    }
    let detail_limit = if matches!(kind, "thinking" | "text") {
        16000
    } else {
        400
    };
    for (key, alt, limit) in [
        ("detail", "detail", detail_limit),
        ("tool", "tool", 80),
        ("key", "key", 160),
        ("call_id", "callId", 128),
        ("raw_status", "rawStatus", 64),
        ("args_preview", "argsPreview", 600),
        ("cell_action", "cellAction", 140),
        ("result_preview", "resultPreview", 800),
    ] {
        let value = text(alias(raw, key, alt), limit, true);
        if !value.is_empty() {
            result[key] = value.into();
        }
    }
    for (key, alt) in [("started_at", "startedAt"), ("completed_at", "completedAt")] {
        let stamp = number(alias(raw, key, alt));
        if stamp > 0.0 {
            result[key] = stamp.into();
        }
    }
    for (key, alt) in [
        ("duration_ms", "durationMs"),
        ("admission_ms", "admissionMs"),
    ] {
        let duration = (number(alias(raw, key, alt)) as u64).min(86_400_000);
        if duration > 0 {
            result[key] = duration.into();
        }
    }
    let evidence = evidence(&raw["evidence"]);
    if !evidence.is_empty() {
        result["evidence"] = evidence.into();
    }
    Some(result)
}

pub(super) fn steps(raw: &Value, key: &str) -> Vec<Value> {
    let limit = if key == "steps" { 48 } else { 200 };
    let values: Vec<_> = raw
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| {
            let named = v["id"].as_str().is_some_and(|s| !s.trim().is_empty());
            match key {
                "provider_summaries" => named && thought(v),
                "text_segments" => named && v["kind"] == "text",
                _ => true,
            }
        })
        .collect();
    let skip = values.len().saturating_sub(limit);
    let omitted = values.iter().fold(skip, |count, item| {
        count
            .saturating_add(number(alias(item, "omitted_before", "omittedBefore")) as usize)
            .min(1_000_000)
    });
    let mut out: Vec<_> = values.into_iter().skip(skip).filter_map(step).collect();
    if let Some(first) = out.first_mut().filter(|_| omitted > 0) {
        first["omitted_before"] = omitted.into();
    }
    out
}

pub(super) fn receipt(raw: &Value) -> Option<Value> {
    let model = text(&raw["model"], 120, false);
    let duration = number(alias(raw, "durationMs", "duration_ms")) as u64;
    let count = number(alias(raw, "toolCount", "tool_count")) as u64;
    if model.is_empty() && duration == 0 && count == 0 {
        return None;
    }
    let route = raw["route"]
        .as_str()
        .filter(|s| matches!(*s, "cloud" | "local"))
        .unwrap_or_default();
    let measurement = text(&raw["measurement"], 40, false);
    let mut value = json!({"model":model,"provider":text(&raw["provider"],80,false),"route":route,
        "durationMs":duration,"toolCount":count,"measurement":if measurement.is_empty(){"estimated"}else{&measurement}});
    for (key, alt) in [
        ("promptTokens", "prompt_tokens"),
        ("cachedInputTokens", "cached_input_tokens"),
    ] {
        let value_raw = alias(raw, key, alt);
        if !value_raw.is_null() {
            value[key] = (number(value_raw) as u64).into();
        }
    }
    Some(value)
}

pub(super) fn turn_receipt(raw: &Value, run: &Value) -> Option<Value> {
    if raw.get("run_id").is_none() {
        return receipt(raw);
    }
    if !run.as_str().is_some_and(|s| !s.is_empty()) || *run != raw["run_id"] {
        return None;
    }
    let clean = super::receipts::sanitize(raw);
    let values = |key: &str| {
        clean[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let provider = values("routes");
    let route = match provider.as_str() {
        "" => "",
        "local" => "local",
        _ => "cloud",
    };
    receipt(&json!({
        "model":values("models"),"provider":provider,"route":route,
        "durationMs":(number(&clean["wall_time_s"])*1000.0).round(),
        "toolCount":clean["tool_calls"],"promptTokens":clean["prompt_tokens"],
        "cachedInputTokens":clean["cached_input_tokens"],"measurement":"run_receipt"
    }))
}

pub(super) fn merge(message: &mut Value) {
    let mut summaries = steps(&message["provider_summaries"], "provider_summaries");
    let narration = steps(&message["text_segments"], "text_segments");
    if summaries.is_empty() && narration.is_empty() {
        return;
    }
    let ids: HashSet<String> = summaries
        .iter()
        .chain(&narration)
        .filter_map(|row| row["id"].as_str().map(str::to_owned))
        .collect();
    let mut unmatched: HashMap<(i64, String), (String, usize)> = HashMap::new();
    summaries.retain(|row| {
        let (Some(segment), Some(detail), Some(source)) = (
            row["segment"].as_i64(),
            row["detail"].as_str(),
            row["source"].as_str(),
        ) else {
            return true;
        };
        // Paged streams were compared as complete passages by the driver.
        // A common opening page alone does not make the passages equal.
        if row.get("summary_page").is_some()
            || row["status"] != "done"
            || [
                " characters total]",
                "[Thought truncated]",
                "[Summary truncated]",
            ]
            .iter()
            .any(|end| detail.ends_with(end))
        {
            return true;
        }
        let (previous, count) = unmatched
            .entry((segment, detail.to_owned()))
            .or_insert((source.to_owned(), 0));
        if *count > 0 && previous != source {
            *count -= 1;
            return false;
        }
        *previous = source.to_owned();
        *count += 1;
        true
    });
    let mut combined: Vec<Value> = message["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| item["id"].as_str().is_none_or(|id| !ids.contains(id)))
        .cloned()
        .collect();
    if !summaries.is_empty() {
        message["provider_summaries"] = json!(summaries);
    }
    combined.extend(summaries);
    combined.extend(narration);
    combined.sort_by(|a, b| number(&a["ts"]).total_cmp(&number(&b["ts"])));
    message["steps"] = combined.into();
}
