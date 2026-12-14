use reqwest::{header::HeaderMap, Response};
use serde_json::{json, Value};
use tokio::sync::watch;

pub(in crate::models) type Receipt = watch::Sender<Value>;

pub(super) fn timings(receipt: &Receipt, timings: &Value) {
    if !timings.is_object() {
        return;
    }
    receipt.send_modify(|observed| {
        for key in [
            "prompt_n",
            "cache_n",
            "predicted_n",
            "prompt_ms",
            "predicted_ms",
            "predicted_per_second",
            "predicted_per_token_ms",
            "prompt_per_second",
        ] {
            if timings[key]
                .as_f64()
                .is_some_and(|n| (0.0..=1e12).contains(&n))
            {
                observed["timings"][key] = timings[key].clone();
            }
        }
    });
}

fn metric(headers: &HeaderMap, name: &str) -> Option<u64> {
    let value = headers.get(name)?.to_str().ok()?;
    value.trim().replace(',', "").parse().ok()
}

fn limits(headers: &HeaderMap, kind: &str) -> Value {
    let value = |name: &str| {
        metric(headers, &format!("anthropic-ratelimit-{kind}-{name}"))
            .or_else(|| metric(headers, &format!("x-ratelimit-{name}-{kind}")))
    };
    let limit = value("limit");
    let remaining = value("remaining");
    let used = limit.zip(remaining).map(|(n, r)| n.saturating_sub(r));
    json!({"limit":limit,"remaining":remaining,"used":used,"reset":""})
}

pub(super) fn status(receipt: &Receipt, response: &Response) {
    if receipt.receiver_count() == 0 {
        return;
    }
    let headers = response.headers();
    let code = response.status().as_u16();
    let health = match code {
        200 => "operational",
        429 => "throttled",
        _ => "error",
    };
    receipt.send_modify(|observed| {
        observed["limits"] = json!({
            "status_code":code,"health":health,"error":"",
            "requests":limits(headers,"requests"),"tokens":limits(headers,"tokens"),
            "retry_after":metric(headers,"retry-after").map(|n|n.to_string()).unwrap_or_default()
        });
    });
}

fn safe_name(value: &Value) -> Option<&str> {
    let text = value.as_str()?.trim();
    if text.is_empty()
        || text.len() > 300
        || text.starts_with(['/', '.'])
        || text.contains("..")
        || text.contains("//")
        || text.contains(":/")
        || text.split('/').count() > 2
        || !text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_:+./@".contains(&b))
        || text.split('/').any(|s| {
            ["sk-", "ghp_", "AIza", "xoxb-", "hf_"]
                .iter()
                .any(|p| s.starts_with(*p))
        })
        || variant1_runtime::display::text(value, 300, false) != text
    {
        return None;
    }
    Some(text)
}

fn price(raw: &Value) -> Option<f64> {
    let value = raw.get("cost_usd").or_else(|| raw.get("cost"))?.as_f64()?;
    (0.0..1e12).contains(&value).then_some(value)
}

pub(in crate::models) fn observe(receipt: &Receipt, source: &Value) {
    if receipt.receiver_count() == 0 || !source.is_object() {
        return;
    }
    let mut identity = Vec::new();
    if let Some(id) = safe_name(&source["id"]).filter(|id| {
        id.len() <= 160
            && ["gen-", "chatcmpl-", "resp_"]
                .iter()
                .any(|p| id.strip_prefix(p).is_some_and(|suffix| !suffix.is_empty()))
            && id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
    }) {
        identity.push(("provider_generation_id", id));
    }
    for (key, name) in [
        ("model", "provider_returned_model_id"),
        ("model_revision", "model_revision"),
        ("model_version", "model_revision"),
        ("modelVersion", "model_revision"),
        ("system_fingerprint", "system_fingerprint"),
    ] {
        if let Some(value) = safe_name(&source[key]) {
            identity.push((name, value));
        }
    }
    let raw = &source["usage"];
    let cost = price(raw).or_else(|| {
        let ticks = raw["cost_in_usd_ticks"].as_f64()?;
        (0.0..1e22).contains(&ticks).then_some(ticks / 1e10)
    });
    let split_cache = raw.get("cache_read_input_tokens").is_some()
        || raw.get("cache_creation_input_tokens").is_some();
    if !identity.is_empty() || cost.is_some() || split_cache {
        receipt.send_modify(|metadata| {
            for (key, value) in identity {
                metadata["identity"][key] = value.into();
            }
            if let Some(cost) = cost {
                metadata["cost_usd"] = cost.into();
            }
            if split_cache {
                metadata["split_cache"] = true.into();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_timings_copy_only_valid_numeric_counters() {
        let (tx, rx) = watch::channel(json!({"identity":{"model":"existing"}}));
        timings(
            &tx,
            &json!({"prompt_n":3,"prompt_ms":2.5,"predicted_per_second":5.25,
            "cache_n":-2,"predicted_ms":1e30,"predicted_n":"secret","prompt":"private",
            "extra":{"api_key":"hidden"}}),
        );
        timings(&tx, &json!({"prompt_n":false,"cache_n":1}));
        assert_eq!(
            *rx.borrow(),
            json!({"identity":{"model":"existing"},"timings":{
            "prompt_n":3,"prompt_ms":2.5,"predicted_per_second":5.25,"cache_n":1}})
        );
    }

    #[test]
    fn receipt_filters_metadata_before_publication() {
        let (tx, rx) = watch::channel(json!({}));
        observe(
            &tx,
            &json!({
                "id":"chatcmpl-allowed","model":"provider/visible-model:free",
                "model_revision":"r1","system_fingerprint":"fp_safe",
                "request":{"url":"file:///private"},"usage":{"cost":0,"details":"private"}
            }),
        );
        let expected = json!({
            "identity":{
                "provider_generation_id":"chatcmpl-allowed",
                "provider_returned_model_id":"provider/visible-model:free",
                "model_revision":"r1","system_fingerprint":"fp_safe"
            },
            "cost_usd":0.0
        });
        assert_eq!(*rx.borrow(), expected);
        observe(&tx, &json!({"id":"resp_"}));
        for invalid in [
            "resp_sk-0123456789abcdefghijkl",
            "file:///private",
            "C:\\private\\model",
            "Bearer token",
            "api_key:internal",
            "org/sk-denied",
        ] {
            observe(
                &tx,
                &json!({"id":invalid,"system_fingerprint":invalid,
                "usage":{"cost":-100},"model":"https://host/private"}),
            );
        }
        assert_eq!(*rx.borrow(), expected);
    }

    #[test]
    fn receipt_cost_is_never_inferred_from_missing_invalid_or_nested_values() {
        let (tx, rx) = watch::channel(json!({}));
        for invalid in [
            json!(null),
            json!("0"),
            json!(-1),
            json!(1e20),
            json!({"cost_usd":1}),
        ] {
            observe(
                &tx,
                &json!({"usage":{"cost":invalid},"message":{"id":"resp_abc","usage":{"cost":2}}}),
            );
        }
        assert_eq!(*rx.borrow(), json!({}));
        observe(
            &tx,
            &json!({"usage":{"cost_in_usd_ticks":50000000,"cache_read_input_tokens":0}}),
        );
        assert_eq!(*rx.borrow(), json!({"split_cache":true,"cost_usd":0.005}));
        observe(&tx, &json!({"usage":{"cost_usd":0,"cost":1.5}}));
        assert_eq!(rx.borrow()["cost_usd"], 0.0);
    }
}
