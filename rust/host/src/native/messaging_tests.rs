use super::*;
use axum::{routing::post, Json};
use serde_json::Value;
use std::fs;
use tokio::net::TcpListener;

#[test]
fn plugins_require_a_bounded_list_of_grants() {
    let grant = json!({"adapter":"demo","package_id":"local.demo","package_digest":"a".repeat(64),"contribution_id":"chat"});
    let allowed = json!([grant]);
    assert_eq!(
        plugin_grants(OsStr::new(&allowed.to_string())).unwrap(),
        allowed
    );
    for value in [
        Value::Null,
        grant.clone(),
        json!([]),
        json!(["demo"]),
        json!([null]),
        json!(vec![grant; 17]),
        json!([{"untrusted":"x".repeat(65536)}]),
    ] {
        assert!(plugin_grants(OsStr::new(&value.to_string())).is_err());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the local CPython layout"]
async fn isolated_text_tickets_refuse_tools_and_recover_without_replay() -> Result<()> {
    for key in [
        "VARIANT1_RUST_MESSAGING",
        "VARIANT1_RUST_MESSAGING_PLUGINS",
        "VARIANT1_RUST_MODEL_CREDENTIALS",
        "VARIANT1_RUST_SERVICE_CREDENTIALS",
        "VARIANT1_CONVERSATION_DB",
        "VARIANT1_PROJECT_ROOT",
    ] {
        assert!(
            std::env::var_os(key).is_none(),
            "unset {key} for the fixture"
        );
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()?;
    let private = tempfile::tempdir()?;
    let profile = private.path().canonicalize()?;
    let config = profile.join("config");
    fs::create_dir(&config)?;
    let (sent, mut calls) = mpsc::channel(8);
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/v1", listener.local_addr()?);
    let app=axum::Router::new().route("/v1/chat/completions",post(move |Json(payload):Json<Value>| {
        let sent=sent.clone();
        async move {
            let ask_tool=payload["messages"].as_array().unwrap().last().unwrap()["content"]=="tool";
            sent.send(payload).await.unwrap();
            let event=if ask_tool {
                json!({"delta":{"role":"assistant","tool_calls":[{"index":0,"id":"t1","type":"function",
                    "function":{"name":"ipython","arguments":"{\"code\":\"print(1)\"}"}}]},"finish_reason":"tool_calls"})
            } else {
                json!({"delta":{"role":"assistant","content":"scoped reply Ω"},"finish_reason":"stop"})
            };
            ([("content-type","text/event-stream")],format!("data: {}\n\ndata: [DONE]\n\n",json!({"choices":[event]})))
        }
    }));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut doc: Value =
        serde_json::from_slice(&fs::read(root.join("config/llm_config.default.json"))?)?;
    doc["mode"] = "cloud".into();
    doc["cloud"]["provider"] = "custom-fixture".into();
    doc["cloud"]["model"] = "test-A".into();
    doc["cloud"]["custom_endpoints"] = json!([{"id":"custom-fixture","name":"Fixture","model":"test-A",
        "models":["test-A"],"base_url":url,"context_length":32768,"discover_models":false}]);
    doc["action_surface"]["support_matrix"]
        .as_array_mut()
        .unwrap()
        .push(json!({
        "profile":"trusted-local.v1","provider":"custom-fixture","adapter":"openai.*",
        "model":"test-*","status":"developer"}));
    fs::write(config.join("llm_config.json"), serde_json::to_vec(&doc)?)?;
    let host = Native::open(&root, &profile, "fixture-messaging", "1.0.0", None).await?;
    let desktop = host.store.active()?;
    let gateway = &host.messaging.gateway;
    let proof = &[41; 32];
    let transport = gateway.transport("telegram", proof)?;
    for request in [
        json!({"type":"messaging:set","adapter":"telegram","config":{"enabled":true,"allowed_users":["7"],"prefix":"!"}}),
        json!({"type":"messaging:set","enabled":true}),
    ] {
        assert_eq!(
            gateway.handle(&request, true).await.unwrap()[0]["type"],
            "messaging:error"
        );
        gateway.handle(&request, false).await.unwrap();
    }
    let router = host.messaging_router();
    let envelope = |id: &str, text: &str| {
        json!({"message_id":id,"user_id":"7","conversation_id":"-9",
        "text":format!("! {text}"),"metadata":{"message_thread_id":12}})
    };
    let first = envelope("1", "hello");
    let received = transport.receive(proof, &first).await?;
    let real = router.dispatch.clone();
    let uncertain = Router {
        dispatch: Arc::new(move |turn| {
            let real = real.clone();
            Box::pin(async move {
                assert_eq!(real(turn).await?, "scoped reply Ω");
                anyhow::bail!("lost confirmation")
            })
        }),
        ..router.clone()
    };
    assert_eq!(
        transport
            .route(proof, &received.id, &uncertain)
            .await?
            .status,
        "unknown"
    );
    assert!(transport.next_delivery(proof).await?.is_none());
    assert!(transport.receive(proof, &first).await?.duplicate);
    assert_eq!(
        transport.route(proof, &received.id, &router).await?.status,
        "routed"
    );
    let delivery = transport.next_delivery(proof).await?.unwrap();
    assert_eq!(delivery.text, "scoped reply Ω");
    transport.confirm(proof, &delivery, "123").await?;
    let request = calls.try_recv()?;
    assert!(request.get("tools").is_none());
    assert!(calls.try_recv().is_err());
    let bound = host
        .store
        .list()?
        .into_iter()
        .find(|row| row["id"] != desktop.session_id)
        .unwrap();
    let chat = bound["id"].as_str().unwrap();
    assert!(!host.interactive_chat(chat).await);
    let next = transport.receive(proof, &envelope("2", "tool")).await?;
    assert_eq!(
        transport.route(proof, &next.id, &router).await?.status,
        "unknown"
    );
    assert!(transport.next_delivery(proof).await?.is_none());
    let payload = calls.try_recv()?;
    assert!(payload.get("tools").is_none());
    assert!(payload["messages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["content"] == "scoped reply Ω"));
    assert!(calls.try_recv().is_err());
    assert!(host.kernels.live_inventory()?.is_empty());
    assert_eq!(host.store.active()?, desktop);
    host.stop().await?;
    server.abort();
    Ok(())
}
