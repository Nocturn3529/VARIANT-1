use super::*;
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Redirect, Response},
    routing::post,
    Router,
};
use std::future::pending;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::time::timeout;
use variant1_host::credentials::CredentialStore;
use variant1_host::models::{ChatOptions, PreparedChatRequest, ResponseError};

#[path = "foundry.rs"]
mod azure;
#[path = "lmstudio.rs"]
mod lmstudio;
#[path = "refresh.rs"]
mod refresh;
#[path = "workspace.rs"]
mod workspace;

const FIRST: &str = "fixture-first-only";
const SECOND: &str = "fixture-second-only";
const PROVIDER: &str = "opencode-go";
const MODEL: &str = "glm-5.4";

struct Protected {
    profile: Fixture,
    key: PathBuf,
    store: CredentialStore,
}

impl Protected {
    fn new() -> Self {
        let profile = Fixture::new();
        let key = profile.0.path().join("synthetic.key");
        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            let mut file = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&key)
                .unwrap();
            writeln!(file, "{}", fernet::Fernet::generate_key()).unwrap();
        }
        #[cfg(windows)]
        fs::write(&key, b"fixture DPAPI opt-in").unwrap();
        let store = CredentialStore::open(&key).unwrap();
        Self {
            profile,
            key,
            store,
        }
    }

    fn settings(&self, provider: &str, model: &str) -> Value {
        let token = self.store.seal(FIRST).unwrap();
        json!({"mode":"cloud","cloud":{
            "provider":provider,"model":model,
            "keys":{(provider):token.encoded()},
            "provider_options":{(provider):{"models":[model]}}},
            "action_surface":{"support_matrix":[{"profile":"trusted-local.v1","provider":provider,"status":"developer"}]}
        })
    }

    fn bound(&self, base: &str) -> Value {
        let mut settings = self.settings(PROVIDER, MODEL);
        let cloud = &mut settings["cloud"];
        cloud["keys"] = json!({});
        cloud["pool_strategies"] = json!({(PROVIDER):"round_robin"});
        cloud["provider_options"][PROVIDER]["base_url"] = json!(base);
        cloud["credential_pools"] = json!({(PROVIDER):[
            {"id":"aaa","secret":"malformed","enabled":false},
            {"id":"bbb","secret":"malformed","expires_at":100},
            {"id":"ccc","secret":"malformed","cooldown_until":99999999999_u64},
            {"id":"first","base_url":base,"secret":self.store.seal(FIRST).unwrap().encoded()},
            {"id":"second","base_url":base,"secret":self.store.seal(SECOND).unwrap().encoded()}
        ]});
        settings
    }

    fn open(&self, settings: &Value) -> Catalog {
        self.profile.put(settings);
        Catalog::open(self.profile.0.path(), Some(&self.key)).unwrap()
    }
}

fn prepare(profile: &ChatProfile) -> Result<PreparedChatRequest, ResponseError> {
    profile.prepare(
        &[json!({"role":"user","content":"fixture"})],
        &ChatOptions::default(),
    )
}

#[tokio::test]
async fn canonical_https_profiles_are_inspected_without_network_or_secret_disclosure() {
    let fixture = Protected::new();
    assert!(Catalog::open(fixture.profile.0.path(), Some(Path::new("relative"))).is_err());
    assert!(Catalog::open(
        fixture.profile.0.path(),
        Some(&fixture.key.with_extension("missing"))
    )
    .is_err());
    for (provider, model, header) in [
        ("openai", "gpt-5.4", "authorization"),
        ("anthropic", "claude-sonnet-4-6", "x-api-key"),
        ("gemini", "gemini-3-flash-preview", "x-goog-api-key"),
        ("opencode-go", "qwen3.8-max", "authorization"),
        ("opencode-go", "gpt-6-luna", "authorization"),
        ("xai", "grok-4.6", "authorization"),
    ] {
        let mut settings = fixture.settings(provider, model);
        let secret = settings["cloud"]["keys"][provider].clone();
        if provider == "opencode-go" {
            // Pre-migration keys cannot be used for a new destination.
            assert!(fixture.open(&settings).default_route().is_null());
            settings["cloud"]["keys"] = json!({});
            settings["cloud"]["credential_pools"][provider] = json!([{
                "id":"reviewed","secret":secret,"base_url":"https://opencode.ai/inference/go"
            }]);
        }
        let catalog = fixture.open(&settings);
        let route = catalog.default_route();
        assert_eq!(route["provider"], provider);
        assert_eq!(route["model"], model);
        assert_eq!(catalog.action_surface(), &settings["action_surface"]);
        assert!(fixture.profile.open().default_route().is_null());
        let admission = catalog.profile_for(&route).unwrap();
        assert!(admission.needs_credential());
        assert!(prepare(&admission).is_err());
        assert!(admission.with_api_key("other").is_err());
        let active = catalog.request_profile(&route, "chat-a").await.unwrap();
        assert!(!active.is_loopback());
        assert!(active.clone().with_chat_cache("chat-b").is_err());
        assert!(active.clone().with_bearer("other").is_err());
        let request = prepare(&active).unwrap();
        let expected = ChatProfile::builtin(provider, model).unwrap();
        assert_eq!(request.url, expected.url());
        assert_eq!(request.endpoint, expected.endpoint());
        let key = &request.headers[header];
        assert!(key.is_sensitive());
        assert!(
            key == if header == "authorization" {
                "Bearer fixture-first-only"
            } else {
                FIRST
            }
        );
        let public = format!(
            "{:?} {} {} {} {} {}",
            request.headers,
            request.url,
            request.payload,
            catalog.action_surface(),
            route,
            catalog.providers_for(&route)
        );
        for private in [
            FIRST,
            secret.as_str().unwrap(),
            "chat-a",
            fixture.key.to_str().unwrap(),
        ] {
            assert!(!public.contains(private));
        }
    }
}

#[tokio::test]
async fn custom_https_requires_an_explicitly_bound_pool_entry() {
    let fixture = Protected::new();
    let provider = "custom-a";
    let base = "https://fixture.invalid/private/v1";
    let mut settings = fixture.settings(provider, MODEL);
    let cloud = &mut settings["cloud"];
    cloud["custom_endpoints"] = json!([{"id":provider,"model":MODEL,"base_url":base}]);
    cloud["provider_options"][provider]["base_url"] = json!(base);
    assert!(fixture.open(&settings).default_route().is_null());
    let cloud = &mut settings["cloud"];
    let token = cloud["keys"][provider].take();
    cloud["credential_pools"] = json!({(provider):[{"id":"bound","secret":token,"base_url":base}]});
    let catalog = fixture.open(&settings);
    let route = catalog.default_route();
    assert_eq!(route["provider"], provider);
    let profile = catalog.request_profile(&route, "one").await.unwrap();
    let prepared = prepare(&profile).unwrap();
    assert_eq!(prepared.url, format!("{base}/chat/completions"));
    assert!(prepared.headers["authorization"].is_sensitive());
    assert!(fixture.profile.open().default_route().is_null());
    for base in [
        "https://different.invalid/private/v1",
        "https://fixture.invalid/public/v1",
        "http://fixture.invalid/private/v1",
        "https://person@fixture.invalid/private/v1",
        "https://fixture.invalid/private/v1?key=test",
        "https://fixture.invalid/private/v1/../other",
    ] {
        let mut stale = settings.clone();
        stale["cloud"]["custom_endpoints"][0]["base_url"] = json!(base);
        assert!(fixture.open(&stale).default_route().is_null());
        assert!(catalog.request_profile(&route, "one").await.is_err());
    }
}

#[test]
fn no_unbound_or_plaintext_credentials_for_loopback_and_no_builtin_origin_overrides() {
    let fixture = Protected::new();
    let base = "http://127.0.0.1:4555/v1";
    let mut unbound = fixture.settings(PROVIDER, MODEL);
    unbound["cloud"]["provider_options"][PROVIDER]["base_url"] = json!(base);
    assert!(fixture.open(&unbound).default_route().is_null());
    let mut plaintext = fixture.settings(PROVIDER, MODEL);
    plaintext["cloud"]["keys"][PROVIDER] = json!(FIRST);
    assert!(fixture.open(&plaintext).default_route().is_null());
    let override_host = fixture.bound("https://different.invalid/v1");
    assert!(fixture.open(&override_host).default_route().is_null());
    let allowed = fixture.bound(base);
    assert_eq!(fixture.open(&allowed).default_route()["model"], MODEL);
    for patch in [
        json!({"base_url":null}),
        json!({"base_url":"http://127.0.0.1:4556/v1"}),
        json!({"secret":"plaintext"}),
        json!({"base_url":"http://127.0.0.1:4555/v2"}),
    ] {
        let mut mixed = allowed.clone();
        mixed["cloud"]["credential_pools"][PROVIDER][4]
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        assert!(fixture.open(&mixed).default_route().is_null());
    }
    let mut fallback = allowed;
    fallback["cloud"]["provider_options"][PROVIDER]["synthetic_auth"] = true.into();
    let synthetic = fixture.open(&fallback);
    let request = prepare(&synthetic.profile_for(&synthetic.default_route()).unwrap()).unwrap();
    assert!(request.headers["authorization"] == "Bearer variant1-loopback-fixture");
}

#[tokio::test]
async fn locked_revoked_or_changed_accounts_fail_before_decryption() {
    let fixture = Protected::new();
    let settings = fixture.bound("http://127.0.0.1:4555/v1");
    let catalog = fixture.open(&settings);
    let route = catalog.default_route();
    let lock = fs::File::create(catalog.dir.join("llm_config.json.lock")).unwrap();
    lock.try_lock().unwrap();
    assert!(catalog.request_profile(&route, "one").await.is_err());
    drop(lock);
    let mut account = route.clone();
    account["account_id"] = "ignored".into();
    assert!(catalog.request_profile(&account, "one").await.is_err());
    assert!(catalog.normalized_route(&account).is_none());
    for (field, entry) in [
        ("credential_revisions", json!({(PROVIDER):22})),
        ("credential_pools", json!({})),
        ("oauth", json!({(PROVIDER):{"console_profile":"changed"}})),
        (
            "provider_options",
            json!({(PROVIDER):{"base_url":"http://127.0.0.1:4556/v1","models":[MODEL]}}),
        ),
        ("pool_strategies", json!({(PROVIDER):"priority"})),
        ("keys", json!({(PROVIDER):"synthetic-stale"})),
    ] {
        let mut changed = settings.clone();
        changed["cloud"][field] = entry;
        fixture.profile.put(&changed);
        let error = catalog.request_profile(&route, "one").await.err().unwrap();
        assert!(!format!("{error:?}").contains("synthetic-stale"));
        assert_eq!(
            catalog.save_default(&choose(PROVIDER, MODEL)).unwrap_err(),
            SAVE_FAILED
        );
    }
    let mut revoke = settings.clone();
    revoke["action_surface"]["support_matrix"][0]["status"] = "revoked".into();
    fixture.profile.put(&revoke);
    assert!(catalog.request_profile(&route, "one").await.is_err());
    fixture.profile.put(&settings);
    catalog.save_default(&choose(PROVIDER, MODEL)).unwrap();
    let active = catalog.request_profile(&route, "one").await.unwrap();
    assert!(prepare(&active).unwrap().headers["authorization"] == "Bearer fixture-first-only");
    fs::remove_file(&fixture.key).unwrap();
    assert!(catalog.request_profile(&route, "one").await.is_err());
}

#[derive(Clone)]
struct Probe {
    seen: Arc<Mutex<Vec<(u8, String)>>>,
    redirect: String,
}

async fn reply(State(probe): State<Probe>, headers: HeaderMap) -> Response {
    let which = match headers.get("authorization").and_then(|v| v.to_str().ok()) {
        Some("Bearer fixture-first-only") => 1,
        Some("Bearer fixture-second-only") => 2,
        _ => 0,
    };
    let cache = headers
        .get("x-opencode-session")
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let mut seen = probe.seen.lock().unwrap();
    seen.push((which, cache));
    match seen.len() {
        1=>Redirect::temporary(&probe.redirect).into_response(),
        2=>(StatusCode::UNAUTHORIZED,FIRST).into_response(),
        _=>([("content-type","text/event-stream")], "data: {\"choices\":[{\"delta\":{\"content\":\"confirmed\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n").into_response(),
    }
}

async fn call(client: &ChatClient, request: PreparedChatRequest) -> Result<String, ResponseError> {
    let (tx, _rx) = mpsc::channel(16);
    timeout(
        Duration::from_secs(3),
        client.stream(request, tx, pending()),
    )
    .await
    .unwrap()
    .map(|turn| turn.text)
}

#[tokio::test]
async fn independent_one_shot_grants_stay_with_the_selected_client_without_redirects_or_retries() {
    let fixture = Protected::new();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let elsewhere = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let destination = format!("http://{}/wrong", elsewhere.local_addr().unwrap());
    let probe = Probe {
        seen: Arc::default(),
        redirect: destination.clone(),
    };
    let router = Router::new()
        .route("/v1/chat/completions", post(reply))
        .with_state(probe.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let settings = fixture.bound(&base);
    let catalog = fixture.open(&settings);
    let route = catalog.default_route();
    let client = catalog.client().unwrap();
    let first = catalog.request_profile(&route, "alpha").await.unwrap();
    let wrong = catalog.client().unwrap();
    let mut redirected = prepare(&first).unwrap();
    redirected.url = destination;
    assert_eq!(
        call(&wrong, redirected).await.unwrap_err(),
        ResponseError::Configuration
    );
    let other = fixture.open(&settings);
    assert_eq!(
        call(&other.client().unwrap(), prepare(&first).unwrap())
            .await
            .unwrap_err(),
        ResponseError::Configuration
    );
    assert_eq!(
        call(&ChatClient::loopback().unwrap(), prepare(&first).unwrap())
            .await
            .unwrap_err(),
        ResponseError::Configuration
    );
    assert!(probe.seen.lock().unwrap().is_empty());
    let before = prepare(&first).unwrap();
    assert_eq!(
        call(&client, before).await.unwrap_err(),
        ResponseError::Status(307)
    );
    assert_eq!(
        call(&client, prepare(&first).unwrap()).await.unwrap_err(),
        ResponseError::Configuration
    );
    let second = catalog.request_profile(&route, "beta").await.unwrap();
    let denied = call(&client, prepare(&second).unwrap()).await.unwrap_err();
    assert_eq!(denied, ResponseError::Status(401));
    assert!(!denied.to_string().contains(FIRST));
    let third = catalog.request_profile(&route, "alpha").await.unwrap();
    assert_eq!(
        call(&client, prepare(&third).unwrap()).await.unwrap(),
        "confirmed"
    );
    assert!(timeout(Duration::from_millis(50), elsewhere.accept())
        .await
        .is_err());
    server.abort();
    let seen = probe.seen.lock().unwrap();
    assert_eq!(
        seen.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        [1, 2, 1]
    );
    assert!(seen[0].1.starts_with("variant1-pc-v1-"));
    assert_ne!(seen[0].1, seen[1].1);
    assert_eq!(seen[0].1, seen[2].1);
    assert!(!seen[0].1.contains("alpha"));
}

#[tokio::test]
async fn api_keys_do_not_take_over_subscription_routes_or_skip_a_bad_encrypted_entry() {
    let fixture = Protected::new();
    for (provider, model) in [("xai", "grok-4.6"), (PROVIDER, MODEL)] {
        let mut document = fixture.settings(provider, model);
        document["cloud"]["oauth"] = json!({(provider):{"account_id":"synthetic-account"}});
        assert!(fixture.open(&document).default_route().is_null());
        if provider == "xai" {
            document["cloud"]["xai_credential_policy"] = json!("api_key_only");
            let active = fixture.open(&document);
            let route = active.default_route();
            assert_eq!(route["provider"], provider);
            let authorized = active.request_profile(&route, "test-only").await.unwrap();
            assert!(prepare(&authorized).unwrap().headers["authorization"].is_sensitive());
            document["cloud"]["xai_credential_policy"] = json!("subscription_only");
            document["cloud"]["oauth"] = json!({});
            assert!(fixture.open(&document).default_route().is_null());
        }
    }
    let mut document = fixture.bound("http://127.0.0.1:4004");
    let token = &mut document["cloud"]["credential_pools"][PROVIDER][3]["secret"];
    *token = if cfg!(windows) {
        "dpapi:malformed-token".into()
    } else {
        "fernet:malformed-token".into()
    };
    let catalog = fixture.open(&document);
    let route = catalog.default_route();
    assert_eq!(route["provider"], PROVIDER);
    for _ in 0..2 {
        let error = catalog.request_profile(&route, "one").await.err().unwrap();
        assert!(!format!("{error:?}").contains("malformed-token"));
    }
}

#[tokio::test]
async fn rechecking_a_custom_route_never_downgrades_to_anonymous_loopback() {
    let fixture = Protected::new();
    let provider = "custom-bound";
    let base = "http://127.0.0.1:4343/custom";
    let mut settings = fixture.settings(provider, MODEL);
    let cloud = &mut settings["cloud"];
    let token = cloud["keys"][provider].take();
    cloud["keys"] = json!({});
    cloud["custom_endpoints"] = json!([{"id":provider,"model":MODEL,"base_url":base}]);
    cloud["credential_pools"] = json!({(provider):[{"id":"bound","secret":token,"base_url":base}]});
    let catalog = fixture.open(&settings);
    let route = catalog.default_route();
    let before = catalog.request_profile(&route, "one").await.unwrap();
    assert!(prepare(&before).unwrap().headers["authorization"].is_sensitive());
    let mut ambiguous = settings.clone();
    ambiguous["cloud"]["custom_endpoints"][0]["synthetic_auth"] = true.into();
    assert!(fixture.open(&ambiguous).default_route().is_null());
    settings["cloud"]["credential_pools"] = json!({});
    fixture.profile.put(&settings);
    assert!(catalog.request_profile(&route, "two").await.is_err());
    assert_eq!(
        catalog.save_default(&choose(provider, MODEL)).unwrap_err(),
        SAVE_FAILED
    );
    assert_eq!(catalog.default_route(), route);
    assert_eq!(fixture.profile.get(), settings);
}

#[tokio::test]
async fn xai_legacy_sign_in_never_enables_a_paid_key_or_rebinds_saved_chats() -> Result<()> {
    let fixture = Protected::new();
    let model = "grok-4.6";
    let mut settings = fixture.settings("xai", model);
    let token = |v: &str| fixture.store.seal(v).unwrap().encoded().to_owned();
    settings["cloud"]["oauth"] = json!({"xai":{
        "provider":"xai","auth_flow":"pkce","managed_external":false,
        "client_id":"b1a00492-073a-47ea-816f-4c329264a828",
        "token_type":"Bearer","access_token":token(SECOND),"refresh_token":token("refresher"),
        "expires_at":4102444800_u64,"scope":"","account_id":"fixture","native_login":"1a".repeat(32)
    }});
    let store = fixture.profile.sessions();
    let a = store.create("", "reviewed")?.session_id;
    let b = store.create("", "other")?.session_id;
    let mut choice = choose("xai", model);
    let mut api = settings.clone();
    api["cloud"]["xai_credential_policy"] = "api_key_only".into();
    let normal = fixture.open(&api);
    let route = normal.default_route();
    assert_eq!(route["model"], model);
    let profile = normal.request_profile(&route, "one").await?;
    assert!(!profile.is_xai_subscription());
    assert_eq!(
        prepare(&profile)?.headers["authorization"],
        format!("Bearer {FIRST}").as_str()
    );
    drop(normal);
    for policy in ["subscription_first", "try_both", "subscription_only"] {
        settings["cloud"]["xai_credential_policy"] = policy.into();
        let catalog = fixture.open(&settings);
        assert!(catalog.default_route().is_null());
        assert!(catalog.request_profile(&route, &a).await.is_err());
    }

    store.set_model_route(&a, &route)?;
    store.set_model_route(&b, &route)?;
    settings["cloud"]["oauth"] = json!({});
    let dormant = fixture.open(&settings);
    assert!(dormant.default_route().is_null());
    assert!(dormant.pin(Some((&store, &a)), &route).is_err());
    drop(dormant);
    settings["cloud"]["xai_credential_policy"] =
        variant1_host::credentials::subscription::XAI_PER_CHAT.into();
    let catalog = fixture.open(&settings);
    assert!(catalog.default_route().is_null());
    assert!(catalog.new_chat_route().is_null());
    assert!(catalog.save_default(&choice).is_err());
    assert!(catalog.normalized_route(&route).is_none());
    assert!(catalog.pin(None, &route).is_err());
    assert!(catalog.request_profile(&route, &a).await.is_err());
    assert!(catalog.pin_for_turn(&store, &a, &route, None).is_err());
    assert!(catalog.save_session(&store, &a, &choice).is_err());
    choice["expected_account_binding"] = catalog.snapshot().binding(&b, "xai").unwrap().into();
    assert!(catalog.save_session(&store, &a, &choice).is_err());
    choice["expected_account_binding"] = catalog.snapshot().binding(&a, "xai").unwrap().into();
    assert_eq!(catalog.save_session(&store, &a, &choice)?, route);
    let pin = catalog.pin_for_turn(&store, &a, &route, None)?;
    assert!(catalog.pinned(&pin, &route, &b).is_err());
    let view = catalog.pinned(&pin, &route, &a)?;
    assert!(view.request_profile(&route, &b).await.is_err());
    let key = view.request_profile(&route, &a).await?;
    assert_eq!(
        prepare(&key)?.headers["authorization"],
        format!("Bearer {FIRST}").as_str()
    );
    assert_eq!(key.adapter(), "openai.chat_completions");
    drop(catalog);
    let reopened = fixture.open(&settings);
    assert!(reopened.pin(Some((&store, &a)), &route).is_ok());
    assert!(reopened.pin(Some((&store, &b)), &route).is_err());
    reopened.update_cloud(|next| {
        next["cloud"]["keys"]["xai"] = token("another-key").into();
        Ok(())
    })?;
    assert!(reopened.pin(Some((&store, &a)), &route).is_err());
    assert!(reopened.save_session(&store, &a, &choice).is_err());
    Ok(())
}
