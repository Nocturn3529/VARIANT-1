use axum::{
    extract::State,
    http::{HeaderMap, Uri},
    routing::post,
    Json, Router,
};
use futures_util::{stream, StreamExt};
use serde_json::{json, Value};
use std::future::pending;
use std::io;
use std::time::Duration;
use tokio::{
    net::TcpListener,
    sync::{mpsc, oneshot},
    time::timeout,
};
use variant1_host::models::{
    read_chat_response, AssistantTurn, ChatClient, ChatOptions, ChatProfile, ChatStream,
    Disposition, Endpoint, ModelEvent, ResponseError, StreamError,
};

fn events(rows: &[Value]) -> String {
    rows.iter()
        .map(|row| format!("event: message\r\ndata: {row}\r\n\r\n"))
        .collect()
}

fn anthropic_start() -> Value {
    json!({"type":"content_block_start","index":2,"content_block":{"type":"tool_use","name":"ipython","id":"once","input":{}}})
}

fn argument(part: &str) -> Value {
    json!({"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":part}})
}

fn anthropic_end(reason: &str) -> Value {
    json!({"type":"message_delta","delta":{"stop_reason":reason},"usage":{"output_tokens":4}})
}

fn close() -> Value {
    json!({"type":"content_block_stop","index":2})
}

fn anthropic() -> String {
    events(&[
        json!({"type":"message_start","message":{"content":[],"usage":{"input_tokens":32,"cache_creation_input_tokens":12,"cache_read_input_tokens":14}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"private"}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"opaque"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"ping"}),
        json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"नमस्ते"}}),
        json!({"type":"content_block_stop","index":1}),
        anthropic_start(),
        argument(r#"{"code":"print("#),
        argument(r#"42)"}"#),
        close(),
        anthropic_end("tool_use"),
        json!({"type":"message_stop"}),
    ])
}

fn gemini_part() -> Value {
    json!({"thoughtSignature":"opaque","functionCall":{"id":"once","name":"ipython","args":{"code":"print(42)"}}})
}
fn candidate(parts: Value) -> Value {
    json!({"candidates":[{"index":0,"content":{"role":"model","parts":parts}}]})
}
fn gemini_end(reason: &str) -> Value {
    json!({"candidates":[{"finishReason":reason}]})
}

fn gemini() -> String {
    events(&[
        candidate(json!([{"text":"private","thought":true},{"text":"नमस्ते"},gemini_part()])),
        gemini_end("STOP"),
        json!({"usageMetadata":{"promptTokenCount":32,"cachedContentTokenCount":14,"candidatesTokenCount":4,"thoughtsTokenCount":3,"toolUsePromptTokenCount":1,"totalTokenCount":40}}),
    ])
}

fn response(body: impl Into<reqwest::Body>) -> reqwest::Response {
    axum::http::Response::new(body.into()).into()
}

async fn play(
    endpoint: Endpoint,
    wire: String,
) -> Result<(AssistantTurn, Vec<ModelEvent>), ResponseError> {
    let body = reqwest::Body::wrap_stream(stream::iter(
        wire.into_bytes()
            .into_iter()
            .map(|byte| Ok::<_, io::Error>(vec![byte])),
    ));
    let (tx, mut rx) = mpsc::channel(32);
    let result = read_chat_response(response(body), endpoint, tx, pending()).await?;
    let mut rows = Vec::new();
    while let Some(row) = rx.recv().await {
        rows.push(row);
    }
    Ok((result, rows))
}

fn options() -> ChatOptions {
    ChatOptions {
        ipython: true,
        json_mode: true,
        max_tokens: 1024,
        ..Default::default()
    }
}

#[test]
fn request_contracts_are_native_and_credentials_are_never_in_the_url() {
    let history = vec![
        json!({"role":"system","content":"one"}),
        json!({"role":"developer","content":"two"}),
        json!({"role":"user","content":[{"type":"image_url","image_url":{"url":"data:image/png;base64,/9j/AA=="}},{"type":"text","text":"caption"}]}),
        json!({"role":"user","content":"next"}),
    ];
    let claude = ChatProfile::anthropic("http://127.0.0.1:8000/base/v1/", "claude-opus-4-7")
        .unwrap()
        .with_api_key("placeholder")
        .unwrap();
    assert_eq!(claude.endpoint(), Endpoint::Anthropic);
    assert!(claude.is_loopback());
    let request = claude.prepare(&history, &options()).unwrap();
    assert_eq!(request.url, "http://127.0.0.1:8000/base/v1/messages");
    assert_eq!(request.headers["anthropic-version"], "2023-06-01");
    assert!(request.headers["x-api-key"].is_sensitive());
    assert_eq!(request.payload["system"], "one\n\ntwo");
    assert_eq!(
        request.payload["messages"],
        json!([{"role":"user","content":[
            {"type":"image","source":{"type":"base64","media_type":"image/jpeg","data":"/9j/AA=="}},
            {"type":"text","text":"caption"},{"type":"text","text":"next"}
        ]}])
    );
    assert_eq!(request.payload["max_tokens"], 1024);
    assert!(request.payload.get("temperature").is_none());
    assert!(request.payload.get("top_p").is_none());
    assert_eq!(
        request.payload["output_config"]["format"]["type"],
        "json_schema"
    );
    let schema = &request.payload["tools"][0]["input_schema"];
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["properties"]["code"]["maxLength"], 200000);
    let gemini = ChatProfile::gemini("http://[::1]:8000/v1beta/", "gemini-3-flash-preview")
        .unwrap()
        .with_api_key("placeholder")
        .unwrap();
    assert!(gemini.is_loopback());
    let request = gemini.prepare(&history, &options()).unwrap();
    assert_eq!(
        request.url,
        "http://[::1]:8000/v1beta/models/gemini-3-flash-preview:streamGenerateContent?alt=sse"
    );
    assert!(request.headers["x-goog-api-key"].is_sensitive());
    assert_eq!(
        request.payload["systemInstruction"],
        json!({"parts":[{"text":"one\n\ntwo"}]})
    );
    assert!(request.payload.get("stream").is_none());
    assert_eq!(
        request.payload["contents"],
        json!([{"role":"user","parts":[
            {"inline_data":{"mime_type":"image/jpeg","data":"/9j/AA==" }},
            {"text":"caption"},{"text":"next"}
        ]}])
    );
    let schema = &request.payload["tools"][0]["functionDeclarations"][0]["parameters"];
    assert_eq!(schema["type"], "OBJECT");
    assert_eq!(schema["properties"]["code"]["type"], "STRING");
    assert_eq!(schema["properties"]["code"]["maxLength"], 200000);
    assert!(schema.get("additionalProperties").is_none());
    assert_eq!(
        request.payload["generationConfig"],
        json!({"maxOutputTokens":1024,"temperature":0.7,"topP":0.95,"thinkingConfig":{"thinkingLevel":"high"}})
    );
    let url_image = [
        json!({"role":"user","content":[{"type":"image_url","image_url":{"url":"https://example.invalid/image"}}]}),
    ];
    assert_eq!(
        claude.prepare(&url_image, &options()).unwrap().payload["messages"][0]["content"][0]
            ["source"]["type"],
        "url"
    );
    assert!(gemini.prepare(&url_image, &options()).is_err());
    for id in [
        "",
        "../escape",
        "m?key=secret",
        "m%23",
        "m#fragment",
        "m:action",
        "m/v1",
        "m\\bad",
    ] {
        assert!(ChatProfile::gemini("http://127.0.0.1", id).is_err());
    }
    assert!(claude.with_bearer("other").is_err());
    assert!(gemini.with_api_key("header\ninjection").is_err());
}

#[test]
fn model_reasoning_settings_and_minima_are_not_interchangeable() {
    let base = "http://127.0.0.1";
    let rows = [json!({"role":"user","content":"fixture"})];
    let minimum = ChatOptions {
        reasoning_budget: Some(0),
        ..options()
    };
    let profile = ChatProfile::anthropic(base, "claude-sonnet-4-6").unwrap();
    assert_eq!(
        profile.reasoning_efforts(),
        ["off", "low", "medium", "high", "max"]
    );
    let profile = profile.with_reasoning_effort("high").unwrap();
    let ordinary = profile.prepare(&rows, &options()).unwrap().payload;
    assert_eq!(ordinary["output_config"]["effort"], "high");
    assert_eq!(ordinary["thinking"]["type"], "adaptive");
    assert_eq!(ordinary["temperature"], 0.7);
    let low = profile.prepare(&rows, &minimum).unwrap().payload;
    assert_eq!(low["thinking"]["type"], "disabled");
    assert!(low["output_config"].get("effort").is_none());
    let mandatory = ChatProfile::anthropic(base, "claude-fable-5-2").unwrap();
    assert_eq!(mandatory.default_reasoning_effort(), Some("high"));
    let policy = mandatory.prepare(&rows, &minimum).unwrap().payload;
    assert_eq!(policy["output_config"]["effort"], "low");
    assert_eq!(policy["thinking"]["type"], "adaptive");
    assert!(mandatory.with_reasoning_effort("off").is_err());
    for (model, expected) in [
        ("gemini-2.5-pro", json!({"thinkingBudget":128})),
        ("gemini-2.5-flash", json!({"thinkingBudget":0})),
        ("gemini-3.5-flash", json!({"thinkingLevel":"minimal"})),
        ("gemini-3.1-pro-preview", json!({"thinkingLevel":"low"})),
        ("unknown", Value::Null),
    ] {
        let result = ChatProfile::gemini(base, model)
            .unwrap()
            .prepare(&rows, &minimum)
            .unwrap();
        assert_eq!(
            result.payload["generationConfig"]["thinkingConfig"],
            expected
        );
    }
}

#[tokio::test]
async fn every_byte_can_be_split_without_exposing_signatures_or_merging_thoughts() {
    for (endpoint, wire) in [
        (Endpoint::Anthropic, anthropic()),
        (Endpoint::Gemini, gemini()),
    ] {
        let (turn, events) = play(endpoint, wire).await.unwrap();
        assert_eq!(turn.disposition, Disposition::Tools);
        assert_eq!(turn.text, "नमस्ते");
        assert_eq!(turn.thinking, "private");
        assert_eq!(turn.usage.input_tokens, Some(32));
        assert_eq!(turn.usage.output_tokens, Some(4));
        assert_eq!(turn.usage.cached_tokens, Some(14));
        assert_eq!(turn.executable_calls().count(), 1);
        let call = &turn.tool_calls[0];
        assert_eq!(call.args["code"], "print(42)");
        assert_eq!(call.id, "once");
        assert_eq!(
            events
                .iter()
                .filter(|v| matches!(v, ModelEvent::ToolActivity(1)))
                .count(),
            1
        );
        assert!(events.contains(&ModelEvent::Text("नमस्ते".into())));
        assert!(events.contains(&ModelEvent::Reasoning("private".into())));
        assert!(events.contains(&ModelEvent::Usage(turn.usage)));
        assert!(!format!("{events:?}").contains("opaque"));
        assert!(!turn.assistant_message().to_string().contains("private"));
        if endpoint == Endpoint::Anthropic {
            assert_eq!(turn.usage.cache_write_tokens, Some(12));
            assert!(call.provider_replay.is_empty());
        } else {
            assert_eq!(turn.usage.reasoning_tokens, Some(3));
            assert_eq!(turn.usage.tool_prompt_tokens, Some(1));
            assert_eq!(turn.usage.total_tokens, Some(40));
            assert_eq!(
                call.provider_replay["gemini"],
                json!({"candidate_index":0,"part_index":2,"thought_signature":"opaque","id":"once"})
            );
        }
    }
}

#[tokio::test]
async fn gemini_retransmission_and_parallel_anonymous_calls_are_bound_once() {
    let anonymous = json!({"functionCall":{"name":"ipython","args":{"code":"x=1"}}});
    let block = candidate(json!([gemini_part(), anonymous, anonymous]));
    let wire = events(&[block.clone(), block, gemini_end("STOP")]);
    let (turn, _) = play(Endpoint::Gemini, wire).await.unwrap();
    assert_eq!(
        turn.executable_calls()
            .map(|call| call.id.as_str())
            .collect::<Vec<_>>(),
        ["once", "gemini_1", "gemini_2"]
    );
    let profile = ChatProfile::gemini("http://127.0.0.1", "model").unwrap();
    let mut assistant = turn.assistant_message();
    assistant["tool_calls"][0]["id"] = json!("internal");
    let mut rows = vec![
        assistant.clone(),
        json!({"role":"tool","tool_call_id":"internal","content":"42"}),
    ];
    rows.extend(
        turn.tool_calls[1..]
            .iter()
            .map(|call| call.result_message("ok")),
    );
    let request = profile.prepare(&rows, &options()).unwrap();
    let model = &request.payload["contents"][0]["parts"];
    assert_eq!(model[0], gemini_part());
    assert_eq!(model[1]["functionCall"]["id"], "gemini_1");
    assert_eq!(model[2]["functionCall"]["id"], "gemini_2");
    assert_eq!(
        request.payload["contents"][1]["parts"][0]["functionResponse"]["id"],
        "once"
    );
    rows.extend(rows.clone());
    assert!(profile.prepare(&rows, &options()).is_err());
}

#[tokio::test]
async fn cancellation_after_tool_activity_never_commits_a_turn() {
    for (endpoint, wire) in [
        (
            Endpoint::Anthropic,
            events(&[anthropic_start(), argument(r#"{"code":"x=1"}"#), close()]),
        ),
        (
            Endpoint::Gemini,
            events(&[candidate(json!([gemini_part()]))]),
        ),
    ] {
        let body = reqwest::Body::wrap_stream(
            stream::iter([Ok::<_, io::Error>(wire)]).chain(stream::pending()),
        );
        let (tx, mut rx) = mpsc::channel(1);
        let (cancel, stop) = oneshot::channel();
        let task = tokio::spawn(read_chat_response(response(body), endpoint, tx, async {
            stop.await.unwrap()
        }));
        assert_eq!(
            timeout(Duration::from_secs(2), rx.recv()).await.unwrap(),
            Some(ModelEvent::ToolActivity(1))
        );
        cancel.send(()).unwrap();
        assert_eq!(
            timeout(Duration::from_secs(2), task)
                .await
                .unwrap()
                .unwrap()
                .unwrap_err(),
            ResponseError::Cancelled
        );
        assert!(rx.recv().await.is_none());
    }
}

#[tokio::test]
async fn blocked_or_length_limited_frames_never_become_executable() {
    for (endpoint, reason, expected) in [
        (
            Endpoint::Anthropic,
            "max_tokens",
            Disposition::TruncatedTools,
        ),
        (Endpoint::Anthropic, "refusal", Disposition::Error),
        (Endpoint::Gemini, "MAX_TOKENS", Disposition::TruncatedTools),
        (Endpoint::Gemini, "SAFETY", Disposition::Error),
        (
            Endpoint::Gemini,
            "MALFORMED_FUNCTION_CALL",
            Disposition::Error,
        ),
        (Endpoint::Gemini, "CANCELLED", Disposition::Aborted),
    ] {
        let wire = if endpoint == Endpoint::Anthropic {
            events(&[
                anthropic_start(),
                argument(r#"{"code":"x=1"}"#),
                close(),
                anthropic_end(reason),
            ])
        } else {
            events(&[candidate(json!([gemini_part()])), gemini_end(reason)])
        };
        let (turn, _) = play(endpoint, wire).await.unwrap();
        assert_eq!(turn.disposition, expected);
        assert_eq!(turn.executable_calls().count(), 0);
        if expected != Disposition::TruncatedTools {
            assert!(turn.tool_calls.is_empty());
        }
    }
}

#[test]
fn malformed_interrupted_and_conflicting_anthropic_sequences_fail_closed() {
    let complete = argument(r#"{"code":"x=1"}"#);
    let stop = anthropic_end("tool_use");
    for rows in [
        vec![anthropic_start(), complete.clone(), close()],
        vec![anthropic_start(), complete.clone(), stop.clone()],
        vec![
            anthropic_start(),
            complete.clone(),
            close(),
            anthropic_end("end_turn"),
        ],
        vec![
            anthropic_start(),
            argument(r#"{"code":"x=1""#),
            close(),
            stop.clone(),
        ],
        vec![
            anthropic_start(),
            anthropic_start(),
            complete.clone(),
            close(),
            stop.clone(),
        ],
        vec![complete.clone(), anthropic_start(), close(), stop.clone()],
        vec![anthropic_start(), close(), complete, stop.clone()],
        vec![stop],
    ] {
        let mut decoder = ChatStream::for_endpoint(Endpoint::Anthropic);
        let result = decoder
            .feed(events(&rows).as_bytes(), |_| {})
            .and_then(|_| decoder.finish(|_| {}));
        assert!(result.is_err(), "{rows:?}");
    }
}

#[test]
fn malformed_interrupted_and_conflicting_gemini_sequences_fail_closed() {
    let start = candidate(json!([gemini_part()]));
    let end = gemini_end("STOP");
    let mut changed = gemini_part();
    changed["functionCall"]["args"]["code"] = json!("changed");
    for rows in [
        vec![start.clone()],
        vec![
            start.clone(),
            json!({"promptFeedback":{"blockReason":"SAFETY"}}),
            end.clone(),
        ],
        vec![start.clone(), candidate(json!([changed])), end.clone()],
        vec![start.clone(), end.clone(), start.clone()],
        vec![json!({"candidates":[{"finishReason":"STOP"},{"finishReason":"STOP"}]})],
        vec![
            candidate(json!([{"functionCall":{"name":"ipython","args":[]}}])),
            end.clone(),
        ],
        vec![
            candidate(
                json!([{"functionCall":{"name":"ipython","args":{"code":"x=1"},"willContinue":true}}]),
            ),
            end,
        ],
    ] {
        let mut decoder = ChatStream::for_endpoint(Endpoint::Gemini);
        let result = decoder
            .feed(events(&rows).as_bytes(), |_| {})
            .and_then(|_| decoder.finish(|_| {}));
        assert!(result.is_err(), "{rows:?}");
    }
    for endpoint in [Endpoint::Gemini, Endpoint::Anthropic] {
        for input in [b"data: {bad}\n".as_slice(), b"data: \xff\n"] {
            let mut decoder = ChatStream::for_endpoint(endpoint);
            assert_eq!(
                decoder.feed(input, |_| {}).unwrap_err(),
                StreamError::MalformedEvent
            );
            assert_eq!(
                decoder.finish(|_| {}).unwrap_err(),
                StreamError::MalformedEvent
            );
        }
        let mut decoder = ChatStream::for_endpoint(endpoint);
        decoder.feed(b"data: [DONE]\n", |_| {}).unwrap();
        assert_eq!(
            decoder.finish(|_| {}).unwrap_err(),
            StreamError::IncompleteEof
        );
    }
}

fn answer(endpoint: Endpoint) -> String {
    if endpoint == Endpoint::Anthropic {
        events(&[
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"confirmed"}}),
            json!({"type":"content_block_stop","index":0}),
            anthropic_end("end_turn"),
            json!({"type":"message_stop"}),
        ])
    } else {
        events(&[
            json!({"candidates":[{"content":{"role":"model","parts":[{"text":"confirmed"}]},"finishReason":"STOP"}]}),
        ])
    }
}

type Captured = (Uri, HeaderMap, Value);

async fn serve(
    State(sent): State<mpsc::Sender<Captured>>,
    uri: Uri,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> String {
    sent.send((uri.clone(), headers, payload.clone()))
        .await
        .unwrap();
    if uri.path() == "/v1/messages" {
        if payload["messages"].as_array().unwrap().len() > 1 {
            answer(Endpoint::Anthropic)
        } else {
            anthropic()
        }
    } else if payload["contents"].as_array().unwrap().len() > 1 {
        answer(Endpoint::Gemini)
    } else {
        gemini()
    }
}

#[tokio::test]
async fn two_real_http_turns_keep_each_result_linked_and_every_secret_in_its_header() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (sent, mut captured) = mpsc::channel(8);
    let app = Router::new()
        .route("/v1/messages", post(serve))
        .route("/v1beta/models/{model}", post(serve))
        .with_state(sent);
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = ChatClient::loopback().unwrap();
    for profile in [
        ChatProfile::anthropic(&base, "claude-sonnet-4-6").unwrap(),
        ChatProfile::gemini(&format!("{base}/v1beta"), "gemini-3.1-pro-preview").unwrap(),
    ] {
        let profile = profile.with_api_key("fixture-secret").unwrap();
        let endpoint = profile.endpoint();
        let (tx, _rx) = mpsc::channel(64);
        let mut history = vec![json!({"role":"user","content":"compute"})];
        let mut external = profile.prepare(&history, &options()).unwrap();
        external.url = external.url.replace(&base, "https://example.invalid");
        assert_eq!(
            client
                .stream(external, tx.clone(), pending())
                .await
                .unwrap_err(),
            ResponseError::Configuration
        );
        let first = client
            .stream(
                profile.prepare(&history, &options()).unwrap(),
                tx.clone(),
                pending(),
            )
            .await
            .unwrap();
        assert_eq!(first.disposition, Disposition::Tools);
        let call = first.executable_calls().next().unwrap();
        assert_eq!(call.args["code"], "print(42)");
        history.push(first.assistant_message());
        let mut result = call.result_message("42");
        result["is_error"] = json!(true);
        history.push(result);
        let second = client
            .stream(
                profile.prepare(&history, &options()).unwrap(),
                tx.clone(),
                pending(),
            )
            .await
            .unwrap();
        assert_eq!(second.disposition, Disposition::Stop);
        assert_eq!(second.text, "confirmed");
        let (uri, headers, initial) = captured.try_recv().unwrap();
        let (next_uri, next_headers, next) = captured.try_recv().unwrap();
        assert_eq!(uri, next_uri);
        assert!(!uri.to_string().contains("fixture-secret"));
        assert!(!initial.to_string().contains("fixture-secret"));
        assert!(!next.to_string().contains("fixture-secret"));
        assert!(!next.to_string().contains("private"));
        let key = if endpoint == Endpoint::Anthropic {
            assert_eq!(uri.path(), "/v1/messages");
            assert_eq!(headers["anthropic-version"], "2023-06-01");
            assert_eq!(
                next["messages"][1]["content"][1],
                json!({"type":"tool_use","id":"once","name":"ipython","input":{"code":"print(42)"}})
            );
            assert_eq!(
                next["messages"][2],
                json!({"role":"user","content":[{"type":"tool_result","tool_use_id":"once","content":"42","is_error":true}]})
            );
            assert!(!next.to_string().contains("opaque"));
            "x-api-key"
        } else {
            assert_eq!(
                uri.path(),
                "/v1beta/models/gemini-3.1-pro-preview:streamGenerateContent"
            );
            assert_eq!(uri.query(), Some("alt=sse"));
            assert_eq!(next["contents"][1]["parts"][1], gemini_part());
            assert_eq!(
                next["contents"][2],
                json!({"role":"user","parts":[{"functionResponse":{"id":"once","name":"ipython","response":{"result":"42"}}}]})
            );
            "x-goog-api-key"
        };
        assert_eq!(headers[key], "fixture-secret");
        assert_eq!(next_headers[key], "fixture-secret");
        assert!(captured.try_recv().is_err());
        let no_tools = profile
            .prepare(&history[..1], &ChatOptions::default())
            .unwrap();
        assert_eq!(
            client.stream(no_tools, tx, pending()).await.unwrap_err(),
            ResponseError::UnsolicitedTools
        );
        assert_eq!(captured.try_recv().unwrap().0, uri);
        assert!(captured.try_recv().is_err());
    }
    server.abort();
}

#[tokio::test]
async fn text_only_messages_fixtures_without_block_headers_cannot_start_tools() {
    let thinking = json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"private"}});
    let text = json!({"type":"content_block_delta","delta":{"type":"text_delta","text":"done"}});
    let wire = events(&[thinking, text.clone(), json!({"type":"message_stop"})]);
    let (turn, _) = play(Endpoint::Anthropic, wire).await.unwrap();
    assert_eq!(turn.text, "done");
    assert_eq!(turn.thinking, "private");
    let broken = events(&[
        text,
        anthropic_start(),
        argument(r#"{"code":"x"}"#),
        close(),
        anthropic_end("tool_use"),
    ]);
    assert!(play(Endpoint::Anthropic, broken).await.is_err());
}

#[tokio::test]
async fn gemini_intermediate_markers_allow_repeated_text_and_require_a_real_finish() {
    for marker in [Value::Null, json!("FINISH_REASON_UNSPECIFIED")] {
        let mut part = candidate(json!([{}, {"text":""}, {"text":"ha"}, gemini_part()]));
        part["candidates"][0]["finishReason"] = marker;
        let empty = candidate(json!([]));
        let (turn, _) = play(
            Endpoint::Gemini,
            events(&[part.clone(), empty, part.clone(), gemini_end("STOP")]),
        )
        .await
        .unwrap();
        assert_eq!(turn.text, "haha");
        assert_eq!(turn.tool_calls.len(), 1);
        assert_eq!(turn.tool_calls[0].id, "once");
        assert_eq!(
            turn.tool_calls[0].provider_replay["gemini"]["thought_signature"],
            "opaque"
        );
        assert_eq!(
            play(Endpoint::Gemini, events(&[part.clone()]))
                .await
                .unwrap_err(),
            ResponseError::Stream(StreamError::IncompleteEof)
        );
        let mut changed = part.clone();
        changed["candidates"][0]["content"]["parts"][3]["thoughtSignature"] = json!("other");
        assert_eq!(
            play(
                Endpoint::Gemini,
                events(&[part, changed, gemini_end("STOP")])
            )
            .await
            .unwrap_err(),
            ResponseError::Stream(StreamError::MalformedToolStream)
        );
    }
}

#[test]
fn every_adapter_rejects_interleaving_or_ambiguous_tool_results() {
    let host = "http://127.0.0.1:8321";
    let call = json!({"id":"a","type":"function","function":{"name":"ipython","arguments":{"code":"x=1"}}});
    let batch = json!({"role":"assistant", "content":"", "tool_calls":[call,{"id":"b","function":call["function"]}]});
    let first = json!({"role":"tool","tool_call_id":"a","content":"ok"});
    let last = json!({"role":"tool","tool_call_id":"b","content":"error","is_error":true});
    for profile in [
        ChatProfile::anthropic(host, "model").unwrap(),
        ChatProfile::gemini(host, "model").unwrap(),
        ChatProfile::responses(host, "model").unwrap(),
        ChatProfile::local(host, "model", None).unwrap(),
    ] {
        let rows = [batch.clone(), first.clone(), last.clone()];
        let request = profile.prepare(&rows, &options()).unwrap();
        if profile.endpoint() == Endpoint::Anthropic {
            let results = &request.payload["messages"][1]["content"];
            assert!(results[0].get("is_error").is_none());
            assert_eq!(results[1]["is_error"], true);
        }
        for invalid in [
            json!({"role":"user","content":"interleaved"}),
            json!({"role":"tool","content":"ambiguous"}),
            json!({"role":"tool","tool_call_id":"a","name":"other","content":"wrong"}),
            json!({"role":"tool","tool_call_id":"a","id":"b","content":"conflict"}),
            json!({"role":"tool","tool_call_id":false,"id":"a","content":"malformed"}),
            json!({"role":"tool","tool_call_id":"a","is_error":"true","content":"bad type"}),
            last.clone(),
        ] {
            let rows = [batch.clone(), invalid, last.clone()];
            assert!(matches!(
                profile.prepare(&rows, &options()),
                Err(ResponseError::InvalidMessages)
            ));
        }
    }
}
