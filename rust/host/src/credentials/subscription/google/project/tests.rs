use super::*;
use axum::{
    body::Bytes,
    extract::OriginalUri,
    http::{HeaderMap, Method},
    response::{IntoResponse, Response},
    Json, Router,
};
use std::{
    cell::Cell,
    collections::VecDeque,
    net::SocketAddr,
    sync::{Arc, Mutex},
};
use tokio::{net::TcpListener, task::JoinHandle};

const ACCESS: &str = "synthetic-google-bearer";
const PROJECT: &str = "subscription-project";
const ACCOUNT: &str = "fixture@example.test";
const LOAD: &str = "/v1internal:loadCodeAssist";
const ENROLL: &str = "/v1internal:onboardUser";
const EMAIL: &str = "/oauth2/v1/userinfo?alt=json";
const MODELS: &str = "/v1internal:fetchAvailableModels";

struct Fixture {
    address: SocketAddr,
    requests: Arc<Mutex<Vec<(String, Value, bool)>>>,
    task: JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Fixture {
    fn client(&self) -> Check<'static, impl Fn() -> bool + Send> {
        self.until(usize::MAX)
    }

    fn until(&self, maximum: usize) -> Check<'static, impl Fn() -> bool + Send> {
        let requests = self.requests.clone();
        let mut check =
            Check::new(ACCESS, move || requests.lock().unwrap().len() < maximum).unwrap();
        check.local = Some(self.address);
        check
    }

    fn paths(&self, expected: &[&str]) {
        let records = self.requests.lock().unwrap();
        assert_eq!(
            records
                .iter()
                .map(|(path, _, _)| path.as_str())
                .collect::<Vec<_>>(),
            expected
        );
        assert!(records.iter().all(|(_, _, valid)| *valid));
    }

    fn body(&self, index: usize) -> Value {
        self.requests.lock().unwrap()[index].1.clone()
    }
}

async fn fixture<const N: usize>(replies: [Response; N]) -> Fixture {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let observed = requests.clone();
    let queue = Arc::new(Mutex::new(VecDeque::from(replies)));
    let app = Router::new().fallback(
        move |method: Method, OriginalUri(uri): OriginalUri, headers: HeaderMap, body: Bytes| {
            let queue = queue.clone();
            let observed = observed.clone();
            async move {
                let path = uri.to_string();
                let valid = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|h| h.to_str().ok())
                    == Some("Bearer synthetic-google-bearer")
                    && headers
                        .get(header::USER_AGENT)
                        .and_then(|h| h.to_str().ok())
                        == Some("VARIANT-1/0.1 (Antigravity-compatible Google AI client)")
                    && headers
                        .get(header::CONTENT_TYPE)
                        .and_then(|h| h.to_str().ok())
                        == Some("application/json")
                    && !headers.contains_key(header::COOKIE)
                    && !headers.contains_key("x-goog-api-key")
                    && !headers.contains_key("x-api-key")
                    && if matches!(path.as_str(), LOAD | ENROLL | MODELS) {
                        method == Method::POST && !body.is_empty()
                    } else {
                        method == Method::GET && body.is_empty()
                    };
                observed.lock().unwrap().push((
                    path,
                    serde_json::from_slice(&body).unwrap_or_default(),
                    valid,
                ));
                queue
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or_else(|| StatusCode::BAD_REQUEST.into_response())
            }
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

fn reply(value: Value) -> Response {
    Json(value).into_response()
}

fn paid() -> Response {
    reply(
        json!({"cloudaicompanionProject":PROJECT,"currentTier":{"id":"free-tier"},"paidTier":{"id":"plus-fixture"}}),
    )
}

fn free(project: &str) -> Response {
    reply(json!({"cloudaicompanionProject":project,"currentTier":{"id":"free-tier"}}))
}

fn offered() -> Response {
    reply(json!({"allowedTiers":[{"id":"upgrade"},{"id":"free-tier"}]}))
}

fn rejected<T>(result: Result<T>, uncertain: bool) {
    let Err(error) = result else {
        panic!("unauthorized response accepted")
    };
    assert_eq!(error.is::<EnrollmentUnconfirmed>(), uncertain);
    for marker in [
        ACCESS,
        PROJECT,
        ACCOUNT,
        "private-detail",
        "operations/test",
    ] {
        assert!(!format!("{error:#?}").contains(marker));
    }
}

#[test]
fn project_and_operation_bindings_reject_paths_aliases_and_escapes() {
    assert!(valid_project("subscription-project"));
    assert!(valid_project("project"));
    for bad in [
        "",
        "short",
        "Upper-Case",
        "123456",
        "end-dash-",
        " project",
        "project ",
        "projects/other",
        "https://other.invalid",
        "project?other",
        "abc%2fdef",
        "non-ascii-東京",
        &"a".repeat(31),
    ] {
        assert!(!valid_project(bad));
    }
    assert!(operation_name("operations/job_10-a"));
    for bad in [
        "",
        "operations",
        "/operations/job",
        "operations/",
        "operations/.",
        "operations/..",
        "operations/../user",
        "operations/project/job",
        "operations/a%2Fb",
        "operations/a?b",
        "operations/a#b",
        "operations/a\\b",
        "operations/a:b",
        "operations/a\nb",
    ] {
        assert!(!operation_name(bad));
    }
}

#[tokio::test]
async fn login_uses_paid_tier_and_verified_google_identity_only_after_project_evidence() {
    assert_eq!(BASE, "https://daily-cloudcode-pa.googleapis.com");
    assert_eq!(USER, "https://www.googleapis.com");
    let server = fixture([
        paid(),
        reply(json!({"email":ACCOUNT,"verified_email":true})),
    ])
    .await;
    let identity = server.client().identify(None, false).await.unwrap();
    assert_eq!(identity.project_id, PROJECT);
    assert_eq!(identity.account_id, format!("email:{ACCOUNT}"));
    assert_eq!(identity.tier, "plus-fixture");
    server.paths(&[LOAD, EMAIL]);
    assert_eq!(
        server.body(0),
        json!({"metadata":{"ideType":"ANTIGRAVITY"}})
    );
    for unavailable in [
        (StatusCode::FORBIDDEN, "private-detail").into_response(),
        reply(json!({"email":ACCOUNT,"verified_email":false})),
        reply(json!({"email":ACCOUNT})),
        reply(json!({"id":"malformed/id"})),
        reply(json!({"email":format!("{ACCESS}@example.test")})),
    ] {
        let server = fixture([paid(), unavailable]).await;
        rejected(server.client().identify(None, false).await, false);
        server.paths(&[LOAD, EMAIL]);
    }
}

#[tokio::test]
async fn refresh_scopes_the_second_load_and_refuses_any_changed_project() {
    let server = fixture([
        free(PROJECT),
        free(PROJECT),
        reply(json!({"id":"unchanged-user"})),
    ])
    .await;
    let identity = server.client().identify(Some(PROJECT), true).await.unwrap();
    assert_eq!(identity.project_id, PROJECT);
    assert_eq!(identity.tier, "free-tier");
    assert_eq!(identity.account_id, "id:unchanged-user");
    server.paths(&[LOAD, LOAD, EMAIL]);
    assert_eq!(
        server.body(1),
        json!({"metadata":{"ideType":"ANTIGRAVITY"},"cloudaicompanionProject":PROJECT})
    );
    for expected in [Some(PROJECT), None] {
        let server = fixture([free(PROJECT), free("other-project")]).await;
        rejected(server.client().identify(expected, true).await, false);
        server.paths(&[LOAD, LOAD]);
    }
    let server = fixture([paid()]).await;
    rejected(
        server.client().identify(Some("other-project"), true).await,
        false,
    );
    server.paths(&[LOAD]);
    let denied = json!({"cloudaicompanionProject":PROJECT,"allowedTiers":[{"id":"free-tier"}]});
    let server = fixture([reply(denied.clone()), reply(denied)]).await;
    rejected(server.client().identify(Some(PROJECT), true).await, false);
    server.paths(&[LOAD, LOAD]);
}

#[tokio::test]
async fn missing_consent_wrong_tier_or_stale_attempt_never_enrolls() {
    for (response, approved) in [
        (offered(), false),
        (reply(json!({"allowedTiers":[{"id":"pro-tier"}]})), true),
        (
            reply(json!({"allowedTiers":[{"id":"free-tier"},{"id":"free-tier"}]})),
            true,
        ),
        (
            reply(
                json!({"allowedTiers":[{"id":"free-tier"}],"ineligibleTiers":[{"id":"free-tier","reasonMessage":"private-detail"}]}),
            ),
            true,
        ),
        (
            reply(
                json!({"cloudaicompanionProject":"unsafe/path","allowedTiers":[{"id":"free-tier"}]}),
            ),
            true,
        ),
        (reply(json!({"currentTier":{"id":"free-tier"}})), true),
        (
            reply(json!({"cloudaicompanionProject":PROJECT,"paidTier":{"id":ACCESS}})),
            true,
        ),
        (
            reply(
                json!({"error":{"message":"private-detail"},"allowedTiers":[{"id":"free-tier"}]}),
            ),
            true,
        ),
        (
            (
                StatusCode::TEMPORARY_REDIRECT,
                [(header::LOCATION, ENROLL)],
                ACCESS,
            )
                .into_response(),
            true,
        ),
    ] {
        let server = fixture([response]).await;
        rejected(server.client().identify(None, approved).await, false);
        server.paths(&[LOAD]);
    }
    let server = fixture([offered()]).await;
    rejected(server.until(0).identify(None, true).await, false);
    rejected(
        server.client().identify(Some("invalid/id"), true).await,
        false,
    );
    server.paths(&[]);
    rejected(server.until(1).identify(None, true).await, false);
    server.paths(&[LOAD]);
}

#[tokio::test]
async fn tuple_shaped_metadata_cannot_authorize_tiers_or_confirm_enrollment() {
    for malformed in [
        json!({"cloudaicompanionProject":PROJECT,"paidTier":["plus-fixture"]}),
        json!({"cloudaicompanionProject":PROJECT,"currentTier":["free-tier"]}),
        json!({"allowedTiers":[["free-tier"]]}),
        json!({"allowedTiers":[{"id":"free-tier"}],"ineligibleTiers":[["free-tier"]]}),
        json!([PROJECT,{"id":"plus-fixture"},null,[],[],null]),
    ] {
        let server = fixture([reply(malformed)]).await;
        rejected(server.client().identify(None, true).await, false);
        server.paths(&[LOAD]);
    }
    for malformed in [
        json!({"done":true,"response":[PROJECT,"free-tier",null]}),
        json!({"done":true,"response":{"cloudaicompanionProject":[PROJECT]}}),
        json!({"done":true,"error":[7]}),
        json!([true, null, null, {}]),
    ] {
        let server = fixture([offered(), reply(malformed)]).await;
        rejected(server.client().identify(None, true).await, true);
        server.paths(&[LOAD, ENROLL]);
    }
    let server = fixture([paid(), reply(json!([ACCOUNT, true, null]))]).await;
    rejected(server.client().identify(None, false).await, false);
    server.paths(&[LOAD, EMAIL]);
}

#[tokio::test]
async fn explicit_onboarding_polls_one_pinned_path_then_rechecks_the_free_tier() {
    let server=fixture([
        offered(),
        reply(json!({"name":"operations/test1","done":false})),
        reply(json!({"done":true,"response":{"cloudaicompanionProject":{"id":PROJECT},"tierId":"free-tier"}})),
        free(PROJECT),free(PROJECT),reply(json!({"email":ACCOUNT,"verified_email":true}))
    ]).await;
    let identity = server.client().identify(None, true).await.unwrap();
    assert_eq!(identity.project_id, PROJECT);
    assert_eq!(identity.tier, "free-tier");
    server.paths(&[
        LOAD,
        ENROLL,
        "/v1internal/operations/test1",
        LOAD,
        LOAD,
        EMAIL,
    ]);
    assert_eq!(
        server.body(1),
        json!({"metadata":{"ideType":"ANTIGRAVITY"},"tierId":"free-tier"})
    );
    assert_eq!(server.body(4)["cloudaicompanionProject"], PROJECT);
}

#[tokio::test]
async fn cancellation_after_enrollment_dispatch_preserves_effect_uncertainty() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let consent = super::super::Enrollment::from(true);
    let mut check = Check::new(ACCESS, || true).unwrap();
    check.local = Some(listener.local_addr().unwrap());
    check.approval = consent.clone();
    let task = tokio::spawn(async move { check.request(Route::Enroll).await });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut prefix = [0; 5];
        tokio::io::AsyncReadExt::read_exact(&mut stream, &mut prefix)
            .await
            .unwrap();
        assert_eq!(&prefix, b"POST ");
        assert!(consent.cancel());
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
    })
    .await
    .unwrap();
    assert!(consent.may_have_applied());
    assert!(!consent.begin());
}

#[tokio::test]
async fn failed_listing_does_not_erase_a_completed_enrollment_or_allow_a_second_post() {
    let server=fixture([
        offered(),
        reply(json!({"done":true,"response":{"cloudaicompanionProject":{"id":PROJECT},"tierId":"free-tier"}})),
        free(PROJECT), free(PROJECT), reply(json!({"email":ACCOUNT,"verified_email":true})),
        StatusCode::FORBIDDEN.into_response(),
    ]).await;
    let consent = super::super::Enrollment::from(true);
    assert!(server
        .client()
        .identify(None, consent.clone())
        .await
        .is_ok());
    assert!(server.client().list().await.is_err());
    assert!(consent.cancel() && consent.may_have_applied() && !consent.begin());
    server.paths(&[LOAD, ENROLL, LOAD, LOAD, EMAIL, MODELS]);
}

#[tokio::test]
async fn uncertain_enrollment_never_changes_operation_or_replays_the_post() {
    for (response, uncertain) in [
        ((StatusCode::BAD_GATEWAY, ACCESS).into_response(), true),
        (
            (
                StatusCode::TEMPORARY_REDIRECT,
                [(header::LOCATION, ENROLL)],
                ACCESS,
            )
                .into_response(),
            true,
        ),
        (reply(json!({"name":"operations/../private-detail"})), true),
        (reply(json!({"name":"operations/test?override=1"})), true),
        (
            reply(
                json!({"name":"operations/test","done":true,"error":{"code":7,"message":"private-detail"}}),
            ),
            false,
        ),
        (
            reply(json!({"done":true,"response":{"tierId":"upgrade"}})),
            true,
        ),
        (
            reply(json!({"done":true,"error":{"message":"private-detail"}})),
            true,
        ),
    ] {
        let server = fixture([offered(), response]).await;
        rejected(server.client().identify(None, true).await, uncertain);
        server.paths(&[LOAD, ENROLL]);
    }
    let server = fixture([
        offered(),
        reply(json!({"name":"operations/test"})),
        reply(json!({"done":true,"name":"operations/switched"})),
    ])
    .await;
    rejected(server.client().identify(None, true).await, true);
    server.paths(&[LOAD, ENROLL, "/v1internal/operations/test"]);
    for invalid in [offered(), paid(), free("other-project")] {
        let server = fixture([
            offered(),
            reply(json!({"done":true,"response":{"cloudaicompanionProject":PROJECT}})),
            invalid,
        ])
        .await;
        rejected(server.client().identify(None, true).await, true);
        server.paths(&[LOAD, ENROLL, LOAD]);
    }
}

#[tokio::test]
async fn owner_is_checked_before_verified_identity_and_before_return_even_for_non_sync_callbacks() {
    let server = fixture([paid()]).await;
    let calls = Cell::new(0);
    let mut check = Check::new(ACCESS, move || {
        calls.set(calls.get() + 1);
        calls.get() != 2
    })
    .unwrap();
    check.local = Some(server.address);
    rejected(
        tokio::spawn(check.identify(None, false)).await.unwrap(),
        false,
    );
    server.paths(&[LOAD]);
    let server = fixture([
        paid(),
        reply(json!({"email":ACCOUNT,"verified_email":true})),
    ])
    .await;
    rejected(server.until(2).identify(None, false).await, false);
    server.paths(&[LOAD, EMAIL]);
    let server = fixture([offered(), reply(json!({"done":true}))]).await;
    rejected(server.until(2).identify(None, true).await, true);
    server.paths(&[LOAD, ENROLL]);
}

#[test]
fn catalog_requires_distinct_public_gemini_model_ids_and_ignores_all_other_metadata() {
    let doc = json!({"models":{
        "gemini-z":{"label":ACCESS,"context_length":12345},
        "gemini-A.1_2":{"isInternal":false},
        "gemini-hidden":{"isInternal":true},
        "gemini-internal":{"isInternal":"false"},
        "gemini-private":{"isPublic":false},
        "gemini-other":{"visibility":"internal"},
        "gemini-malformed":[],
        "gemini-tuple":[false,false,true,"public",null,null],
        "gemini-empty":null,
        "gemini-invalid":1.25,
        "gemini-*":{}, "gemini-":{}, "gemini-bad/alias":{},
        " gemini-wrong":{}, "gemini-wrong ":{}, "gemini-wrong?api_key":{}, "other":{}
    }});
    assert_eq!(
        parse(&serde_json::to_vec(&doc).unwrap()).unwrap(),
        [json!({"id":"gemini-A.1_2"}), json!({"id":"gemini-z"})]
    );
    for invalid in [
        "[]",
        "{}",
        r#"{"models":[{"name":"gemini-x"}]}"#,
        r#"{"models":{"gemini-only":{"isInternal":true}}}"#,
        r#"{"models":{"gemini-tuple":[false,false,true,"public",null,null]}}"#,
        r#"{"models":{"gemini-a":{},"gemini-\u0061":{"isInternal":true}}}"#,
        r#"{"models":{"gemini-a":{"isInternal":true,"isInternal":false}}}"#,
        r#"{"models":{"gemini-a":{}},"error":{"message":"private-detail"}}"#,
        r#"{"models":{"gemini-a":{}},"models":{"gemini-b":{}}}"#,
    ] {
        rejected(parse(invalid.as_bytes()), false);
    }
    let mut doc = json!({"models":{}});
    for n in 0..501 {
        doc["models"][format!("gemini-{n}")] = json!({});
    }
    rejected(parse(&serde_json::to_vec(&doc).unwrap()), false);
    rejected(parse(&vec![b' '; MODEL_LIMIT + 1]), false);
}

#[tokio::test]
async fn listing_posts_empty_json_and_rejects_credential_echoes_without_retry() {
    for invalid in ["", "bad token", "injected\nvalue", &"x".repeat(32769)] {
        assert!(Check::new(invalid, || true).is_err());
    }
    let server = fixture([reply(
        json!({"models":{"gemini-fixture":{},"internal":{},"gemini-hidden":{"isInternal":true}}}),
    )])
    .await;
    assert_eq!(
        server.client().list().await.unwrap(),
        [json!({"id":"gemini-fixture"})]
    );
    server.paths(&[MODELS]);
    assert_eq!(server.body(0), json!({}));
    for invalid in [
        reply(json!({"models":{"gemini-fixture":{},"gemini-synthetic-google-bearer":{}}})),
        (StatusCode::FORBIDDEN, ACCESS).into_response(),
        vec![b'x'; MODEL_LIMIT + 1].into_response(),
        (StatusCode::FOUND, [(header::LOCATION, MODELS)], ACCESS).into_response(),
    ] {
        let server = fixture([invalid]).await;
        rejected(server.client().list().await, false);
        server.paths(&[MODELS]);
    }
}
