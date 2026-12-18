use super::*;
use reqwest::Method;

const BEARER: &str = "synthetic-scope-09";

fn profile() -> ChatProfile {
    ChatProfile::subscription(google_ai::PROVIDER, "gemini-fixture")
        .unwrap()
        .with_api_key(BEARER)
        .unwrap()
}

fn client() -> Client {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .build()
        .unwrap()
}

#[test]
fn cloud_code_assist_uses_only_pinned_bearer_post_with_empty_object() {
    let profile = profile();
    assert_eq!(profile.endpoint(), Endpoint::Gemini);
    let listing = Discovery::new(profile, None).unwrap();
    assert!(listing.grant.is_none());
    let request = listing.request(&client()).unwrap().build().unwrap();
    assert_eq!(request.method(), Method::POST);
    assert_eq!(
        request.url().as_str(),
        "https://daily-cloudcode-pa.googleapis.com/v1internal:fetchAvailableModels"
    );
    assert_eq!(request.body().unwrap().as_bytes().unwrap(), b"{}");
    let headers = request.headers();
    assert_eq!(headers.len(), 4);
    assert_eq!(
        headers[USER_AGENT],
        "VARIANT-1/0.1 (Antigravity-compatible Google AI client)"
    );
    assert_eq!(headers[CONTENT_TYPE], "application/json");
    assert_eq!(headers[ACCEPT], "application/json");
    assert_eq!(headers[AUTHORIZATION], "Bearer synthetic-scope-09");
    assert!(headers[AUTHORIZATION].is_sensitive());
    assert!(!format!("{headers:?}").contains(BEARER));
}

#[test]
fn google_admission_rejects_credential_confusion_and_destination_changes() {
    let anonymous = ChatProfile::subscription(google_ai::PROVIDER, "gemini-fixture").unwrap();
    assert!(Discovery::new(anonymous, None).is_err());
    let valid = profile();
    let mut wrong = valid.clone();
    wrong.base_url = "https://other.invalid".into();
    assert!(Discovery::new(wrong, None).is_err());
    let mut wrong = valid.clone();
    wrong.url = "https://other.invalid/v1internal:streamGenerateContent".into();
    assert!(Discovery::new(wrong, None).is_err());
    for (key, value) in [
        ("x-goog-api-key", "extra"),
        ("x-api-key", "extra"),
        ("accept", "text/event-stream"),
        ("user-agent", "other"),
        ("content-type", "text/plain"),
    ] {
        let mut changed = valid.clone();
        changed.headers.insert(key, HeaderValue::from_static(value));
        assert!(Discovery::new(changed, None).is_err());
    }
    for (header, sensitive) in [
        ("Bearer synthetic-scope-09", false),
        ("Bearer ", true),
        ("Bearer extra token", true),
        ("Basic alternate", true),
    ] {
        let mut changed = valid.clone();
        let mut auth = HeaderValue::from_static(header);
        auth.set_sensitive(sensitive);
        changed.headers.insert(AUTHORIZATION, auth);
        assert!(Discovery::new(changed, None).is_err());
    }
    let mut changed = Discovery::new(valid, None).unwrap();
    let client = client();
    changed.target = "http://127.0.0.1:1/v1internal:fetchAvailableModels".into();
    assert!(changed.request(&client).is_none());
    changed.target = google_ai::LIST.into();
    changed.endpoint = Endpoint::Cloud;
    assert!(changed.request(&client).is_none());
    changed.endpoint = Endpoint::Gemini;
    changed
        .headers
        .append(AUTHORIZATION, HeaderValue::from_static("Bearer other"));
    assert!(changed.request(&client).is_none());
}

#[test]
fn only_sanitized_visible_model_ids_survive_subscription_listing() {
    let listing = Discovery::new(profile(), None).unwrap();
    let data = json!({"models":{
        "gemini-b":{"displayName":BEARER, "inputTokenLimit":12345},
        "gemini-a":{"isInternal":false},
        "gemini-private":{"isInternal":true},
        "gemini-more":{"isPublic":false},
        "gemini-hidden":{"isHidden":true},
        "unrelated":{}
    }});
    let decode = |value: Value| listing.details(&serde_json::to_vec(&value).unwrap());
    assert_eq!(
        decode(data),
        Some(vec![json!({"id":"gemini-a"}), json!({"id":"gemini-b"})])
    );
    for bad in [
        json!({"models":{"gemini-safe":{}, "gemini-synthetic-scope-09":{}}}),
        json!({"models":{"gemini-private":{"isInternal":true}}}),
        json!({"models":{}}),
        json!({"models":[{"name":"models/gemini-a","supportedGenerationMethods":["generateContent"]}]}),
        json!({"data":[{"id":"gemini-a"}]}),
        json!({"error":{"message":BEARER},"models":{"gemini-a":{}}}),
    ] {
        assert!(decode(bad).is_none());
    }
    assert!(listing
        .details(br#"{"models":{"gemini-a":{},"gemini-a":{}}}"#)
        .is_none());
}

#[test]
fn ordinary_gemini_remains_a_get_with_its_own_key_header() {
    let profile = ChatProfile::builtin_loopback(
        "gemini",
        "gemini-fixture",
        "http://127.0.0.1:1711/gemini/v1beta",
    )
    .unwrap();
    let listing = Discovery::new(profile, Some(BEARER)).unwrap();
    let request = listing.request(&client()).unwrap().build().unwrap();
    assert_eq!(request.method(), Method::GET);
    assert_eq!(
        request.url().as_str(),
        "http://127.0.0.1:1711/gemini/v1beta/models?pageSize=100"
    );
    assert!(request.body().is_none());
    assert!(request.headers()["x-goog-api-key"].is_sensitive());
    assert!(!request.headers().contains_key(AUTHORIZATION));
}
