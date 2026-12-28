use super::*;
use crate::{
    credentials::CredentialStore,
    models::{builtin::CODEX, ModelAccess, ModelCatalog},
};
use serde_json::json;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

const MODEL: &str = "gpt-5.3-codex-spark";
const CHAT: &str = "isolated-codex-conversation";
const CACHE: &str = "variant1-pc-v1-50906af2078afc4b9708e43f6d0934bc839565f5";
const ACCESS: &str = "synthetic-access";
const ACCOUNT: &str = "synthetic-account";
const ORIGIN: &str = "https://chatgpt.com/backend-api/codex";

pub(in crate::models) struct Fixture {
    _dir: tempfile::TempDir,
    pub(super) selector: PathBuf,
    pub(in crate::models) settings: Value,
}

impl Fixture {
    pub(in crate::models) fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("synthetic.key");
        #[cfg(unix)]
        {
            use std::{io::Write, os::unix::fs::OpenOptionsExt};
            let mut file = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&path)
                .unwrap();
            writeln!(file, "{}", fernet::Fernet::generate_key()).unwrap();
        }
        #[cfg(windows)]
        std::fs::write(&path, b"synthetic fixture").unwrap();
        let selector = path.canonicalize().unwrap();
        let store = CredentialStore::open(&selector).unwrap();
        let sealed = store.seal(ACCESS).unwrap();
        let settings = json!({"mode":"cloud","cloud":{
            "provider":CODEX,
            "oauth":{(CODEX):{
                "provider":CODEX,
                "client_id":"app_EMoamEEZ73f0CkXaXp7hrann",
                "account_id":ACCOUNT,"auth_flow":"device_code","managed_external":false,
                "scope":"openid","token_type":"Bearer","access_token":sealed.encoded(),"refresh_token":"",
                "expires_at":SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()+3600
            }}
        },"action_surface":{"support_matrix":[{
            "profile":"trusted-local.v1","provider":CODEX,"model":"gpt-*","adapter":"openai_codex.responses","status":"developer"
        }]}});
        Self {
            _dir: dir,
            selector,
            settings,
        }
    }

    pub(in crate::models) fn access(&self) -> ModelAccess {
        ModelAccess::open(&self.settings, &self.selector)
            .unwrap()
            .inspect_fixture()
    }

    fn profile(&self, access: &ModelAccess, route: &Value) -> ChatProfile {
        let catalog = access.catalog(&self.settings).unwrap();
        let profile = catalog.profile_for(route).unwrap();
        access
            .authenticate(&self.settings, route, profile, CHAT)
            .unwrap()
    }
}

fn route(name: &str) -> Value {
    json!({"mode":"cloud","provider":CODEX,"model":name})
}

fn history() -> Vec<Value> {
    vec![
        json!({"role":"system","content":"system text"}),
        json!({"role":"user","content":"hello"}),
    ]
}

#[test]
fn device_subscription_projects_fixed_header_scope_and_stateless_responses() {
    let fixture = Fixture::new();
    let access = fixture.access();
    let catalog = access.catalog(&fixture.settings).unwrap();
    assert_eq!(
        catalog.default,
        json!({"mode":"cloud","provider":CODEX,"model":MODEL,"reasoning_effort":"xhigh"})
    );
    assert_eq!(catalog.providers[0]["name"], "OpenAI Codex (ChatGPT OAuth)");
    assert_eq!(catalog.providers[0]["supports_vision"], true);
    assert_eq!(
        catalog.resolve(&catalog.default).unwrap().limit,
        Some(128000)
    );
    let pending = catalog.profile_for(&catalog.default).unwrap();
    assert!(pending.needs_credential());
    assert_eq!(pending.adapter(), "openai_codex.responses");
    assert_eq!(pending.base_url(), ORIGIN);
    assert_eq!(pending.endpoint(), Endpoint::Responses);
    assert!(pending
        .prepare(&history(), &ChatOptions::default())
        .is_err());
    let profile = fixture.profile(&access, &catalog.default);
    let options = ChatOptions {
        ipython: true,
        json_mode: true,
        ..Default::default()
    };
    let request = profile.prepare(&history(), &options).unwrap();
    assert_eq!(
        request.url,
        "https://chatgpt.com/backend-api/codex/responses"
    );
    let headers = &request.headers;
    assert_eq!(headers["originator"], "VARIANT-1");
    assert_eq!(headers["user-agent"], "VARIANT-1/0.1.0");
    assert_eq!(headers["authorization"], "Bearer synthetic-access");
    assert_eq!(headers["chatgpt-account-id"], ACCOUNT);
    assert_eq!(headers["session_id"], CACHE);
    assert_eq!(headers["content-type"], "application/json");
    assert_eq!(headers["accept"], "text/event-stream");
    assert!(!headers.contains_key("x-api-key"));
    for key in ["authorization", "session_id", "chatgpt-account-id"] {
        assert!(headers[key].is_sensitive());
    }
    let payload = &request.payload;
    assert_eq!(payload["prompt_cache_key"], CACHE);
    assert_eq!(payload["instructions"], "system text");
    assert_eq!(payload["model"], MODEL);
    assert_eq!(payload["store"], false);
    assert_eq!(payload["stream"], true);
    assert_eq!(payload["input"][0]["content"][0]["text"], "hello");
    assert_eq!(
        payload["reasoning"],
        json!({"effort":"xhigh","summary":"auto"})
    );
    assert_eq!(payload["include"], json!(["reasoning.encrypted_content"]));
    assert_eq!(payload["tools"][0]["name"], "ipython");
    assert_eq!(payload["tool_choice"], "auto");
    assert_eq!(payload["parallel_tool_calls"], true);
    for key in [
        "text",
        "messages",
        "temperature",
        "top_p",
        "max_tokens",
        "max_output_tokens",
        "max_completion_tokens",
        "reasoning_effort",
    ] {
        assert!(payload.get(key).is_none(), "{key}");
    }
    let public = format!(
        "{headers:?} {payload} {} {}",
        catalog.providers,
        profile.projection_route(CODEX, "")
    );
    for value in [CHAT, ACCOUNT, ACCESS, "device_code", "fernet:", "dpapi:"] {
        assert!(!public.contains(value));
    }
    let client = access.client().unwrap();
    assert!(request.validated_url(client.identity.as_ref()).is_ok());
    assert!(request.validated_url(client.identity.as_ref()).is_err());
}

#[test]
fn device_lists_and_shared_provider_paths_cannot_broaden_qualification() {
    let mut fixture = Fixture::new();
    assert!(!ChatProfile::builtin_providers().any(|name| name == CODEX));
    assert!(ChatProfile::builtin(CODEX, MODEL).is_err());
    assert!(ChatProfile::builtin_loopback(CODEX, MODEL, "http://127.0.0.1:1831").is_err());
    assert!(!ModelAccess::permits_shared_key(&json!({}), CODEX));
    assert!(ModelCatalog::from_settings(&fixture.settings)
        .unwrap()
        .is_empty());
    let original = fixture.settings.clone();
    for (field, value) in [
        ("auth_flow", json!("codex_cli")),
        ("managed_external", json!(true)),
        ("client_id", json!("different")),
        ("provider", json!("openai")),
        ("account_id", json!("bad\nid")),
        ("expires_at", json!(1)),
    ] {
        fixture.settings = original.clone();
        fixture.settings["cloud"]["oauth"][CODEX][field] = value;
        let access = fixture.access();
        assert!(access.catalog(&fixture.settings).unwrap().is_empty());
        assert!(access
            .subscription_discovery(&fixture.settings, CODEX)
            .is_err());
    }
    fixture.settings = original.clone();
    fixture.settings["cloud"]["provider_options"][CODEX] = json!({"base_url":ORIGIN});
    assert!(fixture
        .access()
        .catalog(&fixture.settings)
        .unwrap()
        .is_empty());
    fixture.settings = original.clone();
    fixture.settings["action_surface"]["support_matrix"] = json!([]);
    assert!(fixture
        .access()
        .catalog(&fixture.settings)
        .unwrap()
        .is_empty());
    fixture.settings = original.clone();
    fixture.settings["action_surface"]["support_matrix"][0]["adapter"] = json!("openai.responses");
    assert!(fixture
        .access()
        .catalog(&fixture.settings)
        .unwrap()
        .is_empty());
    fixture.settings = original;
    fixture.settings["action_surface"]["support_matrix"][0]["model"] = json!("*");
    fixture.settings["action_surface"]["support_matrix"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "profile":"trusted-local.v1","model":"gpt-denied","status":"blocked"
        }));
    fixture.settings["cloud"]["provider_options"][CODEX] = json!({"models":[
        MODEL,"gpt-live","gpt-denied","gpt-","gpt-../path","claude-3","o3","other"
    ]});
    assert_eq!(
        fixture.access().catalog(&fixture.settings).unwrap().len(),
        2
    );
}

#[test]
fn account_scope_is_pinned_even_when_no_id_header_is_required() {
    let mut fixture = Fixture::new();
    let access = fixture.access();
    let old = fixture.profile(&access, &route(MODEL));
    let id = old.wire_identity(CODEX, "forged");
    fixture.settings["cloud"]["oauth"][CODEX]["account_id"] = json!("");
    let fresh = fixture.access();
    let pending = access.catalog(&fixture.settings).unwrap();
    assert!(pending.is_empty());
    let profile = fixture.profile(&fresh, &route(MODEL));
    assert_ne!(profile.wire_identity(CODEX, "forged"), id);
    assert_eq!(
        profile.wire_identity(CODEX, ACCOUNT),
        profile.wire_identity(CODEX, "")
    );
    let request = profile
        .prepare(&history(), &ChatOptions::default())
        .unwrap();
    assert!(!request.headers.contains_key("chatgpt-account-id"));
    let mut other = route(MODEL);
    other["account_id"] = json!(ACCOUNT);
    assert!(fresh
        .catalog(&fixture.settings)
        .unwrap()
        .profile_for(&other)
        .is_none());
}

#[test]
fn codex_efforts_and_internal_minima_are_per_model_and_per_request() {
    let mut fixture = Fixture::new();
    fixture.settings["cloud"]["provider_options"][CODEX] =
        json!({"models":[MODEL,"gpt-5.6-luna","gpt-5.5","gpt-6-astra"]});
    let access = fixture.access();
    let catalog = access.catalog(&fixture.settings).unwrap();
    for (model, normal, minimum, context) in [
        (MODEL, "xhigh", "low", 128_000),
        ("gpt-5.6-luna", "max", "none", 272_000),
        ("gpt-5.5", "xhigh", "none", 272_000),
        ("gpt-6-astra", "xhigh", "low", 128_000),
    ] {
        let selected = route(model);
        let profile = fixture.profile(&access, &selected);
        assert_eq!(profile.default_reasoning_effort(), Some(normal));
        assert_eq!(catalog.resolve(&selected).unwrap().limit, Some(context));
        let mut max = route(model);
        max["reasoning_effort"] = json!("max");
        assert_eq!(
            catalog.normalized_route(&max).is_some(),
            model == "gpt-5.6-luna"
        );
        let mut options = ChatOptions {
            reasoning_budget: Some(0),
            json_mode: true,
            ..Default::default()
        };
        let minimum_body = profile.prepare(&history(), &options).unwrap().payload;
        assert_eq!(minimum_body["reasoning"], json!({"effort":minimum}));
        assert_eq!(minimum_body["text"]["format"]["type"], "json_object");
        assert!(minimum_body.get("include").is_none());
        assert!(minimum_body.get("max_output_tokens").is_none());
        options.ipython = true;
        let tools = profile.prepare(&history(), &options).unwrap().payload;
        assert_eq!(tools.get("include").is_some(), minimum != "none");
        options.reasoning_budget = None;
        let regular = profile.prepare(&history(), &options).unwrap().payload;
        assert_eq!(regular["reasoning"]["effort"], normal);
        assert_eq!(regular["reasoning"]["summary"], "auto");
    }
}

#[test]
fn content_and_session_tampering_is_rejected_before_any_transport() {
    let fixture = Fixture::new();
    let access = fixture.access();
    let client = access.client().unwrap();
    let profile = fixture.profile(&access, &route(MODEL));
    for key in ["store", "max_output_tokens", "top_p", "prompt_cache_key"] {
        let mut request = profile
            .prepare(&history(), &ChatOptions::default())
            .unwrap();
        request.payload[key] = json!(true);
        assert!(request.validated_url(client.identity.as_ref()).is_err());
    }
    let mut request = profile
        .prepare(&history(), &ChatOptions::default())
        .unwrap();
    request
        .headers
        .insert("session_id", HeaderValue::from_static("untrusted"));
    assert!(request.validated_url(client.identity.as_ref()).is_err());
    let mut request = profile
        .prepare(&history(), &ChatOptions::default())
        .unwrap();
    request.url = format!("{ORIGIN}/v1/responses");
    assert!(request.validated_url(client.identity.as_ref()).is_err());
    let intact = profile
        .prepare(&history(), &ChatOptions::default())
        .unwrap();
    assert!(intact.validated_url(client.identity.as_ref()).is_ok());
}

#[test]
fn known_value_collisions_cannot_rewrite_the_route_cache_or_tool_controls() {
    for overlap in [MODEL, CACHE, "ipython", "auto"] {
        let mut fixture = Fixture::new();
        fixture.settings["cloud"]["keys"]["other"] = json!(format!("plain:{overlap}"));
        let access = fixture.access();
        let profile = fixture
            .profile(&access, &route(MODEL))
            .with_cloud_checks(&fixture.settings, Some(&fixture.selector), None, None)
            .unwrap();
        let options = ChatOptions {
            ipython: true,
            ..Default::default()
        };
        assert!(matches!(
            profile.prepare(&history(), &options),
            Err(ResponseError::SecretEgress)
        ));
    }
}

#[tokio::test]
async fn only_private_continuation_can_insert_opaque_items_after_validation() {
    use crate::models::{Disposition, ResponsesReplay};
    let fixture = Fixture::new();
    let access = fixture.access();
    let authenticated = || {
        fixture
            .profile(&access, &route(MODEL))
            .with_cloud_checks(&fixture.settings, Some(&fixture.selector), None, None)
            .unwrap()
    };
    let profile = authenticated();
    let mut messages = history();
    let replay = ResponsesReplay::default();
    let options = ChatOptions {
        ipython: true,
        ..Default::default()
    };
    let first = profile
        .prepare_with_replay(&messages, &options, &replay)
        .unwrap();
    let client = access.client().unwrap();
    first.validated_url(client.identity.as_ref()).unwrap();
    let private = "test-only-opaque-service-data";
    let raw = json!({"type":"response.completed","response":{
        "status":"completed","id":"resp_local","output":[
            {"type":"reasoning","id":"rs_fixture","encrypted_content":private},
            {"type":"function_call","id":"fc_local","call_id":"call_one","name":"ipython",
             "status":"completed","arguments":json!({"code":"1"}).to_string()}
        ]
    }});
    let wire = reqwest::Body::from(format!("event: response\ndata: {raw}\r\n\r\n"));
    let (events, mut emitted) = tokio::sync::mpsc::channel(16);
    let receipt = first.response_receipt();
    let mut turn = response::read_observed(
        axum::http::Response::new(wire).into(),
        first.endpoint,
        events,
        std::future::pending(),
        first.receipt,
    )
    .await
    .unwrap();
    assert_eq!(turn.disposition, Disposition::Tools);
    assert_eq!(turn.tool_calls.len(), 1);
    assert!(!format!("{turn:?}").contains(private));
    assert!(!json!(turn).to_string().contains(private));
    assert!(!receipt.borrow().to_string().contains(private));
    while let Ok(event) = emitted.try_recv() {
        assert!(!format!("{event:?}").contains(private));
    }
    first.continuation.unwrap().record(&mut turn).unwrap();
    assert!(!turn.tool_calls[0].provider_replay["responses"]
        .to_string()
        .contains(private));
    messages.push(turn.assistant_message());
    messages.push(turn.tool_calls[0].result_message("1"));
    assert!(!json!(messages).to_string().contains(private));
    let profile = authenticated();
    let second = profile
        .prepare_with_replay(&messages, &options, &replay)
        .unwrap();
    assert!(!second.payload.to_string().contains(private));
    second.validated_url(client.identity.as_ref()).unwrap();
    let mut outbound = second.payload.clone();
    second
        .continuation
        .as_ref()
        .unwrap()
        .apply(&mut outbound)
        .unwrap();
    let items = outbound["input"].as_array().unwrap();
    let position = items
        .iter()
        .position(|item| item["type"] == "function_call")
        .unwrap();
    assert_eq!(items[position - 1]["encrypted_content"], private);
    assert_eq!(
        items
            .iter()
            .filter(|item| item["type"] == "reasoning")
            .count(),
        1
    );
    assert!(!second
        .response_receipt()
        .borrow()
        .to_string()
        .contains(private));
    assert!(profile
        .prepare_with_replay(&messages, &options, &replay)
        .is_err());
}

#[test]
fn codex_reserves_worker_and_summary_space_without_sending_output_caps() {
    use crate::models::{RequestKind, RequestPolicy};
    let fixture = Fixture::new();
    let access = fixture.access();
    for (kind, limit) in [(RequestKind::Worker, 1024), (RequestKind::Compaction, 1900)] {
        let plan = RequestPolicy::from_settings(&Value::Null)
            .preflight(kind, false, None, &history(), None)
            .unwrap();
        assert_eq!(plan.output_reserve, limit);
        let payload = fixture
            .profile(&access, &route(MODEL))
            .prepare(&history(), &plan.options)
            .unwrap()
            .payload;
        for key in ["max_tokens", "max_output_tokens", "max_completion_tokens"] {
            assert!(payload.get(key).is_none());
        }
    }
}
