use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Notify;
use tokio::time::timeout;
use variant1_kernel_supervisor::bridge::{Bridge, HANDSHAKE, SCHEMA};
use variant1_runtime::bridge::{BridgeConfig, BridgeServer, Cancellation, InvokeHandler};

const SECRET: &[u8] = b"bridge-test-key";
const NONCE: &str = "generation-three";
const LIMIT: usize = 1024;
const WAIT: Duration = Duration::from_secs(5);

fn codec() -> Bridge<'static> {
    Bridge::new(SECRET, NONCE, 3, LIMIT).unwrap()
}

fn request(op: &str, id: &str) -> Value {
    json!({
        "schema": SCHEMA, "nonce": NONCE, "generation": 3,
        "request_id": id, "op": op,
        "execution_id": "cell", "outer_tool_call_id": "outer",
    })
}

fn cancel(target: &str) -> Value {
    let mut body = request("cancel", "cancel");
    body["target_request_id"] = target.into();
    body
}

async fn connect(server: &BridgeServer, bytes: &[u8]) -> TcpStream {
    let mut stream = TcpStream::connect(server.endpoint()).await.unwrap();
    stream.write_all(bytes).await.unwrap();
    stream
}

async fn start_call(server: &BridgeServer, body: &Value) -> TcpStream {
    connect(server, &codec().encode(body.clone()).unwrap()).await
}

async fn read(stream: &mut TcpStream, id: &str) -> Value {
    let bytes = timeout(WAIT, async {
        let size = stream.read_u32().await.unwrap() as usize;
        assert!((1..=LIMIT).contains(&size));
        let mut bytes = vec![0; size];
        stream.read_exact(&mut bytes).await.unwrap();
        bytes
    })
    .await
    .expect("bridge read timed out");
    let value = codec().authenticate(&bytes).unwrap();
    assert_eq!(value["request_id"], id);
    assert_eq!(value["generation"], 3);
    value
}

async fn finish(stream: &mut TcpStream, id: &str) -> Value {
    timeout(WAIT, async {
        loop {
            let frame = read(stream, id).await;
            if frame["in_flight"] != true {
                return frame;
            }
        }
    })
    .await
    .expect("bridge sent progress without settling")
}

async fn exchange(server: &BridgeServer, body: Value) -> Value {
    let mut stream = start_call(server, &body).await;
    finish(&mut stream, body["request_id"].as_str().unwrap()).await
}

fn config() -> BridgeConfig {
    let mut config = BridgeConfig::new(SECRET.to_vec(), NONCE.to_owned(), 3);
    config.max_frame_bytes = LIMIT;
    config.max_in_flight = 1;
    config.cancellation_capacity = 1;
    config.wait_heartbeat = Duration::from_millis(15);
    config
}

async fn handshake(server: &BridgeServer) {
    let mut hello = request("handshake", "hello");
    hello["handshake"] = HANDSHAKE.into();
    let response = exchange(server, hello).await;
    assert_eq!(response["handshake"], HANDSHAKE);
    assert_eq!(response["ok"], true);
    assert!(server.handshaken());
}

async fn ready(handler: impl InvokeHandler + 'static) -> BridgeServer {
    let server = BridgeServer::start(config(), Arc::new(handler))
        .await
        .unwrap();
    handshake(&server).await;
    server.register_execution("cell", "outer").await.unwrap();
    server
}

fn counting(calls: &Arc<AtomicUsize>) -> impl InvokeHandler {
    let calls = Arc::clone(calls);
    move |request: Value, _: Cancellation| {
        calls.fetch_add(1, Ordering::SeqCst);
        async move { Ok(json!({"ok": true, "result": request["args"]})) }
    }
}

#[tokio::test]
async fn only_authenticated_handshake_and_current_execution_reach_the_handler() {
    let calls = Arc::new(AtomicUsize::new(0));
    let server = BridgeServer::start(config(), Arc::new(counting(&calls)))
        .await
        .unwrap();
    assert!(server.endpoint().ip().is_loopback());
    assert_ne!(server.endpoint().port(), 0);
    server.register_execution("cell", "outer").await.unwrap();
    let invoke = request("invoke", "same");
    let mut hello = request("handshake", "hello");
    hello["handshake"] = HANDSHAKE.into();
    let bad_mac = Bridge::new(b"wrong", NONCE, 3, LIMIT)
        .unwrap()
        .encode(hello)
        .unwrap();
    for bytes in [bad_mac, (LIMIT as u32 + 1).to_be_bytes().to_vec()] {
        let mut stream = connect(&server, &bytes).await;
        assert_eq!(
            read(&mut stream, "").await["error"]["code"],
            "bridge_protocol_error"
        );
    }
    assert!(!server.handshaken());
    assert_eq!(
        exchange(&server, invoke.clone()).await["error"]["code"],
        "bridge_protocol_error"
    );
    handshake(&server).await;
    let mut stale = invoke.clone();
    stale["generation"] = 2.into();
    let frame = Bridge::new(SECRET, NONCE, 2, LIMIT)
        .unwrap()
        .encode(stale)
        .unwrap();
    let mut stream = connect(&server, &frame).await;
    assert_eq!(
        read(&mut stream, "same").await["error"]["code"],
        "bridge_protocol_error"
    );
    let mut wrong = invoke.clone();
    wrong["outer_tool_call_id"] = "wrong".into();
    assert_eq!(
        exchange(&server, wrong).await["error"]["code"],
        "outer_call_mismatch"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(exchange(&server, invoke.clone()).await["ok"], true);
    server.forget_execution("cell").await;
    assert_eq!(
        exchange(&server, invoke).await["error"]["code"],
        "stale_execution_admission"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.close().await.unwrap();
}

#[tokio::test]
async fn pre_admission_cancels_are_bounded_and_owned_by_the_execution() {
    let calls = Arc::new(AtomicUsize::new(0));
    let server = ready(counting(&calls)).await;
    server.register_execution("other", "outer").await.unwrap();
    for _ in 0..2 {
        let ack = exchange(&server, cancel("held")).await;
        assert_eq!(ack["active"], false);
        assert_eq!(ack["ok"], true);
    }
    assert_eq!(
        exchange(&server, cancel("overflow")).await["error"]["code"],
        "cancel_capacity_exhausted"
    );
    for mut body in [cancel("held"), request("invoke", "held")] {
        body["execution_id"] = "other".into();
        assert_eq!(
            exchange(&server, body).await["error"]["code"],
            "cancel_origin_mismatch"
        );
    }
    assert_eq!(
        exchange(&server, request("invoke", "held")).await["error"]["code"],
        "cancelled"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(exchange(&server, cancel("later")).await["ok"], true);
    server.forget_execution("cell").await;
    let mut later = request("invoke", "later");
    later["execution_id"] = "other".into();
    assert_eq!(exchange(&server, later).await["ok"], true);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn saturated_invocations_still_allow_authenticated_progress_and_controls() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    let server = ready(move |_: Value, cancellation: Cancellation| {
        counter.fetch_add(1, Ordering::SeqCst);
        async move {
            cancellation.set_waiting_for_user(true);
            cancellation.cancelled().await;
            Ok(json!({"ok": false, "error": {"code": "interrupted"}}))
        }
    })
    .await;
    let active = request("invoke", "active");
    let mut running = start_call(&server, &active).await;
    let progress = read(&mut running, "active").await;
    assert_eq!(progress["in_flight"], true);
    assert_eq!(progress["waiting_for_user"], true);
    let mut queued = start_call(&server, &request("invoke", "queued")).await;
    assert_eq!(read(&mut queued, "queued").await["waiting_for_user"], false);
    assert_eq!(
        exchange(&server, request("invoke", "third")).await["error"]["code"],
        "bridge_capacity_exhausted"
    );
    assert_eq!(
        exchange(&server, active.clone()).await["error"]["code"],
        "duplicate_request_in_flight"
    );
    let mut conflict = active;
    conflict["args"] = json!({"changed": true});
    assert_eq!(
        exchange(&server, conflict).await["error"]["code"],
        "duplicate_request_conflict"
    );
    let mut wrong = cancel("active");
    wrong["outer_tool_call_id"] = "other".into();
    assert_eq!(
        exchange(&server, wrong).await["error"]["code"],
        "cancel_origin_mismatch"
    );
    assert_eq!(exchange(&server, cancel("queued")).await["active"], true);
    assert_eq!(
        finish(&mut queued, "queued").await["error"]["code"],
        "cancelled"
    );
    assert_eq!(exchange(&server, cancel("active")).await["active"], true);
    assert_eq!(
        finish(&mut running, "active").await["error"]["code"],
        "interrupted"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.close().await.unwrap();
}

#[tokio::test]
async fn large_requests_and_invalid_handler_replies_preserve_the_session() {
    let mut config = config();
    config.max_frame_bytes = 128 * 1024;
    let handler = |request: Value, _: Cancellation| async move {
        match request["request_id"].as_str() {
            Some("large") => {
                assert_eq!(request["args"]["text"], "東京".repeat(15_000));
                anyhow::bail!("handler failed")
            }
            Some("spoof") => Ok(json!({"ok": true, "in_flight": true})),
            _ => Ok(json!({"ok": true})),
        }
    };
    let encoder = Bridge::new(SECRET, NONCE, 3, config.max_frame_bytes).unwrap();
    let server = BridgeServer::start(config, Arc::new(handler))
        .await
        .unwrap();
    handshake(&server).await;
    server.register_execution("cell", "outer").await.unwrap();
    let mut body = request("invoke", "large");
    body["args"] = json!({"text": "東京".repeat(15_000)});
    let mut stream = connect(&server, &encoder.encode(body).unwrap()).await;
    let failure = finish(&mut stream, "large").await;
    assert_eq!(failure["error"]["code"], "bridge_host_error");
    assert_eq!(failure["error"]["message"], "handler failed");
    let spoof = exchange(&server, request("invoke", "spoof")).await;
    assert_eq!(spoof["error"]["code"], "bridge_host_error");
    assert_eq!(
        exchange(&server, request("invoke", "next")).await["ok"],
        true
    );
    server.close().await.unwrap();
}

#[tokio::test]
async fn retirement_fences_late_requests_until_the_handler_has_settled() {
    let release = Arc::new(Notify::new());
    let barrier = Arc::clone(&release);
    let server = ready(move |_: Value, token: Cancellation| {
        let barrier = Arc::clone(&barrier);
        async move {
            token.cancelled().await;
            barrier.notified().await;
            Ok(json!({"ok": false, "error": {"code": "cancelled"}}))
        }
    })
    .await;
    let mut stream = start_call(&server, &request("invoke", "running")).await;
    assert_eq!(read(&mut stream, "running").await["in_flight"], true);
    assert!(
        !server
            .cancel_execution("cell", Duration::from_millis(15))
            .await
    );
    assert!(server.register_execution("cell", "new").await.is_err());
    assert_eq!(
        exchange(&server, request("invoke", "late")).await["error"]["code"],
        "stale_execution_admission"
    );
    release.notify_one();
    assert!(server.cancel_execution("cell", WAIT).await);
    assert_eq!(
        finish(&mut stream, "running").await["error"]["code"],
        "cancelled"
    );
    server.close().await.unwrap();
}

#[tokio::test]
async fn multipart_batch_is_signed_correlated_and_never_replayed_on_disconnect() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    let server = ready(move |body: Value, _: Cancellation| {
        counter.fetch_add(1, Ordering::SeqCst);
        async move {
            assert_eq!(body["op"], "invoke_many");
            Ok(json!({
                "ok": true, "generation": 90, "request_id": "ignored",
                "results": ["東京🌗".repeat(8192), {"$variant1_bytes": "AP8="}],
                "receipt": {"status": "ok"}
            }))
        }
    })
    .await;
    let mut stream = start_call(&server, &request("invoke_many", "batch")).await;
    let header = finish(&mut stream, "batch").await;
    let bounds = &header["response_stream"];
    let count = bounds["parts"].as_u64().unwrap();
    assert!(count > 1);
    let mut bytes = Vec::new();
    for index in 0..count {
        let part = read(&mut stream, "batch").await;
        assert_eq!(part["response_part"], index);
        bytes.extend(STANDARD.decode(part["data"].as_str().unwrap()).unwrap());
    }
    assert_eq!(bounds["bytes"], bytes.len());
    assert_eq!(bounds["sha256"], format!("{:x}", Sha256::digest(&bytes)));
    let decoded = Bridge::new(SECRET, NONCE, 3, bytes.len())
        .unwrap()
        .decode(&bytes, Some("batch"))
        .unwrap();
    assert_eq!(decoded["results"][0], "東京🌗".repeat(8192));
    assert_eq!(decoded["results"][1]["$variant1_bytes"], "AP8=");
    assert_eq!(decoded["receipt"]["status"], "ok");
    let mut abandoned = start_call(&server, &request("invoke_many", "abandoned")).await;
    assert!(finish(&mut abandoned, "abandoned").await["response_stream"].is_object());
    drop(abandoned);
    assert!(server.cancel_execution("cell", WAIT).await);
    server.close().await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disconnect_and_shutdown_cancel_clients_and_release_the_listener() {
    let cancelled = Arc::new(Notify::new());
    let signal = Arc::clone(&cancelled);
    let server = ready(move |_: Value, token: Cancellation| {
        let signal = Arc::clone(&signal);
        async move {
            token.cancelled().await;
            signal.notify_one();
            Ok(json!({"ok": false}))
        }
    })
    .await;
    let mut first = start_call(&server, &request("invoke", "first")).await;
    assert_eq!(read(&mut first, "first").await["in_flight"], true);
    drop(first);
    timeout(WAIT, cancelled.notified()).await.unwrap();
    let mut second = start_call(&server, &request("invoke", "second")).await;
    assert_eq!(read(&mut second, "second").await["in_flight"], true);
    let mut incomplete = connect(&server, &[0, 0]).await;
    timeout(WAIT, async {
        let (a, b) = tokio::join!(server.close(), server.close());
        a.unwrap();
        b.unwrap();
        cancelled.notified().await;
        assert!(incomplete.read_u8().await.is_err());
        assert!(TcpStream::connect(server.endpoint()).await.is_err());
        assert!(server.register_execution("late", "outer").await.is_err());
    })
    .await
    .unwrap();
}
