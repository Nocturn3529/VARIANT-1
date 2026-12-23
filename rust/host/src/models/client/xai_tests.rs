use super::*;
use crate::models::{Disposition, ResponsesReplay, StreamError};
use axum::{extract::State, routing::post, Json, Router};
use serde_json::json;
use std::future::pending;
use std::net::SocketAddr;
use tokio::{net::TcpListener, sync::mpsc};

const MODEL: &str = "grok-4.6";
const URL: &str = "https://api.x.ai/v1/responses";
const TOKEN: &str = "synthetic-subscription-fixture";
const CHAT: &str = "disposable-chat";

fn profile() -> ChatProfile {
    ChatProfile::subscription("xai", MODEL)
        .unwrap()
        .with_chat_cache(CHAT)
        .unwrap()
        .with_api_key(TOKEN)
        .unwrap()
}

fn history() -> Vec<Value> {
    vec![
        json!({"role":"system","content":"Use the test output."}),
        json!({"role":"user","content":"Hello"}),
    ]
}

#[test]
fn only_explicit_subscriptions_select_the_pinned_responses_profile() {
    assert_eq!(
        ChatProfile::builtin_providers()
            .filter(|id| *id == "xai")
            .count(),
        1
    );
    assert_eq!(ChatProfile::subscription_base("xai"), None);
    for model in [
        "",
        "grok-",
        "gpt-5",
        " grok-4.6",
        "grok-4.6\n",
        "grok-../chat",
        "grok-4.6?x",
        &"grok-4".repeat(60),
    ] {
        assert!(ChatProfile::xai_subscription(model).is_err());
    }
    let profile = profile();
    assert!(profile.is_xai_subscription());
    assert_eq!(profile.model(), MODEL);
    assert_eq!(profile.base_url(), "https://api.x.ai/v1");
    assert_eq!(profile.url(), URL);
    assert_eq!(profile.api_style(), "openai");
    assert_eq!(profile.adapter(), "xai.responses");
    assert_eq!(profile.wire_transport(), "responses");
    assert_ne!(
        profile.wire_identity("xai", "a"),
        profile.wire_identity("xai", "b")
    );
    let key = ChatProfile::builtin("xai", MODEL)
        .unwrap()
        .with_chat_cache(CHAT)
        .unwrap()
        .with_api_key("synthetic-key")
        .unwrap();
    assert!(!key.is_xai_subscription());
    assert_ne!(
        profile.wire_identity("xai", "a"),
        key.wire_identity("xai", "a")
    );
    assert_eq!(key.adapter(), "openai.chat_completions");
    let request = key.prepare(&history(), &ChatOptions::default()).unwrap();
    assert_eq!(request.url, "https://api.x.ai/v1/chat/completions");
    assert_eq!(request.payload["reasoning_effort"], "low");
    assert!(request.payload.get("input").is_none());
    assert!(request.payload["messages"].is_array());
    let mut wrong = profile.clone();
    wrong.url = "https://example.invalid/v1/responses".into();
    assert!(!wrong.is_xai_subscription());
    assert!(wrong.prepare(&history(), &ChatOptions::default()).is_err());
    assert!(ChatProfile::xai_subscription(MODEL)
        .unwrap()
        .prepare(&history(), &ChatOptions::default())
        .is_err());
}

#[test]
fn authenticated_subscription_requires_a_nonempty_principal_and_one_use_grant() {
    let mut fixture = codex_tests::Fixture::new();
    let mut record = fixture.settings["cloud"]["oauth"]["openai-codex"].take();
    record["provider"] = "xai".into();
    record["auth_flow"] = "pkce".into();
    record["client_id"] = "b1a00492-073a-47ea-816f-4c329264a828".into();
    fixture.settings["cloud"] = json!({"provider":"xai","oauth":{"xai":record}});
    let access = fixture.access();
    let route = json!({"mode":"cloud","provider":"xai","model":MODEL});
    let mut pending = ChatProfile::xai_subscription(MODEL).unwrap();
    pending.grant = access.grant(&fixture.settings, "xai", pending.base_url(), true);
    assert!(pending.needs_credential());
    let profile = access
        .authenticate(&fixture.settings, &route, pending, CHAT)
        .unwrap();
    let options = ChatOptions::default();
    let request = profile.prepare(&history(), &options).unwrap();
    assert_eq!(request.headers[AUTHORIZATION], "Bearer synthetic-access");
    assert!(!request.headers.contains_key("chatgpt-account-id"));
    assert_eq!(
        profile.wire_identity("xai", "a"),
        profile.wire_identity("xai", "b")
    );
    for principal in [None, Some("".into()), Some(" ".into())] {
        let mut broken = profile.clone();
        broken.grant.as_mut().unwrap().principal = principal;
        assert!(matches!(
            broken.prepare(&history(), &options),
            Err(ResponseError::Configuration)
        ));
    }
    let client = access.client().unwrap();
    assert_eq!(
        request
            .validated_url(client.identity.as_ref())
            .unwrap()
            .as_str(),
        URL
    );
    assert!(request.validated_url(client.identity.as_ref()).is_err());
}

#[test]
fn wire_keeps_sampling_and_account_headers_separate_from_codex() {
    let options = ChatOptions {
        max_tokens: 713,
        temperature: 0.27,
        top_p: 0.86,
        json_mode: true,
        ..Default::default()
    };
    let profile = profile();
    let request = profile.prepare(&history(), &options).unwrap();
    assert_eq!(request.headers[AUTHORIZATION], format!("Bearer {TOKEN}"));
    assert!(request.headers[AUTHORIZATION].is_sensitive());
    assert_eq!(
        request.headers["x-grok-conv-id"],
        "variant1-pc-v1-5a15bc3dedebd21a5fc084952c3f7a06580c0d3c"
    );
    assert!(request.headers["x-grok-conv-id"].is_sensitive());
    assert_eq!(request.headers["accept"], "text/event-stream");
    assert_eq!(request.headers[CONTENT_TYPE], "application/json");
    for name in [
        "session_id",
        "chatgpt-account-id",
        "originator",
        "x-api-key",
    ] {
        assert!(!request.headers.contains_key(name));
    }
    assert!(!format!("{:?}", request.headers).contains(TOKEN));
    assert!(!format!("{:?}", request.headers).contains(CHAT));
    assert_eq!(
        request.payload,
        json!({
            "model":MODEL,"instructions":"Use the test output.","stream":true,
            "input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"Hello"}]}],
            "temperature":0.27,"top_p":0.86,"max_output_tokens":713,
            "reasoning":{"effort":"low"},"text":{"format":{"type":"json_object"}}
        })
    );
    assert!(request.validated_url(None).is_err());
    let mut with_image = history();
    with_image[1]["content"] =
        json!([{"type":"image_url","image_url":{"url":"data:image/jpeg;base64,/9j/AA=="}}]);
    let high = profile.with_reasoning_effort("high").unwrap();
    let tools = ChatOptions {
        ipython: true,
        ..options
    };
    let body = high.prepare(&with_image, &tools).unwrap().payload;
    assert_eq!(body["store"], false);
    assert_eq!(body["reasoning"], json!({"effort":"high"}));
    assert_eq!(body["tools"][0]["name"], "ipython");
    assert_eq!(body["tools"][0]["strict"], false);
    assert_eq!(body["tool_choice"], "auto");
    for key in [
        "text",
        "parallel_tool_calls",
        "prompt_cache_key",
        "include",
        "reasoning_effort",
    ] {
        assert!(body.get(key).is_none());
    }
    let minimum = ChatOptions {
        reasoning_budget: Some(0),
        ..tools
    };
    assert_eq!(
        high.prepare(&history(), &minimum).unwrap().payload["reasoning"]["effort"],
        "low"
    );
}

fn localize(request: &mut PreparedChatRequest, address: SocketAddr) {
    assert!(address.ip().is_loopback());
    assert_eq!(request.url, URL);
    assert!(request.destination.grant.is_none());
    assert!(request.validated_url(None).is_err());
    request.url = format!("http://{address}/v1/responses");
    request.destination.url = request.url.clone();
    assert!(request.validated_url(None).is_ok());
}

#[test]
fn prepared_payload_headers_and_destination_are_immutable() {
    for field in ["payload", "headers", "path", "endpoint"] {
        let mut request = profile()
            .prepare(&history(), &ChatOptions::default())
            .unwrap();
        localize(&mut request, "127.0.0.1:1".parse().unwrap());
        match field {
            "payload" => request.payload["input"][0]["content"][0]["text"] = "changed".into(),
            "headers" => {
                request.headers.remove("x-grok-conv-id");
            }
            "path" => request.url.push_str("/other"),
            _ => request.endpoint = Endpoint::Cloud,
        }
        assert_eq!(
            request.validated_url(None),
            Err(ResponseError::Configuration)
        );
    }
}

fn sse(frames: &[Value]) -> String {
    frames
        .iter()
        .map(|frame| format!("data: {frame}\n\n"))
        .collect()
}

async fn respond(
    State(sent): State<mpsc::Sender<(HeaderMap, Value)>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> String {
    let followup =
        body["input"].as_array().unwrap().last().unwrap()["type"] == "function_call_output";
    sent.send((headers, body)).await.unwrap();
    if followup {
        return sse(&[
            json!({"type":"response.output_text.delta","delta":"ok"}),
            json!({"type":"response.completed","response":{"status":"completed"}}),
        ]);
    }
    let item = json!({"type":"function_call","id":"fc_1","call_id":"call_1","name":"ipython","arguments":"{\"code\":\"print(42)\"}"});
    let done = json!({"type":"response.output_item.done","output_index":1,"item":item});
    sse(&[
        json!({"type":"response.function_call_arguments.delta","output_index":1,"item_id":"fc_1","delta":item["arguments"]}),
        done.clone(),
        done,
        json!({"type":"response.completed","response":{"status":"completed","output":[
            {"type":"reasoning","id":"rs_1","encrypted_content":"DO_NOT_REPLAY"},item],
            "usage":{"input_tokens":17,"output_tokens":5,"input_tokens_details":{"cached_tokens":3}}}}),
    ])
}

#[tokio::test]
async fn loopback_receipts_reuse_only_the_exact_call_and_item_ids() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (tx, mut requests) = mpsc::channel(4);
    let app = Router::new()
        .route("/v1/responses", post(respond))
        .with_state(tx);
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = ChatClient::loopback().unwrap();
    let mut rows = history();
    let replay = ResponsesReplay::default();
    let options = ChatOptions {
        ipython: true,
        ..Default::default()
    };
    let (send, mut events) = mpsc::channel(16);
    for step in 0..2 {
        let mut request = profile()
            .prepare_with_replay(&rows, &options, &replay)
            .unwrap();
        assert!(request.continuation.is_none());
        localize(&mut request, address);
        let result = client
            .stream(request, send.clone(), pending())
            .await
            .unwrap();
        if step == 0 {
            assert_eq!(result.disposition, Disposition::Tools);
            assert_eq!(result.tool_calls.len(), 1);
            assert_eq!(result.usage.cached_tokens, Some(3));
            assert_eq!(
                result.tool_calls[0].provider_replay["responses"],
                json!({"item_id":"fc_1"})
            );
            let mut assistant = result.assistant_message();
            assistant["tool_calls"][0]["provider_replay"]["responses"]["reasoning_items"] =
                json!([{"type":"reasoning","encrypted_content":"FOREIGN_REPLAY"}]);
            rows.push(assistant);
            rows.push(result.tool_calls[0].result_message("42"));
        } else {
            assert_eq!(result.text, "ok");
        }
    }
    let (first, _) = requests.try_recv().unwrap();
    let (second, body) = requests.try_recv().unwrap();
    assert_eq!(first["x-grok-conv-id"], second["x-grok-conv-id"]);
    assert_eq!(first["authorization"], format!("Bearer {TOKEN}"));
    assert_eq!(body["input"][1]["id"], "fc_1");
    assert_eq!(body["input"][1]["call_id"], "call_1");
    assert_eq!(
        body["input"][2],
        json!({"type":"function_call_output","call_id":"call_1","output":"42"})
    );
    assert!(!body.to_string().contains("DO_NOT_REPLAY"));
    assert!(!body.to_string().contains("FOREIGN_REPLAY"));
    assert!(requests.try_recv().is_err());
    let mut calls = 0;
    while let Ok(event) = events.try_recv() {
        if let ModelEvent::ToolActivity(count) = event {
            calls += count;
        }
    }
    assert_eq!(calls, 1);
    task.abort();
}

#[tokio::test]
async fn failed_streams_keep_retry_metadata_without_releasing_partial_calls() {
    let error = json!({"type":"response.failed","response":{"error":{
        "type":"rate_limit_exceeded","retry_after_seconds":7,"message":"PRIVATE_ERROR"
    }}});
    let partial = json!({"type":"response.output_item.done","output_index":0,
        "item":{"type":"function_call","id":"fc","name":"ipython","arguments":"{\"code\":\"pass\"}"}
    });
    let request = profile()
        .prepare(&history(), &ChatOptions::default())
        .unwrap();
    let receipt = request.response_receipt();
    let (events, _rx) = mpsc::channel(8);
    let body = reqwest::Body::from(sse(&[partial, error]));
    let result = response::read_observed(
        axum::http::Response::new(body).into(),
        request.endpoint,
        events,
        pending(),
        request.receipt,
    )
    .await;
    assert_eq!(
        result.unwrap_err(),
        ResponseError::Stream(StreamError::ProviderError)
    );
    assert_eq!(receipt.borrow()["limits"]["stream_status_code"], 429);
    assert_eq!(receipt.borrow()["limits"]["retry_after"], "7");
    assert!(!receipt.borrow().to_string().contains("PRIVATE_ERROR"));
}
