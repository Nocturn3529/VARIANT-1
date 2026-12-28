use super::*;
use futures_util::{stream, StreamExt};
use serde_json::{json, Value};
use std::future::pending;
use std::io;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

fn fragment(index: u32, name: &str, args: Value) -> String {
    let obj = json!({"choices":[{"delta":{"tool_calls":[{
        "id":format!("call-{index}"), "index":index,
        "function":{"name":name, "arguments":args},
        "provider_replay":{"native":index}
    }]}}]});
    format!("data: {obj}\r\n")
}

fn finish(reason: &str) -> String {
    format!(
        "data: {}\n",
        json!({"choices": [{"finish_reason": reason}]})
    )
}

fn reply(body: impl Into<reqwest::Body>) -> reqwest::Response {
    axum::http::Response::new(body.into()).into()
}

fn decode(data: &str) -> Result<Completion, StreamError> {
    let mut decoder = ChatStream::default();
    decoder.feed(data.as_bytes(), |_| {})?;
    decoder.finish(|_| {})
}

#[test]
fn fragmented_utf8_and_unterminated_finish_preserve_order_and_metadata() {
    let input = [
        ": comment\r\nevent: message\r\n\r\n".to_owned(),
        fragment(2, "ip", json!("{\"code\":\"")),
        fragment(1, "ipython", json!({})),
        fragment(2, "ython", json!("📝\"}")),
        fragment(1, "ipython", json!("{\"code\":\"भाषा\"}")),
        finish("tool_calls").trim_end().to_owned(),
    ]
    .concat();
    for width in 1..=input.len().min(64) {
        let mut decoder = ChatStream::default();
        let mut frames = Vec::new();
        for fragment in input.as_bytes().chunks(width) {
            decoder.feed(fragment, |event| frames.push(event)).unwrap();
        }
        assert_eq!(frames.len(), 4);
        assert_eq!(decoder.diagnostics().terminal_kind, "");
        let completion = decoder.finish(|event| frames.push(event)).unwrap();
        assert_eq!(decoder.finish(|_| {}).unwrap_err(), StreamError::Closed);
        assert_eq!(decoder.diagnostics().terminal_kind, "finish_reason");
        assert_eq!(frames.len(), 5);
        assert_eq!(completion.disposition, Disposition::Tools);
        assert_eq!(completion.calls.len(), 2);
        let first = &completion.calls[0];
        assert_eq!(first.id, "call-1");
        assert_eq!(first.args["code"], "भाषा");
        assert_eq!(first.provider_replay["native"], 1);
        assert_eq!(completion.calls[1].tool, "ipython");
        assert_eq!(completion.calls[1].args["code"], "📝");
    }
}

#[test]
fn terminal_state_is_sticky_and_metadata_contains_no_prompt() {
    let mut decoder = ChatStream::new(64);
    let mut frames = Vec::new();
    let data = "data:garbled\ndata: []\rdata:{\"model\":\"private\"}\ndata: [DONE]\n";
    decoder
        .feed(data.as_bytes(), |event| frames.push(event))
        .unwrap();
    decoder
        .feed(b"data:{\"error\":true}\n", |_| panic!())
        .unwrap();
    assert!(decoder.done());
    assert_eq!(
        decoder.finish(|_| panic!()).unwrap().disposition,
        Disposition::Stop
    );
    assert_eq!(frames.len(), 1);
    let diagnostics = decoder.diagnostics();
    assert_eq!(diagnostics.data_lines, 4);
    assert_eq!(diagnostics.json_events, 1);
    assert_eq!(diagnostics.malformed_events, 2);
    assert!(!serde_json::to_string(diagnostics)
        .unwrap()
        .contains("private"));
}

#[test]
fn pending_and_complete_frame_limits_are_independent_of_chunk_width() {
    for data in [
        "data: ".to_owned() + &"📝".repeat(50) + "\n",
        "x".repeat(1024),
    ] {
        for width in [1, 31, 1024] {
            let mut stream = ChatStream::new(48);
            let result = data
                .as_bytes()
                .chunks(width)
                .try_for_each(|part| stream.feed(part, |_| {}));
            assert_eq!(result.unwrap_err(), StreamError::OversizedEvent);
            assert_eq!(
                stream.finish(|_| {}).unwrap_err(),
                StreamError::OversizedEvent
            );
        }
    }
}

#[test]
fn no_tool_release_without_clean_and_unambiguous_completion() {
    let call = fragment(0, "ipython", json!("{\"code\":\"1\"}"));
    assert_eq!(decode(&call).unwrap_err(), StreamError::IncompleteEof);
    for tail in [
        "data: {[}\ndata:[DONE]\n",
        "data:{\"choices\":[{\"delta\":true}]}\ndata:[DONE]\n",
        "data:{\"\\u0024serde_json::private::Number\":\"1\"}\ndata:[DONE]\n",
        "data:{\"choices\":[{\"delta\":{\"tool_calls\":\"invalid\"}}]}\ndata:[DONE]\n",
    ] {
        assert_eq!(
            decode(&format!("{call}{tail}")).unwrap_err(),
            StreamError::MalformedToolStream
        );
    }
    assert_eq!(
        decode(&format!("{}{call}", finish("stop"))).unwrap_err(),
        StreamError::MalformedToolStream
    );
    assert_eq!(
        decode(&format!(
            "{call}{}data:{{\"error\":{{\"code\":429}}}}\n",
            finish("stop")
        ))
        .unwrap_err(),
        StreamError::ProviderError
    );
    let mut invalid = call.clone().into_bytes();
    let pos = invalid.windows(7).position(|w| w == b"ipython").unwrap();
    invalid[pos] = 0xff;
    invalid.extend(call.as_bytes());
    invalid.extend(b"data:[DONE]\n");
    let mut decoder = ChatStream::default();
    decoder.feed(&invalid, |_| {}).unwrap();
    assert_eq!(
        decoder.finish(|_| {}).unwrap_err(),
        StreamError::MalformedToolStream
    );
}

#[test]
fn structured_snapshots_and_conflicting_or_invalid_arguments_are_classified() {
    for (args, suffix, code, rejected) in [
        (json!({"code":"a"}), "redundant suffix", "a", false),
        (json!({"code":"b"}), "{\"code\":\"b\"}", "b", false),
        (json!({"code":"b"}), "{\"code\":\"c\"}", "", true),
        (json!({}), "{\"code\":\"c\"}", "c", false),
        (json!("{\"code\":"), "", "", true),
        (json!("{\"code\":NaN}"), "", "", true),
        (json!([1, 2]), "", "", true),
    ] {
        let input =
            fragment(0, "ipython", args) + &fragment(0, "ipython", json!(suffix)) + "data:[DONE]";
        let completion = decode(&input).unwrap();
        let call = &completion.calls[0];
        assert_eq!(call.argument_error.is_some(), rejected);
        if rejected {
            assert!(call.args.is_empty());
        } else {
            assert_eq!(call.args["code"], code);
        }
    }
}

#[tokio::test]
async fn native_partial_and_truncated_calls_are_never_executable() {
    for (reason, expected, bound_calls) in [
        ("length:token budget", Disposition::TruncatedTools, 1),
        ("MAX-OUTPUT-TOKENS", Disposition::TruncatedTools, 1),
        ("cancelled", Disposition::Aborted, 0),
        ("failed", Disposition::Error, 0),
        ("content_filter", Disposition::Error, 0),
        ("tool_calls", Disposition::Tools, 1),
    ] {
        let input = fragment(0, "ipython", json!("{\"code\":")) + &finish(reason) + &finish("stop");
        let (tx, _rx) = mpsc::channel(4);
        let turn = read_chat_response(reply(input), Endpoint::Cloud, tx, pending())
            .await
            .unwrap();
        assert_eq!(turn.disposition, expected);
        assert_eq!(turn.executable_calls().count(), 0);
        assert_eq!(turn.tool_calls.len(), bound_calls);
    }
}

#[tokio::test]
async fn native_usage_and_reasoning_events_are_typed_and_separated() {
    let input = format!(
        "data:{}\ndata:{}\n{}{}data:{}\ndata:[DONE]\n",
        json!({"usage":{"prompt_tokens":125,"prompt_tokens_details":{"cached_tokens":55}},
            "choices":[{"delta":{"reasoning_content":"thought","thinking":"unused",
            "reasoning_details":[{"type":"reasoning.encrypted","data":"PRIVATE"},
                {"type":"reasoning.text","text":"duplicate"},
                {"type":"reasoning.summary","summary":"summary"}]}}]}),
        json!({"choices":[{"delta":{"content":"answer"}}]}),
        fragment(0, "ipython", json!({"category":"task","code":"x=42"})),
        finish("tool_calls"),
        json!({"usage":{"completion_tokens":20,"prompt_tokens":null,"total_tokens":145,
            "completion_tokens_details":{"reasoning_tokens":7}, "ignored":"PRIVATE"}})
    );
    let (tx, mut rx) = mpsc::channel(16);
    let turn = read_chat_response(reply(input), Endpoint::Cloud, tx, pending())
        .await
        .unwrap();
    assert_eq!(turn.thinking, "thought");
    assert_eq!(turn.text, "answer");
    assert_eq!(turn.executable_calls().next().unwrap().args["code"], "x=42");
    assert_eq!(turn.usage.input_tokens, Some(125));
    assert_eq!(turn.usage.cached_tokens, Some(55));
    assert_eq!(turn.usage.output_tokens, Some(20));
    assert_eq!(turn.usage.total_tokens, Some(145));
    assert_eq!(turn.usage.reasoning_tokens, Some(7));
    assert!(!serde_json::to_string(&turn).unwrap().contains("PRIVATE"));
    assert!(matches!(rx.recv().await, Some(ModelEvent::Usage(_))));
    assert_eq!(
        rx.recv().await,
        Some(ModelEvent::Reasoning("thought".into()))
    );
    assert_eq!(rx.recv().await, Some(ModelEvent::Summary("summary".into())));
    assert_eq!(rx.recv().await, Some(ModelEvent::Text("answer".into())));
    assert_eq!(rx.recv().await, Some(ModelEvent::ToolActivity(1)));
    assert_eq!(rx.recv().await, Some(ModelEvent::Usage(turn.usage)));
    assert_eq!(rx.recv().await, None);
}

#[tokio::test]
async fn local_and_cloud_streams_separate_visible_reasoning_from_answers() {
    for endpoint in [Endpoint::Local, Endpoint::Cloud] {
        for (deltas, expected) in [
            (
                vec![
                    json!({"content":"  <thi"}),
                    json!({"content":"nk>First "}),
                    json!({"content":"範囲</thi"}),
                    json!({"content":"nk>Answer"}),
                ],
                "First 範囲",
            ),
            (
                vec![
                    json!({"private":true, "reasoning_content":"skip"}),
                    json!({"reasoning_details":[
                        {"type":"reasoning.text","redacted":true,"text":"skip"},
                        {"type":"reasoning.summary","encrypted":true,"summary":"skip"},
                        {"type":"reasoning.text","text":"First "},
                    ]}),
                    json!({"reasoning_text":"範囲"}),
                    json!({"content":"Answer"}),
                ],
                "First 範囲",
            ),
        ] {
            let mut body = String::new();
            for delta in deltas {
                body.push_str(&format!("data: {}\n", json!({"choices":[{"delta":delta}]})));
            }
            body.push_str(&finish("stop"));
            body.push_str("data: [DONE]\n");
            let (tx, mut rx) = mpsc::channel(16);
            let turn = read_chat_response(reply(body), endpoint, tx, pending())
                .await
                .unwrap();
            assert_eq!(turn.text, "Answer");
            let mut reasoning = String::new();
            let mut answer = String::new();
            while let Some(event) = rx.recv().await {
                match event {
                    ModelEvent::Reasoning(text) => reasoning.push_str(&text),
                    ModelEvent::Text(text) => answer.push_str(&text),
                    _ => panic!("unexpected model event"),
                }
            }
            assert_eq!(answer, turn.text);
            assert_eq!(
                turn.assistant_message(),
                json!({"role":"assistant","content":"Answer"})
            );
            assert_eq!(reasoning, expected);
        }
    }
}

#[tokio::test]
async fn responses_done_fills_in_missing_text_without_repeating_deltas_or_summaries() {
    let frames = [
        json!({"type":"response.reasoning_text.delta","item_id":"rs","output_index":0,"sequence_number":1,"delta":"First"}),
        json!({"type":"response.reasoning_text.delta","item_id":"rs","output_index":0,"sequence_number":1,"delta":"First"}),
        json!({"type":"response.reasoning_text.done","item_id":"rs","output_index":0,"text":"First part"}),
        json!({"type":"response.reasoning_text.done","item_id":"rs","content_index":1,"text":" and second"}),
        json!({"type":"response.reasoning_text.done","item_id":"rs","private":true,"text":"omitted"}),
        json!({"type":"response.reasoning_summary_text.done","item_id":"rs","text":"Short"}),
        json!({"type":"response.output_text.done","output_index":1,"text":"Answer"}),
        json!({"type":"response.completed","response":{"status":"completed"}}),
    ];
    let body: String = frames
        .iter()
        .map(|frame| format!("data: {frame}\n\n"))
        .collect();
    let (tx, mut rx) = mpsc::channel(16);
    let turn = read_chat_response(reply(body), Endpoint::Responses, tx, pending())
        .await
        .unwrap();
    assert_eq!(turn.thinking, "First part and second");
    assert_eq!(turn.text, "Answer");
    for part in ["First", " part", " and second"] {
        assert_eq!(rx.recv().await, Some(ModelEvent::Reasoning(part.into())));
    }
    assert_eq!(rx.recv().await, Some(ModelEvent::Summary("Short".into())));
    assert_eq!(rx.recv().await, Some(ModelEvent::Text("Answer".into())));
    assert_eq!(rx.recv().await, None);
}

#[test]
fn only_interactive_gemini_requests_ask_for_supported_summaries() {
    let profile = ChatProfile::builtin("gemini", "gemini-3-flash-preview")
        .unwrap()
        .with_api_key("test-key")
        .unwrap();
    let messages = [json!({"role":"user","content":"hello"})];
    let replay = ResponsesReplay::default();
    let mut options = ChatOptions::default();
    let has_summary = |request: PreparedChatRequest| {
        request.payload["generationConfig"]["thinkingConfig"]["includeThoughts"] == true
    };
    assert!(!has_summary(
        profile
            .prepare_with_replay(&messages, &options, &replay)
            .unwrap()
    ));
    assert!(has_summary(
        profile
            .prepare_interactive(&messages, &options, &replay)
            .unwrap()
    ));
    options.reasoning_budget = Some(0);
    assert!(!has_summary(
        profile
            .prepare_interactive(&messages, &options, &replay)
            .unwrap()
    ));
}

#[tokio::test]
async fn cancellation_wins_at_dispatch_and_while_waiting_for_trailers() {
    let input = fragment(0, "ipython", json!({"code":"x=1"})) + &finish("tool_calls");
    let (tx, mut rx) = mpsc::channel(4);
    let result = read_chat_response(reply(input.clone()), Endpoint::Local, tx, async {}).await;
    assert_eq!(result.unwrap_err(), ResponseError::Cancelled);
    assert_eq!(rx.recv().await, None);

    let body = reqwest::Body::wrap_stream(
        stream::iter([Ok::<String, io::Error>(input)]).chain(stream::pending()),
    );
    let (cancelled, stop) = oneshot::channel::<()>();
    let (tx, mut rx) = mpsc::channel(1);
    let task = tokio::spawn(read_chat_response(
        reply(body),
        Endpoint::Local,
        tx,
        async { stop.await.unwrap() },
    ));
    assert_eq!(rx.recv().await, Some(ModelEvent::ToolActivity(1)));
    cancelled.send(()).unwrap();
    let result = tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.unwrap_err(), ResponseError::Cancelled);
    assert_eq!(rx.recv().await, None);
}

#[tokio::test]
async fn failed_stream_and_closed_consumer_are_not_success() {
    let input = fragment(0, "ipython", json!({"code":"x=1"})) + &finish("tool_calls");
    let body = reqwest::Body::wrap_stream(stream::iter([
        Ok(input.clone()),
        Err(io::Error::other("disconnect")),
    ]));
    let (tx, _rx) = mpsc::channel(4);
    let result = read_chat_response(reply(body), Endpoint::Cloud, tx, pending()).await;
    assert_eq!(result.unwrap_err(), ResponseError::Transport);
    let (tx, rx) = mpsc::channel(4);
    drop(rx);
    let result = read_chat_response(reply(input), Endpoint::Cloud, tx, pending()).await;
    assert_eq!(result.unwrap_err(), ResponseError::Cancelled);
}

#[test]
fn conflicting_identifiers_and_excessive_slot_counts_are_refused() {
    let original = fragment(0, "ipython", json!({"code":"x=1"}));
    let duplicate = fragment(1, "ipython", json!({"code":"x=2"})).replace("call-1", "call-0");
    let switched = fragment(0, "ipython", json!({"code":"x=3"})).replace("call-0", "other");
    for conflict in [duplicate, switched] {
        assert_eq!(
            decode(&format!("{original}{conflict}data:[DONE]")).unwrap_err(),
            StreamError::MalformedToolStream
        );
    }
    let many: String = (0..1025)
        .map(|index| fragment(index, "ipython", json!("{}")))
        .collect();
    assert_eq!(decode(&many).unwrap_err(), StreamError::OversizedEvent);
}

#[test]
fn only_well_formed_ipython_arguments_reach_the_execution_boundary() {
    for (name, args, accepted) in [
        ("read_file", json!({"code":"42"}), false),
        ("ipython", json!({"category":"build"}), true),
        ("ipython", json!({"code":"1+1"}), true),
        ("ipython", json!({"code":"\n","category":""}), false),
        ("ipython", json!({"code":"x","extra":"y"}), false),
        ("ipython", json!({"code":42}), false),
        ("ipython", json!({"code":"x".repeat(200_001)}), false),
    ] {
        let completed = decode(&(fragment(0, name, args) + "data:[DONE]")).unwrap();
        assert_eq!(completed.calls[0].valid_ipython(), accepted);
    }
}
