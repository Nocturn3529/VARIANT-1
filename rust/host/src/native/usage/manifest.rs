use super::{field, now, Request, COUNTS};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use variant1_host::models::{Endpoint, Usage};

pub(super) const SCHEMA: &str = "variant1.model-request-manifest.v1";

fn id(prefix: &str) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let mut bytes = [0; 16];
    if getrandom::fill(&mut bytes).is_err() {
        bytes[..8].copy_from_slice(&now().to_bits().to_be_bytes());
        bytes[8..].copy_from_slice(&NEXT.fetch_add(1, Ordering::Relaxed).to_be_bytes());
    }
    format!("{prefix}_{:032x}", u128::from_be_bytes(bytes))
}

pub(super) fn identifier(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 300
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".:-_".contains(&b))
        && !text.contains("..")
        && !["sk-", "ghp_", "AIza", "xoxb-", "hf_"]
            .iter()
            .any(|p| text.starts_with(*p))
        && variant1_runtime::display::text(&Value::from(text), 300, false) == text
}

pub(super) fn route_name(raw: &str, local: bool) -> &str {
    let name = if local {
        raw.rsplit(['/', '\\']).next().unwrap_or("")
    } else {
        raw
    };
    if !name.is_empty()
        && name.len() <= 300
        && !name.starts_with(['/', '.'])
        && !name.contains("..")
        && !name.contains(":/")
        && name.split('/').count() <= 2
        && name.split('/').all(|s| {
            !s.is_empty()
                && !["sk-", "ghp_", "AIza", "xoxb-", "hf_"]
                    .iter()
                    .any(|p| s.starts_with(*p))
        })
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || " .-_:()/+@".contains(c))
        && variant1_runtime::display::text(&Value::from(name), 300, false) == name
    {
        name
    } else {
        "unknown"
    }
}

pub(super) fn source(raw: &str) -> &str {
    match raw {
        "automation" | "child" | "chat" | "gateway" | "messaging" | "worker" | "agent" | "goal"
        | "compaction" => raw,
        _ => "",
    }
}

pub(super) fn privacy() -> Value {
    json!({"policy":"metadata_only_with_process_equality.v2","prompt_text_stored":false,
        "tool_values_stored":false,"image_data_stored":false,"headers_stored":false,"url_stored":false,
        "payload_hash_stored":false,"process_scoped_equality_ids_stored":false,"exact_payload_ref":null})
}

fn images(rows: &[Value]) -> usize {
    rows.iter()
        .map(|row| {
            let blocks = |key: &str| {
                row[key]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|part| {
                        matches!(
                            part["type"].as_str(),
                            Some("image" | "image_url" | "input_image")
                        ) || part.get("inlineData").is_some()
                            || part.get("inline_data").is_some()
                    })
                    .count()
            };
            blocks("content") + blocks("attachments") + blocks("parts")
        })
        .sum()
}

pub(super) fn build(input: &Request<'_>, local_model: Option<&str>) -> Value {
    let payload = &input.prepared.payload;
    let local = input.prepared.endpoint == Endpoint::Local;
    let mode = if local { "local" } else { "cloud" };
    let provider = if local {
        "local"
    } else {
        field(input.route, "provider")
    };
    let provider = if identifier(provider) && provider.len() <= 80 {
        provider
    } else {
        "unknown"
    };
    let model = route_name(local_model.unwrap_or_else(|| input.profile.model()), local);
    let transport = match input.prepared.endpoint {
        Endpoint::Gemini if input.profile.wire_transport() == "cloud_code_assist" => {
            "cloud_code_assist"
        }
        Endpoint::Gemini => "gemini",
        Endpoint::Responses => "responses",
        Endpoint::Anthropic => "anthropic",
        _ => "chat_completions",
    };
    let rendered = ["messages", "contents", "input"]
        .into_iter()
        .find_map(|k| payload[k].as_array())
        .map(Vec::as_slice)
        .unwrap_or_default();
    let source_images = images(input.history);
    let rendered_images = images(rendered);
    let admitted = input.admitted;
    let effort = field(input.route, "reasoning_effort");
    let effort = if identifier(effort) && effort.len() <= 24 {
        effort
    } else {
        ""
    };
    let mut run = json!({"run_id":input.run_id,"session_id":input.sid,"source":source(input.source),"work_scope":{},"thread_id":"","parent_run_id":""});
    if identifier(input.goal_id) {
        run["work_scope"]["goal_id"] = input.goal_id.into();
    }
    let tools = payload["tools"].as_array().map_or(0, Vec::len);
    let keys = payload
        .as_object()
        .into_iter()
        .flat_map(|m| m.keys())
        .filter(|s| identifier(s))
        .take(100)
        .collect::<Vec<_>>();
    let margin = admitted.context_limit as i128
        - admitted.prompt_tokens as i128
        - admitted.output_reserve as i128;
    let route = json!({"requested":mode,"selected_mode":mode,"physical_mode":mode,"provider":provider,
        "model":model,"api_style":input.profile.api_style(),"transport":transport,"adapter":input.profile.adapter(),
        "provider_returned_model_id":"revision_unavailable","model_revision":"revision_unavailable",
        "system_fingerprint":"revision_unavailable","endpoint_path":"","retry_kind":if input.correction {"correction"} else {"initial"}});
    let compact = input.source == "compaction";
    let manifest_id = if compact {
        format!(
            "mreq_{}",
            input
                .run_id
                .strip_prefix("compact_")
                .unwrap_or(input.run_id)
        )
    } else {
        id("mreq")
    };
    json!({"type":"model:request_manifest","schema":SCHEMA,"manifest_id":manifest_id,"logical_call_id":id("mcall"),
        "attempt":1,"call_category":if compact {"compaction"} else {"agent"},"captured_at":now(),"run":run,"route":route,
        "request":{"payload_basis":"prepared_payload","payload_keys":keys,"wire_body_bytes":0},
        "messages":{"source":{"count":input.history.len(),"images":source_images},
            "rendered":{"count":rendered.len(),"images":rendered_images}},
        "tools":{"requested_count":u8::from(admitted.options.ipython),"rendered_count":tools},
        "images":{"source_count":source_images,"requested_count":source_images,"rendered_count":rendered_images},
        "generation":{"reasoning_effort":effort,"max_tokens":admitted.options.max_tokens},
        "budget":{"estimator":if admitted.exact {"exact"}else{"native_model_budget"},
            "estimated_input_tokens_lower_bound":admitted.prompt_tokens,"output_reserve_tokens":admitted.output_reserve,
            "context_limit_tokens":admitted.context_limit,"remaining_margin_tokens":margin,"over_budget":margin<0},
        "privacy":privacy(),"usage":null,"provenance":{"usage_available":false},
        "outcome":"pending"})
}

pub(super) fn identity(value: &Value) -> Value {
    let mut response = json!({});
    if let Ok(disposition) =
        serde_json::from_value::<super::super::driver::Outcome>(value["disposition"].clone())
    {
        response["disposition"] = json!(disposition);
    }
    for key in [
        "provider_returned_model_id",
        "model_revision",
        "system_fingerprint",
        "provider_generation_id",
    ] {
        let raw = field(value, key);
        if raw.is_empty() || route_name(raw, false) == "unknown" || raw.contains(' ') {
            continue;
        }
        if key == "provider_generation_id"
            && (!identifier(raw)
                || raw.len() > 160
                || !["gen-", "chatcmpl-", "resp_"].iter().any(|prefix| {
                    raw.strip_prefix(prefix)
                        .is_some_and(|suffix| !suffix.is_empty())
                })
                || !raw
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c)))
        {
            continue;
        }
        response[key] = raw.into();
    }
    response
}

pub(super) fn normalize(sample: &Usage, metadata: &Value, split: bool, partial: bool) -> Value {
    let (input, output) = (sample.input_tokens, sample.output_tokens);
    let cost = metadata["cost_usd"]
        .as_f64()
        .filter(|v| (0.0..1e12).contains(v));
    let cached = sample.cached_tokens.unwrap_or_default();
    let write = sample.cache_write_tokens.unwrap_or_default();
    let mut data = json!({
        "input_tokens":input,"output_tokens":output,"total_tokens":sample.total_tokens,
        "cached_input_tokens":sample.cached_tokens,"reasoning_tokens":sample.reasoning_tokens,
        "cache_write_input_tokens":sample.cache_write_tokens,"tool_prompt_tokens":sample.tool_prompt_tokens,
        "call_category":"agent"});
    let reported = COUNTS
        .iter()
        .filter(|k| data[**k].is_number())
        .copied()
        .collect::<Vec<_>>();
    let provider = !reported.is_empty();
    if !provider && cost.is_none() {
        return Value::Null;
    }
    let mut reported = reported;
    if let Some(usd) = cost {
        data["cost_usd"] = usd.into();
        reported.push("cost_usd");
    }
    let fallback = input.is_none() || output.is_none();
    data["measurement"] = if !provider {
        "estimated"
    } else if fallback {
        "mixed"
    } else {
        "provider_reported"
    }
    .into();
    data["provider_reported"] = provider.into();
    data["estimated"] = fallback.into();
    data["reported_fields"] = json!(reported);
    let split = split || metadata["split_cache"] == true;
    let cap = 1_000_000_000_000;
    let prompt = input.unwrap_or_default();
    let answer = output.unwrap_or_default();
    let total = sample.total_tokens.unwrap_or((prompt + answer).min(cap));
    let volume = if split {
        (prompt + cached + write).min(cap)
    } else {
        prompt
    };
    if !partial || input.is_some() {
        data["prompt_token_volume"] = volume.into();
        data["uncached_input_tokens"] = if split {
            (prompt + write).min(cap)
        } else {
            prompt.saturating_sub(cached)
        }
        .into();
        data["cache_share"] = share(cached, volume).into();
    }
    if !partial || !fallback || sample.total_tokens.is_some() {
        data["total_tokens"] = total.into();
        data["token_volume"] = total.max(volume + answer).min(cap).into();
    }
    data
}

fn share(cached: u64, prompt: u64) -> f64 {
    if prompt == 0 {
        0.
    } else {
        (cached as f64 / prompt as f64 * 1e8).round_ties_even() / 1e8
    }
}

pub(super) fn totals() -> Value {
    let mut data =
        json!({"calls":0,"provider_reported_calls":0,"estimated_calls":0,"cache_share":0.0});
    for key in COUNTS {
        if key != "cost_usd" {
            data[key] = 0.into();
        }
    }
    data
}

pub(super) fn count(totals: &mut Value, usage: &Value) {
    if !usage.is_object() {
        return;
    }
    for key in COUNTS {
        if key != "cost_usd" {
            totals[key] = totals[key]
                .as_u64()
                .unwrap_or_default()
                .saturating_add(usage[key].as_u64().unwrap_or_default())
                .into();
        }
    }
    for key in ["calls", "provider_reported_calls", "estimated_calls"] {
        if key == "calls" || usage[key.trim_end_matches("_calls")] == true {
            totals[key] = totals[key]
                .as_u64()
                .unwrap_or_default()
                .saturating_add(1)
                .into();
        }
    }
    totals["cache_share"] = share(
        totals["cached_input_tokens"].as_u64().unwrap_or_default(),
        totals["prompt_token_volume"].as_u64().unwrap_or_default(),
    )
    .into();
}
