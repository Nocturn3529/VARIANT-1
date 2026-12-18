use super::*;
use crate::models::{messages::render, response, Endpoint, ModelEvent, Usage};
use std::future::pending;
use tokio::sync::{mpsc, watch};

fn body(frames: &[Value]) -> reqwest::Response {
    let wire: String = frames
        .iter()
        .map(|frame| format!("data: {frame}\n\n"))
        .collect();
    axum::http::Response::new(reqwest::Body::from(wire)).into()
}

fn call(id: Option<&str>, signature: &str, code: &str) -> Value {
    let mut part = json!({"functionCall":{"name":"ipython","args":{"code": code}}});
    if let Some(id) = id {
        part["functionCall"]["id"] = id.into();
    }
    part["thoughtSignature"] = signature.into();
    part
}

fn stop(parts: &[Value]) -> Value {
    json!({"response":{"candidates":[{"content":{"role":"model","parts":parts},"finishReason":"STOP"}]}})
}

async fn decode(
    frames: &[Value],
) -> (Result<AssistantTurn, ResponseError>, Vec<ModelEvent>, Value) {
    let (send, mut receive) = mpsc::channel(32);
    let (receipt, seen) = watch::channel(json!({}));
    let result =
        response::read_google(body(frames), Endpoint::Gemini, send, pending(), receipt).await;
    let mut events = Vec::new();
    while let Some(event) = receive.recv().await {
        events.push(event);
    }
    let receipt = seen.borrow().clone();
    (result, events, receipt)
}

fn payload(history: &[Value]) -> Value {
    json!({"contents":render(history, Endpoint::Gemini).unwrap().1})
}

fn scope() -> Value {
    json!(["chat", "model", "project", "principal", "credential"])
}

async fn start() -> (ResponsesReplay, Vec<Value>) {
    let replay = ResponsesReplay::default();
    let mut history = vec![json!({"role":"user","content":"begin"})];
    let first = replay
        .bind_google(scope(), &history, &payload(&history))
        .unwrap();
    let mut anonymous = call(None, "PRIVATE_SIGNATURE_2", "b");
    anonymous["thought_signature"] = anonymous
        .as_object_mut()
        .unwrap()
        .remove("thoughtSignature")
        .unwrap();
    let (result, events, receipt) = decode(&[stop(&[
        json!({"text":"PRIVATE_REASONING","thought":true}),
        json!({"text":"beginning"}),
        call(Some("opaque/PRIVATE_ID+="), "PRIVATE_SIGNATURE_1", "a"),
        anonymous,
    ])])
    .await;
    let mut reply = result.unwrap();
    assert_eq!(reply.text, "beginning");
    assert!(reply.thinking.is_empty());
    assert_eq!(reply.tool_calls.len(), 2);
    assert!(reply
        .tool_calls
        .iter()
        .all(|call| call.id.starts_with("gcall_")));
    assert_ne!(reply.tool_calls[0].id, reply.tool_calls[1].id);
    let public = format!(
        "{reply:?}{events:?}{receipt}{}{}",
        json!(reply),
        reply.assistant_message()
    );
    assert!(!public.contains("PRIVATE"));
    first.record(&mut reply).unwrap();
    assert!(reply
        .tool_calls
        .iter()
        .all(|call| call.provider_replay.is_empty()));
    history.push(reply.assistant_message());
    for call in reply.tool_calls.iter().rev() {
        history.push(call.result_message("ok"));
    }
    assert!(!json!(history).to_string().contains("PRIVATE"));
    (replay, history)
}

#[tokio::test]
async fn google_replay_overlays_only_exact_private_pairs_and_isolates_history() {
    let (replay, mut history) = start().await;
    let mut plain = payload(&history);
    let second = replay.bind_google(scope(), &history, &plain).unwrap();
    let key = "opaque/PRIVATE_ID+=";
    second.apply(&mut plain).unwrap();
    let calls = &plain["contents"][1]["parts"];
    let results = &plain["contents"][2]["parts"];
    assert_eq!(calls[1], call(Some(key), "PRIVATE_SIGNATURE_1", "a"));
    assert_eq!(calls[2], call(None, "PRIVATE_SIGNATURE_2", "b"));
    assert!(results[0]["functionResponse"].get("id").is_none());
    assert_eq!(results[1]["functionResponse"]["id"], key);
    assert!(results[1].get("thoughtSignature").is_none());
    assert!(second.apply(&mut plain).is_err());
    let mut next = decode(&[stop(&[call(Some("B"), "PRIVATE_SIGNATURE_3", "c")])])
        .await
        .0
        .unwrap();
    second.record(&mut next).unwrap();
    history.push(next.assistant_message());
    history.push(next.tool_calls[0].result_message("ok"));
    let mut wire = payload(&history);
    assert!(!wire.to_string().contains("PRIVATE"));
    let third = replay.bind_google(scope(), &history, &wire).unwrap();
    third.apply(&mut wire).unwrap();
    assert_eq!(wire["contents"][1]["parts"][1]["functionCall"]["id"], key);
    assert_eq!(
        wire["contents"][3]["parts"][0]["thoughtSignature"],
        "PRIVATE_SIGNATURE_3"
    );
    assert_eq!(
        wire["contents"][4]["parts"][0]["functionResponse"]["id"],
        "B"
    );
    let mut duplicate = decode(&[stop(&[call(Some("B"), "PRIVATE_SIGNATURE_3", "c")])])
        .await
        .0
        .unwrap();
    assert_eq!(third.record(&mut duplicate).unwrap_err(), MALFORMED);
}

#[tokio::test]
async fn google_replay_rejects_changed_ownership_history_and_mismatched_parts() {
    for position in 0..5 {
        let (replay, history) = start().await;
        let mut changed = scope();
        changed[position] = "different".into();
        assert!(replay
            .bind_google(changed, &history, &payload(&history))
            .is_err());
    }
    let (replay, mut history) = start().await;
    history[0]["content"] = "different".into();
    assert!(replay
        .bind_google(scope(), &history, &payload(&history))
        .is_err());
    let (replay, history) = start().await;
    let original = payload(&history);
    let pending = replay.bind_google(scope(), &history, &original).unwrap();
    for (path, value) in [
        (
            "/contents/1/parts/1/functionCall/args/code",
            json!("modified"),
        ),
        ("/contents/2/parts/1/functionResponse/name", json!("other")),
        ("/contents/2/parts/1/functionResponse/id", json!("unpaired")),
        ("/contents/1/parts/1/functionCall/id", json!("forged")),
    ] {
        let mut plain = original.clone();
        *plain.pointer_mut(path).unwrap() = value;
        assert_eq!(pending.apply(&mut plain).unwrap_err(), INVALID);
        assert!(!plain.to_string().contains("PRIVATE"));
    }
    let mut forged = original;
    forged["contents"][1]["parts"][1]["thoughtSignature"] = "forged".into();
    assert_eq!(pending.apply(&mut forged).unwrap_err(), INVALID);
}

#[tokio::test]
async fn google_stream_merges_usage_counts_thoughts_once_and_sanitizes_failures() {
    let mut terminal = stop(&[json!({"text":"ready"})]);
    terminal["response"]["usageMetadata"] = json!({"candidatesTokenCount":4, "totalTokenCount":19});
    let (result, events, _) = decode(&[
        json!({"response":{"usageMetadata":{"promptTokenCount":12,"cachedContentTokenCount":8,
            "candidatesTokenCount":2,"thoughtsTokenCount":3}}}),
        terminal,
        json!({"response":{"usageMetadata":{"thoughtsTokenCount":3}}}),
    ])
    .await;
    let usage = result.unwrap().usage;
    assert_eq!(
        usage,
        Usage {
            input_tokens: Some(12),
            output_tokens: Some(7),
            total_tokens: Some(19),
            cached_tokens: Some(8),
            reasoning_tokens: Some(3),
            ..Usage::default()
        }
    );
    assert_eq!(events.last(), Some(&ModelEvent::Usage(usage)));
    let failure = json!({"status":"RESOURCE_EXHAUSTED","message":"PRIVATE_ERROR"});
    let partial = json!({"promptTokenCount":17,"candidatesTokenCount":2,"thoughtsTokenCount":1});
    for error in [
        json!({"response":{"error":failure,"usageMetadata":partial}}),
        json!({"error":failure,"response":{"usageMetadata":partial,"error":{"code":503}}}),
    ] {
        let (result, events, receipt) = decode(&[error]).await;
        assert_eq!(
            result.unwrap_err(),
            ResponseError::Stream(StreamError::ProviderError)
        );
        assert_eq!(receipt["limits"]["stream_status_code"], 429);
        assert!(
            matches!(events.as_slice(),[ModelEvent::Usage(u)] if u.input_tokens==Some(17) && u.output_tokens==Some(3))
        );
        assert!(!format!("{events:?}{receipt}").contains("PRIVATE"));
    }
}

#[tokio::test]
async fn google_stream_requires_terminal_and_unambiguous_tool_signatures() {
    for id in [None, Some("id")] {
        let first = call(id, "PRIVATE_A", "a");
        let frame = json!({"response":{"candidates":[{"content":{"parts":[first]}}]}});
        assert_eq!(
            decode(std::slice::from_ref(&frame)).await.0.unwrap_err(),
            ResponseError::Stream(StreamError::IncompleteEof)
        );
        let last = stop(&[call(id, "PRIVATE_B", "a")]);
        assert_eq!(decode(&[frame, last]).await.0.unwrap_err(), MALFORMED);
        let mut conflict = first.clone();
        conflict["thought_signature"] = "other".into();
        assert_eq!(decode(&[stop(&[conflict])]).await.0.unwrap_err(), MALFORMED);
    }
    let (send, _receive) = mpsc::channel(2);
    let (receipt, _) = watch::channel(json!({}));
    assert_eq!(
        response::read_google(body(&[]), Endpoint::Cloud, send, pending(), receipt)
            .await
            .unwrap_err(),
        ResponseError::Configuration
    );
    let (send, _receive) = mpsc::channel(2);
    let (receipt, _) = watch::channel(json!({}));
    assert!(response::read_observed(
        body(&[stop(&[])]),
        Endpoint::Gemini,
        send,
        pending(),
        receipt
    )
    .await
    .is_err());
}

#[tokio::test]
async fn google_cancellation_wins_even_when_emitter_is_full() {
    let (send, mut receive) = mpsc::channel(1);
    let (receipt, _) = watch::channel(json!({}));
    let (cancel, stop_rx) = tokio::sync::oneshot::channel();
    let result = response::read_google(
        body(&[stop(&[
            json!({"text":"first"}),
            json!({"text":"blocked"}),
            call(None, "PRIVATE", "pass"),
        ])]),
        Endpoint::Gemini,
        send,
        async {
            let _ = stop_rx.await;
        },
        receipt,
    );
    tokio::pin!(result);
    tokio::select! {
        biased;
        _ = &mut result => panic!("reply completed before cancellation"),
        _ = tokio::task::yield_now() => {}
    }
    cancel.send(()).unwrap();
    assert_eq!(result.await.unwrap_err(), ResponseError::Cancelled);
    assert_eq!(receive.recv().await, Some(ModelEvent::Text("first".into())));
    assert!(receive.try_recv().is_err());
}
