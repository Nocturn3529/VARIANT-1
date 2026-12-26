use super::{receipt::Receipt, ChatEvent};
use serde_json::{json, Value};

fn status(error: &Value) -> Option<u16> {
    for value in [&error["status_code"], &error["status"], &error["code"]] {
        let code = value.as_u64().or_else(|| {
            let raw = value.as_str()?.trim();
            (raw.len() == 3).then(|| raw.parse().ok()).flatten()
        });
        if let Some(code @ 400..=599) = code {
            return Some(code as u16);
        }
    }
    for value in [
        &error["type"],
        &error["code"],
        &error["metadata"]["error_type"],
        &error["status"],
    ] {
        let Some(raw) = value.as_str().filter(|text| text.len() <= 64) else {
            continue;
        };
        match raw.trim().to_ascii_lowercase().as_str() {
            "subscription_sharing_invalid_user" => return Some(401),
            "subscription_sharing_unsupported_capability" => return Some(400),
            "subscription_sharing_user_not_eligible"
            | "subscription_sharing_route_not_supported" => return Some(403),
            "rate_limit"
            | "rate_limited"
            | "rate_limit_error"
            | "rate_limit_exceeded"
            | "too_many_requests"
            | "subscription_sharing_usage_limit_exceeded"
            | "usage_limit_reached"
            | "resource_exhausted" => return Some(429),
            "subscription_sharing_usage_unavailable"
            | "subscription_sharing_user_unavailable"
            | "service_unavailable"
            | "temporarily_unavailable"
            | "overloaded_error"
            | "unavailable" => return Some(503),
            _ => (),
        }
    }
    None
}

fn retry_after(error: &Value) -> Option<u64> {
    [error, &error["metadata"]].into_iter().find_map(|source| {
        ["retry_after", "retry_after_seconds"]
            .into_iter()
            .find_map(|key| {
                let value = &source[key];
                let n = value.as_f64().or_else(|| {
                    let raw = value.as_str()?.trim();
                    (raw.len() <= 32).then(|| raw.parse::<f64>().ok()).flatten()
                })?;
                (n.is_finite() && n >= 0.0).then(|| n.ceil().min(14_400.) as u64)
            })
    })
}

pub(in crate::models) fn google_frame(mut frame: Value) -> Result<Value, super::StreamError> {
    if let Some(inner) = frame.get_mut("response") {
        let mut inner = inner.take();
        if super::super::nonempty(&frame["error"]) {
            if !frame["usageMetadata"].is_object() && inner["usageMetadata"].is_object() {
                frame["usageMetadata"] = inner["usageMetadata"].take();
            }
        } else {
            if !inner.is_object() || frame.get("candidates").is_some() {
                return Err(super::StreamError::MalformedEvent);
            }
            if inner.get("usageMetadata").is_none() && frame["usageMetadata"].is_object() {
                inner["usageMetadata"] = frame["usageMetadata"].take();
            }
            frame = inner;
        }
    }
    if super::super::nonempty(&frame["error"]) && frame["usageMetadata"].is_object() {
        frame["usage"] = frame["usageMetadata"].take();
    }
    Ok(frame)
}

pub(in crate::models) fn capture(receipt: &Receipt, frame: &mut Value) -> Option<ChatEvent> {
    let kind = frame["type"].as_str().unwrap_or_default();
    let response = &frame["response"];
    let error = if super::super::nonempty(&frame["error"]) {
        &frame["error"]
    } else if kind.starts_with("response.") && !response["error"].is_null() {
        &response["error"]
    } else if matches!(kind, "error" | "response.failed")
        || (kind.starts_with("response.") && response["status"] == "failed")
    {
        &*frame
    } else {
        return None;
    };
    let code = status(error);
    let retry = retry_after(error);
    receipt.send_modify(|observed| {
        let limits = &mut observed["limits"];
        limits["stream_error"] = true.into();
        limits["health"] = if code == Some(429) {
            "throttled"
        } else {
            "error"
        }
        .into();
        if let Some(code) = code {
            limits["stream_status_code"] = code.into();
        }
        if let Some(seconds) = retry {
            limits["retry_after"] = seconds.to_string().into();
        }
    });
    let mut metadata = json!({});
    if frame["usage"].is_object() {
        metadata["usage"] = frame["usage"].take();
    } else if response["usage"].is_object() {
        metadata["usage"] = frame["response"]["usage"].take();
    }
    Some(ChatEvent {
        metadata,
        delta: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{ChatStream, Endpoint, StreamError};

    #[test]
    fn failure_frames_hide_provider_details_and_keep_only_typed_hints() {
        for (wire, frame, code, delay) in [
            (
                Endpoint::Responses,
                json!({"type":"response.failed","response":{"error":{"code":"subscription_sharing_usage_limit_exceeded","message":"private"}}}),
                json!(429),
                json!(null),
            ),
            (
                Endpoint::Responses,
                json!({"type":"response.failed","response":{"error":{"code":"subscription_sharing_usage_unavailable","message":"private"}}}),
                json!(503),
                json!(null),
            ),
            (
                Endpoint::Anthropic,
                json!({"type":"error","error":{"type":"overloaded_error","message":"private"}}),
                json!(503),
                json!(null),
            ),
            (
                Endpoint::Gemini,
                json!({"error":{"status":"RESOURCE_EXHAUSTED","details":"private","retry_after":"0.25"}}),
                json!(429),
                json!("1"),
            ),
            (
                Endpoint::Responses,
                json!({"type":"response.failed","response":{"error":{"code":"payment_required","status":402,"message":"private"},"usage":{"output_tokens":7}}}),
                json!(402),
                json!(null),
            ),
            (
                Endpoint::Responses,
                json!({"type":"error","code":"rate_limit_exceeded","message":"private","retry_after_seconds":9}),
                json!(429),
                json!("9"),
            ),
            (
                Endpoint::Cloud,
                json!({"error":{"type":"private","code":200,"metadata":{"retry_after_seconds":"NaN"}}}),
                json!(null),
                json!(null),
            ),
            (
                Endpoint::Cloud,
                json!({"error":"private"}),
                json!(null),
                json!(null),
            ),
        ] {
            let (tx, rx) = tokio::sync::watch::channel(json!({"limits":{"status_code":200}}));
            let mut stream = ChatStream::for_endpoint(wire);
            stream.receipt = Some(tx);
            let mut events = Vec::new();
            let bytes = format!("data: {frame}\n\ndata: [DONE]\n");
            assert_eq!(
                stream.feed(bytes.as_bytes(), |e| events.push(e)),
                Err(StreamError::ProviderError)
            );
            assert_eq!(events.len(), 1);
            assert!(!json!(events).to_string().contains("private"));
            let limits = &rx.borrow()["limits"];
            assert!(!limits.to_string().contains("private"));
            assert_eq!(limits["status_code"], 200);
            assert_eq!(limits["stream_status_code"], code);
            assert_eq!(limits["retry_after"], delay);
            assert_eq!(
                limits["health"],
                if code == 429 { "throttled" } else { "error" }
            );
            if code == 402 {
                assert_eq!(events[0].metadata["usage"]["output_tokens"], 7);
            }
        }
    }
}
