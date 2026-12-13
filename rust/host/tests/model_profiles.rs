use axum::http::HeaderValue;
use serde_json::{json, Value};
use std::time::Duration;
use tokio::{net::TcpListener, sync::mpsc, time::timeout};
use variant1_host::models::{ChatClient, ChatOptions, ChatProfile, Endpoint, ResponseError};

fn rows() -> Vec<Value> {
    vec![json!({"role":"user","content":"hello"})]
}

fn custom(base: &str, model: &str) -> ChatProfile {
    let config =
        json!({"cloud":{"custom_endpoints":[{"id":"custom-a","model":model,"base_url":base}]}});
    ChatProfile::custom(&config, "custom-a", model).unwrap()
}

#[test]
fn python_projection_routes_bind_base_account_and_wire_separately_from_model() {
    let profile = custom("http://127.0.0.1:4100/v1/", "fixture");
    let route = profile.projection_route("custom-a", "");
    assert_eq!(
        route,
        json!({"mode":"cloud","provider":"custom-a","model":"fixture",
        "wire_identity":"1050d64d83613855f3e61f66414e737e4081ed63c6898f2f1f25d5fbfe42467d"})
    );
    let other = custom("http://127.0.0.1:4100/v1", "other").projection_route("custom-a", "");
    assert_eq!(other["wire_identity"], route["wire_identity"]);
    assert_ne!(route, other);
    assert_ne!(
        profile.wire_identity("custom-a", "account"),
        route["wire_identity"]
    );
    assert_ne!(
        custom("http://127.0.0.1:4101/v1", "fixture").wire_identity("custom-a", ""),
        route["wire_identity"]
    );
    let unicode = custom("http://[::1]:8000/हिन्दी", "fixture").projection_route("custom-β", " 💡 ");
    assert_eq!(
        unicode["wire_identity"],
        "246d31c247bf7061e7ad3fba5c49bdbeb519ceb69278d7a6613e1c78404b031f"
    );
    assert!(!unicode.to_string().contains("💡"));
    let local = ChatProfile::local("http://127.0.0.1:3434", "example.gguf", Some(1024)).unwrap();
    assert_eq!(
        local.wire_identity("local", ""),
        "96739136e15a75233d3500a04cc2e727f4211791f1f48345845532734250e77c"
    );
    let external = ChatProfile::local("http://127.0.0.1:3434/v1", "test", None)
        .unwrap()
        .with_local_runtime("vllm")
        .unwrap();
    assert_eq!(
        external.wire_identity("local", ""),
        "26824e504db64d0d677906fe185b58cf920cd54bd6f669111cc1bd37d68dbdda"
    );
    for (provider, model, identity) in [
        (
            "anthropic",
            "claude-sonnet-4-6",
            "1384e54f2fbcdf43f607f8ae468f9435d27f496466ccc1b4f290506772e188df",
        ),
        (
            "gemini",
            "gemini-3-flash-preview",
            "2a8eca6006e83edae036fdc266c123b399a7ec900eb3263270a439526210499d",
        ),
        (
            "opencode-go",
            "qwen3.8-max",
            "b195c930fb544d0fa78fc0cd5c850dc07e74acfc2f601b1e097274d3d203c50a",
        ),
        (
            "opencode-go",
            "glm-5.4",
            "a75ec123502557bb92af0064e607fec0fc8587f7abdccd0c04ee9c80998eff5e",
        ),
        (
            "opencode-go",
            "gemini-4-argon",
            "172b2b5fd84ff0a0e3c9f0cd6924f941b9c0d14ceed9e2c98abc4e6daa50c00c",
        ),
    ] {
        assert_eq!(
            ChatProfile::builtin(provider, model)
                .unwrap()
                .wire_identity(provider, ""),
            identity
        );
    }
}

#[tokio::test]
async fn every_fixed_profile_is_inspectable_offline_and_is_not_authorized_for_transport() {
    let client = ChatClient::new().unwrap();
    let (tx, _rx) = mpsc::channel(1);
    let mut seen = std::collections::HashSet::new();
    for provider in ChatProfile::builtin_providers() {
        assert!(seen.insert(provider));
        let profile = ChatProfile::builtin(provider, "fixture")
            .unwrap()
            .with_api_key("synthetic-only")
            .unwrap();
        assert!(!profile.is_loopback());
        assert_eq!(profile.model(), "fixture");
        assert!(profile.url().starts_with("https://"));
        let request = profile.prepare(&rows(), &ChatOptions::default()).unwrap();
        assert!(!request.url.contains("synthetic-only"));
        assert!(!request.payload.to_string().contains("synthetic-only"));
        let credentials: Vec<_> = request
            .headers
            .iter()
            .filter(|(_, v)| v.is_sensitive())
            .collect();
        assert_eq!(credentials.len(), 1);
        let expected = match profile.endpoint() {
            Endpoint::Anthropic => "x-api-key",
            Endpoint::Gemini => "x-goog-api-key",
            _ => "authorization",
        };
        assert_eq!(credentials[0].0, expected);
        let result = client.stream(request, tx.clone(), async {}).await;
        assert_eq!(result.unwrap_err(), ResponseError::Configuration);
    }
    assert_eq!(seen.len(), 39);
    for provider in [
        "not-known",
        "openai-codex",
        "google-antigravity",
        "minimax-oauth",
        "azure-foundry",
        "hermes",
        "ollama",
    ] {
        assert!(ChatProfile::builtin(provider, "fixture").is_err());
    }
    for model in ["", " ", "other ", "row\nsplit"] {
        assert!(ChatProfile::builtin("openai", model).is_err());
    }
    assert!(ChatProfile::builtin_loopback("openai", "fixture", "https://example.invalid").is_err());
    assert!(ChatProfile::builtin("gemini", "fixture")
        .unwrap()
        .with_bearer("unexpected")
        .is_err());
}

#[tokio::test]
async fn mutating_a_prepared_destination_header_or_model_is_refused_before_connect() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let profile = ChatProfile::builtin_loopback("openai", "fixture", &base)
        .unwrap()
        .with_api_key("synthetic")
        .unwrap();
    let (tx, _rx) = mpsc::channel(1);
    let client = ChatClient::loopback().unwrap();
    for field in ["base", "path", "model", "host", "key", "style"] {
        let mut request = profile.prepare(&rows(), &ChatOptions::default()).unwrap();
        match field {
            "base" => request.url = "http://127.0.0.1:1/v1/chat/completions".into(),
            "path" => request.url = format!("{base}/other"),
            "model" => request.payload["model"] = json!("redirected"),
            "host" => {
                request
                    .headers
                    .insert("host", HeaderValue::from_static("changed.invalid"));
            }
            "key" => {
                request
                    .headers
                    .insert("authorization", HeaderValue::from_static("replaced"));
            }
            "style" => request.endpoint = Endpoint::Anthropic,
            _ => unreachable!(),
        }
        assert_eq!(
            client
                .stream(request, tx.clone(), async {})
                .await
                .unwrap_err(),
            ResponseError::Configuration
        );
    }
    assert!(timeout(Duration::from_millis(25), listener.accept())
        .await
        .is_err());
}

#[test]
fn opencode_model_wire_does_not_override_credential_kind_or_expose_chat_ids() {
    for (model, adapter) in [
        ("qwen3.8-max", "anthropic.messages"),
        ("minimax-m3", "anthropic.messages"),
        ("gemini-4-argon", "gemini.generate_content"),
        ("glm-5.4", "openai.chat_completions"),
    ] {
        let profile = ChatProfile::builtin("opencode-go", model)
            .unwrap()
            .with_api_key("fake")
            .unwrap()
            .with_chat_cache("synthetic-chat")
            .unwrap();
        assert_eq!(profile.adapter(), adapter);
        let request = profile.prepare(&rows(), &ChatOptions::default()).unwrap();
        assert_eq!(request.headers["user-agent"], "VARIANT-1");
        assert_eq!(request.headers["authorization"], "Bearer fake");
        assert_eq!(
            request.headers["x-opencode-session"],
            "variant1-pc-v1-bc59b1446fcc17e1f4fd58102163867789a63639"
        );
        assert!(request.headers["x-opencode-session"].is_sensitive());
        assert!(!request.headers.contains_key("x-api-key"));
        assert!(!request.headers.contains_key("x-goog-api-key"));
        assert!(!request.payload.to_string().contains("synthetic-chat"));
    }
    assert_eq!(
        ChatProfile::builtin("opencode-zen", "qwen3.8-max")
            .unwrap()
            .endpoint(),
        Endpoint::Cloud
    );
    assert_eq!(
        ChatProfile::builtin("deepinfra", "example").unwrap().url(),
        "https://api.deepinfra.com/v1/openai/chat/completions"
    );
    assert_eq!(
        ChatProfile::builtin("zai", "glm-5.4").unwrap().url(),
        "https://api.z.ai/api/paas/v4/chat/completions"
    );
}

#[test]
fn policies_preserve_declared_sampling_limits_and_per_model_reasoning() {
    let profile = ChatProfile::builtin("openai", "gpt-5.4").unwrap();
    let options = ChatOptions {
        reasoning_budget: Some(0),
        ..Default::default()
    };
    let payload = profile.prepare(&rows(), &options).unwrap().payload;
    assert_eq!(payload["reasoning_effort"], "none");
    assert_eq!(payload["max_completion_tokens"], 512);
    for field in ["max_tokens", "temperature", "top_p"] {
        assert!(payload.get(field).is_none());
    }
    let profile = ChatProfile::builtin("opencode-go", "glm-5.4").unwrap();
    assert_eq!(profile.reasoning_efforts(), ["low", "high", "max"]);
    assert_eq!(profile.default_reasoning_effort(), None);
    let selected = profile.with_reasoning_effort("max").unwrap();
    assert_eq!(
        selected
            .prepare(&rows(), &ChatOptions::default())
            .unwrap()
            .payload["reasoning_effort"],
        "max"
    );
    assert_eq!(
        selected.prepare(&rows(), &options).unwrap().payload["reasoning_effort"],
        "low"
    );
    let profile = ChatProfile::builtin("zai", "glm-5.4").unwrap();
    assert_eq!(profile.default_reasoning_effort(), Some("max"));
    let profile = ChatProfile::builtin("kimi-coding", "kimi-k2.6").unwrap();
    assert_eq!(profile.default_reasoning_enabled(), Some(true));
    assert!(profile.reasoning_toggle());
    let request = profile
        .with_reasoning_enabled(false)
        .unwrap()
        .prepare(&rows(), &ChatOptions::default())
        .unwrap();
    assert_eq!(request.payload["thinking"]["type"], "disabled");
    assert!(request.payload.get("temperature").is_none());
    let profile = ChatProfile::builtin("nvidia", "fixture").unwrap();
    for (budget, expected) in [(None, 1024), (Some(0), 0), (Some(102), 102)] {
        let options = ChatOptions {
            reasoning_budget: budget,
            ..Default::default()
        };
        let request = profile.prepare(&rows(), &options).unwrap();
        assert_eq!(request.payload["reasoning_budget"], expected);
        assert_eq!(
            request.payload["chat_template_kwargs"]["enable_thinking"],
            expected > 0
        );
        assert!(request.payload.get("stream_options").is_none());
    }
}
