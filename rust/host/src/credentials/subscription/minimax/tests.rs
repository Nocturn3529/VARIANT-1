use super::*;
use axum::{
    extract::{Form, OriginalUri},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    net::SocketAddr,
    sync::{Arc, Mutex},
};
use tokio::{net::TcpListener, task::JoinHandle, time::timeout};

const WORLD: &str = "minimax-oauth";
const CN: &str = "minimax-oauth-cn";
const WORLD_URI: &str = "https://api.minimax.io/verify";
const CN_URI: &str = "https://api.minimaxi.com/verify";
const MARKER: &str = "synthetic-sensitive-value";
type Fields = BTreeMap<String, String>;

struct Request {
    path: String,
    headers: HeaderMap,
    fields: Fields,
}

struct Fixture {
    address: SocketAddr,
    seen: Arc<Mutex<Vec<Request>>>,
    task: JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn fixture(
    handler: impl Fn(usize, &Fields) -> Response + Send + Sync + Clone + 'static,
) -> Fixture {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let requests = seen.clone();
    let app =
        Router::new().route(
            "/oauth/{operation}",
            post(
                move |OriginalUri(uri): OriginalUri,
                      headers: HeaderMap,
                      Form(fields): Form<Fields>| async move {
                    let mut rows = requests.lock().unwrap();
                    let response = handler(rows.len(), &fields);
                    rows.push(Request {
                        path: uri.to_string(),
                        headers,
                        fields,
                    });
                    response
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

fn grant(fields: &Fields, uri: &str) -> Value {
    json!({"state":fields["state"],"verification_uri":uri,
        "user_code":"ABCD-1234","expired_in":300,"interval":500})
}

fn success() -> Value {
    json!({"status":"success","access_token":"fixture-access","refresh_token":"rotate+/=&%","expired_in":"900"})
}

fn rejected<T>(result: Result<T>) {
    let Err(error) = result else {
        panic!("invalid response was accepted")
    };
    let message = format!("{error:?} {error:#}");
    assert!(!message.contains(MARKER) && !message.contains("http"));
}

#[tokio::test]
async fn region_pkce_exchange_and_refresh_are_bound_to_one_issuer() {
    for (provider, uri) in [(WORLD, WORLD_URI), (CN, CN_URI)] {
        let server = fixture(move |index, fields| {
            Json(match index {
                0 => grant(fields,uri),
                1 => json!({"status":"pending"}),
                2 => success(),
                3 => json!({"status":"success","token_type":"Bearer","access_token":"renewed","expired_in":900}),
                4 => json!({"status":"success","access_token":"second","refresh_token":"rotated","expired_in":900}),
                _ => Value::Null,
            }).into_response()
        }).await;
        let mut pending = request_at(provider, server.address).await.unwrap();
        assert_eq!(pending.verification_uri, uri);
        assert_eq!(pending.user_code, "ABCD-1234");
        assert_eq!(pending.interval, Duration::from_secs(2));
        assert!((1..=300).contains(&pending.expires_in()));
        pending.interval = Duration::from_millis(1);
        let tokens = poll(pending).await.unwrap();
        assert_eq!(tokens.access_token.as_str(), "fixture-access");
        assert_eq!(tokens.refresh_token.as_str(), "rotate+/=&%");
        assert!(tokens.expires_at > now().unwrap());
        let fresh = refresh_at(provider, &tokens.refresh_token, server.address)
            .await
            .unwrap();
        assert_eq!(fresh.access_token.as_str(), "renewed");
        assert_eq!(fresh.refresh_token.as_str(), "rotate+/=&%");
        let rotated = refresh_at(provider, &fresh.refresh_token, server.address)
            .await
            .unwrap();
        assert_eq!(rotated.refresh_token.as_str(), "rotated");

        let requests = server.seen.lock().unwrap();
        assert_eq!(requests.len(), 5);
        for row in &*requests {
            assert_eq!(
                row.headers[header::CONTENT_TYPE],
                "application/x-www-form-urlencoded"
            );
            assert_eq!(row.headers[header::ACCEPT], "application/json");
            assert!(!row.headers.contains_key(header::AUTHORIZATION));
            assert_eq!(row.fields["client_id"], CLIENT_ID);
        }
        assert_eq!(requests[0].path, "/oauth/code");
        assert!(requests[1..].iter().all(|row| row.path == "/oauth/token"));
        let first = &requests[0].fields;
        let second = &requests[1].fields;
        assert_eq!(first.len(), 6);
        assert_eq!(first["code_challenge_method"], "S256");
        assert_eq!(first["response_type"], "code");
        assert_eq!(first["scope"], SCOPE);
        assert_eq!(URL_SAFE_NO_PAD.decode(&first["state"]).unwrap().len(), 16);
        assert_eq!(second.len(), 4);
        assert_eq!(second["user_code"], "ABCD-1234");
        assert_eq!(second["grant_type"], USER_CODE_GRANT);
        let verifier = &second["code_verifier"];
        assert_eq!(URL_SAFE_NO_PAD.decode(verifier).unwrap().len(), 64);
        assert_eq!(
            URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())),
            first["code_challenge"]
        );
        assert_eq!(second, &requests[2].fields);
        assert_eq!(requests[3].fields.len(), 3);
        assert_eq!(requests[3].fields["grant_type"], "refresh_token");
        assert_eq!(requests[3].fields["refresh_token"], "rotate+/=&%");
    }
}

#[tokio::test]
async fn exact_regions_and_verification_destinations_only() {
    for unsupported in [
        "",
        "minimax",
        "MINIMAX-OAUTH",
        " minimax-oauth",
        "minimax-oauth-cn/",
    ] {
        rejected(request(unsupported).await);
        rejected(refresh(unsupported, MARKER).await);
    }
    for address in ["192.0.2.1:80", "127.0.0.1:0"] {
        rejected(request_at(WORLD, address.parse().unwrap()).await);
    }
    let portal = Issuer::new(WORLD).unwrap().portal;
    assert_eq!(portal, "https://api.minimax.io");
    assert_eq!(Issuer::new(CN).unwrap().portal, "https://api.minimaxi.com");
    for valid in [
        WORLD_URI,
        "https://api.minimax.io/oauth/authorize?user_code=ABCD-1234",
    ] {
        verify_uri(portal, valid, "ABCD-1234").unwrap();
    }
    for invalid in [
        CN_URI,
        "http://api.minimax.io/verify",
        "https://api.minimax.io.example.org/verify",
        "https://api.minimax.io@other.invalid/verify",
        "https://name@api.minimax.io/verify",
        "https://api.minimax.io:443/verify",
        "https://api.minimax.io//other.invalid",
        "https://api.minimax.io/verify#token",
        "https://api.minimax.io/%2fother.invalid",
        "https://api.minimax.io/verify?user_code=wrong",
        "https://api.minimax.io/verify?access_token=private",
        "https://api.minimax.io/verify?user_code=ABCD-1234&next=https://other.invalid",
    ] {
        rejected(verify_uri(portal, invalid, "ABCD-1234"));
    }
}

#[tokio::test]
async fn rejects_mismatched_state_region_or_malformed_grants_before_polling() {
    for (key, value) in [
        ("state", json!(MARKER)),
        ("user_code", json!("unsafe\nvalue")),
        ("access_token", json!(MARKER)),
        ("base_resp", json!({"status_code":1,"status_msg":MARKER})),
        ("verification_uri", json!(CN_URI)),
        ("expired_in", json!(0)),
        ("expired_in", json!(86_401)),
    ] {
        let server = fixture(move |_, fields| {
            let mut payload = grant(fields, WORLD_URI);
            payload[key] = value.clone();
            Json(payload).into_response()
        })
        .await;
        rejected(request_at(WORLD, server.address).await);
        assert_eq!(server.seen.lock().unwrap().len(), 1);
    }
    let reflected = fixture(|_, fields| {
        let mut payload = grant(fields, WORLD_URI);
        payload["user_code"] = json!(fields["state"]);
        Json(payload).into_response()
    })
    .await;
    rejected(request_at(WORLD, reflected.address).await);
    let swapped = fixture(|index, fields| {
        let mut payload = if index == 0 {
            grant(fields, WORLD_URI)
        } else {
            success()
        };
        if index != 0 {
            payload["state"] = json!(MARKER);
        }
        Json(payload).into_response()
    })
    .await;
    rejected(poll(request_at(WORLD, swapped.address).await.unwrap()).await);
}

#[tokio::test]
async fn expiry_denial_and_cancellation_end_the_exchange() {
    let waiting = Arc::new(tokio::sync::Notify::new());
    let notify = waiting.clone();
    let server = fixture(move |index, fields| {
        if fields.contains_key("state") {
            let mut authorization = grant(fields, WORLD_URI);
            authorization["interval"] = json!(999_999);
            Json(authorization).into_response()
        } else if index == 2 {
            Json(json!({"status":"error","error":MARKER})).into_response()
        } else {
            notify.notify_one();
            Json(json!({"status":"pending"})).into_response()
        }
    })
    .await;
    let mut expired = request_at(WORLD, server.address).await.unwrap();
    assert_eq!(expired.interval, Duration::from_secs(30));
    expired.deadline = Instant::now();
    rejected(poll(expired).await);
    assert_eq!(server.seen.lock().unwrap().len(), 1);
    let denied = request_at(WORLD, server.address).await.unwrap();
    rejected(poll(denied).await);
    let pending = request_at(WORLD, server.address).await.unwrap();
    let task = tokio::spawn(poll(pending));
    timeout(Duration::from_secs(3), waiting.notified())
        .await
        .unwrap();
    task.abort();
    assert!(task.await.is_err_and(|error| error.is_cancelled()));
    assert_eq!(server.seen.lock().unwrap().len(), 5);
}

#[tokio::test]
async fn redirects_oversized_responses_and_untrusted_error_text_never_escape() {
    let server = fixture(|index, _| match index {
        0 => (
            StatusCode::TEMPORARY_REDIRECT,
            [(header::LOCATION, "/oauth/code")],
            MARKER,
        )
            .into_response(),
        1 => (StatusCode::UNAUTHORIZED, MARKER).into_response(),
        2 => format!("{MARKER}{{").into_response(),
        3 => format!("{}{}", " ".repeat(LIMIT), success()).into_response(),
        4 => axum::body::Body::from_stream(futures_util::stream::iter([
            Ok::<_, std::io::Error>(" ".repeat(LIMIT)),
            Ok(success().to_string()),
        ]))
        .into_response(),
        _ => Json(success()).into_response(),
    })
    .await;
    for _ in 0..5 {
        rejected(refresh_at(WORLD, MARKER, server.address).await);
    }
    assert_eq!(server.seen.lock().unwrap().len(), 5);
}

#[test]
fn expiry_and_success_payloads_require_valid_typed_fields() {
    let at = 1_900_000_000;
    assert_eq!(Number::Integer(300).expiry(at).unwrap(), at + 300);
    assert_eq!(
        Number::Integer((at + 900) * 1000).expiry(at).unwrap(),
        at + 900
    );
    rejected(Number::Integer((at - 1) * 1000).expiry(at));
    rejected(Number::Text(String::from("NaN")).expiry(at));
    for (key, value) in [
        ("token_type", json!("Basic")),
        ("token_type", Value::Null),
        ("status", json!("pending")),
        ("access_token", json!("x\ny")),
        ("access_token", json!("")),
        ("refresh_token", Value::Null),
        ("error", json!(MARKER)),
        ("expired_in", json!(false)),
        ("expired_in", json!(0)),
    ] {
        let mut payload = success();
        payload[key] = value;
        let result = serde_json::from_value::<Reply>(payload)
            .map_err(|_| anyhow!(INVALID))
            .and_then(|row| row.tokens(None));
        rejected(result);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn checked_exchange_seals_tokens_and_refresh_preserves_the_login_only_in_the_same_store() {
    use super::super::{inspect_token, principal, status, Account, Pending};
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let key = root.path().join("fixture.key");
    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&key)
        .unwrap();
    writeln!(file, "{}", fernet::Fernet::generate_key()).unwrap();
    drop(file);
    let server = fixture(|index, fields| {
        Json(if index == 0 {
            grant(fields, WORLD_URI)
        } else {
            success()
        })
        .into_response()
    })
    .await;
    let pending = Pending {
        account: Account::open(WORLD, &key).unwrap(),
        grant: super::super::Grant::UserCode(request_at(WORLD, server.address).await.unwrap()),
    };
    assert_eq!(pending.verification().0, WORLD_URI);
    let row = pending.poll().await.unwrap().finish(WORLD).unwrap();
    let id = principal(WORLD, &row).unwrap();
    assert_eq!(id.len(), 64);
    assert!(principal(CN, &row).is_none());
    assert!(!row.to_string().contains("fixture-access"));
    let at = now().unwrap();
    assert!(status(WORLD, &row, at)["usable"] == false);
    assert!(status(WORLD, &row, at)["disconnect_only"] == true);
    assert!(!status(WORLD, &row, at).to_string().contains("fernet:"));
    assert!(!Account::due(WORLD, &row, at));
    assert!(Account::due(
        WORLD,
        &row,
        row["expires_at"].as_u64().unwrap() - 120
    ));
    let account = Account::open(WORLD, &key).unwrap();
    assert!(
        super::super::with_access(&account.store, WORLD, &row, at, |_| panic!(
            "legacy model access"
        ))
        .is_err()
    );
    assert!(inspect_token(&account.store, WORLD, &row, at, |s| s == "fixture-access").unwrap());
    assert!(inspect_token(&account.store, CN, &row, at, |_| ()).is_err());
    let renewed = refresh_at(WORLD, "fixture-refresh", server.address)
        .await
        .unwrap();
    let next = account.change(renewed, row).unwrap().finish(WORLD).unwrap();
    assert_eq!(principal(WORLD, &next).unwrap(), id);
    let response = refresh_at(WORLD, "fixture-refresh", server.address)
        .await
        .unwrap();
    let saved = Account::open(WORLD, &key)
        .unwrap()
        .change(response, next)
        .unwrap();
    std::fs::write(&key, fernet::Fernet::generate_key()).unwrap();
    assert!(saved.finish(WORLD).is_err());
}
