use super::*;
use crate::{
    credentials::subscription::{self, CHATGPT},
    models::{chatgpt, ModelAccess, ResponsesReplay},
};
use serde_json::json;

fn setup() -> (codex_tests::Fixture, ModelAccess, Value) {
    let mut fixture = codex_tests::Fixture::new();
    let rows = json!([{"id":"gpt-demo","label":"GPT Demo","context_length":150000,
        "vision":true,"supports_reasoning_summaries":true,
        "reasoning":{"supported":true,"effort":["low","high"],"default":{"type":"effort","value":"low"}}}]);
    let row = subscription::chatgpt::fixture(&fixture.selector, "synthetic-test-access", rows);
    fixture.settings = json!({"mode":"cloud","cloud":{"provider":CHATGPT,"oauth":{(CHATGPT):row}}});
    let access = fixture.access();
    let route =
        json!({"mode":"cloud","provider":CHATGPT,"model":"gpt-demo","reasoning_effort":"high"});
    (fixture, access, route)
}

fn request(settings: &Value, access: &ModelAccess, route: &Value) -> PreparedChatRequest {
    let catalog = access.catalog(settings).unwrap().direct_routes();
    let pending = catalog.profile_for(route).unwrap();
    assert!(pending.clone().with_api_key("unrelated-api-key").is_err());
    let profile = access
        .authenticate(settings, route, pending, "synthetic-chat")
        .unwrap();
    profile
        .prepare_interactive(
            &[json!({"role":"user","content":"hello"})],
            &ChatOptions {
                ipython: true,
                ..Default::default()
            },
            &ResponsesReplay::default(),
        )
        .unwrap()
}

#[test]
fn verified_plan_is_a_direct_single_use_stream_with_no_borrowed_identity() {
    let (fixture, access, route) = setup();
    let catalog = access.catalog(&fixture.settings).unwrap().direct_routes();
    assert_eq!(catalog.resolve(&route).unwrap().limit, Some(150000));
    assert_eq!(catalog.providers[0]["models"][0]["label"], "GPT Demo");
    assert!(access
        .subscription_discovery(&fixture.settings, CHATGPT)
        .is_ok());
    let req = request(&fixture.settings, &access, &route);
    assert_eq!(req.url, chatgpt::RESPONSES);
    assert_eq!(req.headers[AUTHORIZATION], "Bearer synthetic-test-access");
    assert!(req.headers[AUTHORIZATION].is_sensitive());
    assert_eq!(req.headers["user-agent"], "VARIANT-1");
    for key in [
        "chatgpt-account-id",
        "originator",
        "session_id",
        "x-api-key",
    ] {
        assert!(!req.headers.contains_key(key));
    }
    assert_eq!(req.payload["model"], "gpt-demo");
    assert_eq!(req.payload["reasoning"]["effort"], "high");
    assert_eq!(req.payload["reasoning"]["summary"], "auto");
    assert_eq!(req.payload["store"], false);
    assert_eq!(req.payload["stream"], true);
    let client = access.client().unwrap();
    assert!(req.validated_url(client.identity.as_ref()).is_ok());
    assert!(req.validated_url(client.identity.as_ref()).is_err());
}

#[test]
fn account_choices_cannot_escape_their_grant_or_destination() {
    let (fixture, access, route) = setup();
    let catalog = access.catalog(&fixture.settings).unwrap().direct_routes();
    for (field, value) in [
        ("provider", "openai"),
        ("model", "unlisted"),
        ("reasoning_effort", "medium"),
    ] {
        let mut wrong = route.clone();
        wrong[field] = value.into();
        assert!(catalog.profile_for(&wrong).is_none(), "{field}");
    }
    let client = access.client().unwrap();
    let mut req = request(&fixture.settings, &access, &route);
    req.payload["store"] = true.into();
    assert!(req.validated_url(client.identity.as_ref()).is_err());
    req.payload["store"] = false.into();
    req.url = "https://example.invalid/v1/responses".into();
    assert!(req.validated_url(client.identity.as_ref()).is_err());
    req.url = chatgpt::RESPONSES.into();
    req.headers.insert(
        AUTHORIZATION,
        HeaderValue::from_static("Bearer unrelated-api-key"),
    );
    assert!(req.validated_url(client.identity.as_ref()).is_err());
    let req = request(&fixture.settings, &access, &route);
    access.retire();
    assert!(req.validated_url(client.identity.as_ref()).is_err());
}

#[test]
fn legacy_and_unverified_plan_rows_never_appear_in_the_live_picker() {
    let legacy = codex_tests::Fixture::new();
    let access = legacy.access();
    let catalog = access.catalog(&legacy.settings).unwrap().direct_routes();
    assert_eq!(catalog.providers, json!([]));
    assert!(catalog.default.is_null());
    let (mut fixture, _, route) = setup();
    fixture.settings["cloud"]["oauth"][CHATGPT]["workspace_models"][0]["id"] = "unlisted".into();
    let mut other = route.clone();
    other["model"] = "unlisted".into();
    let catalog = fixture
        .access()
        .catalog(&fixture.settings)
        .unwrap()
        .direct_routes();
    assert!(catalog.resolve(&route).is_none());
    assert!(catalog.resolve(&other).is_none());
}
