use axum::{extract::State, http::HeaderMap, routing::post, Json, Router};
use serde_json::{json, Value};
use std::{future::pending, path::Path, process::Command, time::Duration};
use tokio::{net::TcpListener, sync::mpsc, time::timeout};
use variant1_host::{
    credentials::CredentialStore,
    models::{
        without_attachments, ChatOptions, ChatProfile, Endpoint, ModelAccess, ResponseError,
        ToolCall,
    },
};

const BASE: &str = "http://127.0.0.1:3120";
const USER: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
const FIRST: &str = "/9j/AA==";
const LATER: &str = "R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==";
const SECRET: &str = "synthetic-model-input-only";

fn profiles() -> [ChatProfile; 5] {
    let cfg =
        json!({"cloud":{"custom_endpoints":[{"id":"custom-a","model":"fixture","base_url":BASE}]}});
    [
        ChatProfile::custom(&cfg, "custom-a", "fixture").unwrap(),
        ChatProfile::local(BASE, "fixture", Some(0)).unwrap(),
        ChatProfile::anthropic(BASE, "claude-sonnet-4-6").unwrap(),
        ChatProfile::gemini(BASE, "gemini-3-flash-preview").unwrap(),
        ChatProfile::responses(BASE, "fixture").unwrap(),
    ]
}

fn tool(id: &str) -> ToolCall {
    ToolCall {
        id: id.into(),
        tool: "ipython".into(),
        args: Default::default(),
        argument_error: None,
        provider_replay: Default::default(),
    }
}

fn calls(ids: &[&str]) -> Value {
    let calls: Vec<_> = ids
        .iter()
        .map(|id| {
            json!({
                "id":id,"type":"function","function":{"name":"ipython","arguments":"{}"}
            })
        })
        .collect();
    json!({"role":"assistant","content":"","tool_calls":calls})
}

fn user() -> Value {
    json!({"role":"user","content":[
        {"type":"text","text":"नमस्ते\n\n[paper.txt]\nexcerpt"},
        {"type":"image_url","image_url":{"url":format!("data:image/jpeg;base64,{USER}"),"detail":"high"}}
    ]})
}

fn observation() -> Value {
    json!({"origin":"tool_result","tool_call_ids":["a"],"data_b64":FIRST,"media_type":"image/png"})
}

fn history() -> Vec<Value> {
    vec![user(),calls(&["a","b"]),
        tool("a").result_with_attachments("view",&[
            observation(),json!({"type":"text","text":"private note"})
        ]).unwrap(),
        tool("b").result_message("second"),
        calls(&["c"]),
        tool("c").result_with_attachments("updated",&[
            json!({"type":"image","source":{"type":"base64","data":LATER,"media_type":"image/png"}})
        ]).unwrap(),
    ]
}

fn options() -> ChatOptions {
    ChatOptions {
        ipython: true,
        ..Default::default()
    }
}

#[test]
fn related_results_stay_together_and_images_follow_each_completed_round() {
    let rows = history();
    assert_eq!(rows[2]["content"], "view");
    let output = "view\n\nprivate note";
    for profile in profiles() {
        let agent = profile.with_api_key(SECRET).unwrap();
        let request = agent.prepare(&rows, &options()).unwrap();
        let data = request.payload;
        let encoded = data.to_string();
        for content in [USER, FIRST, LATER, "excerpt", "private note"] {
            assert_eq!(encoded.matches(content).count(), 1);
        }
        assert!(!encoded.contains(SECRET));
        assert!(!request.url.contains(SECRET));
        assert!(!encoded.contains("attachments"));
        let messages = &data["messages"];
        match agent.endpoint() {
            Endpoint::Cloud | Endpoint::Local => {
                assert_eq!(
                    messages[2],
                    json!({"role":"tool","tool_call_id":"a","content":output})
                );
                assert_eq!(messages[3]["tool_call_id"], "b");
                assert_eq!(
                    messages[4],
                    json!({"role":"user","content":[{
                        "type":"image_url","image_url":{"url":format!("data:image/jpeg;base64,{FIRST}"),"detail":"high"}
                    }]})
                );
                assert_eq!(messages[6]["tool_call_id"], "c");
                assert_eq!(
                    messages[7]["content"][0]["image_url"]["url"],
                    format!("data:image/gif;base64,{LATER}")
                );
            }
            Endpoint::Anthropic => {
                let content = &messages[2]["content"];
                assert_eq!(
                    content[0],
                    json!({"type":"tool_result","tool_use_id":"a","content":output})
                );
                assert_eq!(content[1]["tool_use_id"], "b");
                assert_eq!(
                    content[2]["source"],
                    json!({"type":"base64","media_type":"image/jpeg","data":FIRST})
                );
                assert_eq!(messages[4]["content"][1]["source"]["data"], LATER);
            }
            Endpoint::Gemini => {
                let parts = &data["contents"][2]["parts"];
                assert_eq!(parts[0]["functionResponse"]["response"]["result"], output);
                assert_eq!(parts[1]["functionResponse"]["id"], "b");
                assert_eq!(
                    parts[2]["inline_data"],
                    json!({"mime_type":"image/jpeg","data":FIRST})
                );
                assert_eq!(
                    data["contents"][4]["parts"][1]["inline_data"]["data"],
                    LATER
                );
            }
            Endpoint::Responses => {
                let input = &data["input"];
                assert_eq!(
                    input[4],
                    json!({"type":"function_call_output","call_id":"a","output":output})
                );
                assert_eq!(input[5]["call_id"], "b");
                assert_eq!(input[6]["content"][0]["type"], "input_image");
                assert_eq!(
                    input[9]["content"][0]["image_url"],
                    format!("data:image/gif;base64,{LATER}")
                );
                assert_eq!(data["store"], false);
            }
        }
    }
}

#[test]
fn repeated_call_id_does_not_move_the_earlier_screenshot_to_a_later_round() {
    let rows = [
        calls(&["a"]),
        tool("a")
            .result_with_attachments("first", &[observation()])
            .unwrap(),
        calls(&["a"]),
        tool("a")
            .result_with_attachments("second", &[json!({"data_b64":LATER})])
            .unwrap(),
    ];
    let model = ChatProfile::responses(BASE, "fixture").unwrap();
    let payload = model.prepare(&rows, &options()).unwrap().payload;
    assert_eq!(payload["store"], false);
    let items = &payload["input"];
    assert_eq!(items[1]["call_id"], items[0]["call_id"]);
    assert_eq!(items[4]["call_id"], items[3]["call_id"]);
    assert_ne!(items[1]["call_id"], items[4]["call_id"]);
    assert_eq!(
        items[2]["content"][0]["image_url"],
        format!("data:image/jpeg;base64,{FIRST}")
    );
    assert_eq!(
        items[5]["content"][0]["image_url"],
        format!("data:image/gif;base64,{LATER}")
    );
    let saved = without_attachments(&rows);
    assert_eq!(saved[1]["tool_call_id"], "a");
    assert_eq!(saved[3]["tool_call_id"], "a");
    let payload = model.prepare(&saved, &options()).unwrap().payload;
    assert!(payload["store"].is_null());
}

#[test]
fn saved_copy_retains_exact_tool_ids_results_and_replay_without_transient_images() {
    let mut rows = history();
    rows[1]["tool_calls"][0]["provider_replay"] =
        json!({"gemini":{"id":"tool-a","thought_signature":"opaque"}});
    rows[3]["content"] = json!(format!(
        "é data: words, DATA:image/jpeg;base64,{FIRST} ✅ data:image/png;base64,{USER} end"
    ));
    let mut saved = without_attachments(&rows);
    assert_eq!(
        saved[0]["content"],
        json!([{"type":"text","text":"नमस्ते\n\n[paper.txt]\nexcerpt"}])
    );
    saved[0]["content"] = json!("नमस्ते");
    assert_eq!(saved[1], rows[1]);
    assert_eq!(saved[2], tool("a").result_message("view"));
    assert_eq!(
        saved[3],
        tool("b").result_message("é data: words, [attachment omitted] ✅ [attachment omitted] end")
    );
    assert_eq!(saved[5], tool("c").result_message("updated"));
    assert_eq!(saved, without_attachments(&saved));
    let encoded = serde_json::to_string(&saved).unwrap();
    for private in [USER, FIRST, LATER, "excerpt", "private note", "attachments"] {
        assert!(!encoded.contains(private));
    }
    assert!(rows[2].get("attachments").is_some());
    for profile in profiles() {
        assert!(profile.prepare(&saved, &options()).is_ok());
    }
}

#[test]
fn malformed_or_mislinked_sidecars_fail_before_the_provider_can_be_called() {
    let call = tool("a");
    assert_eq!(
        call.result_with_attachments("empty", &[]).unwrap(),
        call.result_message("empty")
    );
    for bad in [
        json!({"data_b64":FIRST,"origin":"current_user"}),
        json!({"data_b64":FIRST,"tool_call_ids":["a","b"]}),
        json!({"data_b64":FIRST,"tool_call_id":"b"}),
        json!({"type":false,"data_b64":FIRST}),
        json!({"data_b64":FIRST,"url":"https://example.invalid"}),
        json!({"type":"image_url","image_url":"http://127.0.0.1:1/image"}),
        json!({"type":"image","source":{"type":"url","data":FIRST}}),
        json!({"type":"text","text":"界".repeat(100_001)}),
        json!({"type":"image_url","image_url":{"url":"data:application/pdf;base64,JVBERg=="}}),
        json!({"data_b64":"Zml4dHVyZQ=="}),
        json!({"data_b64":format!("{FIRST}AAAA")}),
        json!({"data_b64":format!("iVBORw0KGgo{}xyz!","A".repeat(4085))}),
    ] {
        assert_eq!(
            call.result_with_attachments("output", &[bad]),
            Err(ResponseError::InvalidMessages)
        );
    }
    let valid = json!({"data_b64":format!("iVBORw0KGgo{}AQ==","A".repeat(4085))});
    assert!(call.result_with_attachments("output", &[valid]).is_ok());
    assert!(call
        .result_with_attachments("output", &vec![observation(); 9])
        .is_err());
    let model = profiles().into_iter().next().unwrap();
    let mut rows = history();
    rows[2]["attachments"] = json!([{"data_b64":FIRST,"tool_call_ids":["b"]}]);
    assert!(model.prepare(&rows, &options()).is_err());
    let mut rows = history();
    rows[2]["attachments"] = json!(vec![observation(); 8]);
    rows[3]["attachments"] = json!([{"data_b64":FIRST}]);
    assert!(model.prepare(&rows, &options()).is_err());
    let mut rows = history();
    rows.insert(3, user());
    assert!(model.prepare(&rows, &options()).is_err());
}

#[test]
#[ignore = "requires the backend Python interpreter"]
fn user_document_and_anchored_tool_image_match_the_python_graph_on_every_wire() {
    let backend = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../backend")
        .canonicalize()
        .unwrap();
    let python = std::env::var_os("VARIANT1_TEST_PYTHON")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            backend.join(if cfg!(windows) {
                ".venv/Scripts/python.exe"
            } else {
                ".venv/bin/python"
            })
        });
    let temp = tempfile::tempdir().unwrap();
    let mut rows = vec![user(), calls(&["a"]), tool("a").result_message("output")];
    let mut child = Command::new(python);
    child
        .env_clear()
        .current_dir(temp.path())
        .env("HOME", temp.path())
        .env("USERPROFILE", temp.path());
    for name in ["PATH", "WINDIR", "SYSTEMROOT"] {
        if let Some(value) = std::env::var_os(name) {
            child.env(name, value);
        }
    }
    let out = child
        .args([
            "-I",
            "-B",
            "-X",
            "utf8",
            "-c",
            r#"
import json, sys
sys.path.insert(0,sys.argv[1])
from model_runtime import message_graph as m
graph=m.build_message_graph(json.loads(sys.argv[2]),json.loads(sys.argv[3]))
print(json.dumps([m.render_openai_chat(graph),m.render_anthropic_messages(graph)[1],
                  m.render_gemini_generate_content(graph)[1],m.render_openai_responses(graph)[1]]))
"#,
        ])
        .arg(&backend)
        .arg(serde_json::to_string(&rows).unwrap())
        .arg(observation().to_string())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let expected: Value = serde_json::from_slice(&out.stdout).unwrap();
    rows[2] = tool("a")
        .result_with_attachments("output", &[observation()])
        .unwrap();
    for profile in profiles() {
        let actual = profile.prepare(&rows, &options()).unwrap().payload;
        let (key, i): (&str, usize) = match profile.endpoint() {
            Endpoint::Cloud | Endpoint::Local => ("messages", 0),
            Endpoint::Anthropic => ("messages", 1),
            Endpoint::Gemini => ("contents", 2),
            Endpoint::Responses => ("input", 3),
        };
        assert_eq!(actual[key], expected[i], "{:?}", profile.endpoint());
    }
}

async fn observed(
    State(tx): State<mpsc::Sender<Value>>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> impl axum::response::IntoResponse {
    assert_eq!(headers["authorization"], format!("Bearer {SECRET}"));
    tx.send(payload).await.unwrap();
    ([("content-type","text/event-stream")], "data: {\"choices\":[{\"delta\":{\"content\":\"confirmed\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")
}

#[tokio::test]
async fn encrypted_fixture_binds_each_round_and_replay_drops_transient_content() {
    let temp = tempfile::tempdir().unwrap();
    let key = temp.path().join("synthetic.key");
    #[cfg(unix)]
    {
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&key)
            .unwrap();
        writeln!(file, "{}", fernet::Fernet::generate_key()).unwrap();
    }
    #[cfg(windows)]
    std::fs::write(&key, b"synthetic fixture").unwrap();
    let key = key.canonicalize().unwrap();
    let secret = CredentialStore::open(&key).unwrap().seal(SECRET).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (tx, mut rx) = mpsc::channel(8);
    let app = Router::new()
        .route("/v1/chat/completions", post(observed))
        .with_state(tx);
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let cfg = json!({"mode":"cloud","cloud":{
        "provider":"opencode-go","model":"glm-5.4",
        "provider_options":{"opencode-go":{"models":["glm-5.4"],"base_url":base}},
        "credential_pools":{"opencode-go":[{"id":"one","base_url":base,"secret":secret.encoded()}]}
    },"action_surface":{"support_matrix":[{"profile":"trusted-local.v1","provider":"opencode-go","status":"developer"}]}});
    let access = ModelAccess::open(&cfg, &key).unwrap();
    let catalog = access.catalog(&cfg).unwrap();
    let selected = &catalog.default;
    let client = access.client().unwrap();
    let rows = history();
    let mut restored = without_attachments(&rows);
    restored[0]["content"] = json!("नमस्ते");
    for (history, expected) in [
        (&rows[..1], [true, false, false]),
        (&rows[..4], [true, true, false]),
        (&rows[..], [true, true, true]),
        (&restored[..], [false, false, false]),
    ] {
        let profile = access
            .authenticate(
                &cfg,
                selected,
                catalog.profile_for(selected).unwrap(),
                "isolated",
            )
            .unwrap();
        assert!(profile.is_loopback());
        let request = profile.prepare(history, &options()).unwrap();
        let (tx, _rx) = mpsc::channel(16);
        let turn = timeout(
            Duration::from_secs(3),
            client.stream(request, tx, pending()),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(turn.text, "confirmed");
        let payload = rx.try_recv().unwrap().to_string();
        assert!(!payload.contains(SECRET));
        assert!(!payload.contains(secret.encoded()));
        for (media, present) in [USER, FIRST, LATER].into_iter().zip(expected) {
            assert_eq!(payload.matches(media).count(), usize::from(present));
        }
        assert_eq!(payload.contains("excerpt"), expected[0]);
        assert_eq!(payload.contains("private note"), expected[1]);
        assert!(rx.try_recv().is_err());
    }
    server.abort();
}
