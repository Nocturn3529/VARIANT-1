use super::*;
use crate::models::{ChatClient, ChatOptions, Discovery, ModelAccess, ModelCatalog};
use axum::{
    extract::State,
    http::{HeaderMap, Uri},
    routing::{get, post},
    Json, Router,
};
use serde_json::json;
use std::{
    collections::BTreeMap,
    future::pending,
    sync::{Arc, Mutex},
};
use tokio::{net::TcpListener, sync::mpsc, task::JoinHandle};

const MODEL: &str = "gemma4:31b-cloud";

fn settings() -> Value {
    json!({"mode":"cloud","cloud":{"provider":"ollama","model":MODEL},
        "action_surface":{"support_matrix":[
            {"profile":"trusted-local.v1","provider":"ollama","model":"*","adapter":"openai.*","status":"qualified"},
            {"profile":"trusted-local.v1","provider":"ollama","model":"revoked-cloud","status":"revoked"}]}})
}

#[test]
fn qualified_desktop_routes_require_pulled_cloud_tags_and_cannot_inherit_a_key() {
    let helper = DesktopProvider::Ollama;
    let cloud = settings();
    let names = BTreeMap::from([(
        "ollama".into(),
        vec![
            json!({"id":"local:latest"}),
            json!({"id":"revoked-cloud"}),
            json!({"id":MODEL}),
        ],
    )]);
    assert!(ModelCatalog::from_settings(&cloud).unwrap().is_empty());
    assert!(!ModelAccess::permits_shared_key(&cloud["cloud"], "ollama"));
    assert!(ChatProfile::builtin("ollama", MODEL).is_err());
    assert!(ChatProfile::builtin_loopback("ollama", MODEL, helper.base()).is_err());
    let live = ModelCatalog::with_discovered(&cloud, None, &names).unwrap();
    assert_eq!(live.len(), 1);
    assert_eq!(live.default["model"], MODEL);
    assert_eq!(live.providers[0]["discovery"], "live");
    let profile = live.profile_for(&live.default).unwrap();
    assert!(profile.is_loopback() && !profile.needs_credential());
    assert_eq!(profile.url(), "http://127.0.0.1:11434/v1/chat/completions");
    assert_eq!(profile.adapter(), "openai.chat_completions");
    assert_eq!(profile.projection_route("ollama", "")["mode"], "cloud");
    assert!(profile.clone().with_api_key("fixture-key").is_err());
    assert!(profile.clone().with_bearer("fixture-key").is_err());
    assert!(Discovery::loopback(profile.clone(), None).is_err());
    assert!(Discovery::desktop(&cloud, helper).is_ok());
    let profile = profile.with_reasoning_effort("high").unwrap();
    let request = profile
        .prepare(
            &[json!({"role":"user","content":"demo"})],
            &ChatOptions::default(),
        )
        .unwrap();
    assert_eq!(request.payload["reasoning_effort"], "high");
    assert_eq!(request.headers.len(), 1);
    for (section, value) in [
        ("keys", json!("plain:fixture")),
        ("oauth", json!({"managed_external":true})),
        ("credential_pools", json!([{"secret":"fixture"}])),
        ("provider_options", json!({"synthetic_auth":true})),
        (
            "provider_options",
            json!({"base_url":"http://127.0.0.1:11435/v1"}),
        ),
        ("provider_options", json!({"api_key":"fixture"})),
        ("provider_options", json!({"profile":{"endpoint":"other"}})),
        ("provider_options", json!({"enabled":false})),
        ("provider_options", json!({"discover_models":false})),
    ] {
        let mut other = cloud.clone();
        other["cloud"][section]["ollama"] = value;
        assert!(!helper.enabled(&other["cloud"]), "{section}");
        assert!(Discovery::desktop(&other, helper).is_err());
        assert!(ModelCatalog::with_discovered(&other, None, &names)
            .unwrap()
            .is_empty());
    }
    let mut filtered = cloud.clone();
    filtered["cloud"]["provider_options"]["ollama"]["models"] = json!(["other:cloud"]);
    assert!(ModelCatalog::with_discovered(&filtered, None, &names)
        .unwrap()
        .is_empty());
}

struct Fixture {
    base: String,
    calls: Arc<Mutex<Vec<String>>>,
    job: JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.job.abort();
    }
}
impl Fixture {
    async fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        let calls = Arc::new(Mutex::new(vec![]));
        let get_handler = |State(calls): State<Arc<Mutex<Vec<String>>>>,
                           url: Uri,
                           headers: HeaderMap| async move {
            assert!(headers.get("authorization").is_none());
            let mut calls = calls.lock().unwrap();
            calls.push(url.to_string());
            if url.path() == "/api/version" {
                Json(json!({"version":"0.15.1"}))
            } else if calls
                .iter()
                .filter(|url| url.as_str() == "/api/tags")
                .count()
                > 2
            {
                Json(json!({"models":[{"name":"local:only"}]}))
            } else {
                Json(json!({"models":[{"name":MODEL,"model":MODEL}]}))
            }
        };
        let app=Router::new()
            .route("/api/version",get(get_handler))
            .route("/api/tags",get(get_handler))
            .route("/v1/chat/completions",post(|State(calls):State<Arc<Mutex<Vec<String>>>>,headers:HeaderMap, Json(body):Json<Value>|async move{
                for name in ["authorization","x-api-key","x-goog-api-key","session_id"] {assert!(headers.get(name).is_none());}
                assert_eq!(body["model"],MODEL);
                assert_eq!(body["messages"][0]["content"],"synthetic");
                calls.lock().unwrap().push("POST".into());
                ([("content-type","text/event-stream")],"data: {\"choices\":[{\"delta\":{\"content\":\"reply\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")
            })).with_state(calls.clone());
        let job = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { base, calls, job }
    }

    fn profile(&self) -> ChatProfile {
        let mut profile = DesktopProvider::Ollama
            .profile(MODEL, &json!({"id":MODEL}))
            .unwrap();
        profile.url = format!("{}/chat/completions", self.base);
        profile.base_url = self.base.clone();
        profile
    }
}

#[tokio::test]
async fn exact_helper_preflight_revalidates_on_each_call_and_after_await() {
    let fixture = Fixture::new().await;
    let client = ChatClient::loopback().unwrap();
    let make = || {
        fixture
            .profile()
            .prepare(
                &[json!({"role":"user","content":"synthetic"})],
                &ChatOptions::default(),
            )
            .unwrap()
    };
    let (tx, _rx) = mpsc::channel(8);
    let mut changed = make();
    changed.payload["messages"][0]["content"] = "changed".into();
    assert!(matches!(
        client.stream(changed, tx.clone(), pending()).await,
        Err(ResponseError::Configuration)
    ));
    assert!(matches!(
        client.stream(make(), tx.clone(), async {}).await,
        Err(ResponseError::Cancelled)
    ));
    assert!(fixture.calls.lock().unwrap().is_empty());
    let first = client.stream(make(), tx.clone(), pending()).await.unwrap();
    assert_eq!(first.text, "reply");
    assert!(matches!(
        client
            .stream_checked(make(), tx.clone(), pending(), || Err(
                ResponseError::Configuration
            ))
            .await,
        Err(ResponseError::Configuration)
    ));
    assert!(matches!(
        client.stream(make(), tx, pending()).await,
        Err(ResponseError::Configuration)
    ));
    assert_eq!(
        *fixture.calls.lock().unwrap(),
        [
            "/api/version",
            "/api/tags",
            "POST",
            "/api/version",
            "/api/tags",
            "/api/version",
            "/api/tags"
        ]
    );
}
