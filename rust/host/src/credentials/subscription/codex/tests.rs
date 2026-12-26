use super::*;
use axum::{
    extract::OriginalUri,
    http::HeaderMap,
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use serde_json::{json, Value};
use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
};
use tokio::{net::TcpListener, task::JoinHandle};

const PROVIDER: &str = "openai-codex";
const SENSITIVE: &str = "synthetic-private-value";
const VERIFIER: &str = "0123456789abcdef0123456789abcdef0123456789abcdef";
type Fields = BTreeMap<String, String>;

struct Record {
    path: String,
    mime: String,
    fields: Fields,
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
        post(
            move |OriginalUri(path): OriginalUri, headers: HeaderMap, body: Bytes| async move {
                assert_eq!(headers[header::ACCEPT], "application/json");
                assert!(!headers.contains_key(header::AUTHORIZATION));
                let mime = headers[header::CONTENT_TYPE].to_str().unwrap().to_owned();
                let fields = if mime == "application/json" {
                    serde_json::from_slice(&body).unwrap()
                } else {
                    let raw = std::str::from_utf8(&body).unwrap();
                    reqwest::Url::parse(&format!("http://127.0.0.1/?{raw}"))
                        .unwrap()
                        .query_pairs()
                        .into_owned()
                        .collect()
                };
                let mut rows = records.lock().unwrap();
                rows.push(Record {
                    path: path.to_string(),
                    mime,
                    fields,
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
    json!({"device_auth_id":SENSITIVE,"user_code":"ABCD-1234","interval":"1","expires_in":"900",
        "verification_uri":"https://other.invalid/verify","token_url":"https://other.invalid/token"})
}

fn approved() -> Value {
    json!({"authorization_code":"synthetic+code%&=","code_verifier":VERIFIER,
        "code_challenge":URL_SAFE_NO_PAD.encode(Sha256::digest(VERIFIER.as_bytes())),
        "redirect_uri":"https://other.invalid/callback"})
}

fn jwt(account: &str, expires: u64) -> String {
    let payload =
        json!({"exp":expires,"https://api.openai.com/auth":{"chatgpt_account_id":account}});
    format!(
        "fixture.{}.synthetic",
        URL_SAFE_NO_PAD.encode(payload.to_string())
    )
}

fn token(value: Value) -> Result<Tokens> {
    serde_json::from_value::<Reply>(value)
        .map_err(|_| anyhow!(INVALID))?
        .tokens(None)
}

fn reject<T>(result: Result<T>) {
    let Err(error) = result else {
        panic!("accepted invalid authorization")
    };
    let text = format!("{error:?} {error:#}");
    for marker in [
        SENSITIVE,
        VERIFIER,
        "ABCD-1234",
        "synthetic+code",
        "https://",
        "http://",
        "fixture.",
    ] {
        assert!(!text.contains(marker));
    }
}

#[tokio::test]
async fn fixed_device_protocol_preserves_pkce_and_refresh_rotation() {
    let expiry = now().unwrap() + 7200;
    let server = fixture(move |index| match index {
        0 => Json(grant()).into_response(),
        1 => StatusCode::FORBIDDEN.into_response(),
        2 => StatusCode::NOT_FOUND.into_response(),
        3 => Json(approved()).into_response(),
        4 => Json(
            json!({"access_token":jwt("acct-1",expiry),"refresh_token":"rotate+/=&%",
            "scope":"openid profile","expires_in":2}),
        )
        .into_response(),
        5 => Json(json!({"access_token":"renewed","expires_in":"300","account_id":"acct-1"}))
            .into_response(),
        6 => Json(json!({"access_token":"second","refresh_token":"rotated","expires_in":3600}))
            .into_response(),
        _ => StatusCode::BAD_REQUEST.into_response(),
    })
    .await;
    let mut pending = request_at(PROVIDER, server.address).await.unwrap();
    assert_eq!(
        pending.verification_uri,
        "https://auth.openai.com/codex/device"
    );
    assert_eq!(pending.user_code, "ABCD-1234");
    assert_eq!(pending.interval, Duration::from_secs(3));
    assert!((1..=900).contains(&pending.expires_in()));
    pending.interval = Duration::from_millis(1);
    let tokens = poll(pending).await.unwrap();
    assert_eq!(tokens.expires_at, expiry);
    assert_eq!(tokens.scope.as_str(), "openid profile");
    assert_eq!(tokens.account_id.as_str(), "acct-1");
    assert_eq!(tokens.refresh_token.as_str(), "rotate+/=&%");
    let refreshed = refresh_at(PROVIDER, &tokens.refresh_token, server.address)
        .await
        .unwrap();
    assert_eq!(refreshed.access_token.as_str(), "renewed");
    assert_eq!(refreshed.refresh_token.as_str(), "rotate+/=&%");
    assert_eq!(refreshed.account_id.as_str(), "acct-1");
    let rotated = refresh_at(PROVIDER, &refreshed.refresh_token, server.address)
        .await
        .unwrap();
    assert_eq!(rotated.refresh_token.as_str(), "rotated");

    let records = server.seen.lock().unwrap();
    assert_eq!(records.len(), 7);
    assert_eq!(records[0].path, "/api/accounts/deviceauth/usercode");
    assert_eq!(records[0].fields.len(), 1);
    assert_eq!(records[0].fields["client_id"], CLIENT_ID);
    assert!(records[..4]
        .iter()
        .all(|row| row.mime == "application/json"));
    for row in &records[1..4] {
        assert_eq!(row.path, "/api/accounts/deviceauth/token");
        assert_eq!(row.fields.len(), 2);
        assert_eq!(row.fields["device_auth_id"], SENSITIVE);
        assert_eq!(row.fields["user_code"], "ABCD-1234");
    }
    for row in &records[4..] {
        assert_eq!(row.path, "/oauth/token");
        assert_eq!(row.mime, "application/x-www-form-urlencoded");
        assert_eq!(row.fields["client_id"], CLIENT_ID);
    }
    let exchange = &records[4].fields;
    assert_eq!(exchange.len(), 5);
    assert_eq!(exchange["grant_type"], "authorization_code");
    assert_eq!(exchange["code"], "synthetic+code%&=");
    assert_eq!(exchange["code_verifier"], VERIFIER);
    assert_eq!(
        exchange["redirect_uri"],
        "https://auth.openai.com/deviceauth/callback"
    );
    for row in &records[5..] {
        assert_eq!(row.fields.len(), 3);
        assert_eq!(row.fields["grant_type"], "refresh_token");
        assert_eq!(row.fields["refresh_token"], "rotate+/=&%");
    }
}

#[tokio::test]
async fn exact_provider_only_invalid_grants_do_not_enter_polling() {
    assert_eq!(AUTH, "https://auth.openai.com");
    for provider in ["", "openai", "OpenAI-Codex", "openai-codex ", "codex-oauth"] {
        reject(request(provider).await);
        reject(refresh(provider, SENSITIVE).await);
    }
    for address in ["192.0.2.1:80", "127.0.0.1:0"] {
        reject(request_at(PROVIDER, address.parse().unwrap()).await);
    }
    for (key, value) in [
        ("user_code", json!(SENSITIVE)),
        ("user_code", json!("AB\nCD")),
        ("device_auth_id", Value::Null),
        ("expires_in", json!(0)),
        ("expires_in", json!(86_401)),
        ("access_token", json!(SENSITIVE)),
        ("error_description", json!(SENSITIVE)),
    ] {
        let server = fixture(move |_| {
            let mut raw = grant();
            raw[key] = value.clone();
            Json(raw).into_response()
        })
        .await;
        reject(request_at(PROVIDER, server.address).await);
        assert_eq!(server.seen.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn incomplete_or_conflicting_approval_never_exchanges() {
    for (key, value) in [
        ("authorization_code", Value::Null),
        ("code_verifier", json!("short")),
        ("code_challenge", json!("unrelated")),
        ("device_auth_id", json!("swapped")),
        ("user_code", json!("OTHER")),
        ("error", json!({"message":SENSITIVE})),
    ] {
        let server = fixture(move |index| {
            if index == 0 {
                return Json(grant()).into_response();
            }
            let mut raw = approved();
            raw[key] = value.clone();
            Json(raw).into_response()
        })
        .await;
        let mut pending = request_at(PROVIDER, server.address).await.unwrap();
        pending.interval = Duration::ZERO;
        reject(poll(pending).await);
        assert_eq!(server.seen.lock().unwrap().len(), 2);
    }
}

#[tokio::test]
async fn failed_code_exchange_never_polls_or_posts_twice() {
    let server = fixture(|index| match index {
        0 => Json(grant()).into_response(),
        1 => Json(approved()).into_response(),
        _ => (StatusCode::FORBIDDEN, SENSITIVE).into_response(),
    })
    .await;
    let mut pending = request_at(PROVIDER, server.address).await.unwrap();
    pending.interval = Duration::ZERO;
    reject(poll(pending).await);
    let rows = server.seen.lock().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[2].path, TOKEN);
}

#[tokio::test]
async fn expired_or_cancelled_grants_cannot_exchange() {
    let notified = Arc::new(tokio::sync::Notify::new());
    let seen = notified.clone();
    let server = fixture(move |index| {
        if index < 2 {
            Json(json!({"device_auth_id":SENSITIVE,"user_code":"ABCD-1234"})).into_response()
        } else {
            seen.notify_one();
            StatusCode::FORBIDDEN.into_response()
        }
    })
    .await;
    let mut expired = request_at(PROVIDER, server.address).await.unwrap();
    assert_eq!(expired.interval, Duration::from_secs(5));
    expired.deadline = Instant::now();
    reject(poll(expired).await);
    assert_eq!(server.seen.lock().unwrap().len(), 1);
    let mut pending = request_at(PROVIDER, server.address).await.unwrap();
    pending.interval = Duration::from_millis(50);
    let task = tokio::spawn(poll(pending));
    tokio::time::timeout(Duration::from_secs(3), notified.notified())
        .await
        .unwrap();
    task.abort();
    assert!(task.await.is_err_and(|e| e.is_cancelled()));
    let records = server.seen.lock().unwrap();
    assert!(records.iter().all(|row| row.path != TOKEN));
}

#[tokio::test]
async fn refresh_is_single_attempt_with_header_and_body_limits() {
    let server = fixture(|index| match index {
        0 => (
            StatusCode::TEMPORARY_REDIRECT,
            [(header::LOCATION, CODE)],
            SENSITIVE,
        )
            .into_response(),
        1 => (StatusCode::FORBIDDEN, SENSITIVE).into_response(),
        2 => (StatusCode::NOT_FOUND, SENSITIVE).into_response(),
        3 => format!("{SENSITIVE}{{").into_response(),
        4 => format!(
            "{}{}",
            " ".repeat(LIMIT),
            json!({"access_token":SENSITIVE,"expires_in":10})
        )
        .into_response(),
        5 => axum::body::Body::from_stream(futures_util::stream::iter([
            Ok::<_, std::io::Error>(" ".repeat(LIMIT)),
            Ok(json!({"access_token":SENSITIVE,"expires_in":10}).to_string()),
        ]))
        .into_response(),
        _ => Json(json!({"access_token":SENSITIVE,"expires_in":10})).into_response(),
    })
    .await;
    for _ in 0..6 {
        reject(refresh_at(PROVIDER, SENSITIVE, server.address).await);
    }
    reject(refresh_at(PROVIDER, "", server.address).await);
    assert_eq!(server.seen.lock().unwrap().len(), 6);
}

#[test]
fn expiry_and_account_hints_are_consistent_or_rejected() {
    let at = now().unwrap();
    let stale = jwt("acct", at - 1);
    let active = jwt("acct", at + 3600);
    for invalid in [
        json!({"access_token":stale,"expires_in":600}),
        json!({"access_token":active,"account_id":"other"}),
        json!({"access_token":active,"account_id":"acct\nextra"}),
        json!({"access_token":active,"token_type":"Basic"}),
        json!({"access_token":active,"error":SENSITIVE}),
        json!({"access_token":SENSITIVE,"expires_in":0}),
        json!({"access_token":SENSITIVE,"expires_in":u64::MAX}),
        json!({"access_token":SENSITIVE}),
        json!({"access_token":SENSITIVE,"scope":"invalid\nprivate","expires_in":10}),
        json!({"access_token":SENSITIVE,"refresh_token":"bad token","expires_in":10}),
        json!({"refresh_token":SENSITIVE,"expires_in":10}),
    ] {
        reject(token(invalid));
    }
    let tokens =
        token(json!({"access_token":active,"account_id":"acct","token_type":"Bearer"})).unwrap();
    assert_eq!(tokens.account_id.as_str(), "acct");
    assert_eq!(tokens.expires_at, at + 3600);
    assert!(tokens.refresh_token.is_empty());
    let opaque = token(json!({"access_token":"opaque","expires_in":600})).unwrap();
    assert!(opaque.account_id.is_empty());
    assert!(opaque.expires_at >= at + 600);
}

#[cfg(unix)]
fn disposable_vault() -> (tempfile::TempDir, std::path::PathBuf) {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let key = root.path().join("device.key");
    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&key)
        .unwrap();
    writeln!(file, "{}", fernet::Fernet::generate_key()).unwrap();
    (root, key)
}

#[cfg(unix)]
#[tokio::test]
async fn device_grant_binds_the_account_and_vault_through_refresh() {
    use super::super::{inspect_token, principal, status, Account, Pending};

    let (_root, key) = disposable_vault();
    let expiry = now().unwrap() + 3600;
    let server = fixture(move |i| Json(match i {
        0=>grant(), 1=>approved(),
        2=>json!({"access_token":jwt("fixture-owner",expiry),"refresh_token":"synthetic-v1","scope":"fixture-only"}),
        3=>json!({"access_token":"synthetic-access","expires_in":300}),
        4=>json!({"access_token":jwt("other-owner",expiry),"refresh_token":"synthetic-v2"}),
        5=>json!({"access_token":jwt("fixture-owner",expiry),"refresh_token":"synthetic-v3"}),
        _=>panic!("unexpected retry")
    }).into_response()).await;
    let account = || Account::open(PROVIDER, &key).unwrap();
    let mut device = request_at(PROVIDER, server.address).await.unwrap();
    device.interval = Duration::from_millis(1);
    let pending = Pending {
        account: account(),
        grant: super::super::Grant::Device(device),
    };
    assert_eq!(pending.verification().0, VERIFY);
    let row = pending.poll().await.unwrap().finish(PROVIDER).unwrap();
    let id = principal(PROVIDER, &row).unwrap();
    assert!(principal("minimax-oauth", &row).is_none());
    assert!(!row.to_string().contains("synthetic-v1"));
    assert!(!row.to_string().contains("fixture."));
    let view = status(PROVIDER, &row, expiry - 1800);
    assert!(
        view["stored"] == true
            && view["usable"] == false
            && view["disconnect_only"] == true
            && view["account_id_present"] == true
    );
    for private in ["fixture-owner", "fixture-only", "fernet:", &id] {
        assert!(!view.to_string().contains(private));
    }
    assert!(!Account::due(PROVIDER, &row, expiry - 121));
    assert!(Account::due(PROVIDER, &row, expiry - 120));
    let mut changed = row.clone();
    changed["account_id"] = "other-owner".into();
    assert_ne!(principal(PROVIDER, &changed).as_ref(), Some(&id));
    assert!(inspect_token(&account().store, PROVIDER, &changed, expiry - 121, |_| ()).is_err());
    let renewal = refresh_at(PROVIDER, "synthetic-v1", server.address)
        .await
        .unwrap();
    let next = account()
        .device_change(renewal, row, true)
        .unwrap()
        .finish(PROVIDER)
        .unwrap();
    assert_eq!(principal(PROVIDER, &next).unwrap(), id);
    assert!(next["account_id"] == "fixture-owner" && next["scope"] == "fixture-only");
    assert!(
        inspect_token(&account().store, PROVIDER, &next, now().unwrap(), |v| v
            == "synthetic-access")
        .unwrap()
    );
    let other = refresh_at(PROVIDER, "synthetic-v1", server.address)
        .await
        .unwrap();
    assert!(account().device_change(other, next.clone(), true).is_err());
    let rotated = refresh_at(PROVIDER, "synthetic-v1", server.address)
        .await
        .unwrap();
    let approval = account().device_change(rotated, next, true).unwrap();
    std::fs::write(&key, fernet::Fernet::generate_key()).unwrap();
    assert!(approval.finish(PROVIDER).is_err());
}

#[cfg(unix)]
#[test]
fn optional_refresh_does_not_make_expired_sessions_renewable() {
    use super::super::{active, editable, status, Account};

    let (_root, key) = disposable_vault();
    let managed = json!({"token_type":"Bearer","managed_external":false,"auth_flow":"device_code","client_id":CLIENT_ID});
    let tokens = token(json!({"access_token":"fixture-only","expires_in":600})).unwrap();
    let account = Account::open(PROVIDER, &key).unwrap();
    let row = account
        .device_change(tokens, managed, false)
        .unwrap()
        .finish(PROVIDER)
        .unwrap();
    let until = row["expires_at"].as_u64().unwrap();
    assert!(active(PROVIDER, &row, until - 1));
    assert!(!active(PROVIDER, &row, until));
    assert!(!Account::due(PROVIDER, &row, until));
    assert!(status(PROVIDER, &row, until)["stored"] == true);
    let mut cloud = json!({"oauth":{PROVIDER:row}});
    assert!(editable(&cloud, PROVIDER));
    for (key, value) in [
        ("managed_external", json!(true)),
        ("auth_flow", json!("codex_cli")),
        ("account_id", json!("unsafe\naccount")),
        ("provider", json!("minimax-oauth")),
        ("scope", json!(["other"])),
    ] {
        cloud["oauth"][PROVIDER][key] = value;
        assert!(!editable(&cloud, PROVIDER));
        cloud["oauth"][PROVIDER] = row.clone();
    }
}
