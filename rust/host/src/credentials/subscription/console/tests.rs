use super::*;
use axum::{
    extract::OriginalUri,
    http::{HeaderMap, Method},
    response::{IntoResponse, Response},
    routing::any,
    Json, Router,
};
use serde_json::{json, Value};
use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
};
use tokio::{net::TcpListener, task::JoinHandle};

const DEVICE: &str = "synthetic-device-code";
const CODE: &str = "ABCD-1234";
const ACCESS: &str = "synthetic-access";
const REFRESH: &str = "synthetic-refresh";
const USER: &str = "user_synthetic";
const ORG: &str = "org_fixture";

struct Record {
    path: String,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
}

struct Fixture {
    address: SocketAddr,
    seen: Arc<Mutex<Vec<Record>>>,
    task: JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn fixture(answer: impl Fn(usize) -> Response + Clone + Send + Sync + 'static) -> Fixture {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let records = seen.clone();
    let app = Router::new().route(
        "/{*path}",
        any(
            move |OriginalUri(uri): OriginalUri,
                  method: Method,
                  headers: HeaderMap,
                  body: Bytes| async move {
                let mut rows = records.lock().unwrap();
                rows.push(Record {
                    path: uri.to_string(),
                    method,
                    headers,
                    body,
                });
                answer(rows.len() - 1)
            },
        ),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async { axum::serve(listener, app).await.unwrap() });
    Fixture {
        address,
        seen,
        task,
    }
}

fn grant() -> Value {
    json!({"device_code":DEVICE,"user_code":CODE,"verification_uri":"device",
        "verification_uri_complete":format!("/console/device?user_code={CODE}"),"expires_in":900,"interval":1})
}

fn approved() -> Value {
    json!({"access_token":ACCESS,"refresh_token":REFRESH,"expires_in":3600,"org_id":ORG})
}

fn user() -> Value {
    json!({"id":USER,"email":"private@example.invalid"})
}

fn orgs() -> Value {
    json!([{"id":ORG,"name":"Synthetic workspace"}])
}

fn reject<T>(result: Result<T>) {
    let Err(error) = result else {
        panic!("accepted invalid Console authorization")
    };
    let text = format!("{error:?} {error:#}");
    for marker in [
        CODE, DEVICE, ACCESS, REFRESH, USER, ORG, "private@", "http://", "https://",
    ] {
        assert!(!text.contains(marker));
    }
}

#[tokio::test]
async fn device_poll_refresh_and_revoke_use_the_pinned_contract() {
    let server = fixture(|i| match i {
        0 => Json(grant()).into_response(),
        1 => (StatusCode::BAD_REQUEST, Json(json!({"error":"authorization_pending"}))).into_response(),
        2 => Json(approved()).into_response(),
        3 | 6 => Json(user()).into_response(),
        4 | 7 => Json(orgs()).into_response(),
        5 => Json(json!({"access_token":"rotated-access","refresh_token":"rotated-refresh","expires_in":3600,"token_type":"Bearer"})).into_response(),
        8 => StatusCode::NO_CONTENT.into_response(),
        _ => StatusCode::BAD_REQUEST.into_response(),
    }).await;

    let mut pending = request_at(server.address).await.unwrap();
    assert_eq!(pending.user_code, CODE);
    assert_eq!(
        pending.verification_uri,
        format!("{VERIFY}?user_code={CODE}")
    );
    assert_eq!(pending.interval, Duration::from_secs(1));
    assert!((1..=600).contains(&pending.expires_in()));
    pending.interval = Duration::from_millis(1);
    let at = now().unwrap();
    let tokens = poll(pending).await.unwrap();
    assert_eq!(tokens.user_id, USER);
    assert_eq!(tokens.org_id.as_deref(), Some(ORG));
    assert_eq!(tokens.access_token.as_str(), ACCESS);
    assert_eq!(tokens.refresh_token.as_str(), REFRESH);
    assert!(tokens.expires_at >= at + 3600);
    let next = refresh_at(
        &tokens.refresh_token,
        tokens.org_id.as_deref(),
        server.address,
    )
    .await
    .unwrap();
    assert_eq!(next.user_id, USER);
    assert_eq!(next.org_id.as_deref(), Some(ORG));
    assert_eq!(next.access_token.as_str(), "rotated-access");
    assert_eq!(next.refresh_token.as_str(), "rotated-refresh");
    revoke_at(&next.refresh_token, server.address)
        .await
        .unwrap();

    let rows = server.seen.lock().unwrap();
    assert_eq!(rows.len(), 9);
    let paths = [
        "auth/device/code",
        "auth/device/token",
        "auth/device/token",
        "api/user",
        "api/orgs",
        "auth/device/token",
        "api/user",
        "api/orgs",
        "auth/oauth/revoke",
    ];
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(row.path, format!("/console/{}", paths[i]));
        assert_eq!(row.headers[header::ACCEPT], "application/json");
        assert_eq!(
            row.headers[header::USER_AGENT],
            "VARIANT-1 opencode-console/0.1.16"
        );
        assert_eq!(row.headers["x-opencode-plugin"], "opencode-console/0.1.16");
        assert!(!row.headers.contains_key("x-org-id"));
        if paths[i].starts_with("api/") {
            assert_eq!(row.method, Method::GET);
            assert!(row.body.is_empty());
            let bearer = if i < 5 {
                "Bearer synthetic-access"
            } else {
                "Bearer rotated-access"
            };
            assert_eq!(row.headers[header::AUTHORIZATION], bearer);
        } else {
            assert_eq!(row.method, Method::POST);
            assert!(!row.headers.contains_key(header::AUTHORIZATION));
            assert_eq!(row.headers[header::CONTENT_TYPE], "application/json");
            let fields: Value = serde_json::from_slice(&row.body).unwrap();
            let expected = match i {
                0 => json!({"client_id":"opencode-console-cli","supports_org_scope":true}),
                1 | 2 => json!({"client_id":CLIENT_ID,"device_code":DEVICE,
                    "grant_type":"urn:ietf:params:oauth:grant-type:device_code"}),
                5 => {
                    json!({"client_id":CLIENT_ID,"refresh_token":REFRESH,"grant_type":"refresh_token"})
                }
                8 => {
                    json!({"client_id":CLIENT_ID,"token":"rotated-refresh","token_type_hint":"refresh_token"})
                }
                _ => unreachable!(),
            };
            assert_eq!(fields, expected);
        }
    }
}

#[test]
fn verification_is_bound_to_the_exact_device_path_and_code() {
    for path in ["device", "/console/device", VERIFY] {
        assert_eq!(verification(path, CODE, false).unwrap(), VERIFY);
        assert_eq!(verification(path, CODE, true).unwrap(), VERIFY);
        for key in ["user_code", "code"] {
            let link = format!("{path}?{key}={CODE}");
            assert_eq!(
                verification(&link, CODE, true).unwrap(),
                format!("{VERIFY}?{key}={CODE}")
            );
            reject(verification(&link, CODE, false));
        }
    }
    for link in [
        "http://opencode.ai/console/device",
        "//opencode.ai/console/device",
        "https://opencode.ai.invalid/console/device",
        "https://opencode.ai:443/console/device",
        "https://private@opencode.ai/console/device",
        "https://opencode.ai/console/login",
        "/console/device#ABCD-1234",
        "/console/../console/device",
        "/console/%64evice",
        "device?code=wrong",
        "device?code=ABCD-1234&user_code=ABCD-1234",
        "device?user_code=ABCD-1234&next=elsewhere",
        "device?device_code=ABCD-1234",
        "device?code=ABCD-1234#secret",
        "device?code=ABCD-1234%00",
        "device?",
    ] {
        reject(verification(link, CODE, true));
    }
    for id in [
        "",
        "../user",
        "name/suffix",
        "name\n",
        "user id",
        ".id",
        "id:",
        &"x".repeat(257),
    ] {
        assert!(!valid_id(id));
    }
    assert!(valid_id("user_9a.b:c-d"));
    reject(Issuer::fixture("127.0.0.1:0".parse().unwrap()));
    reject(Issuer::fixture("192.0.2.9:12345".parse().unwrap()));
}

#[tokio::test]
async fn malformed_or_oversized_device_grants_never_reach_polling() {
    for (field, value) in [
        ("iss", json!("https://opencode.ai/console/")),
        ("issuer", json!("https://other.invalid")),
        ("issuer", Value::Null),
        ("interval", json!(0)),
        ("expires_in", json!(-1)),
        ("expires_in", json!("900")),
        (
            "verification_uri",
            json!("https://other.invalid/console/device"),
        ),
        ("verification_uri_complete", json!("device?code=wrong")),
        ("user_code", json!(DEVICE)),
        ("user_code", json!(format!("prefix-{DEVICE}"))),
        ("user_code", json!("---")),
        ("user_code", json!("code injection")),
        ("user_code", json!("X".repeat(65))),
        ("device_code", json!("")),
        ("access_token", json!(ACCESS)),
        ("error", json!("authorization_pending")),
    ] {
        let mut payload = grant();
        payload["verification_uri_complete"] = json!(VERIFY);
        payload[field] = value;
        let server = fixture(move |_| Json(payload.clone()).into_response()).await;
        reject(request_at(server.address).await);
        assert_eq!(server.seen.lock().unwrap().len(), 1);
    }
    let mut oversized = grant();
    oversized["extra"] = json!("x".repeat(LIMIT));
    let server = fixture(move |_| Json(oversized.clone()).into_response()).await;
    reject(request_at(server.address).await);
    let duplicate = grant()
        .to_string()
        .replacen('{', r#"{"device_code":"other","#, 1);
    let server = fixture(move |_| duplicate.clone().into_response()).await;
    reject(request_at(server.address).await);
}

#[tokio::test]
async fn expired_grants_and_slow_down_do_not_submit_a_late_code() {
    for expired in [true, false] {
        let server = fixture(|i| match i {
            0 => Json(grant()).into_response(),
            _ => Json(json!({"error":"slow_down"})).into_response(),
        })
        .await;
        let mut pending = request_at(server.address).await.unwrap();
        pending.interval = Duration::from_millis(1);
        pending.deadline = Instant::now() + Duration::from_millis(if expired { 0 } else { 100 });
        if expired {
            assert_eq!(pending.expires_in(), 0);
        }
        reject(poll(pending).await);
        assert_eq!(
            server.seen.lock().unwrap().len(),
            if expired { 1 } else { 2 }
        );
    }
}

#[tokio::test]
async fn denial_ambiguity_and_invalid_tokens_stop_without_replay_or_disclosure() {
    for value in [
        json!({"error":"access_denied","error_description":REFRESH}),
        json!({"error":"expired_token"}),
        json!({"error":DEVICE}),
        json!({"error":"authorization_pending","access_token":ACCESS}),
        json!({"access_token":ACCESS,"refresh_token":REFRESH,"expires_in":3600,"issuer":"https://other.invalid"}),
        json!({"access_token":ACCESS,"refresh_token":REFRESH,"expires_in":3600,"token_type":"Basic"}),
        json!({"access_token":ACCESS,"refresh_token":REFRESH,"expires_in":0}),
        json!({"access_token":ACCESS,"expires_in":3600}),
        json!({"access_token":DEVICE,"refresh_token":REFRESH,"expires_in":3600}),
        json!({"access_token":ACCESS,"refresh_token":REFRESH,"expires_in":3600,"org_id":DEVICE}),
        json!({"access_token":ACCESS,"refresh_token":REFRESH,"expires_in":3600,"org_id":format!("org_{ACCESS}")}),
        json!({"access_token":"with\nheader","refresh_token":REFRESH,"expires_in":3600}),
    ] {
        let server = fixture(move |i| match i {
            0 => Json(grant()).into_response(),
            1 => Json(value.clone()).into_response(),
            _ => StatusCode::BAD_REQUEST.into_response(),
        })
        .await;
        let mut pending = request_at(server.address).await.unwrap();
        pending.interval = Duration::from_millis(1);
        reject(poll(pending).await);
        assert_eq!(server.seen.lock().unwrap().len(), 2);
    }
}

#[tokio::test]
async fn scoped_refresh_requires_a_verified_user_and_unambiguous_membership() {
    for (profile, organizations) in [
        (json!({"id":USER}), orgs()),
        (
            json!({"id":"/wrong","email":"private@example.invalid"}),
            orgs(),
        ),
        (json!({"id":USER,"email":""}), orgs()),
        (
            json!({"id":REFRESH,"email":"private@example.invalid"}),
            orgs(),
        ),
        (user(), json!([])),
        (user(), json!([{"id":"other","name":"Synthetic workspace"}])),
        (
            user(),
            json!([{"id":ORG,"name":"One"},{"id":ORG,"name":"Two"}]),
        ),
        (user(), json!([{"id":ORG,"name":""}])),
    ] {
        let server = fixture(move |i| match i {
            0 => Json(json!({"access_token":ACCESS,"refresh_token":REFRESH,"expires_in":3600}))
                .into_response(),
            1 => Json(profile.clone()).into_response(),
            2 => Json(organizations.clone()).into_response(),
            _ => StatusCode::BAD_REQUEST.into_response(),
        })
        .await;
        reject(refresh_at(REFRESH, Some(ORG), server.address).await);
    }
    for scope in [None, Some("org_other")] {
        let server = fixture(|_| Json(approved()).into_response()).await;
        reject(refresh_at(REFRESH, scope, server.address).await);
        assert_eq!(server.seen.lock().unwrap().len(), 1);
    }
    let server = fixture(|i| match i {
        0 => Json(
            json!({"access_token":ACCESS,"refresh_token":REFRESH,"expires_in":3600,"org_id":null}),
        )
        .into_response(),
        1 => Json(user()).into_response(),
        2 => Json(json!([])).into_response(),
        _ => StatusCode::BAD_REQUEST.into_response(),
    })
    .await;
    let tokens = refresh_at(REFRESH, None, server.address).await.unwrap();
    assert_eq!(tokens.user_id, USER);
    assert!(tokens.org_id.is_none());
    assert_eq!(server.seen.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn redirects_and_untrusted_status_codes_never_forward_credentials() {
    fn redirect() -> Response {
        (
            StatusCode::TEMPORARY_REDIRECT,
            [(header::LOCATION, "/unexpected")],
        )
            .into_response()
    }
    let server = fixture(|_| redirect()).await;
    reject(request_at(server.address).await);
    reject(refresh_at(REFRESH, Some(ORG), server.address).await);
    reject(revoke_at(REFRESH, server.address).await);
    assert_eq!(server.seen.lock().unwrap().len(), 3);
    let server = fixture(|i| match i {
        0 => Json(approved()).into_response(),
        _ => redirect(),
    })
    .await;
    reject(refresh_at(REFRESH, Some(ORG), server.address).await);
    assert_eq!(server.seen.lock().unwrap().len(), 2);
    for value in [
        approved(),
        json!({"error":"invalid_grant","error_description":REFRESH}),
    ] {
        let server =
            fixture(move |_| (StatusCode::BAD_REQUEST, Json(value.clone())).into_response()).await;
        reject(refresh_at(REFRESH, Some(ORG), server.address).await);
        assert_eq!(server.seen.lock().unwrap().len(), 1);
    }
}
