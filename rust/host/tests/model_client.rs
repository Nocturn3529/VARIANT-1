use axum::{extract::State, http::HeaderMap, response::Redirect, routing::post, Json, Router};
use serde_json::{json, Value};
use std::future::pending;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio::time::timeout;
use variant1_host::models::{
    ChatClient, ChatOptions, ChatProfile, Disposition, ModelEvent, ResponseError,
};

fn config(base: &str) -> Value {
    json!({"cloud":{
        "provider":"custom-restart-test",
        "model":"restart-default",
        "custom_endpoints":[{
            "id":"custom-restart-test", "name":"Restart test", "base_url":base,
            "model":"restart-default", "models":["restart-amber","restart-indigo"],
            "discover_models":false
        }]
    }})
}

fn agent() -> ChatOptions {
    ChatOptions {
        ipython: true,
        max_tokens: 1024,
        ..Default::default()
    }
}

#[test]
fn custom_and_local_request_defaults_match_chat_completions_policy() {
    let source = config("http://127.0.0.1:80/base/v1/");
    let profile = ChatProfile::custom(&source, "custom-restart-test", "restart-indigo").unwrap();
    assert!(profile.is_loopback());
    assert_eq!(profile.url(), "http://127.0.0.1/base/v1/chat/completions");
    assert_eq!(profile.model(), "restart-indigo");
    assert!(ChatProfile::custom(&source, "custom-restart-test", "missing-model").is_err());
    assert!(ChatProfile::custom(&source, "missing-provider", "restart-indigo").is_err());
    let rows = vec![
        json!({"role":"developer","content":"system"}),
        json!({"role":"user","content":"hello"}),
    ];
    let request = profile.prepare(&rows, &agent()).unwrap();
    assert_eq!(
        request.payload,
        json!({
            "messages":[{"role":"system","content":"system"},{"role":"user","content":"hello"}],
            "model":"restart-indigo","max_tokens":1024,"temperature":0.7,"top_p":0.95,
            "stream":true, "stream_options":{"include_usage":true},
            "tools":[serde_json::from_str::<Value>(include_str!("../src/models/ipython.json")).unwrap()],
            "tool_choice":"auto"
        })
    );
    assert!(!request.headers.contains_key("authorization"));
    let llama = ChatProfile::local("http://[::1]:1234", "", Some(1024)).unwrap();
    assert!(llama.is_loopback());
    let local = llama
        .prepare(
            &rows,
            &ChatOptions {
                json_mode: true,
                reasoning_budget: Some(0),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(local.url, "http://[::1]:1234/v1/chat/completions");
    assert!(local.payload.get("model").is_none());
    assert_eq!(local.payload["reasoning_budget"], 0);
    assert_eq!(
        local.payload["chat_template_kwargs"]["enable_thinking"],
        false
    );
    assert_eq!(local.payload["response_format"]["type"], "json_object");
    let external = ChatProfile::local("http://127.0.0.1:8080", "api-model", None)
        .unwrap()
        .prepare(&rows, &agent())
        .unwrap();
    assert_eq!(external.payload["model"], "api-model");
    assert!(external.payload.get("reasoning_budget").is_none());
}

#[test]
fn history_checks_links_before_io_and_drops_private_metadata() {
    let profile = ChatProfile::local("http://127.0.0.1:4301", "example", None).unwrap();
    let user = json!({"role":"user","content":[
        {"type":"text","text":"hello"},
        {"type":"image_url","image_url":{"url":"data:image/png;base64,/9j/AA=="}}
    ]});
    let assistant = json!({"role":"assistant","content":null,"tool_calls":[{
        "id":"id space","function":{"name":"ipython","arguments":"{\"code\":\"print(42)\"}"},
        "provider_replay":{"private":"PRIVATE"}
    }],"reasoning_content":"PRIVATE"});
    let tool = json!({"role":"tool","tool_call_id":"id space", "content":"42", "is_error":false});
    assert!(profile
        .prepare(std::slice::from_ref(&assistant), &agent())
        .is_err());
    assert!(profile
        .prepare(std::slice::from_ref(&tool), &agent())
        .is_err());
    assert!(profile
        .prepare(
            &[assistant.clone(), assistant.clone(), tool.clone()],
            &agent()
        )
        .is_err());
    let request = profile
        .prepare(
            &[user, assistant.clone(), tool.clone(), assistant, tool],
            &agent(),
        )
        .unwrap();
    let messages = &request.payload["messages"];
    assert_eq!(
        messages[0]["content"][1]["image_url"]["url"],
        "data:image/jpeg;base64,/9j/AA=="
    );
    assert_eq!(messages[1]["tool_calls"][0]["id"], "id_space");
    assert_eq!(messages[2]["tool_call_id"], "id_space");
    assert_eq!(messages[3]["tool_calls"][0]["id"], "id_space__1");
    assert_eq!(messages[4]["tool_call_id"], "id_space__1");
    assert!(!messages.to_string().contains("PRIVATE"));
}

#[tokio::test]
async fn loopback_safeguard_checks_actual_request_and_never_follows_redirects() {
    let client = ChatClient::loopback().unwrap();
    let rows = [json!({"role":"user","content":"hello"})];
    for bad in [
        "file:///tmp/topic",
        "https://user:secret@localhost/",
        "https://example.invalid/v1?secret",
    ] {
        assert!(ChatProfile::local(bad, "model", None).is_err());
    }
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (sent, mut captured) = mpsc::channel::<String>(8);
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(
                |State(sent): State<mpsc::Sender<String>>, headers: HeaderMap| async move {
                    sent.send(headers["authorization"].to_str().unwrap().to_owned())
                        .await
                        .unwrap();
                    Redirect::temporary("/v1/chat/completions")
                },
            ),
        )
        .with_state(sent);
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let profile = ChatProfile::local(&base, "fixture", None)
        .unwrap()
        .with_bearer("placeholder")
        .unwrap();
    let (events, _rx) = mpsc::channel(8);
    let mut request = profile.prepare(&rows, &agent()).unwrap();
    assert!(request.headers["authorization"].is_sensitive());
    request.url = "https://example.invalid/v1/chat/completions".to_owned();
    let result = client.stream(request, events.clone(), pending()).await;
    assert_eq!(result.unwrap_err(), ResponseError::Configuration);
    let result = client
        .stream(
            profile.prepare(&rows, &agent()).unwrap(),
            events.clone(),
            async {},
        )
        .await;
    assert_eq!(result.unwrap_err(), ResponseError::Cancelled);
    let result = client
        .stream(profile.prepare(&rows, &agent()).unwrap(), events, pending())
        .await;
    assert_eq!(result.unwrap_err(), ResponseError::Status(307));
    assert_eq!(captured.try_recv().unwrap(), "Bearer placeholder");
    assert!(captured.try_recv().is_err());
    server.abort();
}

#[tokio::test]
async fn actual_http_client_accepts_a_call_and_returns_one_bound_result() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let source = config(&format!("http://{}", listener.local_addr().unwrap()));
    let profile = ChatProfile::custom(&source, "custom-restart-test", "restart-amber").unwrap();
    let (sent, mut captured) = mpsc::channel::<Value>(8);
    let app = Router::new().route("/v1/chat/completions",post(
        |State(sent):State<mpsc::Sender<Value>>,Json(payload):Json<Value>| async move {
            let after = payload["messages"].as_array().unwrap().iter().any(|item| item["role"]=="tool");
            sent.send(payload).await.unwrap();
            let (delta,reason) = if after {
                (json!({"content":"confirmed"}),"stop")
            } else {
                (json!({"tool_calls":[{"index":0,"id":"call_once","function":{
                    "name":"ipython","arguments":"{\"category\":\"explore\",\"code\":\"print(42)\"}"
                }}]}),"tool_calls")
            };
            format!("data:{}\n\ndata:[DONE]\n\n",json!({"choices":[{"delta":delta,"finish_reason":reason}]}))
        })).with_state(sent);
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = ChatClient::loopback().unwrap();
    let mut rows = vec![json!({"role":"user","content":"compute"})];
    let (tx, mut rx) = mpsc::channel(8);
    let turn = client
        .stream(
            profile.prepare(&rows, &agent()).unwrap(),
            tx.clone(),
            pending(),
        )
        .await
        .unwrap();
    assert_eq!(turn.disposition, Disposition::Tools);
    assert_eq!(rx.try_recv().unwrap(), ModelEvent::ToolActivity(1));
    let call = turn.executable_calls().next().unwrap();
    assert_eq!(call.id, "call_once");
    rows.push(turn.assistant_message());
    rows.push(call.result_message("42"));
    let reply = client
        .stream(
            profile.prepare(&rows, &agent()).unwrap(),
            tx.clone(),
            pending(),
        )
        .await
        .unwrap();
    assert_eq!(reply.text, "confirmed");
    assert_eq!(reply.disposition, Disposition::Stop);
    assert_eq!(rx.try_recv().unwrap(), ModelEvent::Text("confirmed".into()));
    let first = captured.try_recv().unwrap();
    assert_eq!(first["model"], "restart-amber");
    assert_eq!(first["tools"][0]["function"]["name"], "ipython");
    let second = captured.try_recv().unwrap();
    assert_eq!(
        second["messages"][2],
        json!({"role":"tool","tool_call_id":"call_once","content":"42"})
    );
    assert!(captured.try_recv().is_err());
    let no_tools = profile
        .prepare(&rows[..1], &ChatOptions::default())
        .unwrap();
    let result = client.stream(no_tools, tx, pending()).await;
    assert_eq!(result.unwrap_err(), ResponseError::UnsolicitedTools);
    server.abort();
}

#[tokio::test]
#[ignore = "uses the desktop Node fixture"]
async fn desktop_fixture_with_pinned_model_and_one_native_tool_roundtrip() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let profile = tempfile::tempdir().unwrap();
    let node = root.join(if cfg!(windows) {
        "runtimes/node/node.exe"
    } else {
        "runtimes/node/bin/node"
    });
    let mut child = Command::new(if node.is_file() {node} else {"node".into()})
        .current_dir(&root)
        .arg("-e").arg(r#"
        const {startChatFixture} = require('./scripts/tests/packaged-chat-fixture');
        let count=0;
        startChatFixture(process.argv[1], {completionFor(body) {
          if(body.model!=='restart-indigo'||body.tools[0].function.name!=='ipython') throw Error('fixture');
          if(++count===1) return {content:null,tool_calls:[{id:'call_42',type:'function',
            function:{name:'ipython',arguments:JSON.stringify({category:'explore',code:'print(42)'})}}]};
          const row=body.messages.at(-1);
          if(count!==2||row.tool_call_id!=='call_42'||row.content!=='42') throw Error('receipt');
          return {content:'confirmed'};
        }}).then(async server => {
          console.log('ready');
          for await (const _ of process.stdin) {}
          await server.close();
          process.exitCode=count===2?0:1;
        });
        "#).arg(profile.path())
        .kill_on_drop(true).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let ready = timeout(Duration::from_secs(10), lines.next_line())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ready.as_deref(), Some("ready"));
    let cfg: Value = serde_json::from_slice(
        &std::fs::read(profile.path().join("config/llm_config.json")).unwrap(),
    )
    .unwrap();
    let route = ChatProfile::custom(&cfg, "custom-restart-test", "restart-indigo").unwrap();
    assert!(route.is_loopback());
    let (tx, _rx) = mpsc::channel(16);
    let client = ChatClient::loopback().unwrap();
    let mut rows = vec![json!({"role":"user","content":"Run task"})];
    let turn = client
        .stream(
            route.prepare(&rows, &agent()).unwrap(),
            tx.clone(),
            pending(),
        )
        .await
        .unwrap();
    let call = turn.executable_calls().next().unwrap();
    assert_eq!(call.args["code"], "print(42)");
    rows.push(turn.assistant_message());
    rows.push(call.result_message("42"));
    let final_turn = client
        .stream(route.prepare(&rows, &agent()).unwrap(), tx, pending())
        .await
        .unwrap();
    assert_eq!(final_turn.text, "confirmed");
    drop(child.stdin.take());
    assert!(timeout(Duration::from_secs(5), child.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
}
