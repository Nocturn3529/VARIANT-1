use super::*;
use axum::{
    body::{Body, Bytes},
    extract::OriginalUri,
    http::{HeaderMap, Method},
    response::{IntoResponse, Response},
    Router,
};
use std::{
    convert::Infallible,
    net::SocketAddr,
    sync::{Arc, Mutex},
};
use tokio::{net::TcpListener, task::JoinHandle};

const TOKEN: &str = "synthetic-private-bearer";

fn listing(models: &Value) -> Vec<u8> {
    serde_json::to_vec(&json!({"opencode-go":{"models":models}})).unwrap()
}

#[test]
fn python_workspace_shapes_keep_exact_go_chat_rows_only() {
    let rows = parse(
        br#"{
        "opencode":{"models":{"pay-as-you-go":{}}},
        "opencode-go":{"name":"private workspace","models":{
            "deepseek-v4.1-flash":{"limit":{"context":100000,"output":8000},"key":"private"},
            "vector":{"type":"embedding"},
            "no-tools":{"capabilities":{"tools":{"supported":false}}},
            "audio":{"modalities":{"output":["text","audio"]}},
            "image":{"modalities":{"output":["image"]}},
            "unreadable":{"modalities":{"output":"text"}},
            "null-type":{"type":null},
            "disabled":{"capabilities":{"tools":{"supported":"false"}}},
            "invalid":[],
            "decimal":1.25,
            "overflow":18446744073709551616,
            "foreign":{"error":"private"},
            "future-model":{"type":"chat","modalities":{"output":["text"]},
                "capabilities":{"tools":{"supported":true},"reasoning":{
                    "supported":true,"effort":["max","high","bad","max",{"bad":true}],
                    "default":{"type":"effort","value":"high","credential":"private"},
                    "effort_field":"arbitrary.path"}}},
            "kimi-k3.1-pro":{"capabilities":{"reasoning":{"supported":false,"effort":["high"]}}},
            "Exact.ID_1":{"base_url":"https://untrusted.invalid","limit":{"context":-1}}
        }}
    }"#,
    )
    .unwrap();
    assert_eq!(
        rows,
        [
            json!({"id":"deepseek-v4.1-flash","context_length":100000}),
            json!({"id":"future-model","reasoning":{"supported":true,"effort":["high","max"],
            "default":{"type":"effort","value":"high"}}}),
            json!({"id":"kimi-k3.1-pro","reasoning":{"supported":false}}),
            json!({"id":"Exact.ID_1"}),
        ]
    );
    assert!(valid(&Value::Array(rows)));
}

#[test]
fn advertised_defaults_and_context_must_be_typed_and_bounded() {
    let rows = parse(&listing(&json!({
        "a":{"limit":{"context":2_147_483_647},"capabilities":{"reasoning":{
            "supported":true,"toggle":true,"default":{"type":"toggle","value":false}}}},
        "b":{"limit":{"context":"123"},"capabilities":{"reasoning":{
            "supported":true,"effort":["xhigh","low","minimal","none","medium","off","high","max"],
            "default":{"type":"effort","value":"off"}}}},
        "c":{"limit":{"context":2_147_483_648u64},"capabilities":{"reasoning":{
            "supported":true,"effort":["ultra"],"toggle":false,"default":{"type":"toggle","value":true}}}},
        "d":{"limit":{"context":false},"capabilities":{"reasoning":{"supported":"true"}}}
    }))).unwrap();
    assert_eq!(
        rows,
        [
            json!({"id":"a","context_length":2_147_483_647,"reasoning":{"supported":true,"toggle":true,
            "default":{"type":"toggle","value":false}}}),
            json!({"id":"b","reasoning":{"supported":true,"effort":EFFORTS}}),
            json!({"id":"c","reasoning":{"supported":true,"effort":[]}}),
            json!({"id":"d"}),
        ]
    );
    assert!(valid(&Value::Array(rows)));
}

#[test]
fn invalid_names_never_create_normalized_aliases_or_expand_workspace_authority() {
    for id in [
        "",
        " ",
        " go-model",
        "go-model ",
        "go-model\n",
        "go*",
        "go?",
        "go[1]",
        "models/go",
        "../go",
        "go%2Fbad",
        "go:free",
        "https://bad.invalid/go",
        "go model",
        "a\u{202e}b",
        "sk-syntheticlongprivatevalue",
        &"a".repeat(301),
    ] {
        assert!(parse(&listing(&json!({(id):{}}))).is_err());
        assert!(!valid(&json!([{"id":id}])));
    }
    let row = json!({"id":"x".repeat(300)});
    assert!(valid(&json!([row])));
    let mut map = serde_json::Map::new();
    for n in 0..MAX_MODELS {
        map.insert(format!("go-{n}"), json!({}));
    }
    let mut models = Value::Object(map);
    let mut rows = parse(&listing(&models)).unwrap();
    assert!(valid(&json!(rows)));
    models["extra"] = json!({});
    assert!(parse(&listing(&models)).is_err());
    rows.push(json!({"id":"extra"}));
    assert!(!valid(&Value::Array(rows)));
}

#[test]
fn untrusted_envelopes_and_duplicate_grants_cannot_replace_an_inventory() {
    for raw in [
        "[]",
        "{}",
        r#"{"opencode":{"models":{"x":{}}}}"#,
        r#"{"opencode-go":{"models":[]}}"#,
        r#"{"opencode-go":[{"x":{}},null]}"#,
        r#"{"opencode-go":{"models":{}}}"#,
        r#"{"opencode-go":{"models":{"x":{"type":"image"}}}}"#,
        r#"{"opencode-go":{"models":{"x":{}}},"error":"private-message"}"#,
        r#"{"opencode-go":{"models":{"x":{}},"error":{"message":"private-message"}}}"#,
        r#"{"opencode-go":{"models":{"x":{}}},"opencode-go":{"models":{"y":{}}}}"#,
        r#"{"opencode-go":{"models":{"x":{}},"models":{"y":{}}}}"#,
        r#"{"opencode-go":{"models":{"x":{},"\u0078":{"type":"embedding"}}}}"#,
        r#"{"opencode-go":{"models":{"x":{"capabilities":{"tools":{"supported":false,"supported":true}}}}}}"#,
        r#"{"opencode-go":{"models":{"x":{}}}} trailing"#,
    ] {
        let error = parse(raw.as_bytes()).unwrap_err();
        assert!(!format!("{error:#}").contains("private-message"));
    }
    let mut body = listing(&json!({"x":{}}));
    body.resize(MAX_BYTES + 1, b' ');
    assert!(parse(&body).is_err());
}

#[test]
fn only_bounded_console_models_are_persistable() {
    let rows = parse(br#"{"opencode-go":{"models":{"go-model":{}}}}"#).unwrap();
    assert_eq!(rows, [json!({"id":"go-model"})]);
    assert!(valid(&Value::Array(rows)));
    for snapshot in [
        json!({}),
        json!([]),
        json!([null]),
        json!([{}]),
        json!([{"id":"x"},{"id":"x"}]),
        json!([{"id":"x","wire":"other"}]),
        json!([{"id":"x","context_length":null}]),
        json!([{"id":"x","context_length":0}]),
        json!([{"id":"x","context_length":true}]),
        json!([{"id":"x","context_length":2_147_483_648u64}]),
        json!([{"id":"x","reasoning":{"supported":false,"toggle":true}}]),
        json!([{"id":"x","reasoning":{"supported":true,"effort_field":"injected"}}]),
        json!([{"id":"x","reasoning":{"supported":true,"effort":["high","low"]}}]),
        json!([{"id":"x","reasoning":{"supported":true,"effort":["low","low"]}}]),
        json!([{"id":"x","reasoning":{"supported":true,"effort":["low"],"default":{"type":"effort","value":"high"}}}]),
        json!([{"id":"x","reasoning":{"supported":true,"toggle":true,"default":{"type":"toggle","value":true,"extra":1}}}]),
    ] {
        assert!(!valid(&snapshot));
    }
}

struct Fixture {
    address: SocketAddr,
    requests: Arc<Mutex<Vec<bool>>>,
    task: JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Fixture {
    fn client(&self) -> Console {
        Console {
            local: Some(self.address),
        }
    }
}

async fn fixture(reply: fn() -> Response) -> Fixture {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let observed = requests.clone();
    let app =
        Router::new().fallback(
            move |method: Method,
                  OriginalUri(uri): OriginalUri,
                  headers: HeaderMap,
                  body: Bytes| async move {
                let valid = method == Method::GET
                    && uri.path() == "/console/api/v1/models"
                    && uri.query().is_none()
                    && headers
                        .get(header::AUTHORIZATION)
                        .and_then(|h| h.to_str().ok())
                        == Some("Bearer synthetic-private-bearer")
                    && headers
                        .get(header::USER_AGENT)
                        .and_then(|h| h.to_str().ok())
                        == Some("VARIANT-1")
                    && !headers.contains_key("x-org-id")
                    && !headers.contains_key(header::COOKIE)
                    && !headers.contains_key("x-api-key")
                    && body.is_empty();
                observed.lock().unwrap().push(valid);
                reply()
            },
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async { axum::serve(listener, app).await.unwrap() });
    Fixture {
        address,
        requests,
        task,
    }
}

#[tokio::test]
async fn workspace_get_uses_one_bearer_and_drops_private_metadata() {
    let server = fixture(|| {
        listing(&json!({
            "approved":{"name":TOKEN,"key":TOKEN,"limit":{"context":5000}}
        }))
        .into_response()
    })
    .await;
    for invalid in [
        "",
        "with whitespace",
        "bad\r\nX-Other: header",
        &"x".repeat(32769),
    ] {
        assert!(server.client().fetch(invalid).await.is_err());
    }
    let rows = server.client().fetch(TOKEN).await.unwrap();
    assert_eq!(rows, [json!({"id":"approved","context_length":5000})]);
    assert_eq!(server.requests.lock().unwrap().as_slice(), [true]);
    assert_eq!(WORKSPACE_LIST, "https://opencode.ai/console/api/v1/models");
}

#[tokio::test]
async fn redirects_errors_and_unbounded_replies_fail_privately_without_retry() {
    let cases: [fn() -> Response; 6] = [
        || {
            (
                StatusCode::FOUND,
                [(header::LOCATION, "/redirected")],
                TOKEN,
            )
                .into_response()
        },
        || (StatusCode::UNAUTHORIZED, TOKEN).into_response(),
        || (StatusCode::SERVICE_UNAVAILABLE, TOKEN).into_response(),
        || {
            listing(&json!({"approved":{}, "reflected-synthetic-private-bearer":{}}))
                .into_response()
        },
        || vec![b'x'; MAX_BYTES + 1].into_response(),
        || {
            let chunks = [vec![b' '; MAX_BYTES], listing(&json!({"model":{}}))];
            Body::from_stream(futures_util::stream::iter(
                chunks.into_iter().map(Ok::<_, Infallible>),
            ))
            .into_response()
        },
    ];
    for reply in cases {
        let server = fixture(reply).await;
        let error = server.client().fetch(TOKEN).await.unwrap_err();
        assert!(!format!("{error:#?}").contains(TOKEN));
        assert_eq!(server.requests.lock().unwrap().as_slice(), [true]);
    }
}
