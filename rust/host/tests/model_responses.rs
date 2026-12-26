use axum::{extract::State, http::HeaderMap, routing::post, Json, Router};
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
    read_chat_response, ChatClient, ChatOptions, ChatProfile, ChatStream, Disposition, Endpoint,
    ModelEvent, ResponseError,
};

fn agent() -> ChatOptions {
    ChatOptions {
        ipython: true,
        ..Default::default()
    }
}

fn sse(frames: &[Value]) -> String {
    frames
        .iter()
        .map(|f| format!("event: response\ndata: {f}\r\n\r\n"))
        .collect()
}

fn tool(index: u8, code: &str) -> Value {
    json!({"type":"function_call","status":"completed","id":format!("fc_{index}"),"name":"ipython","call_id":format!("provider_{index}"),"arguments":json!({"code":code}).to_string()})
}

fn item(index: u8, code: &str) -> Value {
    json!({"type":"response.output_item.done","output_index":index,"item":tool(index,code)})
}

fn complete() -> Value {
    json!({"type":"response.completed","response":{"status":"completed"}})
}

fn open() -> Value {
    json!({"type":"response.output_item.added","output_index":0,"item":{"id":"fc_0","type":"function_call","name":"ipython","call_id":"provider_0","status":"in_progress","arguments":""}})
}

fn fragment(text: &str) -> Value {
    json!({"type":"response.function_call_arguments.delta","item_id":"fc_0","output_index":0,"delta":text})
}

fn wire() -> String {
    sse(&[
        json!({"type":"response.created","response":{"id":"response_id"}}),
        open(),
        fragment(r#"{"code":"print("#),
        fragment(r#"42)"}"#),
        json!({"type":"response.function_call_arguments.done","item_id":"fc_0","output_index":0,"arguments":"{\"code\":\"print(42)\"}"}),
        item(0, "print(42)"),
        item(0, "print(42)"),
        json!({"type":"response.completed","response":{"id":"response_id","status":"completed","output":[tool(0,"print(42)")],
            "usage":{"input_tokens":61,"output_tokens":5,"input_tokens_details":{"cached_tokens":2}}}}),
    ])
}

fn response(body: impl Into<reqwest::Body>) -> reqwest::Response {
    axum::http::Response::new(body.into()).into()
}

#[test]
fn transport_and_cache_identity_do_not_alias_chat_completions() {
    let profile = ChatProfile::builtin("opencode-go", "gpt-5.6-luna")
        .unwrap()
        .with_api_key("synthetic")
        .unwrap()
        .with_reasoning_effort("high")
        .unwrap();
    assert_eq!(profile.adapter(), "openai.responses");
    assert_eq!(profile.wire_transport(), "responses");
    assert_eq!(profile.api_style(), "openai");
    assert_eq!(
        profile.wire_identity("opencode-go", ""),
        "9dd106c0fe7195becf12b7ec545ed5a14b938629f5260c6e678bf512b935e834"
    );
    assert_eq!(
        profile.url(),
        "https://opencode.ai/inference/go/openai/v1/responses"
    );
    assert_eq!(
        ChatProfile::builtin("openai", "gpt-5.6-luna")
            .unwrap()
            .endpoint(),
        Endpoint::Cloud
    );
    let rows = [
        json!({"role":"system","content":"system"}),
        json!({"role":"user","content":"question"}),
    ];
    let request = profile.prepare(&rows, &agent()).unwrap();
    assert_eq!(request.headers["authorization"], "Bearer synthetic");
    assert_eq!(request.headers["accept"], "text/event-stream");
    let p = request.payload;
    assert_eq!(p["model"], "gpt-5.6-luna");
    assert_eq!(p["instructions"], "system");
    assert_eq!(
        p["input"],
        json!([{"type":"message","role":"user","content":[{"type":"input_text","text":"question"}]}])
    );
    assert_eq!(p["reasoning"], json!({"effort":"high"}));
    assert_eq!(p["max_output_tokens"], 512);
    assert_eq!(p["tools"][0]["strict"], false);
    assert_eq!(p["tools"][0]["name"], "ipython");
    assert_eq!(p["tool_choice"], "auto");
    for key in [
        "messages",
        "temperature",
        "top_p",
        "stream_options",
        "max_tokens",
    ] {
        assert!(p.get(key).is_none());
    }
    assert!(profile.prepare(&rows[..1], &agent()).is_err());
}

#[test]
fn prior_item_id_stays_distinct_from_result_id_but_foreign_replay_is_never_sent() {
    let profile = ChatProfile::responses("http://127.0.0.1:3210", "example").unwrap();
    let replay = json!({"responses":{"item_id":"fc_specific","reasoning_items":[
        {"id":"rs","type":"reasoning","encrypted_content":"opaque","other":"IGNORE"},
        {"id":"rs","type":"reasoning","encrypted_content":"opaque"},
        {"type":"reasoning","text":"IGNORE"}
    ]}});
    let rows = [
        json!({"role":"user","content":[{"type":"image_url","image_url":{"url":"data:image/png;base64,/9j/AA=="}},{"type":"text","text":"hello"}]}),
        json!({"role":"assistant","content":"checking","tool_calls":[
          {"id":"call 1","function":{"name":"ipython","arguments":"{\"code\":\"hi\"}"},"provider_replay":replay},
          {"id":"call 2","function":{"name":"ipython","arguments":{"code":"later"}}}
        ]}),
        json!({"role":"tool","tool_call_id":"call 1","content":"first"}),
        json!({"role":"tool","tool_call_id":"call 2","content":"second"}),
    ];
    let payload = profile.prepare(&rows, &agent()).unwrap().payload;
    assert_eq!(payload["store"], false);
    let input = payload["input"].as_array().unwrap();
    assert_eq!(input.len(), 7);
    assert_eq!(
        input[0]["content"][0],
        json!({"type":"input_image","image_url":"data:image/jpeg;base64,/9j/AA==","detail":"high"})
    );
    assert_eq!(
        input[2],
        json!({"type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"checking"}]})
    );
    assert_eq!(input[3]["id"], "fc_specific");
    assert_eq!(input[4]["id"], "fc_c1_1");
    assert_eq!(
        input[5],
        json!({"type":"function_call_output","call_id":"call_1","output":"first"})
    );
    assert_eq!(input[6]["call_id"], input[4]["call_id"]);
    assert!(!payload.to_string().contains("opaque"));
    assert!(!payload.to_string().contains("encrypted_content"));
    assert!(!payload.to_string().contains("IGNORE"));
}

#[test]
fn finalized_parallel_slots_preserve_provider_order() {
    let mut decoder = ChatStream::for_endpoint(Endpoint::Responses);
    let wire = sse(&[item(1, "second"), item(0, "first"), complete()]);
    for chunk in wire.as_bytes().chunks(1) {
        decoder.feed(chunk, |_| {}).unwrap();
    }
    let result = decoder.finish(|_| {}).unwrap();
    assert_eq!(result.disposition, Disposition::Tools);
    assert_eq!(result.calls.len(), 2);
    assert_eq!(result.calls[0].args["code"], "first");
    assert_eq!(result.calls[1].args["code"], "second");
}

#[test]
fn accepts_only_consistent_identified_receipts_on_a_completed_response() {
    let mut wrong_call = item(0, "first");
    wrong_call["item"]["call_id"] = json!("wrong");
    let mut no_id = item(0, "first");
    no_id["item"].as_object_mut().unwrap().remove("id");
    no_id["item"].as_object_mut().unwrap().remove("call_id");
    for frames in [
        vec![open(), fragment(r#"{"code":"first"}"#), complete()],
        vec![
            open(),
            fragment(r#"{"code":"first""#),
            item(0, "first"),
            complete(),
        ],
        vec![
            open(),
            fragment(r#"{"code":"first"}"#),
            item(0, "second"),
            complete(),
        ],
        vec![open(), wrong_call, complete()],
        vec![no_id, complete()],
        vec![item(0, "first"), fragment("end"), complete()],
        vec![item(0, "first"), item(0, "second"), complete()],
        vec![
            item(0, "first"),
            json!({"type":"response.completed","response":{"output":[tool(0,"second")]}}),
        ],
        vec![
            item(0, "first"),
            json!({"type":"response.completed","response":{"output":[]}}),
        ],
        vec![
            item(0, "first"),
            json!({"type":"response.completed","response":{"output":[{"type":"message","content":[]}]}}),
        ],
        vec![
            json!({"type":"response.created","response":{"id":"r".repeat(4097)}}),
            complete(),
        ],
        vec![
            item(0, "first"),
            json!({"type":"response.failed","response":{"status":"failed"}}),
        ],
        vec![
            item(0, "first"),
            json!({"type":"response.completed","response":{"status":"incomplete"}}),
        ],
        vec![item(0, "first")],
    ] {
        let mut stream = ChatStream::for_endpoint(Endpoint::Responses);
        let wire = sse(&frames) + "data: [DONE]\n";
        assert!(
            stream
                .feed(wire.as_bytes(), |_| {})
                .and_then(|_| stream.finish(|_| {}))
                .is_err(),
            "{frames:?}"
        );
    }
    for (kind, disposition) in [
        ("response.incomplete", Disposition::Truncated),
        ("response.cancelled", Disposition::Aborted),
    ] {
        let mut stream = ChatStream::for_endpoint(Endpoint::Responses);
        stream
            .feed(
                sse(&[item(0, "first"), json!({"type":kind,"response":{}})]).as_bytes(),
                |_| {},
            )
            .unwrap();
        let result = stream.finish(|_| {}).unwrap();
        assert_eq!(result.disposition, disposition);
        assert!(result.calls.is_empty());
    }
}

#[tokio::test]
async fn readable_thoughts_public_summary_and_visible_text_do_not_replay_snapshots() {
    let delta = json!({"type":"response.reasoning_summary_text.delta","sequence_number":2,"output_index":0,"item_id":"rs","delta":"summary"});
    let output =
        json!({"type":"message","id":"msg","content":[{"type":"output_text","text":"answer"}]});
    let summary = json!({"type":"reasoning","id":"rs","encrypted_content":"SECRET","content":[{"type":"text","text":"SECRET"}],"summary":[{"type":"summary_text","text":"summary"}]});
    let body = sse(&[
        json!({"type":"response.reasoning_text.delta","delta":"thought"}),
        delta.clone(),
        delta,
        json!({"type":"response.reasoning_summary_text.done","text":"summary","item_id":"rs"}),
        json!({"type":"response.output_item.done","item":summary,"output_index":0}),
        json!({"type":"response.output_text.delta","item_id":"msg","output_index":1,"delta":"ans"}),
        json!({"type":"response.output_text.done","item_id":"msg","output_index":1,"text":"answer"}),
        json!({"type":"response.completed","response":{"output":[summary,output]}}),
    ]);
    let (tx, mut rx) = mpsc::channel(8);
    let turn = read_chat_response(response(body), Endpoint::Responses, tx, pending())
        .await
        .unwrap();
    assert_eq!(turn.text, "answer");
    assert_eq!(turn.thinking, "thought");
    assert_eq!(
        rx.recv().await,
        Some(ModelEvent::Reasoning("thought".into()))
    );
    assert_eq!(rx.recv().await, Some(ModelEvent::Summary("summary".into())));
    assert_eq!(rx.recv().await, Some(ModelEvent::Text("ans".into())));
    assert_eq!(rx.recv().await, Some(ModelEvent::Text("wer".into())));
    assert_eq!(rx.recv().await, None);
    assert!(!serde_json::to_string(&turn).unwrap().contains("SECRET"));
}

#[tokio::test]
async fn cancellation_after_item_done_and_before_response_completion_drops_the_call() {
    let (tx, mut rx) = mpsc::channel(1);
    let (cancel, stop) = oneshot::channel();
    let body = reqwest::Body::wrap_stream(
        stream::iter([Ok::<_, io::Error>(sse(&[item(0, "first")]))]).chain(stream::pending()),
    );
    let task = tokio::spawn(read_chat_response(
        response(body),
        Endpoint::Responses,
        tx,
        async { stop.await.unwrap() },
    ));
    assert_eq!(
        timeout(Duration::from_secs(2), rx.recv()).await.unwrap(),
        Some(ModelEvent::ToolActivity(1))
    );
    cancel.send(()).unwrap();
    assert_eq!(task.await.unwrap().unwrap_err(), ResponseError::Cancelled);
}

#[tokio::test]
async fn exact_http_binding_roundtrip_uses_the_endpoint_declared_wire_once() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (sent, mut captured) = mpsc::channel(8);
    let app = Router::new()
        .route(
            "/v1/responses",
            post(
                |State(sent): State<mpsc::Sender<(HeaderMap, Value)>>,
                 headers: HeaderMap,
                 Json(body): Json<Value>| async move {
                    let after = body["input"].as_array().unwrap().last().unwrap()["type"]
                        == "function_call_output";
                    sent.send((headers, body)).await.unwrap();
                    if after {
                        sse(&[
                            json!({"type":"response.output_text.delta","delta":"confirmed"}),
                            complete(),
                        ])
                    } else {
                        wire()
                    }
                },
            ),
        )
        .with_state(sent);
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let profile = ChatProfile::builtin_loopback("opencode-zen", "gpt-6.1-sol", &base)
        .unwrap()
        .with_api_key("synthetic")
        .unwrap();
    let client = ChatClient::new().unwrap();
    let (tx, mut rx) = mpsc::channel(16);
    let mut rows = vec![json!({"role":"user","content":"fixture"})];
    let turn = client
        .stream(
            profile.prepare(&rows, &agent()).unwrap(),
            tx.clone(),
            pending(),
        )
        .await
        .unwrap();
    assert_eq!(turn.usage.input_tokens, Some(61));
    assert_eq!(turn.usage.output_tokens, Some(5));
    assert_eq!(turn.usage.cached_tokens, Some(2));
    assert_eq!(turn.executable_calls().count(), 1);
    assert_eq!(rx.recv().await, Some(ModelEvent::ToolActivity(1)));
    assert_eq!(rx.recv().await, Some(ModelEvent::Usage(turn.usage)));
    let call = &turn.tool_calls[0];
    assert_eq!(call.id, "provider_0");
    assert_eq!(call.args["code"], "print(42)");
    rows.push(turn.assistant_message());
    rows.push(call.result_message("42"));
    let answer = client
        .stream(profile.prepare(&rows, &agent()).unwrap(), tx, pending())
        .await
        .unwrap();
    assert_eq!(answer.text, "confirmed");
    let (headers, first) = captured.try_recv().unwrap();
    assert_eq!(headers["authorization"], "Bearer synthetic");
    assert_eq!(first["tools"][0]["name"], "ipython");
    let (_, second) = captured.try_recv().unwrap();
    assert_eq!(second["input"][1]["id"], "fc_0");
    assert_eq!(second["input"][1]["call_id"], "provider_0");
    assert_eq!(
        second["input"][2],
        json!({"type":"function_call_output","call_id":"provider_0","output":"42"})
    );
    assert!(captured.try_recv().is_err());
    server.abort();
}
